//! vCard / VCF 解析器（iPhone/Android 导出的联系人文件，vCard 2.1/3.0/4.0）。
//!
//! VCF 不是一行一条记录：`BEGIN:VCARD` 到 `END:VCARD` 之间是一个人的整张卡片，
//! 而且长行会折行（续行以空格/Tab 开头，Apple 导出的 PHOTO 能把几十万行 base64
//! 折在一起）。所以这里按「整文件流式 + 逻辑行展开」来解析：
//!
//! - 折行：以 ` ` / `\t` 开头的行拼回上一行（去掉续行的那个空白字符）；
//! - 二进制属性（PHOTO/LOGO/SOUND/KEY）整段丢弃，连续行一起跳，不把 base64 拼进内存；
//! - 值里的 `\,` `\;` `\n` `\\` 反转义；`ENCODING=QUOTED-PRINTABLE` 做 QP 解码；
//! - `N` 的 `姓;名;中间名;前缀;后缀` 只作兜底（有 FN 时优先用 FN）；拼姓名时若
//!   「名里含姓」或「姓里含名」，谁被包含谁就放弃，直接把包含方当最终姓名；
//! - `ADR` 的 7 段按「国家、省、市、街道、补充、邮箱、邮编」重排后落成地址；
//! - `TEL` 只收手机号（结构性校验见 `norm_phone`），座机/客服号一律丢弃；
//! - 一张卡片里没有任何有效手机号时，整张卡片的全部数据都丢弃；
//! - `NOTE` / `BDAY` / `ORG` / `EMAIL` 一律忽略，不做文本扫描也不落任何实体。
//!
//! 实体清洗/校验仍复用 `parse::field_to_entities`，与 csv/txt/sql 走完全相同的规则。

use std::collections::HashSet;
use std::path::Path;

use crate::model::{Kind, RawRow};
use crate::parse::{decode_bytes, field_to_entities, Field};

/// 值是二进制/超长 base64 的属性：整条（含折行续行）直接丢掉
const BIN_PROPS: [&str; 4] = ["PHOTO", "LOGO", "SOUND", "KEY"];

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// 按扩展名判断是不是 VCF（.vcf / .vcard）
pub fn ext_is_vcf(path: &Path) -> bool {
    matches!(ext_of(path).as_str(), "vcf" | "vcard")
}

/// 这行是不是 vCard 的开头（容忍 BOM、前后空白、大小写）
pub fn is_vcf_start(line: &str) -> bool {
    line.trim_start_matches('\u{feff}')
        .trim()
        .eq_ignore_ascii_case("BEGIN:VCARD")
}

/// 打开文件看开头几行是不是 `BEGIN:VCARD`（内容嗅探，不依赖扩展名）
pub fn head_is_vcf(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut buf = [0u8; 8192];
    let n = match f.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let text = decode_bytes(&buf[..n]);
    text.lines().take(8).any(is_vcf_start)
}

/// 一个流式 vCard 解析器：逐行喂进来，遇到 `END:VCARD` 通过回调输出一条 RawRow。
pub struct VcfParser {
    in_card: bool,
    /// 当前卡片的起始行号（写进 RawRow.line，方便回到源文件定位）
    card_line: u32,
    /// 当前 card 的 FN / N 姓名候选（FN 优先）
    fn_names: Vec<String>,
    n_names: Vec<String>,
    /// 其它已映射字段
    fields: Vec<(Field, String)>,
    /// 尚未"落定"的逻辑行（可能还有折行续行没读完）
    pending: String,
    has_pending: bool,
    pending_line: u32,
    /// pending 是 QP 编码且以 `=` 结尾 → 下一行即使是普通行也算续行（vCard 2.1 软换行）
    pending_qp: bool,
    /// 当前 pending 是二进制属性，续行直接丢弃
    skip_prop: bool,
}

impl Default for VcfParser {
    fn default() -> Self {
        Self::new()
    }
}

impl VcfParser {
    pub fn new() -> Self {
        VcfParser {
            in_card: false,
            card_line: 0,
            fn_names: Vec::new(),
            n_names: Vec::new(),
            fields: Vec::new(),
            pending: String::new(),
            has_pending: false,
            pending_line: 0,
            pending_qp: false,
            skip_prop: false,
        }
    }

    /// 喂一行（不含行尾 \r\n），行号从 1 开始。记录结束时回调产生 RawRow。
    pub fn feed_line(&mut self, raw_line: &str, line_no: u32, f: &mut dyn FnMut(RawRow)) {
        let mut line = raw_line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = line.strip_prefix('\u{feff}') {
            line = rest;
        }
        if line.is_empty() {
            return;
        }
        let starts_ws = line.starts_with(' ') || line.starts_with('\t');
        let qp_cont = !starts_ws && self.has_pending && self.pending_qp && self.pending.ends_with('=');
        if starts_ws || qp_cont {
            // 折行续行：二进制属性直接丢；普通属性去掉那个起头的空白后拼回去
            if self.skip_prop {
                return;
            }
            let add = if starts_ws { &line[1..] } else { line };
            self.pending.push_str(add);
            return;
        }
        // 新的逻辑行：先把上一条落定
        self.flush_pending(f);
        self.skip_prop = is_binary_header(line);
        if self.skip_prop {
            return;
        }
        self.pending.clear();
        self.pending.push_str(line);
        self.has_pending = true;
        self.pending_line = line_no;
        self.pending_qp = header_has_qp(line);
    }

    /// 文件读完：把最后一条还没等到下一行的属性落定，再收掉未闭合的卡片
    pub fn finish(&mut self, f: &mut dyn FnMut(RawRow)) {
        self.flush_pending(f);
        if self.in_card {
            self.emit_card(f);
        }
    }

    fn flush_pending(&mut self, f: &mut dyn FnMut(RawRow)) {
        if !self.has_pending {
            return;
        }
        self.has_pending = false;
        self.skip_prop = false;
        let line = std::mem::take(&mut self.pending);
        let ln = self.pending_line;
        self.process_property(&line, ln, f);
    }

    fn process_property(&mut self, line: &str, line_no: u32, f: &mut dyn FnMut(RawRow)) {
        let Some((head, raw_val)) = split_head_value(line) else {
            return;
        };
        let parts = split_head(head);
        let Some(raw_name) = parts.first() else { return };
        // 属性名可能带分组前缀：item1.TEL → TEL
        let name = raw_name
            .rsplit('.')
            .next()
            .unwrap_or(raw_name)
            .trim()
            .to_ascii_uppercase();
        if name.is_empty() {
            return;
        }
        let qp = parts.iter().skip(1).any(|p| {
            p.to_ascii_uppercase().contains("QUOTED-PRINTABLE")
        });
        let val = if qp {
            decode_bytes(&qp_decode(raw_val))
        } else {
            raw_val.to_string()
        };
        let val_trim = val.trim();

        if name == "BEGIN" {
            if val_trim.eq_ignore_ascii_case("VCARD") {
                // 上一张卡漏了 END:VCARD 就直接开始下一张：先把上一张收掉，别把它丢了
                if self.in_card {
                    self.emit_card(f);
                }
                self.reset_card();
                self.in_card = true;
                self.card_line = line_no;
            }
            return;
        }
        if name == "END" {
            if self.in_card {
                self.emit_card(f);
            }
            return;
        }
        if !self.in_card {
            return;
        }
        match name.as_str() {
            "FN" => {
                let v = unescape_vcard(val_trim);
                if !v.trim().is_empty() {
                    self.fn_names.push(v);
                }
            }
            "N" => {
                let comps = split_structured(val_trim);
                if let Some(n) = name_from_n(&comps) {
                    self.n_names.push(n);
                }
            }
            "TEL" => {
                // 只收手机号：整格是手机就收整格；一格塞了多个号码就逐个筛，座机/客服号一律丢弃
                let v = unescape_vcard(val_trim);
                if !v.trim().is_empty() {
                    if let Some((_, true)) = crate::normalize::norm_phone(&v) {
                        self.fields.push((Field::Phone, v));
                    } else {
                        for part in crate::normalize::split_multi(&v) {
                            if let Some((_, true)) = crate::normalize::norm_phone(part) {
                                self.fields.push((Field::Phone, part.to_string()));
                            }
                        }
                    }
                }
            }
            "ADR" => {
                let comps: Vec<String> = split_structured(val_trim)
                    .into_iter()
                    .map(|c| unescape_vcard(&c))
                    .collect();
                if let Some(a) = addr_from_adr(&comps) {
                    self.fields.push((Field::AddrHome, a));
                }
            }
            // NOTE / BDAY / ORG / EMAIL 按要求一律放弃；其它属性（TITLE/URL/X-* 等）也不是图谱实体
            _ => {}
        }
    }

    fn reset_card(&mut self) {
        self.fn_names.clear();
        self.n_names.clear();
        self.fields.clear();
    }

    fn emit_card(&mut self, f: &mut dyn FnMut(RawRow)) {
        let mut fields = std::mem::take(&mut self.fields);
        // FN 优先；没有 FN（或全是空）时才用 N 合并出来的名字
        if self.fn_names.iter().any(|s| !s.trim().is_empty()) {
            for n in self.fn_names.drain(..) {
                fields.push((Field::Name, n));
            }
        } else {
            for n in self.n_names.drain(..) {
                fields.push((Field::Name, n));
            }
        }
        self.fn_names.clear();
        self.n_names.clear();
        self.in_card = false;

        let mut ents = Vec::with_capacity(fields.len() * 2);
        for (field, v) in fields {
            field_to_entities(field, &v, &mut ents);
        }
        // 同一张卡片里同一个实体只留一份
        let mut seen: HashSet<(u8, String)> = HashSet::new();
        ents.retain(|e| seen.insert((e.kind as u8, e.key.clone())));
        // 没有有效手机号的联系人整张丢弃（姓名、地址等全部不要）
        if !ents.iter().any(|e| e.kind == Kind::Phone) {
            return;
        }
        if ents.len() >= 2 {
            f(RawRow { ents, src: 0, line: self.card_line.max(1) });
        }
    }
}

/// 找 `名字;参数...:值` 里第一个不在引号里的冒号
fn split_head_value(line: &str) -> Option<(&str, &str)> {
    let mut in_q = false;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_q = !in_q,
            ':' if !in_q => return Some((&line[..i], &line[i + 1..])),
            _ => {}
        }
    }
    None
}

/// 按不在引号里的分号切参数/结构化分量
fn split_head(head: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_q = false;
    let mut start = 0usize;
    for (i, ch) in head.char_indices() {
        match ch {
            '"' => in_q = !in_q,
            ';' if !in_q => {
                out.push(&head[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&head[start..]);
    out
}

/// 结构化字段（N/ADR）：按**未转义**的分号切段（`\;` 是值里的分号，不是分隔符）
fn split_structured(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                cur.push('\\');
                cur.push(n);
            }
        } else if c == ';' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

/// vCard 文本值反转义：`\n` `\,` `\;` `\:` `\\`
fn unescape_vcard(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some(':') => out.push(':'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// N 字段拼姓名：`姓;名;中间名;前缀;后缀`。
///
/// 通讯录里常见「名里已经带了姓」（如 姓=张、名=张三），硬拼会得到「张张三」这种脏数据。
/// 规则：谁被包含，谁就放弃，直接用包含方作为最终姓名——
///   - 名里含姓 → 直接用「名」（放弃姓）
///   - 姓里含名 → 直接用「姓」（放弃名）
///   - 互不包含 → 含中文时「姓+名+中间名」直拼；西文按「前缀 名 中间名 姓 后缀」用空格拼。
///   - 只有一段 → 直接用那一段。
fn name_from_n(parts: &[String]) -> Option<String> {
    let at = |i: usize| {
        parts
            .get(i)
            .map(|s| unescape_vcard(s.trim()))
            .filter(|s| !s.is_empty())
    };
    let family = at(0);
    let given = at(1);
    let add = at(2);
    let prefix = at(3);
    let suffix = at(4);
    // 包含判定：中文天然适用，西文统一转小写避免大小写差异导致漏判
    if let (Some(f), Some(g)) = (family.as_ref(), given.as_ref()) {
        let fl = f.to_lowercase();
        let gl = g.to_lowercase();
        if gl.contains(&fl) {
            // 名里包含姓：放弃拼接，直接用完整的「名」
            return Some(g.clone());
        }
        if fl.contains(&gl) {
            // 姓里包含名：放弃名，直接用「姓」作为最终姓名
            return Some(f.clone());
        }
    }
    let cjk = parts.iter().any(|p| p.chars().any(crate::normalize::is_cjk));
    let joined = if cjk {
        [family, given, add]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("")
    } else {
        [prefix, given, add, family, suffix]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
    };
    if joined.trim().is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// ADR 七段：`邮箱;补充;街道;城市;省;邮编;国家` → 按中文习惯拼成一条地址
fn addr_from_adr(parts: &[String]) -> Option<String> {
    let at = |i: usize| {
        parts
            .get(i)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    };
    let country = at(6).filter(|c| {
        let l = c.to_ascii_lowercase();
        !matches!(l.as_str(), "china" | "cn" | "prc") && c != "中国" && c != "中华人民共和国"
    });
    let mut s = String::new();
    // 国家 → 省 → 市 → 街道 → 补充 → 邮箱
    for x in [country, at(4), at(3), at(2), at(1), at(0)].into_iter().flatten() {
        s.push_str(&x);
    }
    if let Some(p) = at(5) {
        s.push_str(&p);
    }
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

/// 属性头是不是二进制属性（PHOTO/LOGO/SOUND/KEY 或 ENCODING=B/BASE64）
fn header_has_qp(line: &str) -> bool {
    match split_head_value(line) {
        Some((head, _)) => head.to_ascii_uppercase().contains("QUOTED-PRINTABLE"),
        None => false,
    }
}

fn is_binary_header(line: &str) -> bool {
    let Some((head, _)) = split_head_value(line) else {
        return false;
    };
    let parts = split_head(head);
    let Some(raw_name) = parts.first() else { return false };
    let name = raw_name
        .rsplit('.')
        .next()
        .unwrap_or(raw_name)
        .trim()
        .to_ascii_uppercase();
    if BIN_PROPS.contains(&name.as_str()) {
        return true;
    }
    parts.iter().skip(1).any(|p| {
        let u = p.to_ascii_uppercase();
        u == "ENCODING=B" || u == "ENCODING=BASE64" || u == "BASE64"
    })
}

/// Quoted-Printable 解码：`=XX` → 字节，`=\r\n`/孤立 `=` 软换行丢掉
fn qp_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    let hex = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    while i < b.len() {
        if b[i] == b'=' {
            if i + 2 < b.len() {
                if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                    continue;
                }
            }
            // 软换行（= 后面没有合法两位十六进制）——跳过这个等号
            i += 1;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(text: &str) -> Vec<RawRow> {
        let mut vp = VcfParser::new();
        let mut rows = Vec::new();
        let mut push = |r: RawRow| rows.push(r);
        for (i, l) in text.lines().enumerate() {
            vp.feed_line(l, i as u32 + 1, &mut push);
        }
        vp.finish(&mut push);
        rows
    }

    #[test]
    fn basic_card_name_phone_adr() {
        let vcf = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:;赵六;;;\r\nFN:赵六\r\nTEL;type=CELL:13800001111\r\nADR;type=HOME:;;示例路1号;成都市;四川省;610000;China\r\nEND:VCARD\r\n";
        let rows = parse_all(vcf);
        assert_eq!(rows.len(), 1);
        let ents = &rows[0].ents;
        assert!(ents.iter().any(|e| e.kind == Kind::Name && e.key == "赵六"), "{:?}", ents);
        assert!(ents.iter().any(|e| e.kind == Kind::Phone && e.key == "13800001111"), "{:?}", ents);
        assert!(
            ents.iter().any(|e| e.kind == Kind::Address && e.key.contains("示例路1号") && e.key.contains("四川省")),
            "{:?}",
            ents
        );
    }

    #[test]
    fn folded_note_and_photo_are_handled() {
        // NOTE 折行（按新规则整条放弃）+ PHOTO 大片 base64 折行（不能当实体）
        let mut vcf = String::new();
        vcf.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:钱七\r\n");
        vcf.push_str("TEL:13900002222\r\n");
        vcf.push_str("NOTE:第一行\\n第二行\r\n 续行内容 电话 13900003333\r\n");
        vcf.push_str("PHOTO;ENCODING=b;TYPE=JPEG:");
        for i in 0..50 {
            vcf.push_str("QUJDREVGR0g=");
            if i % 5 == 4 {
                vcf.push_str("\r\n ");
            }
        }
        vcf.push_str("\r\nBEGIN:VCARD\r\nFN:孙八\r\nTEL:13700004444\r\nEND:VCARD\r\n");
        let rows = parse_all(&vcf);
        assert_eq!(rows.len(), 2, "两张卡都有有效手机号，都应保留");
        assert!(rows.iter().any(|r| r.ents.iter().any(|e| e.kind == Kind::Name && e.key == "孙八")));
        for r in &rows {
            for e in &r.ents {
                assert!(!e.key.contains("QUJD"), "base64 被当成了实体: {:?}", e);
                // NOTE 已放弃：里面的号码不能被抽出来
                assert!(e.key != "13900003333", "NOTE 里的号码不应进入实体: {:?}", e);
            }
        }
    }

    #[test]
    fn name_containment_avoids_bad_concatenation() {
        // 名里含姓 → 直接用名；姓里含名 → 直接用姓；互不包含才正常拼
        let vcf = concat!(
            "BEGIN:VCARD\r\nN:张;张三;;;\r\nTEL:13800001111\r\nEND:VCARD\r\n",
            "BEGIN:VCARD\r\nN:欧阳娜娜;娜娜;;;\r\nTEL:13800002222\r\nEND:VCARD\r\n",
            "BEGIN:VCARD\r\nN:王;五;;;\r\nTEL:13800003333\r\nEND:VCARD\r\n",
            "BEGIN:VCARD\r\nN:Doe;John;;;\r\nTEL:13800004444\r\nEND:VCARD\r\n",
            "BEGIN:VCARD\r\nN:李;李;;;\r\nTEL:13800005555\r\nEND:VCARD\r\n",
        );
        let rows = parse_all(vcf);
        assert_eq!(rows.len(), 5);
        let names: Vec<String> = rows
            .iter()
            .map(|r| {
                let ns: Vec<&str> = r
                    .ents
                    .iter()
                    .filter(|e| e.kind == Kind::Name)
                    .map(|e| e.key.as_str())
                    .collect();
                assert_eq!(ns.len(), 1, "{:?}", ns);
                ns[0].to_string()
            })
            .collect();
        // 西文姓名经统一的 norm_name 归一化后空格会去掉（"John Doe" → "JohnDoe"），与其它格式一致
        assert_eq!(names, vec!["张三", "欧阳娜娜", "王五", "JohnDoe", "李"], "{:?}", names);
    }

    #[test]
    fn only_mobile_tel_kept_and_card_without_mobile_dropped() {
        let vcf = concat!(
            // 只有座机 → 整张卡（含姓名/地址）丢弃
            "BEGIN:VCARD\r\nFN:陆甲\r\nTEL:028-88886666\r\nADR:;;示例路1号;成都市;四川省;610000;中国\r\nEND:VCARD\r\n",
            // 座机 + 手机 → 保留，且只留手机
            "BEGIN:VCARD\r\nFN:陆乙\r\nTEL:028-88886666\r\nTEL;type=CELL:13800003333\r\nEND:VCARD\r\n",
            // 400 客服号不是手机 → 丢弃
            "BEGIN:VCARD\r\nFN:陆丙\r\nTEL:4001234567\r\nEND:VCARD\r\n",
            // 没有 TEL，只有 NOTE 里带号码（NOTE 已放弃）→ 丢弃
            "BEGIN:VCARD\r\nFN:陆丁\r\nNOTE:电话 13900001111\r\nEND:VCARD\r\n",
            // BDAY / ORG / EMAIL 即使有也不产出实体
            "BEGIN:VCARD\r\nFN:陆戊\r\nTEL:13700005555\r\nBDAY:19900101\r\nORG:某公司\r\nEMAIL:a@example.com\r\nEND:VCARD\r\n",
        );
        let rows = parse_all(vcf);
        let names: Vec<&str> = rows
            .iter()
            .flat_map(|r| r.ents.iter())
            .filter(|e| e.kind == Kind::Name)
            .map(|e| e.key.as_str())
            .collect();
        assert_eq!(names, vec!["陆乙", "陆戊"], "{:?}", names);
        for r in &rows {
            let phones: Vec<&str> = r
                .ents
                .iter()
                .filter(|e| e.kind == Kind::Phone)
                .map(|e| e.key.as_str())
                .collect();
            assert!(phones == vec!["13800003333"] || phones == vec!["13700005555"], "{:?}", phones);
            assert!(r.ents.iter().all(|e| e.kind == Kind::Name || e.kind == Kind::Phone), "{:?}", r.ents);
        }
    }

    #[test]
    fn fn_priority_and_n_fallback() {
        let vcf = "BEGIN:VCARD\r\nN:张;三;;;\r\nFN:张三\r\nTEL:13800001111\r\nEND:VCARD\r\nBEGIN:VCARD\r\nN:李;四;;;\r\nTEL:13800002222\r\nEND:VCARD\r\n";
        let rows = parse_all(vcf);
        assert_eq!(rows.len(), 2);
        for r in &rows {
            // 每张卡只应有一个姓名实体，且是干净的「张三 / 李四」
            let names: Vec<&str> = r
                .ents
                .iter()
                .filter(|e| e.kind == Kind::Name)
                .map(|e| e.key.as_str())
                .collect();
            assert_eq!(names.len(), 1, "{:?}", names);
        }
        let all_names: Vec<&str> = rows
            .iter()
            .flat_map(|r| r.ents.iter())
            .filter(|e| e.kind == Kind::Name)
            .map(|e| e.key.as_str())
            .collect();
        assert!(all_names.contains(&"张三") && all_names.contains(&"李四"), "{:?}", all_names);
    }

    #[test]
    fn item_group_and_qp() {
        let vcf = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN;ENCODING=QUOTED-PRINTABLE:=E7=8E=8B=E4=BA=94\r\nitem1.TEL:13600005555\r\nEND:VCARD\r\n";
        let rows = parse_all(vcf);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ents.iter().any(|e| e.kind == Kind::Name && e.key == "王五"), "{:?}", rows[0].ents);
        assert!(rows[0].ents.iter().any(|e| e.kind == Kind::Phone));
    }
}
