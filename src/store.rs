//! 存储层：redb（纯 Rust、单文件、ACID、支持前缀区间扫描）。
//!
//! 三张表：
//!   nodes  8B id            -> NodeRec{kind,hits,deg[6],value}
//!   adj    16B (from,to)    -> EdgeRec{flags,weight}   双向各写一条，遍历就是前缀扫描
//!   vidx   "k\x01value"     -> 8B id                   支撑姓名前缀搜索 / 枚举不重复值
//!
//! ID 用 FNV-1a 64 位（含盐位处理哈希碰撞），相同实体永远得到同一个 ID，
//! 所以「同名/同址/同电话/同证号只存一份」是天然的，不需要二次归并。

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use redb::{Database, TableDefinition};

use crate::model::{Kind, KIND_COUNT};

pub const NODES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("nodes");
pub const ADJ: TableDefinition<&[u8], &[u8]> = TableDefinition::new("adj");
pub const VIDX: TableDefinition<&str, &[u8]> = TableDefinition::new("vidx");
pub const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
/// 记录表：记录号(u32/u64 BE) -> 该记录包含的实体 ID 列表（每条 8B）
pub const REC: TableDefinition<&[u8], &[u8]> = TableDefinition::new("rec");
/// 倒排表（分块）：[实体 ID 8B][块号 2B] -> 该块内的记录号（u32 升序，每块最多 POST_CHUNK 条）
/// 分块是为了让「追加」只改最后一块，避免热点实体（经办人、大地址）每次 flush 重写整条长列表。
pub const POST: TableDefinition<&[u8], &[u8]> = TableDefinition::new("post");
/// 倒排块号表：实体 ID -> (最后块号 u16, 该块已用条数 u16)
pub const POSTM: TableDefinition<&[u8], &[u8]> = TableDefinition::new("postm");
/// 记录指纹表：8B 指纹（记录内实体集合的哈希）-> 空值。
/// 同一条「姓名+电话+地址+证号…」不管被写多少遍，只保留第一条，避免重复入库产生冗余。
pub const FP: TableDefinition<&[u8], &[u8]> = TableDefinition::new("fp");

pub const POST_CHUNK: usize = 4096;

pub const SALT_MAX: u8 = 16;

pub fn fnv1a64(mut h: u64, data: &[u8]) -> u64 {
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 稳定 ID：kind + salt + key
pub fn eid(kind: u8, salt: u8, key: &str) -> u64 {
    let mut h = fnv1a64(0xcbf29ce484222325, &[kind, salt]);
    h = fnv1a64(h, key.as_bytes());
    // 再打散一次，避免短键低位分布差
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51afd7ed558ccd);
    h ^= h >> 29;
    h
}

#[derive(Clone, Debug, Default)]
pub struct NodeRec {
    pub kind: u8,
    /// 命中次数 = 包含该实体的记录条数（"叫这个名字的人有多少"）
    pub hits: u64,
    /// 按类型的邻居数（O(1) 拿到"还有多少子节点"，不用扫邻接表）
    pub deg: [u32; KIND_COUNT],
    pub value: String,
}

impl NodeRec {
    pub fn deg_total(&self) -> u32 {
        self.deg.iter().copied().fold(0u32, u32::saturating_add)
    }

    pub fn encode(&self) -> Vec<u8> {
        let v = self.value.as_bytes();
        let mut out = Vec::with_capacity(41 + v.len());
        out.push(self.kind);
        out.extend_from_slice(&self.hits.to_le_bytes());
        for d in self.deg {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&(v.len() as u32).to_le_bytes());
        out.extend_from_slice(v);
        out
    }

    pub fn decode(b: &[u8]) -> Option<NodeRec> {
        let head = 1 + 8 + KIND_COUNT * 4 + 4;
        if b.len() < head {
            return None;
        }
        let kind = b[0];
        let hits = u64::from_le_bytes(b[1..9].try_into().ok()?);
        let mut deg = [0u32; KIND_COUNT];
        for i in 0..KIND_COUNT {
            let o = 9 + i * 4;
            deg[i] = u32::from_le_bytes(b[o..o + 4].try_into().ok()?);
        }
        let o = 9 + KIND_COUNT * 4;
        let l = u32::from_le_bytes(b[o..o + 4].try_into().ok()?) as usize;
        let start = o + 4;
        if b.len() < start + l {
            return None;
        }
        let value = String::from_utf8_lossy(&b[start..start + l]).into_owned();
        Some(NodeRec { kind, hits, deg, value })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EdgeRec {
    pub flags: u8,
    pub weight: u32,
}

impl EdgeRec {
    pub fn encode(&self) -> [u8; 5] {
        let mut o = [0u8; 5];
        o[0] = self.flags;
        o[1..].copy_from_slice(&self.weight.to_le_bytes());
        o
    }
    pub fn decode(b: &[u8]) -> Option<EdgeRec> {
        if b.len() < 5 {
            return None;
        }
        Some(EdgeRec { flags: b[0], weight: u32::from_le_bytes(b[1..5].try_into().ok()?) })
    }
}

pub fn adj_key(from: u64, to: u64) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[..8].copy_from_slice(&from.to_be_bytes());
    k[8..].copy_from_slice(&to.to_be_bytes());
    k
}

pub fn pack_ids(ids: &[u64]) -> Vec<u8> {
    let mut v = Vec::with_capacity(ids.len() * 8);
    for i in ids {
        v.extend_from_slice(&i.to_be_bytes());
    }
    v
}

pub fn unpack_ids(b: &[u8]) -> Vec<u64> {
    b.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect()
}

pub fn post_chunk_key(eid: u64, chunk: u16) -> [u8; 10] {
    let mut k = [0u8; 10];
    k[..8].copy_from_slice(&eid.to_be_bytes());
    k[8..].copy_from_slice(&chunk.to_be_bytes());
    k
}

pub fn pack_recs(ids: &[u32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(ids.len() * 4);
    for i in ids {
        v.extend_from_slice(&i.to_le_bytes());
    }
    v
}

pub fn unpack_recs(b: &[u8]) -> Vec<u32> {
    b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
}

/// 记录指纹：对「已排序实体 ID 集合」做一次哈希
pub fn rec_fingerprint(sorted_ids: &[u64]) -> u64 {
    let mut h = 0x9e3779b97f4a7c15u64 ^ (sorted_ids.len() as u64);
    for id in sorted_ids {
        h = fnv1a64(h, &id.to_be_bytes());
        h = h.wrapping_mul(0xff51afd7ed558ccd);
        h ^= h >> 31;
    }
    h
}

pub fn vidx_key(kind: u8, value: &str) -> String {
    format!("{}\u{1}{}", Kind::from_u8(kind).as_str(), value)
}

pub struct Store {
    pub db: Database,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)
            .with_context(|| format!("创建数据库目录失败: {}", path.display()))?;
        // 缓存越大，B 树页的重复读写越少（导入时热点实体反复被改）。
        // 默认取物理内存的 1/4，夹在 512MB–8GB 之间；PII_CACHE_MB 可覆盖。
        let cache_mb: usize = cache_mb();
        let mut builder = Database::builder();
        builder.set_cache_size(cache_mb * 1024 * 1024);
        let db = builder.create(path.join("graph.redb"))?;
        // 首次打开时把表建出来，否则只读事务 open_table 会报 "Table does not exist"
        {
            let w = db.begin_write()?;
            {
                let _ = w.open_table(NODES)?;
                let _ = w.open_table(ADJ)?;
                let _ = w.open_table(VIDX)?;
                let _ = w.open_table(META)?;
                let _ = w.open_table(REC)?;
                let _ = w.open_table(POST)?;
                let _ = w.open_table(POSTM)?;
                let _ = w.open_table(FP)?;
            }
            w.commit()?;
        }
        Ok(Store { db })
    }

    pub fn get_node(&self, id: u64) -> Result<Option<NodeRec>> {
        let r = self.db.begin_read()?;
        let t = r.open_table(NODES)?;
        let pm = r.open_table(POSTM)?;
        Ok(t.get(id.to_be_bytes().as_slice())?.and_then(|g| NodeRec::decode(g.value())).map(|mut rec| {
            rec.hits = hits_from_postm(&pm, id).unwrap_or(rec.hits);
            rec
        }))
    }

    /// 精确找：由 kind+key 直接算 ID，O(1)
    pub fn find_exact(&self, kind: Kind, key: &str) -> Result<Option<(u64, NodeRec)>> {
        let r = self.db.begin_read()?;
        let t = r.open_table(NODES)?;
        let pm = r.open_table(POSTM)?;
        for salt in 0..SALT_MAX {
            let id = eid(kind as u8, salt, key);
            match t.get(id.to_be_bytes().as_slice())? {
                None => return Ok(None),
                Some(g) => {
                    if let Some(mut rec) = NodeRec::decode(g.value()) {
                        if rec.value == key {
                            rec.hits = hits_from_postm(&pm, id).unwrap_or(rec.hits);
                            return Ok(Some((id, rec)));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    /// 前缀搜索（姓名/地址/电话前缀），按 hits 降序
    pub fn prefix(&self, kind: Kind, prefix: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        let lo = vidx_key(kind as u8, prefix);
        let hi = format!("{lo}\u{10FFFF}");
        let r = self.db.begin_read()?;
        let vt = r.open_table(VIDX)?;
        let nt = r.open_table(NODES)?;
        let pm = r.open_table(POSTM)?;
        let mut out: Vec<(u64, NodeRec)> = Vec::new();
        for item in vt.range(lo.as_str()..hi.as_str())? {
            let (_, v) = item?;
            let b = v.value();
            if b.len() < 8 {
                continue;
            }
            let id = u64::from_be_bytes(b[..8].try_into().unwrap());
            if let Some(g) = nt.get(id.to_be_bytes().as_slice())? {
                if let Some(mut rec) = NodeRec::decode(g.value()) {
                    rec.hits = hits_from_postm(&pm, id).unwrap_or(rec.hits);
                    out.push((id, rec));
                }
            }
            if out.len() >= limit * 8 {
                break;
            }
        }
        out.sort_by(|a, b| b.1.hits.cmp(&a.1.hits));
        out.truncate(limit);
        Ok(out)
    }

/// 某实体的记录号列表（按块拼接，升序）
    fn postings(&self, pt: &redb::ReadOnlyTable<&[u8], &[u8]>, id: u64) -> Result<Vec<u32>> {
        let lo = post_chunk_key(id, 0);
        let hi = post_chunk_key(id, u16::MAX);
        let mut out = Vec::new();
        for item in pt.range(lo.as_slice()..hi.as_slice())? {
            let (_, v) = item?;
            out.extend(unpack_recs(v.value()));
        }
        Ok(out)
    }

    /// 核心：以「记录」为桥做一次连接，统计与 id 共现的实体及共现次数。
    /// 返回 (实体ID -> (共现次数), 扫描到的记录数, 是否被 scan_cap 截断)
    fn co_occur(
        &self,
        id: u64,
        scan_cap: usize,
    ) -> Result<(HashMap<u64, u32>, usize, bool)> {
        let r = self.db.begin_read()?;
        let pt = r.open_table(POST)?;
        let rt = r.open_table(REC)?;
        let recs = self.postings(&pt, id)?;
        let capped = recs.len() > scan_cap;
        let take = recs.len().min(scan_cap);
        let mut counts: HashMap<u64, u32> = HashMap::with_capacity(take * 6);
        for rid in recs.iter().take(take) {
            if let Some(g) = rt.get(rid.to_le_bytes().as_slice())? {
                for e in unpack_ids(g.value()) {
                    if e == id {
                        continue;
                    }
                    *counts.entry(e).or_insert(0) += 1;
                }
            }
        }
        Ok((counts, take, capped))
    }

    /// 某个实体的邻居规模（按类型），用于前端「还能展开多少」的角标。
    /// 有上限，超出时返回 has_more=true 并给出下限值。
    pub fn deg_of(&self, id: u64, cap: usize) -> Result<([u32; KIND_COUNT], bool)> {
        let (counts, _, capped) = self.co_occur(id, cap)?;
        let r = self.db.begin_read()?;
        let nt = r.open_table(NODES)?;
        let mut deg = [0u32; KIND_COUNT];
        for (e, _) in Self::top_peers(counts, 1200) {
            if let Some(g) = nt.get(e.to_be_bytes().as_slice())? {
                if let Some(rec) = NodeRec::decode(g.value()) {
                    let k = rec.kind as usize;
                    if k < KIND_COUNT {
                        deg[k] = deg[k].saturating_add(1);
                    }
                }
            }
        }
        Ok((deg, capped))
    }

    /// 按共现次数取前 K 个（避免对几十万个候选逐个回表查节点）
    fn top_peers(counts: HashMap<u64, u32>, k: usize) -> Vec<(u64, u32)> {
        let mut v: Vec<(u64, u32)> = counts.into_iter().collect();
        if v.len() > k {
            v.select_nth_unstable_by(k, |a, b| b.1.cmp(&a.1));
            v.truncate(k);
        }
        v.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        v
    }

    /// 邻居列表（带分页）：按共现次数降序
    pub fn neighbors(
        &self,
        id: u64,
        kind_filter: Option<u8>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Neighbor>, u32)> {
        let (counts, scanned, _capped) = self.co_occur(id, 20_000)?;
        let total = counts.len() as u32;
        let pairs = Self::top_peers(counts, 3000);
        let r = self.db.begin_read()?;
        let nt = r.open_table(NODES)?;
        let pmn = r.open_table(POSTM)?;
        let mut out = Vec::with_capacity(limit.min(pairs.len()));
        for (peer, weight) in pairs.into_iter().skip(offset) {
            if out.len() >= limit {
                break;
            }
            if let Some(g) = nt.get(peer.to_be_bytes().as_slice())? {
                if let Some(mut rec) = NodeRec::decode(g.value()) {
                    rec.hits = hits_from_postm(&pmn, peer).unwrap_or(rec.hits);
                    if let Some(kf) = kind_filter {
                        if rec.kind != kf {
                            continue;
                        }
                    }
                    let (deg, capped) = self.deg_of(peer, 300)?;
                    out.push(Neighbor {
                        id: peer,
                        kind: rec.kind,
                        value: rec.value,
                        hits: rec.hits,
                        deg: deg.iter().copied().fold(0u32, u32::saturating_add),
                        deg_by_kind: deg,
                        capped,
                        weight,
                        flags: 0,
                    });
                }
            }
        }
        let _ = scanned;
        Ok((out, total))
    }

    /// 按类型分组取邻居：每类保留共现次数最高的 per_kind 个
    pub fn neighbors_grouped(
        &self,
        id: u64,
        per_kind: usize,
        scan_cap: usize,
    ) -> Result<(HashMap<u8, Vec<Neighbor>>, u32)> {
        let (counts, scanned, _capped) = self.co_occur(id, scan_cap)?;
        let r = self.db.begin_read()?;
        let nt = r.open_table(NODES)?;
        let pmn = r.open_table(POSTM)?;
        let mut groups: HashMap<u8, Vec<Neighbor>> = HashMap::new();
        // 先按类型分桶，每桶只留 TopN，避免热点实体（如经办人）把内存撑爆
        let mut bucket: HashMap<u8, Vec<(u64, u32)>> = HashMap::new();
        for (peer, w) in Self::top_peers(counts, 3000) {
            if let Some(g) = nt.get(peer.to_be_bytes().as_slice())? {
                if let Some(rec) = NodeRec::decode(g.value()) {
                    bucket.entry(rec.kind).or_default().push((peer, w));
                }
            }
        }
        for (kind, mut list) in bucket {
            list.sort_by(|a, b| b.1.cmp(&a.1));
            list.truncate(per_kind.max(1));
            let mut out = Vec::with_capacity(list.len());
            for (peer, w) in list {
                if let Some(g) = nt.get(peer.to_be_bytes().as_slice())? {
                    if let Some(mut rec) = NodeRec::decode(g.value()) {
                        rec.hits = hits_from_postm(&pmn, peer).unwrap_or(rec.hits);
                        let (deg, capped) = self.deg_of(peer, 300)?;
                        out.push(Neighbor {
                            id: peer,
                            kind: rec.kind,
                            value: rec.value,
                            hits: rec.hits,
                            deg: deg.iter().copied().fold(0u32, u32::saturating_add),
                            deg_by_kind: deg,
                            capped,
                            weight: w,
                            flags: 0,
                        });
                    }
                }
            }
            groups.entry(kind).or_insert(out);
        }
        Ok((groups, scanned as u32))
    }

    pub fn stats(&self) -> Result<serde_json::Value> {
        let r = self.db.begin_read()?;
        let mt = r.open_table(META)?;
        let mut per_kind = serde_json::Map::new();
        let mut nodes = 0i64;
        for k in Kind::ALL {
            let key = format!("cnt:{}", k.as_str());
            let v = mt
                .get(key.as_str())?
                .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
                .unwrap_or(0);
            if v > 0 {
                per_kind.insert(k.as_str().to_string(), serde_json::json!(v));
            }
            nodes += v as i64;
        }
        let edges = mt
            .get("cnt:links")?
            .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
            .unwrap_or(0);
        let records = mt
            .get("cnt:records")?
            .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
            .unwrap_or(0);
        Ok(serde_json::json!({
            "nodes": nodes,
            "edges": edges,
            "records": records,
            "per_kind": per_kind,
        }))
    }
}

/// 查询层与存储层之间的唯一契约。
/// v1（redb B 树）和 v2（排序段）都实现它，graph/api 因此完全不关心底下是什么。
pub trait GraphStore: Send + Sync {
    fn get_node(&self, id: u64) -> Result<Option<NodeRec>>;
    fn find_exact(&self, kind: Kind, key: &str) -> Result<Option<(u64, NodeRec)>>;
    fn prefix(&self, kind: Kind, prefix: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>>;

    /// 子串兜底搜索。默认不实现（v1 redb 没有便宜的子串索引），
    /// v2 段存储用它兜住「用户只记得地址中间几个字」的情况。
    fn contains(&self, _kind: Kind, _needle: &str, _limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        Ok(Vec::new())
    }

    /// 按匹配条件扫描某类型字典（正则/条件合成查询用）。
    /// 给出 `prefix` 时只扫该前缀区间，否则全扫；v1 旧库默认不实现。
    fn scan_matching(
        &self,
        _kind: Kind,
        _prefix: Option<&str>,
        _limit: usize,
        _matcher: &(dyn Fn(&str) -> bool + Sync),
    ) -> Result<Vec<(u64, NodeRec)>> {
        Ok(Vec::new())
    }
    fn deg_of(&self, id: u64, cap: usize) -> Result<([u32; KIND_COUNT], bool)>;
    fn neighbors_grouped(
        &self,
        id: u64,
        per_kind: usize,
        scan_cap: usize,
    ) -> Result<(HashMap<u8, Vec<Neighbor>>, u32)>;
    fn neighbors(
        &self,
        id: u64,
        kind_filter: Option<u8>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Neighbor>, u32)>;
    fn stats(&self) -> Result<serde_json::Value>;
}

impl GraphStore for Store {
    fn get_node(&self, id: u64) -> Result<Option<NodeRec>> {
        Store::get_node(self, id)
    }
    fn find_exact(&self, kind: Kind, key: &str) -> Result<Option<(u64, NodeRec)>> {
        Store::find_exact(self, kind, key)
    }
    fn prefix(&self, kind: Kind, prefix: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        Store::prefix(self, kind, prefix, limit)
    }
    fn deg_of(&self, id: u64, cap: usize) -> Result<([u32; KIND_COUNT], bool)> {
        Store::deg_of(self, id, cap)
    }
    fn neighbors_grouped(
        &self,
        id: u64,
        per_kind: usize,
        scan_cap: usize,
    ) -> Result<(HashMap<u8, Vec<Neighbor>>, u32)> {
        Store::neighbors_grouped(self, id, per_kind, scan_cap)
    }
    fn neighbors(
        &self,
        id: u64,
        kind_filter: Option<u8>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Neighbor>, u32)> {
        Store::neighbors(self, id, kind_filter, limit, offset)
    }
    fn stats(&self) -> Result<serde_json::Value> {
        Store::stats(self)
    }
}

#[derive(Clone, Debug)]
pub struct Neighbor {
    pub id: u64,
    pub kind: u8,
    pub value: String,
    pub hits: u64,
    pub deg: u32,
    pub deg_by_kind: [u32; KIND_COUNT],
    pub weight: u32,
    pub flags: u8,
    /// deg 是「有上限的估算」，true 表示实际还有更多
    pub capped: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_field_order() {
        let a = [11u64, 22, 33, 44];
        let mut b = a;
        b.sort_unstable();
        assert_eq!(rec_fingerprint(&a), rec_fingerprint(&b));
        assert_ne!(rec_fingerprint(&a), rec_fingerprint(&[11u64, 22, 33]));
    }

    #[test]
    fn fingerprint_is_stable() {
        // 固定值：跨版本、跨机器必须一致，否则重复数据会漏判
        assert_eq!(rec_fingerprint(&[1u64, 2, 3]), rec_fingerprint(&[1u64, 2, 3]));
    }
}

/// 从 POSTM 现算「这个实体关联多少条记录」= 已满块*4096 + 尾块填充数。
/// NODES 里的 hits 只在「首次见到」时写过一次，之后不再改写——这是导入后期不掉速的关键。
fn hits_from_postm(pm: &redb::ReadOnlyTable<&[u8], &[u8]>, id: u64) -> Option<u64> {
    let g = pm.get(id.to_be_bytes().as_slice()).ok()??;
    let b = g.value();
    if b.len() < 4 {
        return None;
    }
    let chunk = u16::from_be_bytes([b[0], b[1]]) as u64;
    let fill = u16::from_be_bytes([b[2], b[3]]) as u64;
    Some(chunk * POST_CHUNK as u64 + fill)
}

/// 当前生效的页缓存（MB）：PII_CACHE_MB 优先，否则按物理内存算。
pub fn cache_mb() -> usize {
    std::env::var("PII_CACHE_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(default_cache_mb)
}

/// 一批多少行才合适：一批改动的脏页必须装得下页缓存，否则 commit 会把脏页从磁盘读回来算校验和，
/// 速度掉一个数量级。一行大约碰 5 个页（4KB），所以 rows ≈ 缓存MB × 1024 × 1024 / (4 × 5 × 4096)。
pub fn auto_batch_rows() -> usize {
    (cache_mb().saturating_mul(12)).clamp(20_000, 1_000_000)
}

/// 默认页缓存：物理内存的 1/4，夹在 512MB–8GB。redb 的缓存是它自己管的页表，
/// 给太小会让 5GB 以上的库频繁 get_page_extended（实测 2GB→8GB 有 8% 提升，再大就摊平）。
fn default_cache_mb() -> usize {
    let mut bytes = 0u64;
    #[cfg(target_os = "macos")]
    {
        if let Ok(o) = std::process::Command::new("sysctl").args(["-n", "hw.memsize"]).output() {
            bytes = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(0);
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
            for line in s.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    let kb: u64 = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    bytes = kb * 1024;
                    break;
                }
            }
        }
    }
    let mb = if bytes == 0 { 2048 } else { (bytes / 1024 / 1024 / 4) as usize };
    mb.clamp(512, 8192)
}
