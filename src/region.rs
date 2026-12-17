//! 行政区划代码表（复用 web/region.js 里的 P/C/D 数据），给后台把「归属地关键词」
//! 合成为身份证前 6 位正则/前缀用。
//!
//! 关键词与前端 `regionOf()` 的口径保持一致：在省/市/区县全称里做子串匹配，
//! 省匹配放宽成 2 位前缀、市匹配放宽成 4 位前缀、区县匹配精确到 6 位代码。

use std::collections::BTreeSet;
use std::sync::OnceLock;

struct RegionTable {
    p: Vec<(String, String)>,
    c: Vec<(String, String)>,
    d: Vec<(String, String)>,
}

static TABLE: OnceLock<RegionTable> = OnceLock::new();

fn pairs(v: &serde_json::Value, key: &str) -> Vec<(String, String)> {
    v.get(key)
        .and_then(|x| x.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, val)| Some((k.clone(), val.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn load() -> &'static RegionTable {
    TABLE.get_or_init(|| {
        let raw = include_str!("../web/region.js");
        let json = raw
            .find('{')
            .and_then(|a| raw.rfind('}').map(|b| (a, b)))
            .and_then(|(a, b)| serde_json::from_str::<serde_json::Value>(&raw[a..=b]).ok());
        match json {
            Some(v) => RegionTable {
                p: pairs(&v, "P"),
                c: pairs(&v, "C"),
                d: pairs(&v, "D"),
            },
            None => RegionTable { p: Vec::new(), c: Vec::new(), d: Vec::new() },
        }
    })
}

/// 把归属地关键词（如「四川」「新津」「眉山」「都江堰」）换算成身份证前 6 位的前缀集合。
/// 返回的是 2/4/6 位前缀（省/市/区县），已去掉被更短前缀包含的冗余项；
/// 词表里一个都匹配不到时返回空 Vec（表示不可能命中）。
pub fn matching_prefixes(tokens: &[String]) -> Vec<String> {
    let t = load();
    let mut out: BTreeSet<String> = BTreeSet::new();
    for raw in tokens {
        let tok = raw.trim();
        if tok.is_empty() {
            continue;
        }
        // 纯数字关键词直接当行政区划前缀（2/4/6 位）
        if matches!(tok.len(), 2 | 4 | 6) && tok.bytes().all(|b| b.is_ascii_digit()) {
            out.insert(tok.to_string());
            continue;
        }
        for (code, name) in &t.p {
            if name.contains(tok) {
                out.insert(code.clone());
            }
        }
        for (code, name) in &t.c {
            if matches!(name.as_str(), "市辖区" | "县" | "省直辖县级行政区划") {
                continue;
            }
            if name.contains(tok) {
                out.insert(code.clone());
            }
        }
        for (code, name) in &t.d {
            if name.contains(tok) {
                out.insert(code.clone());
            }
        }
    }
    let all: Vec<String> = out.into_iter().collect();
    let mut keep = Vec::new();
    for p in &all {
        if all.iter().any(|q| q.len() < p.len() && p.starts_with(q.as_str())) {
            continue; // 已被省/市前缀覆盖
        }
        keep.push(p.clone());
    }
    keep
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(tok: &str) -> Vec<String> {
        matching_prefixes(&[tok.to_string()])
    }

    #[test]
    fn keyword_maps_to_code_prefixes() {
        assert_eq!(m("四川"), vec!["51"]);
        assert_eq!(m("成都"), vec!["5101"]);
        assert_eq!(m("叙永"), vec!["510524"]);
        assert_eq!(m("都江堰"), vec!["510181"]);
        // 「眉山」既包含眉山市(5114)也包含峨眉山市(511181)：两者都算，和前端 regionOf 的子串口径一致
        assert_eq!(m("眉山"), vec!["511181", "5114"]);
        assert!(m("不存在的地方xyz").is_empty());
        assert_eq!(m("510524"), vec!["510524"]);
    }

    #[test]
    fn multiple_tokens_union_and_redundancy_dropped() {
        let r = matching_prefixes(&["四川".into(), "新津".into()]);
        assert_eq!(r, vec!["51"]);
        let r = matching_prefixes(&["新津".into(), "都江堰".into()]);
        assert_eq!(r, vec!["510118", "510181"]);
    }
}
