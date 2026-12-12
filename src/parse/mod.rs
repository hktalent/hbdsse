//! 解析层：把杂乱 txt / sql 变成 RawRow。
//!
//! 支持四种形态，可自动嗅探：
//! 1. labeled  「姓名：赵六 身份证：5101... 电话：138...」
//! 2. delimited CSV/TSV/竖线分隔（有无表头都行）
//! 3. sql      INSERT INTO ... VALUES (...),(...);  （支持 CREATE TABLE 列序推断）
//! 4. regex    用户自定义正则（命名捕获组 name/id/phone/addr/...）

pub mod delimited;
pub mod labeled;
pub mod regexp;
pub mod sql;
pub mod sheet;

use crate::model::{Entity, Kind, RawRow, FLAG_AGENT, FLAG_FAMILY, FLAG_ID_BAD};
use crate::normalize::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Name,
    Family,
    IdCard,
    Phone,
    AddrHome,
    AddrWork,
    Postal,
    Agent,
    Ignore,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Auto,
    Labeled,
    Delimited,
    Sql,
    Regex,
}

impl Format {
    pub fn parse(s: &str) -> Format {
        match s.to_ascii_lowercase().as_str() {
            "labeled" | "label" => Format::Labeled,
            "csv" | "tsv" | "psv" | "delimited" | "dsv" => Format::Delimited,
            "sql" => Format::Sql,
            "regex" | "re" => Format::Regex,
            _ => Format::Auto,
        }
    }
}

/// 把中文/英文列名映射到字段
pub fn map_header(h: &str) -> Field {
    let h = norm_text(h).to_lowercase();
    let h = h.trim_matches('"').trim();
    if h.is_empty() {
        return Field::Unknown;
    }
    let has = |ws: &[&str]| ws.iter().any(|w| h.contains(w));
    if has(&["家庭成员", "家属", "同住", "其他成员", "成员", "family", "relative"]) {
        return Field::Family;
    }
    if has(&["身份证", "证件号", "证件号码", "idcard", "id_card", "idno", "id_no", "sfzh", "sfz"]) {
        return Field::IdCard;
    }
    if has(&["经办", "办理人", "录入人", "审核人", "采集人", "operator", "agent", "handler", "staff"]) {
        return Field::Agent;
    }
    if has(&["邮编", "邮政", "postal", "zip"]) {
        return Field::Postal;
    }
    if has(&["单位地址", "工作地址", "办公地址", "公司地址", "work_addr", "office"]) {
        return Field::AddrWork;
    }
    if has(&[
        "地址", "住址", "住所", "居住地", "居住地址", "户籍地", "户籍所在", "通讯地址", "详细地址",
        "address", "addr", "dz", "wz",
    ]) {
        return Field::AddrHome;
    }
    if has(&["手机", "电话", "联系方式", "固话", "座机", "tel", "phone", "mobile", "lxdh"]) {
        return Field::Phone;
    }
    if has(&["姓名", "名字", "户主", "业主", "name", "xm"]) {
        return Field::Name;
    }
    if has(&["序号", "编号", "id", "no.", "备注", "remark", "时间", "日期"]) {
        return Field::Ignore;
    }
    Field::Unknown
}

/// 是不是明显的分隔符格式（一行里至少 2 个 ASCII 分隔符）
pub fn looks_delimited(s: &str) -> bool {
    s.bytes().filter(|b| matches!(b, b',' | b'\t' | b'|' | b';')).count() >= 2
}

/// 一批样本行里，按「标签式」能产出 ≥2 实体的行数
pub fn count_rows_labeled(lines: &[String]) -> usize {
    lines
        .iter()
        .filter(|l| labeled::parse_line(l).map(|r| r.ents.len() >= 2).unwrap_or(false))
        .count()
}

/// 同一批样本行里，按「分隔符」能产出 ≥2 实体的行数
pub fn count_rows_delimited(lines: &[String]) -> usize {
    let mut d = delimited::DelimParser::new(None);
    let mut ok = 0usize;
    for l in lines {
        let mut got: Vec<crate::model::RawRow> = Vec::new();
        if let Some(r) = d.feed(l) {
            got.push(r);
        }
        got.extend(d.drain());
        ok += got.iter().filter(|r| r.ents.len() >= 2).count();
    }
    ok += d.finish().iter().filter(|r| r.ents.len() >= 2).count();
    ok
}

/// 用「真解析一遍，看谁成功多」来决定整份文件走哪种形态。
/// 比只看标签个数/分隔符个数稳，尤其当前几行是表头、备注或空行时。
pub fn pick_labeled(lines: &[String]) -> bool {
    let l = count_rows_labeled(lines);
    let d = count_rows_delimited(lines);
    l > 0 && l >= d
}

/// 把「一个字段 = 一个原始字符串」落成实体（自动拆多值、清洗、校验）
pub fn field_to_entities(field: Field, raw: &str, out: &mut Vec<Entity>) {
    let raw = raw.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("null") || raw == "NULL" || raw == "\\N" {
        return;
    }
    // 列判错时的兜底：姓名/成员/经办人列里如果放的是地址，绝不能丢给 norm_name ——
    // norm_name 只保留汉字，会把「示例路12号3栋2单元501号」变成「示例路号栋单元号」，
    // 门牌号全丢。这里直接按地址收，数字一个不动。
    // 兜底两条：形态判定（含数字+关键词）或关键词计数 ≥2（省/市/区/街/号/栋/单元…）。
    // 只要像地址，就走 norm_addr —— 绝不让 norm_name 把门牌号吃掉。
    let addr_in_name_col =
        delimited::looks_like_addr(raw) || crate::normalize::addr_kw_count(raw) >= 2;

    // 强地址：关键词 ≥3 且够长，任何列都必须按地址收。
    // 否则列投票把地址判成电话列时，norm_phone 会把「…11栋1单元401室」抽成 111401 假座机。
    if raw.chars().count() >= 10 && crate::normalize::addr_kw_count(raw) >= 3 {
        if let Some(a) = norm_addr(raw) {
            let flags = if field == Field::Agent { FLAG_AGENT } else { 0 };
            out.push(Entity::new(Kind::Address, a, raw.to_string(), flags));
            return;
        }
    }

    match field {
        Field::Name if addr_in_name_col => {
            if let Some(a) = norm_addr(raw) {
                out.push(Entity::new(Kind::Address, a.clone(), raw.to_string(), 0));
            }
        }
        Field::Agent if addr_in_name_col => {
            if let Some(a) = norm_addr(raw) {
                out.push(Entity::new(Kind::Address, a.clone(), raw.to_string(), FLAG_AGENT));
            }
        }
        Field::Name => {
            if let Some(n) = norm_name(raw) {
                out.push(Entity::new(Kind::Name, n.clone(), raw.to_string(), 0));
            }
        }
        Field::Family => {
            for part in split_multi(raw) {
                if delimited::looks_like_addr(part) {
                    if let Some(a) = norm_addr(part) {
                        out.push(Entity::new(Kind::Address, a.clone(), part.to_string(), FLAG_FAMILY));
                    }
                    continue;
                }
                if let Some(n) = norm_name(part) {
                    out.push(Entity::new(Kind::Name, n.clone(), part.to_string(), FLAG_FAMILY));
                }
            }
        }
        Field::IdCard => {
            if let Some((id, ok)) = norm_id(raw) {
                // 校验位不对的号照样收（真实语料里脏数据很多，删了会丢人），
                // 但打上标记，图上可以显示"这号有问题"
                let flags = if ok { 0 } else { FLAG_ID_BAD };
                out.push(Entity::new(Kind::IdCard, id.clone(), raw.to_string(), flags));
            }
        }
        Field::Phone => {
            for part in split_multi(raw) {
                if let Some((p, _mobile)) = norm_phone(part) {
                    out.push(Entity::new(Kind::Phone, p.clone(), part.to_string(), 0));
                }
            }
        }
        Field::AddrHome | Field::AddrWork => {
            // 地址不按空格切：空格是地址内部的排版，不是分隔符
            for part in crate::normalize::split_addrs(raw) {
                if let Some(a) = norm_addr(part) {
                    out.push(Entity::new(Kind::Address, a.clone(), part.to_string(), 0));
                }
            }
        }
        Field::Postal => {
            if let Some(p) = norm_postal(raw) {
                out.push(Entity::new(Kind::Postal, p.clone(), raw.to_string(), 0));
            }
        }
        Field::Agent => {
            if let Some(n) = norm_name(raw) {
                out.push(Entity::new(Kind::Agent, n.clone(), raw.to_string(), FLAG_AGENT));
            }
        }
        Field::Ignore | Field::Unknown => {}
    }
}

#[allow(dead_code)]
/// 按「字段:值」列表组装一行记录
pub fn row_from_fields(fields: &[(Field, String)]) -> Option<RawRow> {
    let mut ents = Vec::with_capacity(fields.len());
    for (f, v) in fields {
        field_to_entities(*f, v, &mut ents);
    }
    if ents.len() < 2 {
        return None;
    }
    Some(RawRow { ents, src: 0, line: 0 })
}

/// 字节解码：先试 UTF-8，失败按 GBK/GB18030 解（国内 txt 常见）
pub fn decode_bytes(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let (cow, _, _) = encoding_rs::GB18030.decode(b);
            cow.into_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_mapping() {
        assert_eq!(map_header("身份证"), Field::IdCard);
        assert_eq!(map_header("家庭成员"), Field::Family);
        assert_eq!(map_header("家庭地址"), Field::AddrHome);
        assert_eq!(map_header("联系电话"), Field::Phone);
        assert_eq!(map_header("邮政编码"), Field::Postal);
        assert_eq!(map_header("经办人"), Field::Agent);
        assert_eq!(map_header("姓名"), Field::Name);
    }

    #[test]
    fn id_field_produces_entity() {
        let mut v = Vec::new();
        field_to_entities(Field::IdCard, "510108199712200260", &mut v);
        assert_eq!(v.len(), 1, "身份证未解析成实体");
        assert_eq!(v[0].key, "510108199712200260");
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;
    use crate::model::Kind;

    #[test]
    fn address_in_name_column_keeps_digits() {
        // 列被判成姓名时，地址里的门牌号一个都不能丢
        let mut ents = Vec::new();
        field_to_entities(Field::Name, "成都市青羊区示例路12号3栋2单元501号", &mut ents);
        assert!(ents.iter().any(|e| e.kind == Kind::Address
            && e.key.contains("12号3栋2单元501号")), "{:?}", ents);
        assert!(!ents.iter().any(|e| e.kind == Kind::Name));

        let mut ents = Vec::new();
        field_to_entities(Field::Family, "示例路12号,张三", &mut ents);
        assert!(ents.iter().any(|e| e.kind == Kind::Address && e.key.contains("12号")), "{:?}", ents);
        assert!(ents.iter().any(|e| e.kind == Kind::Name && e.key == "张三"), "{:?}", ents);
    }

    #[test]
    fn short_address_column_votes_address() {
        use crate::parse::delimited::sniff_columns;
        let f = sniff_columns(&["示例路12号".to_string()]);
        assert_eq!(f[0], Field::AddrHome, "短地址不能判成姓名");
        let f = sniff_columns(&["青羊区光华村".to_string()]);
        assert_eq!(f[0], Field::AddrHome);
        // 正常姓名不受影响
        let f = sniff_columns(&["赵六".to_string()]);
        assert_eq!(f[0], Field::Name);
    }
}
