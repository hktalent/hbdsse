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
use std::collections::HashMap;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// 段清单：每行 `<段号>\t<目录名>`，按段号升序。原子写（先写 tmp 再 rename）。
pub const PARTS: &str = "PARTS";
/// 整个库的 build 大门：普通 build 持共享锁可并行，--reset 持独占锁排他
pub const BUILD_GATE: &str = ".build.gate";
/// 选段目录/清理残段这类短临界区用的全局互斥锁
pub const BUILD_LIFECYCLE: &str = ".build.lock";
/// 段号分配 + 写 PARTS 时使用的锁
pub const PARTS_LOCK: &str = ".parts.lock";
/// 每个 gen-* 目录里的活跃标记锁：build 期间独占，其它 build 清理残段时跳过
pub const GEN_LOCK: &str = ".gen.lock";
/// 去重身份证/手机号统计缓存文件（放在库根目录，随段指纹失效重算）。
pub const STATS_CACHE: &str = "stats-cache.json";
const STATS_CACHE_VERSION: u32 = 1;
static COUNTS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// 正在后台重算统计的 (库根目录, 段指纹)，避免轮询/热加载重复起线程
static COUNTS_REFRESHING: std::sync::Mutex<Vec<(PathBuf, String)>> =
    std::sync::Mutex::new(Vec::new());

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

/// 跨进程 flock 文件锁。进程退出（包括被 kill）时内核自动释放，不会留下死锁文件。
pub struct FileLock {
    f: std::fs::File,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.f.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

impl FileLock {
    /// exclusive=true 独占，false 共享；nonblocking=true 拿不到返回 Ok(None)
    pub fn acquire(path: &Path, exclusive: bool, nonblocking: bool) -> Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("打开锁文件失败 {}", path.display()))?;
        let mut op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
        if nonblocking {
            op |= libc::LOCK_NB;
        }
        let rc = unsafe { libc::flock(f.as_raw_fd(), op) };
        if rc == 0 {
            Ok(Some(FileLock { f }))
        } else {
            let e = std::io::Error::last_os_error();
            if nonblocking && e.kind() == std::io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(anyhow::anyhow!("文件锁失败 {}：{e}", path.display()))
            }
        }
    }

    fn blocking(path: &Path, exclusive: bool) -> Result<Self> {
        Ok(Self::acquire(path, exclusive, false)?
            .expect("阻塞式 flock 成功时必然返回 Some"))
    }
}

/// build 总闸：普通 build 共享（可多个并行），--reset 独占（等所有普通 build 结束并阻止新 build 进入）
pub fn lock_build_gate(root: &Path, reset: bool) -> Result<FileLock> {
    FileLock::blocking(&root.join(BUILD_GATE), reset)
}

/// 短临界区：选 gen 目录、创建/锁定新 gen、清理未登记残段
pub fn lock_build_lifecycle(root: &Path) -> Result<FileLock> {
    FileLock::blocking(&root.join(BUILD_LIFECYCLE), true)
}

/// 段号分配 + PARTS 重写互斥
pub fn lock_parts(root: &Path) -> Result<FileLock> {
    FileLock::blocking(&root.join(PARTS_LOCK), true)
}

/// 尝试给某个 gen 目录加活跃锁；返回 None 表示另一个 build 正在使用它
pub fn acquire_gen_lock(dir: &Path) -> Result<Option<FileLock>> {
    std::fs::create_dir_all(dir)?;
    FileLock::acquire(&dir.join(GEN_LOCK), true, true)
}

/// 探测某个 gen 目录是否有活跃 build（只探测已存在的锁文件，不创建）
pub fn gen_dir_active(dir: &Path) -> bool {
    let lp = dir.join(GEN_LOCK);
    if !lp.is_file() {
        return false;
    }
    match FileLock::acquire(&lp, true, true) {
        Ok(Some(g)) => {
            drop(g);
            false
        }
        Ok(None) => true,
        Err(_) => true,
    }
}

// ---------------------------------------------------------------- 清单读写

pub fn read_parts(root: &Path) -> Result<Vec<(u8, String)>> {
    let p = root.join(PARTS);
    // 只有"真的不存在"才算空库；读失败（EMFILE/权限/IO）必须原样报出来，
    // 否则 fd 耗尽会被误报成「不是段库（既没有 PARTS，也没有 CURRENT）」
    let txt = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => anyhow::bail!("读段清单失败 {}：{e}", p.display()),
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
    let tmp = root.join(format!(".{PARTS}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, s)?;
    std::fs::rename(&tmp, root.join(PARTS))?;
    Ok(())
}

/// 现有段清单；文件不存在时，把 `CURRENT` 指向的那一代当成第 0 段（老库平滑升级）。
pub fn list_or_seed(root: &Path) -> Result<Vec<(u8, String)>> {
    let mut v = read_parts(root)?;
    if v.is_empty() {
        let cur = seg::current_stamp_checked(root)?;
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
        let stamp = self.stamp();
        let cache_path = self.root.join(STATS_CACHE);
        let fresh = read_counts_cache(&cache_path, &stamp).ok();
        let stale = if fresh.is_none() {
            std::fs::read_to_string(&cache_path)
                .ok()
                .and_then(|t| serde_json::from_str::<EntityCounts>(&t).ok())
        } else {
            None
        };
        let pending = fresh.is_none();
        if pending {
            // 后台异步刷新：本次请求先立即返回旧值/待更新状态，不让页面卡在一次全量字典扫描上
            self.spawn_counts_refresh(&stamp);
        }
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
            "unique_pending": pending,
        });
        if let Some(c) = fresh.or(stale) {
            v["unique_idcard"] = serde_json::json!(c.unique_idcard);
            v["unique_phone"] = serde_json::json!(c.unique_phone);
            v["unique_computed_at"] = serde_json::json!(c.computed_at);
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

/// 顺序读取 dict-<kind>.dat 的原始压缩记录：`[shared u8][suffix bytes][0]`。
/// 块首记录的 shared=0（写侧 prev 清空），所以整份文件可以直接顺序解析，
/// 不需要按 4KB 块 pread，也不给每个键分配 String。
struct DictStream {
    f: std::fs::File,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
    cur: Vec<u8>,
}

impl DictStream {
    fn open(path: &Path) -> Result<Self> {
        Ok(DictStream {
            f: std::fs::File::open(path).with_context(|| format!("打开字典失败 {}", path.display()))?,
            buf: vec![0u8; 1 << 20],
            pos: 0,
            len: 0,
            eof: false,
            cur: Vec::with_capacity(32),
        })
    }

    fn fill(&mut self) -> Result<bool> {
        if self.pos < self.len {
            return Ok(true);
        }
        if self.eof {
            return Ok(false);
        }
        loop {
            match std::io::Read::read(&mut self.f, &mut self.buf) {
                Ok(0) => {
                    self.eof = true;
                    self.pos = 0;
                    self.len = 0;
                    return Ok(false);
                }
                Ok(n) => {
                    self.pos = 0;
                    self.len = n;
                    return Ok(true);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// 读下一个键到 cur；文件结束返回 false
    fn advance(&mut self) -> Result<bool> {
        if !self.fill()? {
            return Ok(false);
        }
        let shared = self.buf[self.pos] as usize;
        self.pos += 1;
        if shared <= self.cur.len() {
            self.cur.truncate(shared);
        } else {
            self.cur.clear();
        }
        loop {
            if self.pos >= self.len && !self.fill()? {
                return Ok(false);
            }
            let start = self.pos;
            let end = self.len;
            let mut zero = None;
            let mut p = start;
            // suffix 通常只有 8~18 字节，直接扫 NUL
            while p < end {
                if self.buf[p] == 0 {
                    zero = Some(p);
                    break;
                }
                p += 1;
            }
            match zero {
                Some(z) => {
                    self.cur.extend_from_slice(&self.buf[start..z]);
                    self.pos = z + 1;
                    return Ok(true);
                }
                None => {
                    self.cur.extend_from_slice(&self.buf[start..end]);
                    self.pos = end;
                }
            }
        }
    }

    fn key(&self) -> &[u8] {
        &self.cur
    }
}

fn count_unique_kind(dirs: &[PathBuf], kind: Kind) -> Result<u64> {
    let fname = format!("dict-{}.dat", kind.as_str());
    let mut streams: Vec<DictStream> = dirs
        .iter()
        .map(|d| DictStream::open(&d.join(&fname)))
        .collect::<Result<_>>()?;
    let k = streams.len();
    if k == 0 {
        return Ok(0);
    }
    let mut alive = vec![false; k];
    for (i, s) in streams.iter_mut().enumerate() {
        alive[i] = s.advance()?;
    }
    // 败者树/锦标赛树：每次取最小只比较 log2(K) 次，而不是 K 次。
    // data/db4 有约 10 亿个 phone/idcard 键，线性扫描会把比较次数放大到 8 倍。
    let mut leaf_base = 1usize;
    while leaf_base < k {
        leaf_base <<= 1;
    }
    let mut tree = vec![usize::MAX; leaf_base * 2];
    fn better(streams: &[DictStream], alive: &[bool], a: usize, b: usize) -> usize {
        let a = if a != usize::MAX && alive[a] { a } else { usize::MAX };
        let b = if b != usize::MAX && alive[b] { b } else { usize::MAX };
        match (a, b) {
            (usize::MAX, x) | (x, usize::MAX) => x,
            (x, y) => {
                if streams[x].key() <= streams[y].key() {
                    x
                } else {
                    y
                }
            }
        }
    }
    for i in 0..k {
        tree[leaf_base + i] = if alive[i] { i } else { usize::MAX };
    }
    let mut p = leaf_base - 1;
    while p > 0 {
        tree[p] = better(&streams, &alive, tree[p * 2], tree[p * 2 + 1]);
        p -= 1;
    }
    let mut last: Vec<u8> = Vec::with_capacity(32);
    let mut n = 0u64;
    while tree[1] != usize::MAX {
        let i = tree[1];
        if last.as_slice() != streams[i].key() {
            n += 1;
            last.clear();
            last.extend_from_slice(streams[i].key());
        }
        alive[i] = streams[i].advance()?;
        let mut pos = leaf_base + i;
        tree[pos] = if alive[i] { i } else { usize::MAX };
        pos >>= 1;
        while pos > 0 {
            tree[pos] = better(&streams, &alive, tree[pos * 2], tree[pos * 2 + 1]);
            pos >>= 1;
        }
    }
    Ok(n)
}

fn compute_counts(root: &Path, stamp: &str, dirs: &[PathBuf]) -> Result<EntityCounts> {
    let t0 = std::time::Instant::now();
    eprintln!(
        "  ⏳ 后台生成去重实体统计（跨 {} 段扫描身份证/手机号字典，只此一次）…",
        dirs.len()
    );
    let (unique_idcard, unique_phone) = std::thread::scope(|scope| -> Result<(u64, u64)> {
        let hi = scope.spawn(|| count_unique_kind(dirs, Kind::IdCard));
        let hp = scope.spawn(|| count_unique_kind(dirs, Kind::Phone));
        let a = hi
            .join()
            .map_err(|_| anyhow::anyhow!("身份证统计线程异常退出"))?
            .with_context(|| "统计去重身份证数量失败")?;
        let b = hp
            .join()
            .map_err(|_| anyhow::anyhow!("手机号统计线程异常退出"))?
            .with_context(|| "统计去重手机号数量失败")?;
        Ok((a, b))
    })?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let c = EntityCounts {
        version: STATS_CACHE_VERSION,
        stamp: stamp.to_string(),
        unique_idcard,
        unique_phone,
        computed_at: now,
    };
    // 统计期间如果又封了新段，这份结果已经过期，直接丢弃，避免覆盖更新的缓存
    if parts_stamp(root) != stamp {
        eprintln!("  ℹ️ 统计期间段清单已变化，丢弃这次的过期统计结果");
        return Ok(c);
    }
    let path = root.join(STATS_CACHE);
    let tmp = root.join(format!(".{STATS_CACHE}.tmp"));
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

impl PartsDb {
    /// 同步确保去重统计缓存是最新的（CLI/测试/需要等结果的调用方用）；
    /// HTTP 统计接口走 `stats()` 的非阻塞后台刷新路径。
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
        let dirs: Vec<PathBuf> = self.parts.iter().map(|p| p.db.dir.clone()).collect();
        compute_counts(&self.root, &stamp, &dirs)
    }

    /// 后台启动一次去重统计刷新（同一库+同一段指纹只会有 1 个线程）。
    fn spawn_counts_refresh(&self, stamp: &str) -> bool {
        let key = (self.root.clone(), stamp.to_string());
        {
            let mut guard = COUNTS_REFRESHING.lock().unwrap_or_else(|e| e.into_inner());
            if guard.iter().any(|k| k == &key) {
                return false;
            }
            guard.push(key);
        }
        let root = self.root.clone();
        let stamp_owned = stamp.to_string();
        let dirs: Vec<PathBuf> = self.parts.iter().map(|p| p.db.dir.clone()).collect();
        let cleanup_root = root.clone();
        let cleanup_stamp = stamp_owned.clone();
        let root_in = root.clone();
        let stamp_in = stamp_owned.clone();
        let root_in2 = cleanup_root.clone();
        let stamp_in2 = cleanup_stamp.clone();
        match std::thread::Builder::new()
            .name("entity-counts".into())
            .spawn(move || {
                let _guard = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let cache_path = root_in.join(STATS_CACHE);
                if read_counts_cache(&cache_path, &stamp_in).is_err() {
                    if let Err(e) = compute_counts(&root_in, &stamp_in, &dirs) {
                        eprintln!("  ⚠️ 后台去重统计失败：{e:#}");
                    }
                }
                drop(_guard);
                if let Ok(mut guard) = COUNTS_REFRESHING.lock() {
                    guard.retain(|k| !(k.0 == root_in2 && k.1 == stamp_in2));
                }
            }) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("  ⚠️ 启动后台去重统计线程失败：{e}");
                if let Ok(mut guard) = COUNTS_REFRESHING.lock() {
                    guard.retain(|k| k.0 != cleanup_root || k.1 != cleanup_stamp);
                }
                false
            }
        }
    }

    /// 热加载切换到新段后立即后台预热去重统计，不用等前端轮询触发。
    pub fn warm_counts_async(&self) {
        let stamp = self.stamp();
        let path = self.root.join(STATS_CACHE);
        if read_counts_cache(&path, &stamp).is_ok() {
            return;
        }
        self.spawn_counts_refresh(&stamp);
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
    fn dict_stream_decodes_blocks_without_string_alloc() {
        let path = std::env::temp_dir().join(format!("pgdict-stream-{}.dat", std::process::id()));
        // 块1：abc → abde；块2 首条 shared=0 重置前缀：xyz → xy
        let raw: Vec<u8> = b"\x00abc\x00\x02de\x00\x00xyz\x00\x01y\x00".to_vec();
        std::fs::write(&path, raw).unwrap();
        let mut s = DictStream::open(&path).unwrap();
        let mut got = Vec::new();
        while s.advance().unwrap() {
            got.push(String::from_utf8_lossy(s.key()).into_owned());
        }
        assert_eq!(got, vec!["abc", "abde", "xyz", "xy"]);
        let _ = std::fs::remove_file(&path);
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
