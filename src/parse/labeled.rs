//! 「标签式」文本解析：姓名：赵六 身份证：5101... 电话：138...
//!
//! 不用「每个字段一条正则」，而是先定位所有标签，再取相邻标签之间的内容作为值，
//! 这样字段值里带逗号、地址很长也不会截断。

use std::sync::LazyLock;

use regex::Regex;

use super::{field_to_entities, Field};
use crate::model::RawRow;

static LABELS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(家庭其他成员|家庭成员|家属|成员|身份证号码|身份证号|身份证|证件号码|证件号|手机号码|手机号|手机|联系电话|联系方式|电话号码|固定电话|座机|固话|电话|工作地址|单位地址|办公地址|家庭住址|家庭地址|户籍地址|现住址|住址|地址|邮政编码|邮编|经办人员|经办人|办理人|录入人|审核人|采集人|姓名|名字|户主|籍贯|性别|民族|出生日期|工作单位|单位名称|备注|(?-u:\bXM\b)|(?-u:\bSFZH\b)|(?-u:\bLXDH\b)|(?-u:\bYZBM\b)|(?-u:\bJBR\b)|(?-u:\bDZ\b))",
    )
    .unwrap()
});

fn label_field(l: &str) -> Field {
    match l {
        "家庭其他成员" | "家庭成员" | "家属" | "成员" => Field::Family,
        "身份证号码" | "身份证号" | "身份证" | "证件号码" | "证件号" | "SFZH" => Field::IdCard,
        "手机号码" | "手机号" | "手机" | "联系电话" | "联系方式" | "电话号码" | "固定电话"
        | "座机" | "固话" | "电话" | "LXDH" => Field::Phone,
        "工作地址" | "单位地址" | "办公地址" => Field::AddrWork,
        "家庭住址" | "家庭地址" | "户籍地址" | "现住址" | "住址" | "地址" | "DZ" => Field::AddrHome,
        "邮政编码" | "邮编" | "YZBM" => Field::Postal,
        "经办人员" | "经办人" | "办理人" | "录入人" | "审核人" | "采集人" | "JBR" => Field::Agent,
        // 与业务无关但常出现的列：认出来并丢弃，避免它们被当成「姓名」
        "籍贯" | "性别" | "民族" | "出生日期" | "工作单位" | "单位名称" | "备注" => Field::Ignore,
        "XM" => Field::Name,
        _ => Field::Name,
    }
}

fn trim_val(s: &str) -> String {
    let s = s.trim();
    let s = s.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，' | ';' | '；' | '|' | '=')
    });
    s.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '|' | '.' | '。')
    })
    .to_string()
}

/// 是否像一条带标签的记录
pub fn looks_labeled(line: &str) -> bool {
    LABELS.find_iter(line).count() >= 2
}

pub fn parse_line(line: &str) -> Option<RawRow> {
    let ms: Vec<_> = LABELS.find_iter(line).collect();
    if ms.len() < 2 {
        return None;
    }
    let mut ents = Vec::with_capacity(ms.len());
    for (i, m) in ms.iter().enumerate() {
        let start = m.end();
        let end = ms.get(i + 1).map(|x| x.start()).unwrap_or(line.len());
        if start >= end {
            continue;
        }
        let val = trim_val(&line[start..end]);
        if val.is_empty() {
            continue;
        }
        field_to_entities(label_field(m.as_str()), &val, &mut ents);
    }
    if ents.len() < 2 {
        return None;
    }
    Some(RawRow { ents, src: 0, line: 0 })
}
