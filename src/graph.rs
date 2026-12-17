//! 查询引擎：关键词检索 + 子图展开（层数 / 扇出可控）。
//!
//! 关键设计：节点记录里已经带好「各类型邻居数」，所以前端能 O(1) 知道
//! 某个节点还有没有子节点、还有多少个，不需要先取数据才知道能不能展开。

use anyhow::Result;
use regex::{Regex, RegexBuilder};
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
pub const MATCH_REGEX: &str = "regex";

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

/* ================= 身份证正则 / 条件合成查询 =================
   前端把查询框内容和筛选面板（性别 / 年龄 / 归属地）一并送到后台，由后台把它们
   合成为一条针对 18 位身份证号的正则，在有序字典里扫描匹配；不把候选数据拉回浏览器
   再判断性别和年龄。 */

/// 筛选面板条件（来自 /api/graph、/api/node 的查询参数）
#[derive(Clone, Debug, Default)]
pub struct IdFilter {
    /// Some(true)=男，Some(false)=女，None=不限
    pub sex_male: Option<bool>,
    pub min_age: Option<u32>,
    pub max_age: Option<u32>,
    pub regions: Vec<String>,
}

impl IdFilter {
    pub fn parse(
        sex: Option<&str>,
        min_age: Option<&str>,
        max_age: Option<&str>,
        region: Option<&str>,
    ) -> Self {
        let sex_male = match sex.map(|s| s.trim()) {
            Some("male") => Some(true),
            Some("female") => Some(false),
            _ => None,
        };
        let parse_age = |v: Option<&str>| -> Option<u32> {
            let s = v?.trim();
            if s.is_empty() {
                return None;
            }
            s.parse::<u32>().ok().filter(|n| *n <= 130)
        };
        let regions = region
            .unwrap_or("")
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '、' | ';' | '；'))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        Self {
            sex_male,
            min_age: parse_age(min_age),
            max_age: parse_age(max_age),
            regions,
        }
    }

    pub fn active(&self) -> bool {
        self.sex_male.is_some()
            || self.min_age.is_some()
            || self.max_age.is_some()
            || !self.regions.is_empty()
    }
}

/// 编译好的身份证条件匹配器：把性别 / 年龄 / 归属地合成一条正则。
pub struct IdMatcher {
    pub filter: IdFilter,
    re: Option<Regex>,
    impossible: bool,
}

impl IdMatcher {
    pub fn compile(filter: IdFilter) -> Result<Self> {
        if !filter.active() {
            return Ok(Self { filter, re: None, impossible: false });
        }
        let mut impossible = false;
        let region_part = if filter.regions.is_empty() {
            r"\d{6}".to_string()
        } else {
            let prefixes = crate::region::matching_prefixes(&filter.regions);
            if prefixes.is_empty() {
                impossible = true;
                r"\d{6}".to_string()
            } else {
                let alts: Vec<String> = prefixes
                    .iter()
                    .map(|p| match p.len() {
                        2 => format!(r"{}\d{{4}}", regex::escape(p)),
                        4 => format!(r"{}\d{{2}}", regex::escape(p)),
                        _ => regex::escape(p),
                    })
                    .collect();
                format!("(?:{})", alts.join("|"))
            }
        };
        let date_part = match age_range_regex(filter.min_age, filter.max_age, today_local()) {
            Ok(Some(r)) => r,
            Ok(None) => r"\d{8}".to_string(),
            Err(_) => {
                impossible = true;
                r"\d{8}".to_string()
            }
        };
        let sex_part = match filter.sex_male {
            Some(true) => r"\d{2}[13579]",
            Some(false) => r"\d{2}[02468]",
            None => r"\d{2}\d",
        };
        let pat = format!("^{}{}{}[0-9Xx]$", region_part, date_part, sex_part);
        let re = RegexBuilder::new(&pat)
            .case_insensitive(true)
            .build()
            .map_err(|e| anyhow::anyhow!("筛选条件合成正则失败：{e}"))?;
        Ok(Self { filter, re: Some(re), impossible })
    }

    pub fn active(&self) -> bool {
        self.re.is_some()
    }

    pub fn is_impossible(&self) -> bool {
        self.impossible
    }

    /// 这个身份证号（按 18 位字符串）是否满足筛选条件
    pub fn allows_id(&self, label: &str) -> bool {
        if self.impossible {
            return false;
        }
        match &self.re {
            Some(r) => r.is_match(label),
            None => true,
        }
    }
}

/// 查询框文本是否含正则元字符（决定走身份证正则查询还是普通关键词搜索）
pub fn is_regex_query(q: &str) -> bool {
    q.chars().any(|c| matches!(c, '^' | '$' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'))
}

/// 查询框是 6 位纯数字（身份证地区码/邮编形态）
pub fn is_region_prefix_query(q: &str) -> bool {
    q.len() == 6 && q.bytes().all(|b| b.is_ascii_digit())
}

/// 从 `^字面前缀...` 里提取可用来走字典前缀区间的固定前缀
fn literal_prefix_from_regex(pat: &str) -> Option<String> {
    let mut chars = pat.chars();
    if chars.next()? != '^' {
        return None;
    }
    let mut pref = String::new();
    for c in chars {
        if c.is_ascii_alphanumeric() {
            pref.push(c);
        } else {
            break;
        }
    }
    if pref.is_empty() { None } else { Some(pref) }
}

/// 身份证号条件查询：支持正则 / 6 位地区前缀 / 结尾通配（如 510524*），
/// 同时叠加后台合成的筛选正则，只返回满足全部条件的身份证种子。
pub fn search_id(
    store: &dyn GraphStore,
    q: &str,
    idm: Option<&IdMatcher>,
    limit: usize,
) -> Result<Vec<NodeView>> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let limit = limit.max(1);
    if let Some(m) = idm {
        if m.active() && m.is_impossible() {
            return Ok(Vec::new());
        }
    }
    enum Pat {
        Prefix(String),
        Re(Regex),
    }
    let (pat, match_kind, lit_prefix): (Pat, &'static str, Option<String>) = if is_regex_query(q) {
        // 纯数字+X/*/? 的写法按通配符翻译，免得把 `510524*` 当成「4 重复 0 次以上」
        let glob_only = q.chars().all(|c| c.is_ascii_digit() || matches!(c, 'x' | 'X' | '*' | '?'));
        let (pat_str, mut pref) = if glob_only {
            let mut p = String::from("^");
            let mut pref = String::new();
            let mut in_lit = true;
            for c in q.chars() {
                match c {
                    '*' => {
                        p.push_str("[0-9Xx]*");
                        in_lit = false;
                    }
                    '?' => {
                        p.push_str("[0-9Xx]");
                        in_lit = false;
                    }
                    c => {
                        p.push(c);
                        if in_lit {
                            pref.push(c);
                        }
                    }
                }
            }
            p.push('$');
            (p, pref)
        } else {
            let pref = literal_prefix_from_regex(q).unwrap_or_default();
            (q.to_string(), pref)
        };
        if pref.len() < 2 {
            pref.clear();
        }
        let re = RegexBuilder::new(&pat_str)
            .case_insensitive(true)
            .build()
            .map_err(|e| anyhow::anyhow!("正则表达式无效：{e}"))?;
        (
            Pat::Re(re),
            MATCH_REGEX,
            if pref.is_empty() { None } else { Some(pref) },
        )
    } else if is_region_prefix_query(q) {
        (Pat::Prefix(q.to_string()), MATCH_PREFIX, Some(q.to_string()))
    } else {
        let pref: String = q.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        (
            Pat::Prefix(q.to_string()),
            MATCH_PREFIX,
            if pref.len() >= 2 { Some(pref) } else { None },
        )
    };

    let matcher = |s: &str| -> bool {
        let ok_pat = match &pat {
            Pat::Prefix(p) => s.starts_with(p.as_str()),
            Pat::Re(r) => r.is_match(s),
        };
        ok_pat && idm.map_or(true, |m| m.allows_id(s))
    };
    // 候选多取一些：没有手机号关联的身份证会被剔除，留下的才计数到 limit
    let fetch = limit.saturating_mul(4).min(400).max(limit);
    let rows = store.scan_matching(Kind::IdCard, lit_prefix.as_deref(), fetch, &matcher)?;
    let mut out = Vec::with_capacity(limit.min(rows.len()));
    for (id, rec) in rows {
        if out.len() >= limit {
            break;
        }
        let (deg, capped) = store.deg_of(id, 500)?;
        // 没有手机号关联的身份证不输出到前端
        if deg[Kind::Phone as usize] == 0 || !has_mobile_phone(store, id)? {
            continue;
        }
        out.push(NodeView::new_with_deg(id, &rec, 0, deg, capped).as_match(match_kind));
    }
    Ok(out)
}

/// 身份证是否关联了手机号（只认 11 位、1[3-9] 开头的手机号；座机不算）
fn has_mobile_phone(store: &dyn GraphStore, id: u64) -> Result<bool> {
    let (groups, _) = store.neighbors_grouped(id, 200, 4_000)?;
    Ok(groups.get(&(Kind::Phone as u8)).map_or(false, |list| {
        list.iter().any(|n| crate::normalize::mobile_strict_ok(&n.value))
    }))
}

/* ---------- 年龄 → 出生日期正则 ---------- */

type Ymd = (i32, u32, u32);

fn leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 31,
    }
}

fn next_day((y, m, d): Ymd) -> Ymd {
    let dim = days_in_month(y, m);
    if d < dim {
        (y, m, d + 1)
    } else if m < 12 {
        (y, m + 1, 1)
    } else {
        (y + 1, 1, 1)
    }
}

fn today_local() -> Ymd {
    #[cfg(unix)]
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&t, &mut tm).is_null() {
            return (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32);
        }
    }
    utc_today()
}

/// 系统时区取不到时的兜底：按 UTC 秒换算年月日
fn utc_today() -> Ymd {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let z = secs / 86_400 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

const VALID_MMDD: &str = r"(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01])";
const FULL_DAY: &str = r"(?:0[1-9]|[12]\d|3[01])";

/// 某一年内的日期区间（YYYYMMDD）正则；整年走紧凑写法，边界年份枚举到日
fn year_partial_regex(y: i32, sm: u32, sd: u32, em: u32, ed: u32) -> String {
    if sm == 1 && sd == 1 && em == 12 && ed == 31 {
        return format!("{}{}", y, VALID_MMDD);
    }
    let mut alts: Vec<String> = Vec::new();
    let mut m = sm;
    while m <= em {
        let dim = days_in_month(y, m);
        let d1 = if m == sm { sd } else { 1 };
        let d2 = if m == em { ed } else { dim };
        if d1 == 1 && d2 == dim {
            // 把连续整月合并成一组
            let mut months = Vec::new();
            while m <= em {
                let dd1 = if m == sm { sd } else { 1 };
                let dd2 = if m == em { ed } else { days_in_month(y, m) };
                if dd1 == 1 && dd2 == days_in_month(y, m) {
                    months.push(format!("{:02}", m));
                    m += 1;
                } else {
                    break;
                }
            }
            let mpat = if months.len() == 1 {
                months[0].clone()
            } else {
                format!("(?:{})", months.join("|"))
            };
            alts.push(format!("{}{}", mpat, FULL_DAY));
        } else {
            let days: Vec<String> = (d1..=d2).map(|d| format!("{:02}", d)).collect();
            alts.push(format!("{:02}(?:{})", m, days.join("|")));
            m += 1;
        }
    }
    if alts.len() == 1 {
        format!("{}{}", y, alts[0])
    } else {
        format!("{}(?:{})", y, alts.join("|"))
    }
}

fn date_range_regex(lo: Ymd, hi: Ymd) -> String {
    if lo.0 == hi.0 {
        return year_partial_regex(lo.0, lo.1, lo.2, hi.1, hi.2);
    }
    let mut parts: Vec<String> = Vec::new();
    parts.push(year_partial_regex(lo.0, lo.1, lo.2, 12, 31));
    let fy1 = lo.0 + 1;
    let fy2 = hi.0 - 1;
    if fy1 <= fy2 {
        let years: Vec<String> = (fy1..=fy2).map(|y| y.to_string()).collect();
        let ypat = if years.len() == 1 {
            years[0].clone()
        } else {
            format!("(?:{})", years.join("|"))
        };
        parts.push(format!("{}{}", ypat, VALID_MMDD));
    }
    parts.push(year_partial_regex(hi.0, 1, 1, hi.1, hi.2));
    format!("(?:{})", parts.join("|"))
}

/// 年龄段 → 出生日期正则；返回 None 表示没有年龄限制。
/// 年龄含端点：[min, max] 对应当前日期下的生日闭区间。
fn age_range_regex(min_age: Option<u32>, max_age: Option<u32>, today: Ymd) -> Result<Option<String>> {
    if min_age.is_none() && max_age.is_none() {
        return Ok(None);
    }
    if let (Some(mn), Some(mx)) = (min_age, max_age) {
        if mn > mx {
            anyhow::bail!("最小年龄大于最大年龄");
        }
    }
    let (y0, m0, d0) = today;
    let lo: Ymd = match max_age {
        Some(mx) => {
            let base_y = y0 - mx as i32 - 1;
            if base_y < 1900 {
                (1900, 1, 1)
            } else {
                let nd = next_day((base_y, m0, d0));
                if nd.0 < 1900 { (1900, 1, 1) } else { nd }
            }
        }
        None => (1900, 1, 1),
    };
    let hi: Ymd = match min_age {
        Some(mn) => {
            let uy = y0 - mn as i32;
            if uy < 1900 {
                // 下限大到不可能有人满足
                anyhow::bail!("年龄下限过大");
            }
            (uy, m0, d0)
        }
        None => today,
    };
    // 元组按 (年,月,日) 字典序即日期序
    if lo > hi {
        anyhow::bail!("年龄范围内没有合法生日");
    }
    Ok(Some(date_range_regex(lo, hi)))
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
    subgraph_filtered(store, seeds, depth, fanout, allow, None)
}

/// 带身份证筛选的 BFS：idm 生效时，钻探出来的身份证邻居在后台就按性别/年龄/归属地
/// 过滤掉（不把不满足条件的号送到浏览器再筛）；姓名/经办人节点按其身份证邻居联动保留。
pub fn subgraph_filtered(
    store: &dyn GraphStore,
    seeds: &[u64],
    depth: u32,
    fanout: usize,
    allow: Option<&[bool; 6]>,
    idm: Option<&IdMatcher>,
) -> Result<SubGraph> {
    use std::collections::{HashMap, VecDeque};

    let mut level: HashMap<u64, u32> = HashMap::new();
    let mut nodes: Vec<NodeView> = Vec::new();
    let mut edges: Vec<EdgeView> = Vec::new();
    let mut edge_seen: std::collections::HashSet<(u64, u64)> = std::collections::HashSet::new();
    let mut queue: VecDeque<(u64, u32)> = VecDeque::new();
    let mut truncated = false;
    let mut name_keep_cache: HashMap<u64, bool> = HashMap::new();
    let idm_active = idm.map_or(false, |m| m.active());
    if let Some(m) = idm {
        if idm_active && m.is_impossible() {
            // 条件不可能命中：只保留种子本身，不展开任何邻居
            for &s in seeds {
                if level.contains_key(&s) {
                    continue;
                }
                if let Some(rec) = store.get_node(s)? {
                    level.insert(s, 0);
                    nodes.push(NodeView::new(s, &rec, 0));
                }
            }
            return Ok(SubGraph { nodes, edges, truncated });
        }
    }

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
            // 后台按筛选条件过滤邻居：身份证按号本身判定；姓名/经办人按是否连着
            // 「符合条件的身份证」联动（一个身份证邻居都没有的保留，和原前端规则一致）
            if idm_active {
                let m = idm.unwrap();
                let keep = match Kind::from_u8(n.kind) {
                    Kind::IdCard => m.allows_id(&n.value),
                    Kind::Name | Kind::Agent => {
                        if let Some(v) = name_keep_cache.get(&n.id) {
                            *v
                        } else {
                            let (groups, _) = store.neighbors_grouped(n.id, 200, 2_000)?;
                            let keep = match groups.get(&(Kind::IdCard as u8)) {
                                Some(list) if !list.is_empty() => {
                                    list.iter().any(|nb| m.allows_id(&nb.value))
                                }
                                _ => true,
                            };
                            name_keep_cache.insert(n.id, keep);
                            keep
                        }
                    }
                    _ => true,
                };
                if !keep {
                    continue;
                }
            }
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

#[cfg(test)]
mod idq {
    use super::*;
    use crate::store::Neighbor;
    use std::collections::HashMap;

    #[test]
    fn age_range_regex_boundaries() {
        let today = (2026, 12, 17);
        let pat = age_range_regex(Some(15), Some(23), today).unwrap().unwrap();
        let re = Regex::new(&pat).unwrap();
        // 15~23 岁：2002-12-18 ~ 2011-12-17（含端点）
        assert!(re.is_match("20021218"));
        assert!(!re.is_match("20021217"));
        assert!(re.is_match("20111217"));
        assert!(!re.is_match("20111218"));
        assert!(re.is_match("20050615"));
        assert!(!re.is_match("20021130"));

        // 只限下限：≥18 岁 → <= 2008-12-17
        let pat = age_range_regex(Some(18), None, today).unwrap().unwrap();
        let re = Regex::new(&pat).unwrap();
        assert!(re.is_match("20081217"));
        assert!(!re.is_match("20081218"));
        assert!(re.is_match("19900101"));

        // 只限上限：≤22 岁 → >= 2003-12-18
        let pat = age_range_regex(None, Some(22), today).unwrap().unwrap();
        let re = Regex::new(&pat).unwrap();
        assert!(re.is_match("20031218"));
        assert!(!re.is_match("20031217"));
        assert!(re.is_match("20260101"));

        assert!(age_range_regex(Some(30), Some(20), today).is_err());
        assert!(age_range_regex(None, None, today).unwrap().is_none());
    }

    #[test]
    fn matcher_synthesizes_sex_and_region() {
        // 510524 19900101 001 4：第 17 位=1 奇数 → 男
        let male = "510524199001010014";
        // 510524 19900101 002 4：第 17 位=2 偶数 → 女
        let female = "510524199001010024";

        let m = IdMatcher::compile(IdFilter::parse(Some("male"), None, None, None)).unwrap();
        assert!(m.allows_id(male));
        assert!(!m.allows_id(female));

        let m = IdMatcher::compile(IdFilter::parse(Some("female"), None, None, None)).unwrap();
        assert!(m.allows_id(female));
        assert!(!m.allows_id(male));

        // 归属地：四川(51) + 新津(510118)
        let m = IdMatcher::compile(IdFilter::parse(None, None, None, Some("新津"))).unwrap();
        assert!(m.allows_id("510118199001010014"));
        assert!(!m.allows_id("510181199001010014"));
        let m = IdMatcher::compile(IdFilter::parse(None, None, None, Some("四川"))).unwrap();
        assert!(m.allows_id("510181199001010014"));
        assert!(!m.allows_id("520181199001010014"));

        // 词表里匹配不到 → 不可能命中
        let m = IdMatcher::compile(IdFilter::parse(None, None, None, Some("不存在xyz"))).unwrap();
        assert!(m.is_impossible());
        assert!(!m.allows_id(male));
    }

    struct MockStore {
        items: Vec<(u64, NodeRec)>,
        neigh: HashMap<u64, Vec<Neighbor>>,
    }

    impl MockStore {
        fn new(items: Vec<(u64, &str)>) -> Self {
            let items = items
                .into_iter()
                .map(|(id, v)| {
                    (
                        id,
                        NodeRec { kind: Kind::IdCard as u8, hits: 1, deg: [0; 6], value: v.to_string() },
                    )
                })
                .collect();
            Self { items, neigh: HashMap::new() }
        }
    }

    impl GraphStore for MockStore {
        fn get_node(&self, id: u64) -> Result<Option<NodeRec>> {
            Ok(self.items.iter().find(|(i, _)| *i == id).map(|(_, r)| r.clone()))
        }
        fn find_exact(&self, _k: Kind, _key: &str) -> Result<Option<(u64, NodeRec)>> {
            Ok(None)
        }
        fn prefix(&self, _k: Kind, _p: &str, _l: usize) -> Result<Vec<(u64, NodeRec)>> {
            Ok(Vec::new())
        }
        fn scan_matching(
            &self,
            _kind: Kind,
            prefix: Option<&str>,
            limit: usize,
            matcher: &(dyn Fn(&str) -> bool + Sync),
        ) -> Result<Vec<(u64, NodeRec)>> {
            let mut out = Vec::new();
            for (id, rec) in &self.items {
                if let Some(p) = prefix {
                    if !rec.value.starts_with(p) {
                        continue;
                    }
                }
                if matcher(&rec.value) {
                    out.push((*id, rec.clone()));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            Ok(out)
        }
        fn deg_of(&self, id: u64, _cap: usize) -> Result<([u32; 6], bool)> {
            let mut deg = [0u32; 6];
            if let Some(list) = self.neigh.get(&id) {
                for nb in list {
                    if (nb.kind as usize) < 6 {
                        deg[nb.kind as usize] = deg[nb.kind as usize].saturating_add(1);
                    }
                }
            }
            Ok((deg, false))
        }
        fn neighbors_grouped(
            &self,
            id: u64,
            _per_kind: usize,
            _scan_cap: usize,
        ) -> Result<(HashMap<u8, Vec<Neighbor>>, u32)> {
            let mut g: HashMap<u8, Vec<Neighbor>> = HashMap::new();
            let list = self.neigh.get(&id).cloned().unwrap_or_default();
            let total = list.len() as u32;
            for nb in list {
                g.entry(nb.kind).or_default().push(nb);
            }
            Ok((g, total))
        }
        fn neighbors(
            &self,
            _id: u64,
            _kf: Option<u8>,
            _l: usize,
            _o: usize,
        ) -> Result<(Vec<Neighbor>, u32)> {
            Ok((Vec::new(), 0))
        }
        fn stats(&self) -> Result<serde_json::Value> {
            Ok(serde_json::json!({}))
        }
    }

    #[test]
    fn search_id_prefix_glob_and_regex_with_filter() {
        let male = "510524199001010014";
        let female = "510524199001010024";
        let female2 = "510181199001010024";
        let no_phone = "510524199001010034";
        let mut store = MockStore::new(vec![(1, male), (2, female), (3, female2), (4, no_phone)]);
        let mk_phone = |id: u64, v: &str| Neighbor {
            id,
            kind: Kind::Phone as u8,
            value: v.to_string(),
            hits: 1,
            deg: 1,
            deg_by_kind: [0; 6],
            capped: false,
            weight: 1,
            flags: 0,
        };
        for (id, phone) in [(1, "13800000001"), (2, "13800000002"), (3, "13800000003")] {
            store.neigh.insert(id, vec![mk_phone(id + 100, phone)]);
        }

        // 6 位前缀 + 性别筛选：只留 510524 的女性，且必须关联手机号
        let m = IdMatcher::compile(IdFilter::parse(Some("female"), None, None, None)).unwrap();
        let got = search_id(&store, "510524", Some(&m), 50).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, female);
        assert_eq!(got[0].match_, MATCH_PREFIX);

        // 结尾通配 510524* 同样按前缀处理，且 * 不会被当成正则重复符号
        let got = search_id(&store, "510524*", Some(&m), 50).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, female);
        assert_eq!(got[0].match_, MATCH_REGEX);

        // 正则 ^51... 匹配 4 个，但其中 1 个没有手机号关联，后台直接剔除
        let got = search_id(&store, "^51\\d{16}$", None, 50).unwrap();
        assert_eq!(got.len(), 3);
        assert!(got.iter().all(|n| n.label != no_phone));

        // 非法正则要返回错误而不是 panic
        assert!(search_id(&store, "^510524[", None, 50).is_err());
    }

    #[test]
    fn subgraph_filter_removes_non_matching_idcard_neighbors() {
        let female = "510524199001010024";
        let male = "510524199001010014";
        let mut store = MockStore::new(vec![(1, "seed"), (2, female), (3, male)]);
        let mk = |id: u64, kind: Kind, value: &str| Neighbor {
            id,
            kind: kind as u8,
            value: value.to_string(),
            hits: 1,
            deg: 1,
            deg_by_kind: [0; 6],
            capped: false,
            weight: 1,
            flags: 0,
        };
        store.neigh.insert(
            1,
            vec![
                mk(2, Kind::IdCard, female),
                mk(3, Kind::IdCard, male),
                mk(4, Kind::Phone, "13800001111"),
            ],
        );
        let m = IdMatcher::compile(IdFilter::parse(Some("female"), None, None, None)).unwrap();
        let g = subgraph_filtered(&store, &[1], 1, 40, None, Some(&m)).unwrap();
        let labels: Vec<&str> = g.nodes.iter().map(|n| n.label.as_str()).collect();
        assert!(labels.contains(&female));
        assert!(labels.contains(&"13800001111"));
        assert!(!labels.contains(&male));
        assert!(g.edges.iter().all(|e| e.source == "0000000000000001" || e.target == "0000000000000001"));
        assert_eq!(g.edges.len(), 2);
    }
}
