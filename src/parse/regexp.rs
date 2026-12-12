//! 自定义正则解析：给用户兜底用。
//!
//! 用法示例：
//!   --pattern '(?P<name>[^\s,]{2,6}),(?P<id>\d{17}[\dXx]),(?P<phone>1\d{10}),(?P<addr>[^,]+)'
//!
//! 支持的捕获组名：name / family / id|idcard / phone|tel / addr|address /
//! addr_work|work / postal|zip / agent

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use regex::Regex;

use super::{field_to_entities, Field};
use crate::model::RawRow;

pub struct RegexParser {
    re: Regex,
    groups: Vec<(usize, Field)>,
}

impl RegexParser {
    pub fn new(pattern: &str) -> Result<Self> {
        let re = Regex::new(pattern).map_err(|e| anyhow!("正则编译失败: {e}"))?;
        let map: HashMap<&str, Field> = [
            ("name", Field::Name),
            ("family", Field::Family),
            ("id", Field::IdCard),
            ("idcard", Field::IdCard),
            ("phone", Field::Phone),
            ("tel", Field::Phone),
            ("addr", Field::AddrHome),
            ("address", Field::AddrHome),
            ("addr_work", Field::AddrWork),
            ("work", Field::AddrWork),
            ("postal", Field::Postal),
            ("zip", Field::Postal),
            ("agent", Field::Agent),
        ]
        .into_iter()
        .collect();

        let mut groups = Vec::new();
        for name in re.capture_names().flatten() {
            let f = map
                .get(name.to_ascii_lowercase().as_str())
                .copied()
                .ok_or_else(|| anyhow!("未知捕获组名: {name}"))?;
            let idx = re.capture_names().position(|x| x == Some(name)).unwrap();
            groups.push((idx, f));
        }
        if groups.is_empty() {
            return Err(anyhow!("正则里至少要有一个命名捕获组"));
        }
        Ok(RegexParser { re, groups })
    }

    pub fn parse_line(&self, line: &str) -> Option<RawRow> {
        let caps = self.re.captures(line)?;
        let mut ents = Vec::new();
        for (idx, f) in &self.groups {
            if let Some(m) = caps.get(*idx) {
                field_to_entities(*f, m.as_str(), &mut ents);
            }
        }
        if ents.len() < 2 {
            return None;
        }
        Some(RawRow { ents, src: 0, line: 0 })
    }
}
