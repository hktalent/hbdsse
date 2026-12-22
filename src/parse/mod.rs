//! 解析层：把杂乱 txt / sql 变成 RawRow。
//!
//! 支持四种形态，可自动嗅探：
//! 1. labeled  「姓名：赵六 身份证：5101... 电话：138...」
//! 2. delimited CSV/TSV/竖线分隔（有无表头都行）
//! 3. sql      INSERT INTO ... VALUES (...),(...);  （支持 CREATE TABLE 列序推断）
//! 4. regex    用户自定义正则（命名捕获组 name/id/phone/addr/...）

/// 解析规则版本。改动任何「值 → 实体」的判定（模式识别、正规化、拆行）都要 +1：
/// 断点表按版本隔离，旧版本留下的进度不会被误当成「这份文件已经解析完了」，
/// 否则换了解析器却跳过已完成文件，库里会是一半旧规则、一半新规则的混合数据。
pub const PARSE_VERSION: u32 = 4;

pub mod delimited;
pub mod detect;
pub mod ibd;
pub mod labeled;
pub mod regexp;
pub mod sql;
pub mod sheet;
pub mod vcf;

use crate::model::{Entity, Kind, RawRow, FLAG_AGENT, FLAG_FAMILY, FLAG_ID_BAD};
use crate::normalize::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Field {
    Name,
    Family,
    IdCard,
    Phone,
    AddrHome,
    AddrWork,
    Postal,
    Agent,
    /// 机构/单位名（公司、学校、医院、站所…）—— 用 Kind::Agent 存，但走 norm_org
    Org,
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
    /// vCard / VCF 联系人文件（BEGIN:VCARD…END:VCARD 多行记录）
    Vcf,
    /// MySQL InnoDB 表空间（.ibd + 同名 .frm）
    Ibd,
    /// Oracle exp/imp dmp 导出文件（需配合 dmp 抽取或 --only-dmp）
    Dmp,
}

impl Format {
    pub fn parse(s: &str) -> Format {
        match s.to_ascii_lowercase().as_str() {
            "labeled" | "label" => Format::Labeled,
            "csv" | "tsv" | "psv" | "delimited" | "dsv" => Format::Delimited,
            "sql" => Format::Sql,
            "regex" | "re" => Format::Regex,
            "vcf" | "vcard" => Format::Vcf,
            "ibd" | "mysql" | "innodb" => Format::Ibd,
            "dmp" => Format::Dmp,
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
    // 单位/公司名。必须排在「单位地址」判定之后（那是地址不是单位），
    // 并且排掉「单位电话」「公司电话」这类——它们是电话列。
    if !has(&["电话", "手机", "传真", "tel", "phone", "fax"])
        && has(&["单位", "公司", "工作单位", "所属单位", "employer", "company", "org", "corp"])
    {
        return Field::Org;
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
    // 关键词计数只算一次（下面 231 行还要用），别一个值扫三遍
    let kw = crate::normalize::addr_kw_count(raw);
    let addr_in_name_col = delimited::looks_like_addr(raw) || kw >= 2;

    // 列错位是常态：先看值自己长什么样，强形态直接覆盖列的判断。
    // 例：身份证列里放的是手机号、姓名列里放的是地址、地址列里塞了两个人的门牌。
    let v = detect::detect(raw);
    if v.junk {
        return;
    }
    if let Some(k) = v.kind {
        let same = matches!(
            (k, field),
            (crate::model::Kind::Name, Field::Name | Field::Family | Field::Agent)
                | (crate::model::Kind::IdCard, Field::IdCard)
                | (crate::model::Kind::Phone, Field::Phone)
                | (crate::model::Kind::Address, Field::AddrHome | Field::AddrWork)
                | (crate::model::Kind::Postal, Field::Postal)
        );
        let single = !raw.contains([',', '，', '、', ';', '；', '|']);
        if !same && single && v.conf >= 80 {
            let mut extra = v.flags;
            if field == Field::Family {
                extra |= FLAG_FAMILY as u32;
            }
            if field == Field::Agent {
                extra |= FLAG_AGENT as u32;
            }
            let mut tmp = Vec::new();
            field_to_entities(by_kind(k), raw, &mut tmp);
            for mut e in tmp {
                e.flags = e.flags | extra as u8;
                out.push(e);
            }
            if !out.is_empty() {
                return;
            }
        }
    }
    // 列本身判不出来（Unknown/Ignore）：从这格自由文本里捞所有能认出的字段
    if matches!(field, Field::Unknown | Field::Ignore) {
        let mut tmp = Vec::new();
        for (k, key) in detect::scan_text(raw) {
            tmp.push(crate::model::Entity::new(k, key, raw.to_string(), 0));
        }
        // 整格就是一个机构名时，scan_text 会按地址收（`四川省教育厅` 命中「省」）。
        // 但它更像单位：改成机构，否则「单位名称」列会整列变成地址。
        // 只在整格全是地址、且不含门牌号数字时才这样改，避免吞掉真正的地址。
        if tmp.iter().all(|e| e.kind == Kind::Address)
            && !raw.chars().any(|c| c.is_ascii_digit())
        {
            if let Some(o) = norm_org(raw) {
                out.push(Entity::new(Kind::Agent, o, raw.to_string(), FLAG_AGENT));
                return;
            }
        }
        out.extend(tmp);
        if !out.is_empty() {
            return;
        }
    }

    // 强地址：关键词 ≥3 且够长，任何列都必须按地址收。
    // 否则列投票把地址判成电话列时，norm_phone 会把「…11栋1单元401室」抽成 111401 假座机。
    if kw >= 3 && raw.chars().count() >= 10 {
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
            // 整格先试一次：空格/横线/括号/+86 都是排版，不是分隔符。
            // 否则「139 8001 6559」会被 split_multi 切成 139 / 8001 / 6559 三段全丢。
            if let Some((p, _m)) = norm_phone(raw) {
                out.push(Entity::new(Kind::Phone, p.clone(), raw.to_string(), 0));
            } else {
                for part in split_multi(raw) {
                    if let Some((p, _mobile)) = norm_phone(part) {
                        out.push(Entity::new(Kind::Phone, p.clone(), part.to_string(), 0));
                    }
                }
            }
        }
        Field::AddrHome | Field::AddrWork => {
            // 地址列里混着单位名是常态（`四川省教育厅` 以「省」开头，很容易被地址规则吞掉）。
            // norm_org 只认机构后缀（厅/局/公司/学校…），不看开头，所以先让它过一遍；
            // 带门牌号的（`…12号院`）会被 norm_org 的数字规则挡回去，地址不会丢。
            if let Some(o) = norm_org(raw) {
                out.push(Entity::new(Kind::Agent, o, raw.to_string(), FLAG_AGENT));
                return;
            }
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
        Field::Org => {
            // 单位列必须先按机构收：`示例省示例厅` 这种以「省」开头、汉字够长的单位名
            // 会被 looks_like_addr 判成地址，整列单位就会跑进地址里。
            if let Some(o) = norm_org(raw) {
                // 机构用 Kind::Agent 承载，打 FLAG_AGENT 标弱关联：
                // 「同公司」不等于「同一个人」，图上不该和身份证同级。
                out.push(Entity::new(Kind::Agent, o, raw.to_string(), FLAG_AGENT));
            } else if addr_in_name_col {
                // 单位列里塞地址是常见错位（「工作单位」写成门牌），按地址收
                if let Some(a) = norm_addr(raw) {
                    out.push(Entity::new(Kind::Address, a.clone(), raw.to_string(), 0));
                }
            }
        }
        Field::Ignore | Field::Unknown => {}
    }
}

fn by_kind(k: crate::model::Kind) -> Field {
    match k {
        crate::model::Kind::Name => Field::Name,
        crate::model::Kind::Phone => Field::Phone,
        crate::model::Kind::IdCard => Field::IdCard,
        crate::model::Kind::Address => Field::AddrHome,
        crate::model::Kind::Postal => Field::Postal,
        crate::model::Kind::Agent => Field::Agent,
    }
}

/// 按「字段:值」列表组装记录，必要时拆成多条（一行多人）
pub fn rows_of(fields: &[(Field, String)], line: u32) -> Vec<RawRow> {
    let mut ents = Vec::with_capacity(fields.len());
    for (f, v) in fields {
        field_to_entities(*f, v, &mut ents);
    }
    detect::split_persons(ents)
        .into_iter()
        .filter(|g| g.len() >= 2)
        .map(|ents| RawRow { ents, src: 0, line })
        .collect()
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
    fn org_not_taken_as_address() {
        // 单位名以「省」开头，地址规则会先命中；两个入口都必须优先收成机构。
        for f in [Field::Unknown, Field::AddrHome, Field::AddrWork, Field::Org] {
            let mut v = Vec::new();
            field_to_entities(f, "示例省示例厅", &mut v);
            assert!(v.iter().any(|e| e.kind == Kind::Agent), "{f:?} 未收成机构: {v:?}");
            assert!(!v.iter().any(|e| e.kind == Kind::Address), "{f:?} 误收成地址: {v:?}");
        }
        // 带门牌号的真地址不能被机构规则吞掉
        let mut v = Vec::new();
        field_to_entities(Field::AddrHome, "示例市示例区示例路12号3栋2单元501室", &mut v);
        assert!(v.iter().any(|e| e.kind == Kind::Address), "真地址丢了: {v:?}");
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
    fn mislabeled_columns_are_reclassified() {
        // 身份证列里放手机号、姓名列里放地址：都按值自己认
        let mut ents = Vec::new();
        field_to_entities(Field::IdCard, "13800000009", &mut ents);
        assert_eq!(ents.len(), 1);
        assert_eq!(ents[0].kind, Kind::Phone, "{:?}", ents);

        let mut ents = Vec::new();
        field_to_entities(Field::Phone, "510104199001011230", &mut ents);
        assert_eq!(ents[0].kind, Kind::IdCard, "{:?}", ents);

        let mut ents = Vec::new();
        field_to_entities(Field::Postal, "四川省成都市青羊区示例大道东三段示例花园小区11栋1单元401室", &mut ents);
        assert_eq!(ents[0].kind, Kind::Address, "{:?}", ents);
        assert!(ents[0].key.contains("11栋1单元401室"), "门牌号丢了: {:?}", ents);

        // 14 位时间戳不能当身份证
        let mut ents = Vec::new();
        field_to_entities(Field::IdCard, "20030901000000", &mut ents);
        assert!(ents.is_empty(), "时间戳被当成身份证: {:?}", ents);
    }

    #[test]
    fn one_row_two_people_is_split() {
        let pairs = vec![
            (Field::Name, "张三".to_string()),
            (Field::IdCard, "510104199001011230".to_string()),
            (Field::Phone, "13800000009".to_string()),
            (Field::Name, "李四".to_string()),
            (Field::IdCard, "510104199001011231".to_string()),
            (Field::Phone, "13900000001".to_string()),
        ];
        let rows = rows_of(&pairs, 7);
        assert_eq!(rows.len(), 2, "一行两个人没拆开: {:?}", rows);
        let k1: Vec<&str> = rows[0].ents.iter().map(|e| e.key.as_str()).collect();
        let k2: Vec<&str> = rows[1].ents.iter().map(|e| e.key.as_str()).collect();
        assert!(k1.contains(&"张三") && k1.contains(&"510104199001011230") && k1.contains(&"13800000009"), "{:?}", k1);
        assert!(k2.contains(&"李四") && k2.contains(&"510104199001011231") && k2.contains(&"13900000001"), "{:?}", k2);
        // 绝不能串：张三名下不能出现李四的电话
        assert!(!k1.contains(&"13900000001"), "{:?}", k1);
        assert!(!k2.contains(&"13800000009"), "{:?}", k2);
    }

    #[test]
    fn short_address_column_votes_address() {
        use crate::parse::delimited::sniff_columns;
        let f = sniff_columns(&["示例路12号".to_string()]);
        assert_eq!(f[0], Field::AddrHome, "短地址不能判成姓名");
        let f = sniff_columns(&["青羊区示例路".to_string()]);
        assert_eq!(f[0], Field::AddrHome);
        // 正常姓名不受影响
        let f = sniff_columns(&["赵六".to_string()]);
        assert_eq!(f[0], Field::Name);
    }
}
