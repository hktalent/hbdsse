//! 查询引擎：关键词检索 + 子图展开（层数 / 扇出可控）。
//!
//! 关键设计：节点记录里已经带好「各类型邻居数」，所以前端能 O(1) 知道
//! 某个节点还有没有子节点、还有多少个，不需要先取数据才知道能不能展开。

use anyhow::Result;
use serde::Serialize;

use crate::model::Kind;
use crate::store::{GraphStore, NodeRec};

#[derive(Serialize, Clone, Debug)]
pub struct NodeView {
    pub id: String,
    pub kind: &'static str,
    pub label: String,
    /// 命中记录数（"这个名字有多少人"）
    pub hits: u64,
    /// 邻居总数
    pub deg: u32,
    /// 按类型邻居数：{name:1, phone:3, ...}
    pub deg_by_kind: Vec<u32>,
    /// 层号（种子=0），前端据此限制最多 3 层
    pub level: u32,
    /// 本次返回里带上来的子节点数
    pub children_shown: u32,
    /// 是否还有没返回的子节点（>0 说明可以继续点开）
    pub has_more: bool,
    /// 这个节点是怎么被查出来的：exact=值完全相等，prefix=前缀相近，contains=子串包含。
    /// 前端据此提示"没有精确命中"，后端也只有在完全没有精确命中时才把近似结果当种子。
    #[serde(rename = "match")]
    pub match_: &'static str,
}

pub const MATCH_EXACT: &str = "exact";
pub const MATCH_PREFIX: &str = "prefix";
pub const MATCH_CONTAINS: &str = "contains";

#[derive(Serialize, Clone, Debug)]
pub struct EdgeView {
    pub source: String,
    pub target: String,
    pub weight: u32,
    pub family: bool,
    pub agent: bool,
}

#[derive(Serialize, Debug)]
pub struct SubGraph {
    pub nodes: Vec<NodeView>,
    pub edges: Vec<EdgeView>,
    pub truncated: bool,
}

pub fn hex(id: u64) -> String {
    format!("{id:016x}")
}

pub fn unhex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.trim(), 16).ok()
}

impl NodeView {
    pub fn new(id: u64, rec: &NodeRec, level: u32) -> NodeView {
        Self::new_with_deg(id, rec, level, rec.deg, false)
    }

    /// 用外部算出的（有上限的）度数构造节点视图
    pub fn new_with_deg(
        id: u64,
        rec: &NodeRec,
        level: u32,
        deg: [u32; crate::model::KIND_COUNT],
        capped: bool,
    ) -> NodeView {
        let total: u32 = deg.iter().copied().fold(0u32, u32::saturating_add);
        NodeView {
            id: hex(id),
            kind: Kind::from_u8(rec.kind).as_str(),
            label: rec.value.clone(),
            hits: rec.hits,
            deg: total,
            deg_by_kind: deg.to_vec(),
            level,
            children_shown: 0,
            has_more: total > 0 || capped,
            match_: MATCH_EXACT,
        }
    }

    /// 标上匹配方式（精确 / 前缀 / 子串），让调用方可以只拿精确的那一批
    pub fn as_match(mut self, m: &'static str) -> NodeView {
        self.match_ = m;
        self
    }
}

/// 关键词检索：先精确命中所有类型，再按需做前缀补全
/// 查询串"本身是什么"就只按那几类去试。
///
/// 以前是无脑试全部 6 类：一串长地址会被 `norm_postal` 抽掉所有字母只剩数字
/// （「…示例大道东三段示例花园小区11栋1单元401室」→ `111401`），恰好命中一个邮编，
/// 于是搜地址返回「111401 命中」。判定输入形态比暴力归一化可靠得多。
fn query_kinds(q: &str) -> Vec<Kind> {
    use crate::normalize::{addr_kw_count, is_cjk, is_digit_like, norm_text};

    if is_digit_like(q) {
        let d: String = norm_text(q).chars().filter(|c| c.is_ascii_digit()).collect();
        return match d.len() {
            6 => vec![Kind::Postal],
            7..=12 => vec![Kind::Phone],
            15 | 18 | 20 => vec![Kind::IdCard],
            _ => vec![Kind::Phone, Kind::IdCard, Kind::Postal],
        };
    }
    if q.chars().any(is_cjk) {
        // 两个以上地址关键词 = 地址，不要再去人名空间瞎试
        if addr_kw_count(q) >= 2 {
            return vec![Kind::Address];
        }
        return vec![Kind::Name, Kind::Agent, Kind::Address];
    }
    vec![
        Kind::Name,
        Kind::Phone,
        Kind::IdCard,
        Kind::Address,
        Kind::Postal,
        Kind::Agent,
    ]
}

pub fn search(store: &dyn GraphStore, q: &str, kind: Option<Kind>, limit: usize) -> Result<Vec<NodeView>> {
    let q = q.trim();
    let mut out: Vec<NodeView> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // 前缀 / 子串结果先收着：只有"精确一个都没有"时才拿出来，否则查「李刚」会把
    // 「李刚甲」「李刚乙」一起当命中，看起来像查错了人。
    let mut loose: Vec<NodeView> = Vec::new();

    // 1) 精确命中：按类型分别归一化后直接算 ID
    let kinds: Vec<Kind> = match kind {
        Some(k) => vec![k],
        None => query_kinds(q),
    };
    for k in kinds {
        let key = match k {
            Kind::Name | Kind::Agent => crate::normalize::norm_name(q),
            Kind::Phone => crate::normalize::norm_phone(q).map(|(p, _)| p),
            Kind::IdCard => crate::normalize::norm_id(q).map(|(i, _)| i),
            Kind::Address => crate::normalize::norm_addr(q),
            Kind::Postal => crate::normalize::norm_postal(q),
        };
        let Some(key) = key else { continue };
        if let Some((id, rec)) = store.find_exact(k, &key)? {
            if seen.insert(id) {
                let (deg, capped) = store.deg_of(id, 500)?;
                out.push(NodeView::new_with_deg(id, &rec, 0, deg, capped));
            }
            // 这一类型已经精确命中，就不再做前缀补全
            continue;
        }
        // 前缀相近只在姓名/地址/经办人上有意义（"只记得开头几个字"）
        if matches!(k, Kind::Name | Kind::Address | Kind::Agent) {
            for (id, rec) in store.prefix(k, &key, limit)? {
                if seen.insert(id) {
                    let (deg, capped) = store.deg_of(id, 500)?;
                    loose.push(NodeView::new_with_deg(id, &rec, 0, deg, capped).as_match(MATCH_PREFIX));
                }
            }
        }
    }

    // 2) 一个精确命中都没有，才用前缀结果顶上
    if out.is_empty() {
        out = loose;
    }

    // 3) 还是没有：子串扫描兜底（地址/姓名只记得中间几个字）
    if out.is_empty() {
        let kinds: Vec<Kind> = match kind {
            Some(k) => vec![k],
            None => vec![Kind::Address, Kind::Name, Kind::Agent],
        };
        for k in kinds {
            for (id, rec) in store.contains(k, q, limit)? {
                if seen.insert(id) {
                    let (deg, capped) = store.deg_of(id, 500)?;
                    out.push(NodeView::new_with_deg(id, &rec, 0, deg, capped).as_match(MATCH_CONTAINS));
                }
            }
        }
    }
    // 4) 同名去重：一个人可能同时以「姓名」和「经办人」两种身份入库（自己既是被记录人，
    //    也在别人的记录里当经办人）。两边的值完全一样时只留一个种子——姓名排在经办人前面，
    //    所以保留下来的是姓名节点。否则查「邓燕」会画出两个一模一样、互不相连的中心节点。
    let mut name_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    out.retain(|n| {
        if n.kind != Kind::Name.as_str() && n.kind != Kind::Agent.as_str() {
            return true;
        }
        name_seen.insert(n.label.clone())
    });
    out.sort_by(|a, b| b.hits.cmp(&a.hits));
    out.truncate(limit);
    Ok(out)
}

/// 从若干种子出发做 BFS，最多 depth 层、每节点最多 fanout 个子节点
/// allow: 每个 Kind 是否参与取邻居（None = 全部）。被关掉的类型不占 fanout 名额，
/// 否则一个邮编/经办人节点就能把 40 个位置吃光，看起来像"展开没东西"。
pub fn subgraph(
    store: &dyn GraphStore,
    seeds: &[u64],
    depth: u32,
    fanout: usize,
    allow: Option<&[bool; 6]>,
) -> Result<SubGraph> {
    use std::collections::{HashMap, VecDeque};

    let mut level: HashMap<u64, u32> = HashMap::new();
    let mut nodes: Vec<NodeView> = Vec::new();
    let mut edges: Vec<EdgeView> = Vec::new();
    let mut edge_seen: std::collections::HashSet<(u64, u64)> = std::collections::HashSet::new();
    let mut queue: VecDeque<(u64, u32)> = VecDeque::new();
    let mut truncated = false;

    for &s in seeds {
        if level.contains_key(&s) {
            continue;
        }
        if let Some(rec) = store.get_node(s)? {
            level.insert(s, 0);
            nodes.push(NodeView::new(s, &rec, 0));
            queue.push_back((s, 0));
        }
    }

    while let Some((id, lvl)) = queue.pop_front() {
        if lvl >= depth {
            continue;
        }
        // 按类型分组取候选（每类取权重最高的若干），再轮转挑选，
        // 避免「经办人 / 邮编」这种弱关联把姓名、电话、地址挤掉
        let (by_kind, total_neighbors) = store.neighbors_grouped(id, fanout, 4_000)?;
        let total = total_neighbors as usize;
        let mut picked: Vec<crate::store::Neighbor> = Vec::with_capacity(fanout);
        let mut depth_i = 0usize;
        'outer: while picked.len() < fanout {
            let mut progressed = false;
            for k in [0u8, 1, 2, 3, 4, 5] {
                if let Some(a) = allow {
                    if !a[k as usize] {
                        continue;
                    }
                }
                if let Some(v) = by_kind.get(&k) {
                    if let Some(item) = v.get(depth_i) {
                        picked.push(item.clone());
                        progressed = true;
                        if picked.len() >= fanout {
                            break 'outer;
                        }
                    }
                }
            }
            if !progressed {
                break;
            }
            depth_i += 1;
        }

        let mut shown = 0u32;
        for n in picked {
            let (a, b) = if id <= n.id { (id, n.id) } else { (n.id, id) };
            if edge_seen.insert((a, b)) {
                edges.push(EdgeView {
                    source: hex(a),
                    target: hex(b),
                    weight: n.weight,
                    family: n.flags & crate::model::FLAG_FAMILY != 0,
                    agent: n.flags & crate::model::FLAG_AGENT != 0,
                });
            }
            shown += 1;
            match level.get(&n.id).copied() {
                Some(existing) if existing <= lvl + 1 => {}
                _ => {
                    level.insert(n.id, lvl + 1);
                    let rec = NodeRec {
                        kind: n.kind,
                        hits: n.hits,
                        deg: n.deg_by_kind,
                        value: n.value.clone(),
                    };
                    nodes.push(NodeView::new(n.id, &rec, lvl + 1));
                    queue.push_back((n.id, lvl + 1));
                }
            }
        }
        let total_u = total as u32;
        if let Some(v) = nodes.iter_mut().find(|x| x.id == hex(id)) {
            v.children_shown = shown;
            v.has_more = total_u > shown;
        }
        if total_u > shown {
            truncated = true;
        }
    }

    // 度数大的排前面，画图更稳
    nodes.sort_by(|a, b| a.level.cmp(&b.level).then(b.deg.cmp(&a.deg)));
    Ok(SubGraph { nodes, edges, truncated })
}

#[cfg(test)]
mod qk {
    use super::*;

    #[test]
    fn long_address_never_becomes_postal() {
        // 回归：整串地址曾被抽成 111401 当邮编命中
        let q = "四川省成都市青羊区示例大道东三段示例花园小区11栋1单元401室";
        assert_eq!(query_kinds(q), vec![Kind::Address]);
    }

    #[test]
    fn digit_only_goes_to_numeric_spaces() {
        assert_eq!(query_kinds("111401"), vec![Kind::Postal]);
        assert_eq!(query_kinds("13900002222"), vec![Kind::Phone]);
        assert_eq!(query_kinds("139-0000-2222"), vec![Kind::Phone]);
        assert_eq!(query_kinds("510104199001011234"), vec![Kind::IdCard]);
    }

    #[test]
    fn short_name_keeps_address_prefix() {
        assert_eq!(query_kinds("赵六"), vec![Kind::Name, Kind::Agent, Kind::Address]);
    }
}
