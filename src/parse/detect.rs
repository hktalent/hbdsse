//! 模式识别层：不信任列，按值本身的形态判断它是什么。
//!
//! 真实语料里"列错"是常态：导出系统的列顺序变了、CSV 少了/多了一个分隔符、
//! Excel 里一格塞了两个人的信息、身份证列里混进了手机号。
//! 只按列名/列序判定，一次错位就会把整行的人拆错、把两个人粘成一个。
//!
//! 所以每个值都先过一遍这里：认出强形态（身份证校验位、手机号前缀、
//! 地址关键词、日期的 14 位时间戳……），强形态直接覆盖列的判断；
//! 认不出的才回落到列语义。

use crate::model::{Kind, FLAG_ID_BAD};
use crate::normalize::*;

/// 一次识别的结果。
#[derive(Clone, Copy, Debug)]
pub struct Verdict {
    pub kind: Option<Kind>,
    /// 0..=100。>=80 视为"强形态"，可以覆盖列的判断。
    pub conf: u8,
    pub flags: u32,
    /// 明显不是身份数据（14 位时间戳、精度丢失的号码），直接丢弃
    pub junk: bool,
}

impl Verdict {
    const NONE: Verdict = Verdict { kind: None, conf: 0, flags: 0, junk: false };
    fn of(kind: Kind, conf: u8) -> Verdict {
        Verdict { kind: Some(kind), conf, flags: 0, junk: false }
    }
    fn junk() -> Verdict {
        Verdict { kind: None, conf: 100, flags: 0, junk: true }
    }
}

/// 8 位日期是否真实（19900230 这种不算）
pub fn date8_ok(s: &str) -> bool {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let y: u32 = s[0..4].parse().unwrap_or(0);
    let m: u32 = s[4..6].parse().unwrap_or(0);
    let d: u32 = s[6..8].parse().unwrap_or(0);
    // 交给统一的口径：日期真实、年份 1900..今年、年龄不足百岁
    crate::normalize::birth_ok(y, m, d)
}

fn time_ok(s: &str) -> bool {
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let h: u32 = s[0..2].parse().unwrap_or(99);
    let mi: u32 = s[2..4].parse().unwrap_or(99);
    let se: u32 = s[4..6].parse().unwrap_or(99);
    h < 24 && mi < 60 && se < 60
}

/// 14 位 "YYYYMMDDhhmmss"、12 位 "YYYYMMDDhhmm" → 是时间戳，不是身份证
pub fn looks_like_timestamp(s: &str) -> bool {
    match s.len() {
        14 => date8_ok(&s[0..8]) && time_ok(&s[8..14]),
        12 => date8_ok(&s[0..8]) && s[8..12].bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

fn compact(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// 核心：认形态。
pub fn detect(raw: &str) -> Verdict {
    // 热路径：绝大多数值本来就规矩（纯 ASCII、无全角、无多余空白），
    // 这时不复制字符串，直接用原串，省掉每个值一次 String 分配。
    let owned;
    let t: &str = if needs_norm(raw) {
        owned = norm_text(raw);
        &owned
    } else {
        raw
    };
    if t.is_empty() {
        return Verdict::NONE;
    }
    // compact 只服务于数字形态（身份证/时间戳/邮编）：先把"有数字 + 长度对得上"判断掉，
    // 没数字的值（姓名、单位名、纯汉字地址）连这一趟都不做。
    let has_digit = t.as_bytes().iter().any(|b| b.is_ascii_digit());
    // 上界放到 40：`5101 0119 7402 2443 459` 这种带一堆空格的 18 位号也要能被 compact 认出来
    let need_c = has_digit && (6..=40).contains(&t.len());
    let c_owned;
    let c: &str = if need_c {
        c_owned = compact(t);
        &c_owned
    } else {
        ""
    };

    // ---- 身份证：18 位（17 数字 + 校验位），校验位合法是铁证
    if c.len() == 18 && c[..17].bytes().all(|b| b.is_ascii_digit()) {
        let last = c.as_bytes()[17];
        if last.is_ascii_digit() || last == b'X' {
            // 地区码、生日、年龄任何一项说不通，就不是身份证：
            // 51010000000000 这类占位值、2099 年出生的号，一旦当人入库，
            // 会把成百上千条无关记录连到同一个"人"上
            if !crate::normalize::id_geo_birth_ok(&c) {
                return Verdict::junk();
            }
            if id_checksum_ok(&c) {
                return Verdict::of(Kind::IdCard, 100);
            }
            // 校验位错 + 尾部 0000：Excel/Navicat 把 18 位号存成 double 丢精度，
            // 成百上千个不同的人会塌缩成同一个串，这种必须丢
            if c.ends_with("0000") {
                return Verdict::junk();
            }
            let mut v = Verdict::of(Kind::IdCard, 80);
            v.flags |= FLAG_ID_BAD as u32;
            return v;
        }
    }

    // ---- 15 位老身份证：6 位地区 + 6 位生日 + 3 位顺序码，生日必须真实
    if c.len() == 15 && all_digits(c) {
        let mut full = String::with_capacity(18);
        full.push_str(&c[0..6]);
        full.push_str("19");
        full.push_str(&c[6..15]);
        if crate::normalize::id_geo_birth_ok(&full) {
            let mut v = Verdict::of(Kind::IdCard, 70);
            v.flags |= FLAG_ID_BAD as u32;
            return v;
        }
        // 15 位数字但生日/地区说不通：不是老身份证。这里不下 junk 结论——
        // 「0086 13900001655」这类去掉国际区号后正好 15 位，还要继续往下按电话认。
    }

    // ---- 14/12 位时间戳：绝不可能是身份证
    if all_digits(c) && looks_like_timestamp(c) {
        return Verdict::junk();
    }

    // ---- 手机号：11 位、1[3-9] 开头。
    // 先交给 norm_phone：它是按"数字流"判的，空格、横线、括号、+86 前缀都只是排版，
    // 「139 8001 6559」「+86 139-8001-6559」「（139）8001 6559」都要认成同一个号。
    if let Some((_, true)) = norm_phone(t) {
        return Verdict::of(Kind::Phone, 95);
    }

    // ---- 一格塞了多个电话（13900001655/028-86660000、139…,028-…）：
    // 只要拆开后每段都是电话，这格就是电话列，别让它掉进身份证的"14–22 位宽松"分支。
    if t.contains([',', '，', '、', ';', '；', '/', '|']) {
        let parts: Vec<&str> = t
            .split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；' | '/' | '|'))
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() > 1
            && parts.iter().all(|p| norm_phone(p).is_some())
        {
            return Verdict::of(Kind::Phone, 92);
        }
    }

    // ---- 座机：区号 010 / 02x / 0[3-9]xx + 7/8 位号码，可带 - 或空格
    // 「0 开头的 10~12 位」不再一律算电话：0100002961 这种单位编码会造出假座机节点
    let sep_only = has_digit
        && t.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | ' ' | '(' | ')' | '+'));
    if sep_only {
        let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
        if (10..=12).contains(&digits.len()) && crate::normalize::landline_ok(&digits) {
            return Verdict::of(Kind::Phone, 88);
        }
    }

    let kw = addr_kw_count(t);
    let cjk_n = t.chars().filter(|c| is_cjk(*c)).count();
    let names_like = cjk_n >= 2 && kw == 0 && !has_digit;

    // ---- 地址：省/市/区/街/号/栋/单元/室 这类词出现两个以上，或带门牌号。
    // 必须排在邮编前面：地址里的门牌号拼起来也常常正好 6 位数字
    // （…11栋1单元401室 → 111401），先判邮编会把整条地址吞成邮编。
    if kw >= 2 || (kw >= 1 && t.chars().count() >= 8 && has_digit) {
        return Verdict::of(Kind::Address, if kw >= 3 { 90 } else { 82 });
    }

    // ---- 邮编：整格就是 6 位数字（带「邮编」前缀也认）。可信度低，
    // 只在列本身说"这是邮编"或列判不出来时才采用
    // 中国大陆邮编首位是 1~8；000000 / 999999 / 111111 这类是占位，不是邮编
    let postal_shape = c.len() == 6
        && all_digits(&c)
        && (b'1'..=b'8').contains(&c.as_bytes()[0])
        && !c.bytes().all(|b| b == c.as_bytes()[0]);
    if postal_shape && cjk_n == 0 && t.chars().count() <= 8 {
        return Verdict::of(Kind::Postal, 45);
    }

    // ---- 单个行政区划（成都市 / 青羊区 / 双流县 / 龙泉驿区）：带后缀又没有数字，
    // 以前会掉进姓名分支，把「成都市」记成一个人
    if cjk_n >= 2 && cjk_n <= 8 && !has_digit {
        const SUF: [char; 10] = ['省', '市', '区', '县', '州', '镇', '乡', '街', '路', '道'];
        if let Some(last) = t.chars().last() {
            if SUF.contains(&last) {
                // 82 分是为了越过 field_to_entities 的"强形态覆盖列"门槛（>=80）：
                // 姓名列里放的「成都市」必须被纠成地址，而不是记成一个人
                return Verdict::of(Kind::Address, 82);
            }
        }
    }

    // ---- 姓名：2~4 个汉字，无地址关键词、无数字
    if names_like && cjk_n <= 4 {
        // 2 字最像人名；3~4 字可能是公司/店铺（示例大厦），置信度压低，
        // 只用来兜底，不至于把单位名塞进人名
        return Verdict::of(Kind::Name, if cjk_n == 2 { 62 } else { 50 });
    }
    // 少数民族姓名：带间隔号
    if t.contains('·') && cjk_n >= 2 && kw == 0 && t.chars().count() <= 24 {
        return Verdict::of(Kind::Name, 66);
    }
    // 纯数字但没有形态：可能单位编号/工号，不当身份字段
    Verdict::NONE
}

/// 从一段自由文本里"捞"出所有身份字段（标签式或裸形态都吃）。
/// 用于列判不出来、或一格塞了整句话的情况。
pub fn scan_text(raw: &str) -> Vec<(Kind, String)> {
    let mut out: Vec<(Kind, String)> = Vec::new();
    let t = norm_text(raw);
    if t.is_empty() {
        return out;
    }
    // 1) 标签式：「姓名：张三」「身份证号 5101…」
    for (label, val) in split_labeled(&t) {
        let f = crate::parse::map_header(&label);
        let mut tmp = Vec::new();
        crate::parse::field_to_entities(f, &val, &mut tmp);
        for e in tmp {
            out.push((e.kind, e.key));
        }
    }
    // 快路径：整格就是一个 token（无空格、无标点，导出的系统表值基本都是这种）。
    // 这时不必再逐字符重建一遍字符串、也不必跑标签拆分：detect 一次就是全部结论。
    if t
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || is_cjk(c) || c == '·' || c == '-')
    {
        let v = detect(&t);
        if let Some(k) = v.kind {
            if v.conf >= 70 {
                let mut tmp = Vec::new();
                crate::parse::field_to_entities(field_of(k), &t, &mut tmp);
                for e in tmp {
                    out.push((e.kind, e.key));
                }
            }
        }
        return out;
    }

    // 2) 裸形态：按非字母数字（保留汉字）切开逐个试
    let mut cur = String::new();
    let mut flush = |cur: &mut String, out: &mut Vec<(Kind, String)>| {
        if cur.is_empty() {
            return;
        }
        let v = detect(cur);
        if let Some(k) = v.kind {
            if v.conf >= 70 {
                // 用对应类型的正规化再收一次，保证 key 和别处一致
                let mut tmp = Vec::new();
                crate::parse::field_to_entities(field_of(k), cur, &mut tmp);
                for e in tmp {
                    out.push((e.kind, e.key));
                }
            }
        }
        cur.clear();
    };
    for ch in t.chars() {
        if ch.is_ascii_alphanumeric() || is_cjk(ch) || ch == '·' || ch == '-' {
            cur.push(ch);
        } else {
            flush(&mut cur, &mut out);
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn field_of(k: Kind) -> crate::parse::Field {
    use crate::parse::Field;
    match k {
        Kind::Name => Field::Name,
        Kind::Phone => Field::Phone,
        Kind::IdCard => Field::IdCard,
        Kind::Address => Field::AddrHome,
        Kind::Postal => Field::Postal,
        Kind::Agent => Field::Agent,
    }
}

/// 「姓名：张三 电话：138…」→ [("姓名","张三"), ("电话","138…")]
fn split_labeled(t: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut idx: Vec<usize> = Vec::new();
    // 找形如 "xx:" / "xx：" 的标签起点
    let chars: Vec<char> = t.chars().collect();
    let mut i = 0usize;
    let mut last_label_end = 0usize;
    let mut cur_label = String::new();
    let mut cur_val_start = 0usize;
    while i < chars.len() {
        if chars[i] == ':' || chars[i] == '：' {
            // 往回取标签（最多 6 个字，且不含空格/分隔符）
            let mut j = i;
            let mut lab: Vec<char> = Vec::new();
            while j > 0 && lab.len() < 6 {
                let c = chars[j - 1];
                // 冒号也算边界：`a:b:c` 这种连续冒号不能让标签往回越过上一个值
                if c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，' | ';' | '；' | '|' | '、') {
                    break;
                }
                lab.push(c);
                j -= 1;
            }
            if !lab.is_empty() {
                // 收上一段的"值"；j 可能落在上一段值之前（连续冒号、标签重叠），此时没有值可收
                if !cur_label.is_empty() && cur_val_start <= j {
                    let val: String = chars[cur_val_start..j].iter().collect::<String>();
                    let val = val.trim_matches(|c: char| {
                        c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '|')
                    });
                    if !val.is_empty() {
                        out.push((cur_label.clone(), val.to_string()));
                    }
                }
                last_label_end = i + 1;
                cur_label = lab.into_iter().rev().collect();
                cur_val_start = last_label_end;
                idx.push(i);
            }
        }
        i += 1;
    }
    if !cur_label.is_empty() && cur_val_start < chars.len() {
        let val: String = chars[cur_val_start..].iter().collect::<String>();
        let val = val.trim();
        if !val.is_empty() {
            out.push((cur_label, val.to_string()));
        }
    }
    let _ = idx;
    out
}

/// 一行里塞了多个人的信息时（导出合并、列错位），把实体切成多条记录。
///
/// 触发条件只认「≥2 个不同身份证」——这是"这一行不止一个人"最硬的信号。
/// 切法：按出现顺序对齐（第 k 个姓名 ↔ 第 k 个身份证 ↔ 第 k 个电话/地址…），
/// 每种类型用各自的游标，**绝不把一个电话复制给两个人**，宁缺勿错。
/// 家庭成员标记的名字只跟第一组，不参与主对齐。
/// 只有标准长度（15/18 位）的身份证才算「多了一个人」的证据。
/// 14–22 位的脏值（地区码 51010000000000、被拼接出来的号码）不是人；
/// 拿它们当证据会把同一条记录拆成两个人，地址/电话被分到假身份证名下，
/// 造成「按身份证查不到地址、按地址却关联到一堆无关的人」。
fn is_person_id(e: &crate::model::Entity) -> bool {
    if e.kind != Kind::IdCard {
        return false;
    }
    let k = e.key.as_bytes();
    match k.len() {
        // 18 位：前 17 位必须是数字，末位是数字或 X
        18 => k[..17].iter().all(|b| b.is_ascii_digit()) && (k[17].is_ascii_digit() || k[17] == b'X'),
        // 15 位：必须全数字
        15 => k.iter().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

pub fn split_persons(ents: Vec<crate::model::Entity>) -> Vec<Vec<crate::model::Entity>> {
    use crate::model::Entity;
    let n_ids = ents.iter().filter(|e| is_person_id(e)).count();
    if n_ids < 2 {
        return vec![ents];
    }
    let n = n_ids;
    let mut groups: Vec<Vec<Entity>> = (0..n).map(|_| Vec::new()).collect();
    let mut cursor: [usize; 6] = [0; 6];
    for e in ents {
        let ki = e.kind as usize;
        let family = e.flags & crate::model::FLAG_FAMILY != 0;
        // 非标准长度的「身份证」固定跟第一组，且不推进游标：
        // 它既不可能是第二个人，也不该把后面真正的姓名/电话/地址挤到别的组。
        let weak_id = e.kind == Kind::IdCard && !is_person_id(&e);
        let slot = if family || weak_id { 0 } else { cursor[ki] };
        let slot = slot.min(n - 1);
        if !family && !weak_id {
            cursor[ki] = cursor[ki].saturating_add(1);
        }
        groups[slot].push(e);
    }
    groups.retain(|g| !g.is_empty());
    if groups.is_empty() {
        return Vec::new();
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_placeholders_are_not_person_fields() {
        // 编码进了姓名列（C1010…）不能变成"人"
        assert!(detect("C1010251006363").kind.is_none());
        // 单位编码不是座机
        assert!(detect("0100002961").kind.is_none());
        // 占位邮编
        assert!(detect("999999").kind.is_none());
        assert!(detect("000000").kind.is_none());
        // 18 位但生日是 2099 年 → 不是身份证
        assert!(detect("510104209901011234").junk);
        // 正常号仍然是身份证
        assert_eq!(detect("510104199001011230").kind, Some(Kind::IdCard));
    }

    #[test]
    fn idcard_strong() {
        let v = detect("510104199001011230");
        assert_eq!(v.kind, Some(Kind::IdCard));
        assert!(v.conf >= 90, "{:?}", v);
        // 校验位错但形态对：留着，打标记
        let v = detect("510104199001011239");
        assert_eq!(v.kind, Some(Kind::IdCard));
        assert_eq!(v.flags & FLAG_ID_BAD as u32, FLAG_ID_BAD as u32);
    }

    #[test]
    fn timestamps_are_junk_not_idcard() {
        for s in ["20030901000000", "20030919165847", "19900101000000"] {
            let v = detect(s);
            assert!(v.junk, "{} 被当成数据了: {:?}", s, v);
        }
        // 14 位的脏号码但不是时间戳，仍然按身份证收（真实库里有人为加位）
        let v = detect("51010419900101");
        assert!(!v.junk);
    }

    #[test]
    fn phone_vs_postal_vs_address() {
        assert_eq!(detect("13800000009").kind, Some(Kind::Phone));
        assert_eq!(detect("028-86661234").kind, Some(Kind::Phone));
        assert_eq!(detect("610000").kind, Some(Kind::Postal));
        let v = detect("四川省成都市青羊区示例大道东三段示例花园小区11栋1单元401室");
        assert_eq!(v.kind, Some(Kind::Address));
        assert!(v.conf >= 80);
        // 门牌号带数字的短地址
        assert_eq!(detect("示例路12号3栋2单元501号").kind, Some(Kind::Address));
    }

    #[test]
    fn name_only_when_name_like() {
        assert_eq!(detect("赵六").kind, Some(Kind::Name));
        assert_eq!(detect("欧阳娜娜").kind, Some(Kind::Name));
        // 4 字单位名和人名本来就分不开，置信度压低即可，不能当强证据
        assert!(detect("示例大厦").conf < 80);
        assert_eq!(detect("成都市青羊区示例大厦").kind, Some(Kind::Address));
    }

    #[test]
    fn scan_free_text() {
        let got = scan_text("姓名：张三 身份证：510104199001011230 电话：13800000009");
        let kinds: Vec<Kind> = got.iter().map(|(k, _)| *k).collect();
        assert!(kinds.contains(&Kind::Name), "{:?}", got);
        assert!(kinds.contains(&Kind::IdCard), "{:?}", got);
        assert!(kinds.contains(&Kind::Phone), "{:?}", got);
    }

    #[test]
    fn labeled_with_back_to_back_colons() {
        // 真实导出里出现过 "姓名::张三"、"a:b:c" 这类脏数据，曾触发切片越界 panic
        for t in [
            "姓名::张三",
            "姓名：：张三",
            "a:b:c",
            "电话::",
            "::::",
            "姓名:张三::电话:13800000001",
            "户号:12:34:56 姓名:李四",
            "姓名:",
            ":张三",
        ] {
            let got = scan_text(t);
            let _ = got.len(); // 只要不 panic 就算过
            let _ = split_labeled(t);
        }
    }

    #[test]
    fn phone_survives_formatting() {
        // 空格、横线、括号、+86 都是排版：必须是同一个号，且必须认成电话
        for t in [
            "13900001655",
            "139 8001 6559",
            "139-8001-6559",
            "+8613900001655",
            "0086 13900001655",
            "（139）8001 6559",
            "电话:13900001655",
        ] {
            let v = detect(t);
            assert_eq!(v.kind, Some(Kind::Phone), "{t} -> {:?}", v.kind);
        }
        // 一格两个号码：整格算电话，后面按分隔符拆成两条
        let v = detect("13900001655/028-86660000");
        assert_eq!(v.kind, Some(Kind::Phone), "{:?}", v.kind);
    }

    #[test]
    fn city_alone_is_address_not_person() {
        assert_eq!(detect("成都市").kind, Some(Kind::Address));
        assert_eq!(detect("青羊区").kind, Some(Kind::Address));
        // 真名不能被行政区划后缀规则误伤
        assert_eq!(detect("张三").kind, Some(Kind::Name));
        assert_eq!(detect("欧阳娜娜").kind, Some(Kind::Name));
    }

    #[test]
    fn weak_id_does_not_split_one_person() {
        use crate::model::Entity;
        let mk = |k: Kind, v: &str| Entity::new(k, v.to_string(), v.to_string(), 0);
        // 同一个人：一个 18 位身份证 + 一个 14 位地区码，外加两个地址
        let ents = vec![
            mk(Kind::IdCard, "11010519491231002X"),
            mk(Kind::IdCard, "11000000000000"),
            mk(Kind::Address, "示例路1号"),
            mk(Kind::Address, "示例大道2号"),
            mk(Kind::Phone, "13800000009"),
        ];
        let groups = split_persons(ents);
        assert_eq!(groups.len(), 1, "地区码把同一个人拆成了两条记录");
        assert_eq!(groups[0].len(), 5, "拆开后实体被分到了不同组");
    }

    #[test]
    fn two_real_ids_still_split() {
        use crate::model::Entity;
        let mk = |k: Kind, v: &str| Entity::new(k, v.to_string(), v.to_string(), 0);
        let ents = vec![
            mk(Kind::IdCard, "11010519491231002X"),
            mk(Kind::IdCard, "110105194912310021"),
            mk(Kind::Name, "张三"),
            mk(Kind::Name, "李四"),
        ];
        let groups = split_persons(ents);
        assert_eq!(groups.len(), 2, "两个真实身份证仍然要拆成两行");
    }
}