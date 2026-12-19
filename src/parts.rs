//! 多段拼装：一次 build 产出一"段"，多段并存，查询时做并集 + 按 (kind, key) 去重。
//!
//! ## 为什么要有这一层
//!
//! 段存储是不可变的：字典里的序号就是实体 ID，往有序字典里插一个键，后面所有序号后移，
//! 倒排表和边的端点全部作废。所以"往老库里追加"只能整代重写——935 GB 的输入重写一次
//! 要 1.4 TB 中间产物，机器装不下。
//!
//! 拼装层换了个办法：**每批数据自己封一段，段内序号在段内稳定**，把段号编进 ID：
//!
//! ```text
//! ID = kind(8bit) | part(8bit) | idx(48bit)
//! ```
//!
//! 于是新数据只要新封一段，老段一个字节都不用动；查询时同时对 N 段做二分，再按
//! `(kind, key)` 把"同一个人出现在两段里"合并成一个节点。磁盘是 1×，不重写。
//!
//! ## 去重规则（关键）
//!
//! 跨段同一实体（同一个手机号出现在第 1 段和第 3 段）：
//! - `find_exact` 命中多段 → 返回**段号最小**那一段的 ID 作为代表，`hits` 累加；
//! - 展开邻居时，各段结果按 `(kind, value)` 合并，权重累加；
//! - 因为代表 ID 能反查回 key（读那个段的字典），再按 key 到所有段查成员，
//!   所以"用哪个 ID 当代表"不影响结果，也不需要维护全局 ID 映射表。
//!
//! 段的记录号是段内局部号，全局记录号 = 各段 base 累加（`rec_base`）。查询图不需要它，
//! 只有 `verify`/`audit` 这类"回到原始行"的路径才用。

use crate::model::{Kind, KIND_COUNT};
use crate::seg::{self, SegDb};
use crate::store::{GraphStore, Neighbor, NodeRec};
use anyhow::{Context, Result};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};

/// 段清单：每行 `<段号>\t<目录名>`，按段号升序。原子写（先写 tmp 再 rename）。
pub const PARTS: &str = "PARTS";
/// 去重身份证/手机号统计缓存文件（放在库根目录，随段指纹失效重算）。
pub const STATS_CACHE: &str = "stats-cache.json";
const STATS_CACHE_VERSION: u32 = 1;
static COUNTS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const IDX_MASK: u64 = (1u64 << 48) - 1;

/// 段号在 ID 里的位置：kind 最高 8 位，段号次 8 位，剩下 48 位是段内序号。
pub fn gid(kind: u8, part: u8, idx: u64) -> u64 {
    ((kind as u64) << 56) | ((part as u64) << 48) | (idx & IDX_MASK)
}

pub fn split_id(id: u64) -> (u8, u8, u64) {
    (
        (id >> 56) as u8,
        ((id >> 48) & 0xff) as u8,
        id & IDX_MASK,
    )
}

pub struct Part {
    pub no: u8,
    pub dir_name: String,
    pub db: SegDb,
    /// 这一段的记录在全局记录号里的起点
    pub rec_base: u64,
}

pub struct PartsDb {
    pub root: PathBuf,
    pub parts: Vec<Part>,
    pub records: u64,
    pub per_kind: [u64; KIND_COUNT],
    pub edges: u64,
    pub bytes_in: u64,
}

// ---------------------------------------------------------------- 清单读写

pub fn read_parts(root: &Path) -> Result<Vec<(u8, String)>> {
    let p = root.join(PARTS);
    let Ok(txt) = std::fs::read_to_string(&p) else {
        return Ok(Vec::new());
    };
    let mut v = Vec::new();
    for line in txt.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split('\t');
        let (Some(no), Some(dir)) = (it.next(), it.next()) else {
            continue;
        };
        let (Ok(no), dir) = (no.trim().parse::<u8>(), dir.trim()) else {
            continue;
        };
        if dir.is_empty() {
            continue;
        }
        v.push((no, dir.to_string()));
    }
    v.sort_by_key(|(n, _)| *n);
    Ok(v)
}

fn write_parts(root: &Path, list: &[(u8, String)]) -> Result<()> {
    let mut s = String::from("# 段清单：<段号>\\t<目录名>。每一段都是一次 build 独立封的代，段内只读\n");
    for (no, dir) in list {
        s.push_str(&format!("{no}\t{dir}\n"));
    }
    let tmp = root.join(format!(".{PARTS}.tmp"));
    std::fs::write(&tmp, s)?;
    std::fs::rename(&tmp, root.join(PARTS))?;
    Ok(())
}

/// 现有段清单；文件不存在时，把 `CURRENT` 指向的那一代当成第 0 段（老库平滑升级）。
pub fn list_or_seed(root: &Path) -> Result<Vec<(u8, String)>> {
    let mut v = read_parts(root)?;
    if v.is_empty() {
        let cur = seg::current_stamp(root);
        if !cur.is_empty() {
            v.push((0, cur));
        }
    }
    Ok(v)
}

/// 下一段的段号。段号只有 8 位，够 255 段。
pub fn next_part_no(root: &Path) -> Result<u8> {
    let list = list_or_seed(root)?;
    let no = list.iter().map(|(n, _)| *n).max().map(|m| m as u16 + 1).unwrap_or(0);
    if no > 255 {
        anyhow::bail!("段号用完了（255 段上限）：请把若干段合并成一段后再继续");
    }
    Ok(no as u8)
}

/// 把刚封好的一代登记成第 `no` 段。重复登记同一个目录会覆盖而不是重复追加。
pub fn register_part(root: &Path, dir_name: &str, no: u8) -> Result<()> {
    let mut list = list_or_seed(root)?;
    list.retain(|(_, d)| d != dir_name);
    list.push((no, dir_name.to_string()));
    list.sort_by_key(|(n, _)| *n);
    write_parts(root, &list)
}

/// 删掉清单里的某一段（只改清单，不动目录）
pub fn drop_part(root: &Path, dir_name: &str) -> Result<()> {
    let mut list = read_parts(root)?;
    list.retain(|(_, d)| d != dir_name);
    write_parts(root, &list)
}

/// 指纹：段清单变了就要热切换。没有 PARTS 的老库退回 CURRENT。
pub fn parts_stamp(root: &Path) -> String {
    match std::fs::read(root.join(PARTS)) {
        Ok(b) => {
            let mut h = 0xcbf29ce484222325u64;
            h = crate::store::fnv1a64(h, &b);
            // 只哈希 PARTS 不够：clean 是"同一个段目录名就地换成新内容"，
            // PARTS 一个字节都不变，serve 就永远用着旧段（甚至指向已删掉的 inode）。
            // 所以把每个段 manifest.json 的大小和 mtime 也算进签名。
            if let Ok(txt) = std::str::from_utf8(&b) {
                for line in txt.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    let name = line.split_whitespace().last().unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let mp = root.join(name).join("manifest.json");
                    if let Ok(md) = std::fs::metadata(&mp) {
                        h = crate::store::fnv1a64(h, name.as_bytes());
                        h = crate::store::fnv1a64(h, &md.len().to_le_bytes());
                        let mt = md
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_nanos() as u64)
                            .unwrap_or(0);
                        h = crate::store::fnv1a64(h, &mt.to_le_bytes());
                    }
                }
            }
            format!("parts:{h:016x}")
        }
        Err(_) => seg::current_stamp(root),
    }
}

// ---------------------------------------------------------------- 打开

impl PartsDb {
    pub fn open(root: &Path) -> Result<Self> {
        let list = list_or_seed(root)?;
        if list.is_empty() {
            anyhow::bail!(
                "不是段库（既没有 {PARTS}，也没有 {CURRENT}）: {}",
                root.display(),
                CURRENT = seg::CURRENT
            );
        }
        let mut parts: Vec<Part> = Vec::new();
        let mut base = 0u64;
        let mut per_kind = [0u64; KIND_COUNT];
        let mut edges = 0u64;
        let mut bytes_in = 0u64;
        for (no, name) in list {
            let dir = root.join(&name);
            let db = SegDb::open(&dir)
                .with_context(|| format!("装载第 {no} 段失败（{name}）"))?;
            for (i, n) in db.per_kind.iter().enumerate() {
                per_kind[i] += *n;
            }
            edges += db.edges;
            bytes_in += db.bytes_in;
            let rec_base = base;
            base += db.records;
            parts.push(Part { no, dir_name: name, db, rec_base });
        }
        Ok(PartsDb { root: root.to_path_buf(), parts, records: base, per_kind, edges, bytes_in })
    }

    pub fn stamp(&self) -> String {
        parts_stamp(&self.root)
    }

    fn part(&self, no: u8) -> Option<&Part> {
        self.parts.iter().find(|p| p.no == no)
    }

    /// 跨段并发扇出：每个段丢一个线程同时查，结果按段号升序收回。
    /// 收回顺序固定，调用方照样按段号从小到大合并，所以「代表 ID 取段号最小成员」的语义不变。
    /// 段数很少（通常 2~8），用作用域线程即可，不依赖线程池/第三方库；
    /// 某段线程 panic 会转成 Err，不会把整个 serve 带崩。
    fn fanout<T, F>(&self, f: F) -> Vec<Result<T>>
    where
        T: Send,
        F: Fn(&Part) -> Result<T> + Sync,
    {
        if self.parts.len() <= 1 {
            return self.parts.iter().map(&f).collect();
        }
        std::thread::scope(|s| {
            let hs: Vec<_> = self
                .parts
                .iter()
                .map(|p| {
                    let f = &f;
                    s.spawn(move || f(p))
                })
                .collect();
            hs.into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("分段查询线程异常退出")))
                })
                .collect()
        })
    }

    /// 只对给定成员（段号, 段内序号）并发扇出，结果顺序与传入顺序一致
    fn fanout_members<T, F>(&self, members: &[(u8, u64)], f: F) -> Vec<Result<T>>
    where
        T: Send,
        F: Fn(&Part, u64) -> Result<T> + Sync,
    {
        let live: Vec<(&Part, u64)> = members
            .iter()
            .filter_map(|(no, idx)| self.part(*no).map(|p| (p, *idx)))
            .collect();
        if live.len() <= 1 {
            return live.iter().map(|(p, idx)| f(p, *idx)).collect();
        }
        std::thread::scope(|s| {
            let hs: Vec<_> = live
                .iter()
                .map(|(p, idx)| {
                    let f = &f;
                    let p = *p;
                    let idx = *idx;
                    s.spawn(move || f(p, idx))
                })
                .collect();
            hs.into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("分段查询线程异常退出")))
                })
                .collect()
        })
    }

    /// 同一个 key 在各段里的成员（段号 → 段内序号）。用来把"跨段同一个人"合成一个节点。
    fn members(&self, kind: Kind, key: &str) -> Result<Vec<(u8, u64)>> {
        let per = self.fanout(|p| {
            Ok(p.db
                .find_exact(kind, key)?
                .map(|(local, _)| (p.no, seg::id_idx(local))))
        });
        let mut out = Vec::new();
        for r in per {
            if let Some(m) = r? {
                out.push(m);
            }
        }
        Ok(out)
    }

    /// 所有段里同一个 key 的命中数之和（"叫这个名字的人有多少条记录"）
    fn hits_of(&self, kind: Kind, key: &str) -> Result<u64> {
        let per = self.fanout(|p| {
            Ok(p.db
                .find_exact(kind, key)?
                .map(|(_, rec)| rec.hits)
                .unwrap_or(0))
        });
        let mut n = 0u64;
        for r in per {
            n += r?;
        }
        Ok(n)
    }

    pub fn verify(&self, sample: usize) -> Result<()> {
        for p in &self.parts {
            println!("—— 第 {} 段 {}（{} 条记录）", p.no, p.dir_name, p.db.records);
            p.db.verify(sample)?;
        }
        Ok(())
    }
}

/// 把一个段的局部邻居按 (kind, value) 合并进聚合表
fn merge_grouped(
    agg: &mut HashMap<(u8, String), Neighbor>,
    part_no: u8,
    groups: HashMap<u8, Vec<Neighbor>>,
) {
    for (_, nbs) in groups {
        for nb in nbs {
            let k = (nb.kind, nb.value.clone());
            let gid = gid(nb.kind, part_no, seg::id_idx(nb.id));
            match agg.get_mut(&k) {
                Some(e) => {
                    e.hits = e.hits.saturating_add(nb.hits);
                    e.weight = e.weight.saturating_add(nb.weight);
                    e.capped |= nb.capped;
                    for i in 0..KIND_COUNT {
                        e.deg_by_kind[i] = e.deg_by_kind[i].max(nb.deg_by_kind[i]);
                    }
                    e.deg = e.deg_by_kind.iter().copied().fold(0u32, u32::saturating_add);
                }
                None => {
                    // 代表 ID 取段号最小的那一段的一个成员
                    let mut nb = nb;
                    nb.id = gid;
                    agg.insert(k, nb);
                }
            }
        }
    }
}

impl GraphStore for PartsDb {
    fn get_node(&self, id: u64) -> Result<Option<NodeRec>> {
        let (kind, part_no, idx) = split_id(id);
        let Some(p) = self.part(part_no) else { return Ok(None) };
        let Some(mut rec) = p.db.get_node(seg::pack_id(kind, idx))? else { return Ok(None) };
        if let Some(k) = Kind::ALL.iter().find(|k| **k as u8 == kind) {
            // 同一个 key 可能也在别的段里：命中数要合起来看，否则用户会以为"只有一条"
            rec.hits = self.hits_of(*k, &rec.value)?;
        }
        Ok(Some(rec))
    }

    fn find_exact(&self, kind: Kind, key: &str) -> Result<Option<(u64, NodeRec)>> {
        // 每段并发查一次，按段号升序合并：段号最小的成员做代表，hits 累加
        let per = self.fanout(|p| {
            Ok(p.db
                .find_exact(kind, key)?
                .map(|(local, rec)| (p.no, seg::id_idx(local), rec)))
        });
        let mut first: Option<(u8, u64, NodeRec)> = None;
        let mut hits = 0u64;
        for r in per {
            if let Some((no, idx, rec)) = r? {
                hits += rec.hits;
                if first.is_none() {
                    first = Some((no, idx, rec));
                }
            }
        }
        let Some((no, idx, mut rec)) = first else { return Ok(None) };
        rec.hits = hits.max(rec.hits);
        Ok(Some((gid(kind as u8, no, idx), rec)))
    }

    fn prefix(&self, kind: Kind, prefix: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        let per = self.fanout(|p| {
            Ok(p.db
                .prefix(kind, prefix, limit)?
                .into_iter()
                .map(|(local, rec)| (gid(kind as u8, p.no, seg::id_idx(local)), rec))
                .collect::<Vec<_>>())
        });
        let mut agg: HashMap<String, (u64, NodeRec)> = HashMap::new();
        for r in per {
            for (id, rec) in r? {
                agg.entry(rec.value.clone())
                    .and_modify(|e| e.1.hits += rec.hits)
                    .or_insert((id, rec));
            }
        }
        let mut out: Vec<(u64, NodeRec)> = agg.into_values().collect();
        out.sort_by(|a, b| b.1.hits.cmp(&a.1.hits));
        out.truncate(limit);
        Ok(out)
    }

    fn contains(&self, kind: Kind, needle: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        let per = self.fanout(|p| {
            Ok(p.db
                .contains(kind, needle, limit)?
                .into_iter()
                .map(|(local, rec)| (gid(kind as u8, p.no, seg::id_idx(local)), rec))
                .collect::<Vec<_>>())
        });
        let mut agg: HashMap<String, (u64, NodeRec)> = HashMap::new();
        for r in per {
            for (id, rec) in r? {
                agg.entry(rec.value.clone())
                    .and_modify(|e| e.1.hits += rec.hits)
                    .or_insert((id, rec));
            }
        }
        let mut out: Vec<(u64, NodeRec)> = agg.into_values().collect();
        out.sort_by(|a, b| b.1.hits.cmp(&a.1.hits));
        out.truncate(limit);
        Ok(out)
    }

    fn scan_matching(
        &self,
        kind: Kind,
        prefix: Option<&str>,
        limit: usize,
        matcher: &(dyn Fn(&str) -> bool + Sync),
    ) -> Result<Vec<(u64, NodeRec)>> {
        let per = self.fanout(|p| {
            Ok(p.db
                .scan_matching(kind, prefix, limit, matcher)?
                .into_iter()
                .map(|(local, rec)| (gid(kind as u8, p.no, seg::id_idx(local)), rec))
                .collect::<Vec<_>>())
        });
        let mut agg: HashMap<String, (u64, NodeRec)> = HashMap::new();
        for r in per {
            for (id, rec) in r? {
                agg.entry(rec.value.clone())
                    .and_modify(|e| e.1.hits = e.1.hits.saturating_add(rec.hits))
                    .or_insert((id, rec));
            }
        }
        let mut out: Vec<(u64, NodeRec)> = agg.into_values().collect();
        out.sort_by(|a, b| b.1.hits.cmp(&a.1.hits));
        out.truncate(limit);
        Ok(out)
    }

    fn deg_of(&self, id: u64, cap: usize) -> Result<([u32; KIND_COUNT], bool)> {
        let (kind, part_no, idx) = split_id(id);
        let members = self.members_from(part_no, kind, idx)?;
        if members.len() <= 1 {
            let no = members.first().map(|(n, _)| *n).unwrap_or(part_no);
            let i = members.first().map(|(_, i)| *i).unwrap_or(idx);
            return match self.part(no) {
                Some(p) => p.db.deg_of(seg::pack_id(kind, i), cap),
                None => Ok(([0u32; KIND_COUNT], false)),
            };
        }
        // 多段：度数不能简单相加——同一个邻居在两段里都有，会被算两次。
        // 这里各段并发展开后按值去重统计唯一邻居，跟"展开后真正能看到几个节点"一致。
        let per = self.fanout_members(&members, |p, i| {
            let local = seg::pack_id(kind, i);
            let (groups, _) = p.db.neighbors_grouped(local, cap.max(1), cap.max(1))?;
            let mut sets: Vec<std::collections::HashSet<String>> =
                (0..KIND_COUNT).map(|_| Default::default()).collect();
            for (k, v) in groups {
                if let Some(set) = sets.get_mut(k as usize) {
                    for nb in v {
                        set.insert(nb.value);
                    }
                }
            }
            let deg = p.db.deg_of(local, cap).ok();
            Ok((sets, deg))
        });
        let mut seen: Vec<std::collections::HashSet<String>> =
            (0..KIND_COUNT).map(|_| Default::default()).collect();
        let mut capped = false;
        for r in per {
            let (sets, deg) = r?;
            for (k, set) in sets.into_iter().enumerate() {
                if let Some(dst) = seen.get_mut(k) {
                    dst.extend(set);
                }
            }
            if let Some((d, c)) = deg {
                capped |= c;
                for k in 0..KIND_COUNT {
                    if d[k] as usize >= cap {
                        capped = true;
                    }
                }
            }
        }
        let mut deg = [0u32; KIND_COUNT];
        for k in 0..KIND_COUNT {
            deg[k] = seen[k].len() as u32;
        }
        Ok((deg, capped))
    }

    fn neighbors_grouped(
        &self,
        id: u64,
        per_kind: usize,
        scan_cap: usize,
    ) -> Result<(HashMap<u8, Vec<Neighbor>>, u32)> {
        let (kind, part_no, idx) = split_id(id);
        let members = self.members_from(part_no, kind, idx)?;
        let per = self.fanout_members(&members, |p, i| {
            let local = seg::pack_id(kind, i);
            let (groups, t) = p.db.neighbors_grouped(local, per_kind, scan_cap)?;
            Ok((p.no, groups, t))
        });
        let mut agg: HashMap<(u8, String), Neighbor> = HashMap::new();
        let mut total = 0u32;
        for r in per {
            let (no, groups, t) = r?;
            total = total.max(t);
            merge_grouped(&mut agg, no, groups);
        }
        let mut out: HashMap<u8, Vec<Neighbor>> = HashMap::new();
        for ((k, _), nb) in agg {
            out.entry(k).or_default().push(nb);
        }
        for v in out.values_mut() {
            v.sort_by(|a, b| b.weight.cmp(&a.weight).then(b.hits.cmp(&a.hits)));
            v.truncate(per_kind.max(1));
        }
        Ok((out, total))
    }

    fn neighbors(
        &self,
        id: u64,
        kind_filter: Option<u8>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Neighbor>, u32)> {
        let (kind, part_no, idx) = split_id(id);
        let members = self.members_from(part_no, kind, idx)?;
        let per = self.fanout_members(&members, |p, i| {
            let (nbs, _) = p.db.neighbors(seg::pack_id(kind, i), None, 3000, 0)?;
            Ok((p.no, nbs))
        });
        let mut agg: HashMap<(u8, String), Neighbor> = HashMap::new();
        for r in per {
            let (no, nbs) = r?;
            for nb in nbs {
                let k = (nb.kind, nb.value.clone());
                let g = gid(nb.kind, no, seg::id_idx(nb.id));
                match agg.get_mut(&k) {
                    Some(e) => {
                        e.hits = e.hits.saturating_add(nb.hits);
                        e.weight = e.weight.saturating_add(nb.weight);
                    }
                    None => {
                        let mut nb = nb;
                        nb.id = g;
                        agg.insert(k, nb);
                    }
                }
            }
        }
        let mut all: Vec<Neighbor> = agg.into_values().collect();
        all.retain(|n| kind_filter.map(|k| n.kind == k).unwrap_or(true));
        all.sort_by(|a, b| b.weight.cmp(&a.weight).then(b.hits.cmp(&a.hits)));
        let total = all.len() as u32;
        Ok((all.into_iter().skip(offset).take(limit).collect(), total))
    }

    fn stats(&self) -> Result<serde_json::Value> {
        let per_kind: Vec<u64> = self.per_kind.to_vec();
        let per_kind_map: serde_json::Map<String, serde_json::Value> = Kind::ALL
            .iter()
            .enumerate()
            .map(|(i, k)| (k.as_str().to_string(), serde_json::json!(self.per_kind[i])))
            .collect();
        let nodes: u64 = self.per_kind.iter().sum();
        let parts: Vec<serde_json::Value> = self
            .parts
            .iter()
            .map(|p| {
                serde_json::json!({
                    "part": p.no,
                    "dir": p.dir_name,
                    "records": p.db.records,
                    "entities": p.db.per_kind,
                    "edges": p.db.edges,
                    "bytes_in": p.db.bytes_in,
                })
            })
            .collect();
        let counts = self.entity_counts_cached();
        let mut v = serde_json::json!({
            "layout": "parts",
            "root": self.root.display().to_string(),
            "parts": parts,
            "records": self.records,
            "nodes": nodes,
            "per_kind": per_kind_map,
            "entities": per_kind,
            "edges": self.edges,
            "bytes_in": self.bytes_in,
        });
        match counts {
            Ok(c) => {
                v["unique_idcard"] = serde_json::json!(c.unique_idcard);
                v["unique_phone"] = serde_json::json!(c.unique_phone);
                v["unique_computed_at"] = serde_json::json!(c.computed_at);
            }
            Err(e) => {
                eprintln!("  ⚠️ 去重身份证/手机号统计失败：{e:#}");
            }
        }
        Ok(v)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EntityCounts {
    pub version: u32,
    pub stamp: String,
    pub unique_idcard: u64,
    pub unique_phone: u64,
    pub computed_at: u64,
}

fn count_unique_kind(parts: &[Part], kind: Kind) -> Result<u64> {
    let mut iters: Vec<seg::SegKeyIter<'_>> = parts.iter().map(|p| p.db.key_iter(kind)).collect();
    let mut heap: BinaryHeap<Reverse<(String, usize)>> = BinaryHeap::new();
    for (i, it) in iters.iter_mut().enumerate() {
        if let Some(k) = it.next_key()? {
            heap.push(Reverse((k, i)));
        }
    }
    let mut last: Option<String> = None;
    let mut n = 0u64;
    while let Some(Reverse((key, i))) = heap.pop() {
        if last.as_deref() != Some(key.as_str()) {
            n += 1;
            last = Some(key);
        }
        if let Some(next) = iters[i].next_key()? {
            heap.push(Reverse((next, i)));
        }
    }
    Ok(n)
}

impl PartsDb {
    /// 跨段去重统计身份证/手机号数量。结果按段清单指纹缓存在 `<db>/stats-cache.json`，
    /// 只有缓存缺失或段清单/manifest 变化时才重新扫描字典；并发请求只会算一次。
    pub fn entity_counts_cached(&self) -> Result<EntityCounts> {
        let stamp = self.stamp();
        let path = self.root.join(STATS_CACHE);
        if let Ok(c) = read_counts_cache(&path, &stamp) {
            return Ok(c);
        }
        let _guard = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(c) = read_counts_cache(&path, &stamp) {
            return Ok(c);
        }
        let t0 = std::time::Instant::now();
        eprintln!("  ⏳ 首次生成去重实体统计（跨 {} 段扫描身份证/手机号字典，只此一次）…", self.parts.len());
        let unique_idcard = count_unique_kind(&self.parts, Kind::IdCard)
            .with_context(|| "统计去重身份证数量失败")?;
        let unique_phone =
            count_unique_kind(&self.parts, Kind::Phone).with_context(|| "统计去重手机号数量失败")?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let c = EntityCounts {
            version: STATS_CACHE_VERSION,
            stamp,
            unique_idcard,
            unique_phone,
            computed_at: now,
        };
        let tmp = self.root.join(format!(".{STATS_CACHE}.tmp"));
        let write_res = serde_json::to_vec_pretty(&c)
            .map_err(anyhow::Error::from)
            .and_then(|b| {
                std::fs::write(&tmp, &b)?;
                std::fs::rename(&tmp, &path)?;
                Ok(())
            });
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("  ⚠️ 写入统计缓存失败 {}：{e:#}", path.display());
        } else {
            eprintln!(
                "  ✓ 去重统计完成：身份证 {} · 手机号 {} · 用时 {:.1}s（已缓存 {}）",
                unique_idcard,
                unique_phone,
                t0.elapsed().as_secs_f64(),
                path.display()
            );
        }
        Ok(c)
    }
}

fn read_counts_cache(path: &Path, stamp: &str) -> Result<EntityCounts> {
    let txt = std::fs::read_to_string(path)?;
    let c: EntityCounts = serde_json::from_str(&txt)?;
    if c.version != STATS_CACHE_VERSION {
        anyhow::bail!("统计缓存版本过旧");
    }
    if c.stamp != stamp {
        anyhow::bail!("统计缓存对应的段已变化");
    }
    Ok(c)
}

impl PartsDb {
    /// 某一段里的某个实体，在**所有**段里的成员（段号, 段内序号）。
    /// ID 只带一个段号，但同一个 key 可能在多段里各有一份，展开时必须全都拿到。
    fn members_from(&self, part_no: u8, kind: u8, idx: u64) -> Result<Vec<(u8, u64)>> {
        let Some(p) = self.part(part_no) else { return Ok(Vec::new()) };
        let Some(key) = p.db.key_of(kind, idx)? else {
            return Ok(vec![(part_no, idx)]);
        };
        let Some(k) = Kind::ALL.iter().find(|k| **k as u8 == kind) else {
            return Ok(vec![(part_no, idx)]);
        };
        let m = self.members(*k, &key)?;
        if m.is_empty() {
            Ok(vec![(part_no, idx)])
        } else {
            Ok(m)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_codec_roundtrip() {
        for kind in 0u8..6 {
            for part in [0u8, 1, 7, 255] {
                let idx = 0x1234_5678_9abcu64;
                let id = gid(kind, part, idx);
                assert_eq!(split_id(id), (kind, part, idx));
            }
        }
        // 段号只在中间 8 位里，不会串到 kind 或 idx
        assert_eq!(gid(2, 3, 0) >> 48, (2 << 8) | 3);
    }

    #[test]
    fn parts_manifest_roundtrip() {
        let dir = std::env::temp_dir().join(format!("pgparts-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 没有清单时视作空
        assert!(read_parts(&dir).unwrap().is_empty());
        assert_eq!(next_part_no(&dir).unwrap(), 0);
        // 登记三段（乱序登记也要按段号排好）
        write_parts(&dir, &[(0, "gen-a".into()), (1, "gen-b".into())]).unwrap();
        assert_eq!(next_part_no(&dir).unwrap(), 2);
        register_part(&dir, "gen-c", 2).unwrap();
        let got = read_parts(&dir).unwrap();
        assert_eq!(got, vec![
            (0, "gen-a".to_string()),
            (1, "gen-b".to_string()),
            (2, "gen-c".to_string()),
        ]);
        // 重复登记同一目录不会变成两行
        register_part(&dir, "gen-c", 2).unwrap();
        assert_eq!(read_parts(&dir).unwrap().len(), 3);
        // 指纹随清单变化
        let a = parts_stamp(&dir);
        register_part(&dir, "gen-d", 3).unwrap();
        assert_ne!(a, parts_stamp(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
