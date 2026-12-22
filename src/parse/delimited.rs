//! CSV / TSV / 竖线等分隔文本解析：有表头按表头，无表头按内容嗅探。

use super::{field_to_entities, map_header, Field};
use crate::model::RawRow;
use crate::normalize::norm_text;

pub struct DelimParser {
    /// 0 = 自动；0xFF = 中文逗号
    delim: u8,
    cols: Option<Vec<Field>>,
    /// 定列/定分隔符之前缓冲的原始行（含行号，回放时才能对上源文件）
    pending: Vec<(String, u32)>,
    /// 已经 feed 进来的行数
    lineno: u32,
    pending_bytes: usize,
    /// 定列后统一回放的已解析行
    replay: Vec<RawRow>,
}

const WARM_MIN: usize = 8; // 至少攒这么多行再定案
const WARM_MAX: usize = 40; // 最多攒这么多行
const WARM_BYTES: usize = 96 * 1024;

impl DelimParser {
    pub fn new(delim: Option<u8>) -> Self {
        DelimParser {
            delim: delim.unwrap_or(0),
            cols: None,
            pending: Vec::new(),
            lineno: 0,
            pending_bytes: 0,
            replay: Vec::new(),
        }
    }

    /// 用已定案的布局直接构造解析器。并行解析时，一个文件只定一次案，
    /// 各线程共用同一套列映射 —— 否则每个线程各猜一套，同一条数据会被解析成不同的实体。
    pub fn from_layout(delim: u8, cols: Vec<Field>) -> Self {
        DelimParser {
            delim,
            cols: Some(cols),
            pending: Vec::new(),
            lineno: 0,
            pending_bytes: 0,
            replay: Vec::new(),
        }
    }

    /// 当前已定案的 (分隔符, 列映射)，未定案返回 None
    pub fn layout(&self) -> Option<(u8, Vec<Field>)> {
        self.cols.as_ref().map(|c| (self.delim, c.clone()))
    }

    /// 取出已解析但还没交给调用方的行（预热阶段回放的行）
    pub fn drain(&mut self) -> Vec<RawRow> {
        if self.replay.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut self.replay)
        }
    }

    /// 文件读完时调用：把预热缓冲里剩下的行定案并吐出来
    pub fn finish(&mut self) -> Vec<RawRow> {
        if self.cols.is_none() && !self.pending.is_empty() {
            self.decide();
        }
        self.drain()
    }

    fn split_with(delim: u8, line: &str) -> Vec<String> {
        if delim == 0xFF {
            return line.split('，').map(|s| s.trim().to_string()).collect();
        }
        let d = delim as char;
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut in_q = false;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if in_q {
                if c == '"' {
                    if chars.peek() == Some(&'"') {
                        cur.push('"');
                        chars.next();
                    } else {
                        in_q = false;
                    }
                } else {
                    cur.push(c);
                }
            } else if c == '"' {
                in_q = true;
            } else if c == d {
                out.push(cur.trim().to_string());
                cur.clear();
            } else {
                cur.push(c);
            }
        }
        out.push(cur.trim().to_string());
        out
    }

    /// 表头行 → 列映射（已知列名 ≥3 且不含身份证/电话形态，避免把数据行当表头）
    fn header_cols(rows: &[Vec<String>]) -> Option<(Vec<Field>, usize)> {
        for (idx, r) in rows.iter().take(3).enumerate() {
            let mapped: Vec<Field> = r.iter().map(|v| map_header(v)).collect();
            let known = mapped
                .iter()
                .filter(|f| !matches!(f, Field::Unknown | Field::Ignore))
                .count();
            let data_like = r.iter().filter(|v| looks_like_id(v) || looks_like_phone(v)).count();
            if known >= 3 && data_like == 0 {
                return Some((mapped, idx));
            }
        }
        None
    }

    /// 定分隔符 + 定列：所有候选分隔符各跑一遍，取「切出有效行最多」的那个
    fn decide(&mut self) {
        let lines = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;
        let cands: &[u8] = if self.delim != 0 { &[self.delim] } else { &[b'\t', b',', b'|', b';', 0x01, 0xFF] };

        let mut best: Option<(u8, Vec<Field>, usize, Vec<Vec<String>>, Vec<u32>, usize)> = None;
        for &c in cands {
            let mut rows: Vec<Vec<String>> = Vec::with_capacity(lines.len());
            let mut lno: Vec<u32> = Vec::with_capacity(lines.len());
            for (l, n) in &lines {
                let v = Self::split_with(c, l);
                if v.len() >= 2 && !v.iter().all(|x| x.is_empty()) {
                    rows.push(v);
                    lno.push(*n);
                }
            }
            if rows.is_empty() {
                continue;
            }
            let mut skip = 0usize;
            let cols = match Self::header_cols(&rows) {
                Some((m, idx)) => {
                    skip = idx + 1;
                    m
                }
                None => vote_columns(&rows),
            };
            let usable = cols.iter().filter(|f| !matches!(f, Field::Unknown | Field::Ignore)).count();
            if usable < 2 {
                continue;
            }
            let score = rows
                .iter()
                .skip(skip)
                .filter(|v| Self::row_of(&cols, v, 0).is_some())
                .count();
            if best.as_ref().map_or(true, |(_, _, s, _, _, _)| score > *s) {
                best = Some((c, cols, score, rows, lno, skip));
            }
        }

        let Some((c, cols, _score, rows, lno, skip)) = best else {
            // 没有任何分隔符切得开：这一批只能放弃
            self.cols = Some(Vec::new());
            return;
        };
        self.delim = c;
        self.cols = Some(cols.clone());
        // 表头行必须跳过，否则「姓名」两个字会被当成一个人的名字入库
        for (i, v) in rows.iter().enumerate().skip(skip) {
            let line = lno.get(i).copied().unwrap_or(0);
            for r in Self::rows_of(&cols, v, line) {
                self.replay.push(r);
            }
        }
    }

    pub fn feed(&mut self, raw_line: &str) -> Option<RawRow> {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        self.lineno += 1;
        if line.trim().is_empty() {
            return None;
        }
        if self.cols.is_some() {
            let vals = Self::split_with(self.delim, line);
            if vals.len() < 2 {
                return None;
            }
            let cols = self.cols.as_ref().unwrap();
            let mut rows = Self::rows_of(cols, &vals, self.lineno);
            if rows.is_empty() {
                return None;
            }
            // 一行多人拆出来的第 2 条起，交给 drain() 一并吐出去
            self.replay.extend(rows.drain(1..));
            return rows.pop();
        }

        // 预热：先攒行，攒够一次定案
        self.pending_bytes += line.len();
        self.pending.push((line.to_string(), self.lineno));
        if self.pending.len() >= WARM_MAX || self.pending_bytes >= WARM_BYTES {
            self.decide();
            return None;
        }
        if self.pending.len() >= WARM_MIN {
            // 早期就能稳定切出大半行，就别再等了
            let lines = self.pending.clone();
            let cand = Self::trial(&lines);
            if cand >= self.pending.len() * 3 / 4 {
                self.decide();
            }
        }
        None
    }

    /// 试跑一遍，返回「按最佳候选能切出的有效行数」
    fn trial(lines: &[(String, u32)]) -> usize {
        let mut best = 0usize;
        for &c in &[b'\t', b',', b'|', b';', 0x01, 0xFF] {
            let mut rows = Vec::new();
            for (l, _) in lines {
                let v = Self::split_with(c, l);
                if v.len() >= 2 {
                    rows.push(v);
                }
            }
            if rows.len() * 2 < lines.len() {
                continue;
            }
            let cols = match Self::header_cols(&rows) {
                Some((m, _)) => m,
                None => vote_columns(&rows),
            };
            let usable = cols.iter().filter(|f| !matches!(f, Field::Unknown | Field::Ignore)).count();
            if usable < 2 {
                continue;
            }
            let n = rows.iter().filter(|v| Self::row_of(&cols, v, 0).is_some()).count();
            best = best.max(n);
        }
        best
    }

    fn pairs(cols: &[Field], vals: &[String]) -> Vec<(Field, String)> {
        vals.iter()
            .enumerate()
            .map(|(i, v)| (cols.get(i).copied().unwrap_or(Field::Unknown), v.clone()))
            .collect()
    }

    fn rows_of(cols: &[Field], vals: &[String], line: u32) -> Vec<RawRow> {
        if cols.is_empty() {
            return Vec::new();
        }
        super::rows_of(&Self::pairs(cols, vals), line)
    }

    fn row_of(cols: &[Field], vals: &[String], line: u32) -> Option<RawRow> {
        Self::rows_of(cols, vals, line).into_iter().next()
    }
}

fn looks_like_id(v: &str) -> bool {
    let t = norm_text(v);
    // 15 位（老身份证）、18 位（现行）是标准，但真实语料里常见被拼上前缀/后缀、
    // 或直接是 19–20 位的脏数据。只认 15/18 会让整列被判成 Unknown，整列的人全部丢掉，
    // 这比「多认一点」的代价大得多，所以放宽到 14–22 位。
    let n = t.chars().filter(|c| c.is_ascii_alphanumeric()).count();
    (14..=22).contains(&n) && t.chars().any(|c| c.is_ascii_digit())
}

fn looks_like_phone(v: &str) -> bool {
    let t = norm_text(v);
    let d = t.chars().filter(|c| c.is_ascii_digit()).count();
    let other: usize = t.chars().filter(|c| !c.is_ascii_digit() && !matches!(c, '-' | '+' | ' ')).count();
    if other != 0 {
        return false;
    }
    // 8 位日期（19900101 / 20320825）会让整列被判成「电话列」，
    // 于是每一行都把出生日期当成号码入库 —— 千万级的假电话节点就是这么来的
    if crate::normalize::date_like8(&t) {
        return false;
    }
    (7..=12).contains(&d) && !t.starts_with('0') || (11..=13).contains(&d) && t.starts_with('0')
}

fn addr_kw(v: &str) -> usize {
    // 纯 ASCII 不含任何中文关键词，先一刀切掉（热路径上是绝大多数值）
    if v.is_ascii() {
        return 0;
    }
    const SINGLE: [char; 15] =
        ['省', '市', '区', '县', '路', '街', '巷', '号', '苑', '栋', '幢', '室', '村', '镇', '乡'];
    const MULTI: [&str; 7] = ["小区", "单元", "大道", "花园", "公寓", "大厦", "号楼"];
    let mut mask = 0u32;
    for ch in v.chars() {
        if let Some(i) = SINGLE.iter().position(|c| *c == ch) {
            mask |= 1 << i;
        }
    }
    mask.count_ones() as usize + MULTI.iter().filter(|k| v.contains(*k)).count()
}

fn cjk_count(v: &str) -> usize {
    v.chars().filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c)).count()
}

/// 地址判定。原来要求「≥2 个关键词」，结果像「示例路12号」「青羊区示例路」这种短地址
/// 一个关键词都不够，整列被判成姓名，再走 norm_name 只留汉字 —— 门牌号全被吃掉
/// （成都市青羊区示例路12号3栋2单元501号 会变成 成都市青羊区示例路号栋单元号）。
/// 现在：≥2 个关键词，或「1 个关键词 + 足够长」，或「带数字 + 地址关键词」都算地址。
pub(crate) fn looks_like_addr(v: &str) -> bool {
    // 纯 ASCII 不可能有地址关键词，直接否（省掉三次全串扫描）
    if v.is_ascii() {
        return false;
    }
    let kw = addr_kw(v);
    let cjk = cjk_count(v);
    if kw >= 2 {
        return true;
    }
    if kw >= 1 && cjk >= 6 {
        return true;
    }
    let has_digit = v.chars().any(|c| c.is_ascii_digit());
    has_digit && kw >= 1 && cjk >= 4
}

fn looks_like_postal(v: &str) -> bool {
    let t = norm_text(v);
    t.len() == 6 && t.chars().all(|c| c.is_ascii_digit()) && !t.starts_with('0')
}

fn field_from_index(i: usize) -> Field {
    match i {
        0 => Field::Name,
        1 => Field::Family,
        2 => Field::IdCard,
        3 => Field::Phone,
        4 => Field::AddrHome,
        5 => Field::AddrWork,
        6 => Field::Postal,
        7 => Field::Agent,
        8 => Field::Ignore,
        _ => Field::Unknown,
    }
}

/// 多行投票定列：每列取「出现最多的非 Unknown 类型」
/// 按整列多数投票判定列类型（表头缺失或表头认不出时用）。
/// 唯一的实现：表格和文本都走它，避免两套阈值得出不同结论。
pub(crate) fn vote_columns(rows: &[Vec<String>]) -> Vec<Field> {
    let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    sniff_columns_voted(rows, width)
}

/// 单行样本的列类型判断：单值情况下多数票阈值 0.6/0.8 等价于命中即判定。
/// 单行 INSERT 的 dump 用它可避免每次 clone + 全表投票。
pub(crate) fn sniff_single_value(v: &str) -> Field {
    let t = v.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("null") {
        return Field::Unknown;
    }
    if looks_like_id(t) {
        Field::IdCard
    } else if looks_like_addr(t) {
        Field::AddrHome
    } else if looks_like_postal(t) {
        Field::Postal
    } else if looks_like_phone(t) {
        Field::Phone
    } else if looks_like_person_name(t) {
        Field::Name
    } else {
        Field::Unknown
    }
}

/// 像不像一个「人名」（用于没有表头、只能靠内容判列的场景）。
///
/// 关键是否定词表：漏了它，`工作单位` 列里的「青羊分局」「金牛分局」会被判成姓名，
/// 于是查某个手机号会冒出两个"姓名"——一个真的、一个单位名。
pub(crate) fn looks_like_person_name(v: &str) -> bool {
    let t = v.trim();
    if t.is_empty() {
        return false;
    }
    // 组织机构 / 状态 / 备注 的常见尾巴，命中就不当人名
    const NOT_NAME: [&str; 42] = [
        "分局", "派出所", "公安局", "公安", "公司", "集团", "银行", "医院", "学校", "学院", "大学",
        "中心", "街道", "社区", "委员", "政府", "法院", "检察", "支队", "大队", "中队", "工厂",
        "营业", "网点", "物业", "超市", "市场", "管理", "服务", "已", "未", "无", "注销", "死亡",
        "迁", "空挂", "备注", "不详", "未知", "待核", "核查", "正常",
    ];
    if NOT_NAME.iter().any(|k| t.contains(k)) {
        return false;
    }
    if looks_like_addr(t) {
        return false;
    }
    let cjk = cjk_count(t);
    let len = t.chars().count();
    let digits = t.chars().filter(|c| c.is_ascii_digit()).count();
    let other = len - cjk - digits;
    // 2–9 个汉字；也接受「1 个汉字 + ≤3 位序号」——导出系统会给重名加后缀（张0 / 张1），
    // 少了这一条，整列 张0…张199999 会被判成非人名，姓名整列消失。
    if other != 0 || digits > 3 {
        return false;
    }
    (2..=9).contains(&cjk) || (cjk == 1 && digits >= 1)
}

/// 按整列多数投票判定列类型（用于表头缺失/表头认不出的列）。
/// 单个单元格去猜是错的：任何 2–4 个汉字的值都会变成"姓名"。
pub(crate) fn sniff_columns_voted(sample: &[Vec<String>], width: usize) -> Vec<Field> {
    let mut out = vec![Field::Unknown; width];
    for (i, slot) in out.iter_mut().enumerate() {
        let mut vals: Vec<&str> = Vec::new();
        for row in sample {
            if let Some(v) = row.get(i) {
                let v = v.trim();
                if !v.is_empty() && !v.eq_ignore_ascii_case("null") {
                    vals.push(v);
                }
            }
        }
        if vals.is_empty() {
            continue;
        }
        let n = vals.len() as f64;
        let mut idc = 0usize;
        let mut ph = 0usize;
        let mut addr = 0usize;
        let mut postal = 0usize;
        let mut name = 0usize;
        for v in &vals {
            if looks_like_id(v) {
                idc += 1;
            } else if looks_like_addr(v) {
                addr += 1;
            } else if looks_like_postal(v) {
                postal += 1;
            } else if looks_like_phone(v) {
                ph += 1;
            } else if looks_like_person_name(v) {
                name += 1;
            }
        }
        // 姓名列要求更高的纯度：宁可判成 Unknown（丢掉），也不能把单位/备注当人名
        let cand = [
            (Field::IdCard, idc, 0.6),
            (Field::Phone, ph, 0.6),
            (Field::AddrHome, addr, 0.6),
            (Field::Postal, postal, 0.6),
            (Field::Name, name, 0.8),
        ];
        let mut best: Option<(Field, f64)> = None;
        for (f, c, thr) in cand {
            let r = c as f64 / n;
            if c > 0 && r >= thr && best.map(|(_, br)| r > br).unwrap_or(true) {
                best = Some((f, r));
            }
        }
        if let Some((f, _)) = best {
            *slot = f;
        }
    }
    out
}

pub(crate) fn sniff_columns(vals: &[String]) -> Vec<Field> {
    let mut out = vec![Field::Unknown; vals.len()];
    let mut name_seen = false;
    for (i, v) in vals.iter().enumerate() {
        let v = v.trim();
        if v.is_empty() || v.eq_ignore_ascii_case("null") {
            continue;
        }
        if looks_like_id(v) {
            out[i] = Field::IdCard;
        } else if looks_like_addr(v) {
            out[i] = Field::AddrHome;
        } else if looks_like_postal(v) {
            out[i] = Field::Postal;
        } else if looks_like_phone(v) {
            out[i] = Field::Phone;
        } else {
            let cjk = v.chars().filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c)).count();
            let len = v.chars().count();
            let digits = v.chars().filter(|c| c.is_ascii_digit()).count();
            // 姓名：2–4 个汉字；也接受「1 个汉字 + 少量数字/字母」（导出系统会给重名加序号，
            // 如 张0 / 张1 / 赵六2），否则这类列会整列判成 Unknown。
            if looks_like_person_name(v) {
                if !name_seen {
                    out[i] = Field::Name;
                    name_seen = true;
                } else if cjk >= 2 && len <= 12 {
                    out[i] = Field::Family;
                }
            } else if cjk >= 2 && len <= 12 {
                out[i] = Field::Family;
            } else if looks_like_addr(v) {
                // 兜底：值本身像地址，别因为上面长度规则判成姓名
                out[i] = Field::AddrHome;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    #[test]
    fn person_name_vetoes_orgs_and_status() {
        // 单位 / 状态 / 备注 绝不能当成人名
        for bad in ["青羊分局", "金牛分局", "成都市公安局", "XX科技有限公司", "已迁移", "注销", "备注", "四川省成都市青羊区示例路1号"] {
            assert!(!looks_like_person_name(bad), "{bad} 不该判成人名");
        }
        // 正常姓名、少数民族长名、导出系统加的序号后缀，都要认
        for good in ["张伟", "李娜", "欧阳娜娜", "阿卜杜拉买买提", "张0", "赵六2"] {
            assert!(looks_like_person_name(good), "{good} 应该判成人名");
        }
    }

    #[test]
    fn vote_columns_does_not_tag_org_column_as_name() {
        let rows: Vec<Vec<String>> = vec![
            vec!["张伟".into(), "青羊分局".into(), "13900001234".into()],
            vec!["李娜".into(), "金牛分局".into(), "13900005678".into()],
            vec!["欧阳娜娜".into(), "武侯分局".into(), "13900009999".into()],
        ];
        let cols = vote_columns(&rows);
        assert_eq!(cols[0], Field::Name);
        assert_ne!(cols[1], Field::Name, "单位列不能判成姓名");
        assert_ne!(cols[1], Field::Family);
        assert_eq!(cols[2], Field::Phone);
    }

    #[test]
    fn date_column_is_not_a_phone_column() {
        // 一列出生日期不能让整列被判成电话列，否则每行都会产出一个假号码
        assert!(!looks_like_phone("19900101"));
        assert!(!looks_like_phone("20320825"));
        assert!(looks_like_phone("13900000001"));
        assert!(looks_like_phone("028-86661234"));
        let rows: Vec<Vec<String>> = vec![
            vec!["赵六".into(), "19900101".into(), "510104199001011230".into()],
            vec!["钱七".into(), "19920315".into(), "510104199203151234".into()],
        ];
        let cols = vote_columns(&rows);
        assert_ne!(cols[1], Field::Phone, "日期列被判成了电话列");
    }

    #[test]
    fn csv_with_header() {
        let mut p = DelimParser::new(None);
        assert!(p.feed("姓名,家庭成员,身份证,电话,地址,邮编,经办人").is_none());
        assert!(p
            .feed("张三,李四,510108199712200260,13800000012,四川省成都市金牛区示例大道北段1号样板里10栋6单元123室,610090,王五")
            .is_none());
        let rows = p.finish();
        assert_eq!(rows.len(), 1, "表头要跳过，数据行要留下");
        let kinds: Vec<Kind> = rows[0].ents.iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&Kind::IdCard), "身份证没进来: {:?}", kinds);
        assert!(kinds.contains(&Kind::Name));
        assert!(kinds.contains(&Kind::Phone));
        assert!(kinds.contains(&Kind::Address));
        // 表头文字不能变成人名
        assert!(!rows[0].ents.iter().any(|e| e.raw == "姓名" || e.raw == "家庭成员"));
    }

    #[test]
    fn prose_first_line_then_pipe() {
        // 首行是说明文字、没有分隔符：不能因为首行就把整份文件判成逗号
        let mut p = DelimParser::new(None);
        assert!(p.feed("本文件为2023年社区登记数据，请勿外传").is_none());
        let mut rows = Vec::new();
        for i in 0..10 {
            let line = format!("四川省成都市金牛区天府大道北段{i}号|王小明|1390000{i:04}|5101041990030782{i:02}");
            if let Some(r) = p.feed(&line) {
                rows.push(r);
            }
            rows.extend(p.drain());
        }
        rows.extend(p.finish());
        assert_eq!(rows.len(), 10);
        assert!(rows.iter().any(|r| r.ents.iter().any(|e| e.raw == "王小明")));
    }

    #[test]
    fn column_order_phone_first() {
        // 列序不是「姓名在前」也要认对：电话,姓名,身份证
        let mut p = DelimParser::new(None);
        let mut rows = Vec::new();
        for i in 0..10 {
            let line = format!("1391111{i:04},赵六,5101051991010112{i:02}");
            if let Some(r) = p.feed(&line) {
                rows.push(r);
            }
            rows.extend(p.drain());
        }
        rows.extend(p.finish());
        assert_eq!(rows.len(), 10);
        let kinds: Vec<Kind> = rows[0].ents.iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&Kind::Phone));
        assert!(kinds.contains(&Kind::IdCard));
        assert!(rows[0].ents.iter().any(|e| e.kind == Kind::Name && e.raw == "赵六"));
    }
}


#[cfg(test)]
mod regress {
    use super::*;
    use crate::model::Kind;

    fn addrs_of(r: &crate::model::RawRow) -> Vec<String> {
        r.ents
            .iter()
            .filter(|e| e.kind == Kind::Address)
            .map(|e| e.key.clone())
            .collect()
    }

    fn drain_all(p: &mut DelimParser, lines: &[String]) -> Vec<crate::model::RawRow> {
        let mut rows = Vec::new();
        for l in lines {
            if let Some(r) = p.feed(l) {
                rows.push(r);
            }
            rows.extend(p.drain());
        }
        rows.extend(p.finish());
        rows
    }

    #[test]
    fn addr_keeps_digits_and_hyphen() {
        // 门牌号里的数字和 "-" 一个都不能丢
        let lines: Vec<String> = (0..12)
            .map(|i| {
                format!(
                    "赵六{}|5101041990010{:04}|1390000{:04}|成都市青羊区示例路12-3号3栋2单元501号",
                    i, i, i
                )
            })
            .collect();
        let mut p = DelimParser::new(None);
        let rows = drain_all(&mut p, &lines);
        assert!(!rows.is_empty(), "整份文件被丢掉了");
        for r in &rows {
            let a = addrs_of(r);
            assert_eq!(a.len(), 1, "地址被切成几段: {:?}", a);
            assert!(a[0].contains("12-3号"), "门牌号丢了: {}", a[0]);
            assert!(a[0].contains("501"), "房号丢了: {}", a[0]);
        }
    }

    #[test]
    fn addr_with_spaces_is_one_entity() {
        // 空格是地址内部排版，不是分隔符：不能切出「501号」这种碎片
        let lines: Vec<String> = (0..12)
            .map(|i| {
                format!(
                    "赵六{}|5101041990010{:04}|1390000{:04}|成都市青羊区示例路 12号 3栋 2单元 501号",
                    i, i, i
                )
            })
            .collect();
        let mut p = DelimParser::new(None);
        let rows = drain_all(&mut p, &lines);
        assert!(!rows.is_empty());
        for r in &rows {
            let a = addrs_of(r);
            assert_eq!(a.len(), 1, "带空格的地址被切碎了: {:?}", a);
            assert!(a[0].contains("12号3栋2单元501号"), "地址内容不对: {}", a[0]);
        }
    }
}
