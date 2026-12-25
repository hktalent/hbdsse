//! 存储 v2：排序段 + 前缀压缩字典 + delta postings + 记录表。
//!
//! 与 v1（redb B 树）的根本区别：
//!   - 写入只有追加，没有任何随机回写 → 没有「库大于内存就崩」的悬崖；
//!   - 关系不存边表。两个实体相邻，是因为它们出现在同一条记录里，`refs.dat` 已经说了这件事。
//!     邻居查询 = 实体 → postings（顺序读）→ 逐条记录展开，边表成本为 0；
//!   - 前缀查询不需要单独索引：字典按字节序排好，二分到前缀再顺序前推。
//!
//! 磁盘布局（一个段 = 一个目录）：
//!   manifest.json
//!   dict-<kind>.dat   4KB 块，块内 front-coding：[共享前缀长度 u8][后缀][0x00]
//!   dict-<kind>.idx   块索引：[offset u64][first_no u32][key_len u16][块首键]，常驻内存
//!   post-<kind>.dat   实体 → 记录号，delta + varint，按字典序单调递增
//!   cnt-<kind>.bin    每实体 posting 条数（varint），用来推偏移
//!   refs.dat          记录 → [(类型, 实体序号)]
//!   refs.idx          每 1024 条记录的字节偏移（u64）

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::mpsc;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use crate::sys::{pread, pread_exact};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::json;

use crate::model::{Kind, RawRow, KIND_COUNT};
use crate::store::{Neighbor, NodeRec};

const BLOCK: usize = 4096;
pub(crate) const REF_CKPT: usize = 1024;
/// post 段每多少个实体记一个真实字节偏移
pub(crate) const ENT_CK: u64 = 1024;
const IDX_MASK: u64 = (1u64 << 48) - 1;

/// 段目录里记录「已导入文件指纹」的旁路文件：每行 `<路径 FNV64 哈希(16进制)>\t<字节数>`。
/// 只存哈希，不落明文文件名/路径；用于跨次导入判重、按大小发现「导入后被改过」。
pub const SOURCES: &str = "sources.idx";
const FNV_BASIS: u64 = 0xcbf29ce484222325;

/// 输入文件路径的稳定指纹：只存这个 64 位哈希，不落明文文件名/路径。
pub fn path_fp(p: &Path) -> u64 {
    crate::store::fnv1a64(FNV_BASIS, p.display().to_string().as_bytes())
}

pub fn pack_id(kind: u8, idx: u64) -> u64 {
    ((kind as u64) << 56) | (idx & IDX_MASK)
}

pub fn id_kind(id: u64) -> u8 {
    (id >> 56) as u8
}

pub fn id_idx(id: u64) -> u64 {
    id & IDX_MASK
}

// ---------------------------------------------------------------- varint

pub(crate) fn put_vu(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn get_vu(b: &[u8], p: &mut usize) -> u64 {
    let mut n = 0u64;
    let mut shift = 0u32;
    while *p < b.len() {
        let c = b[*p];
        *p += 1;
        n |= ((c & 0x7f) as u64) << shift;
        if c & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 63 {
            break;
        }
    }
    n
}

/// 严格版 varint：缓冲区在数字没读完就返回 None，方便读窗口按需扩大后重试
fn get_vu_ck(b: &[u8], p: &mut usize) -> Option<u64> {
    let mut n = 0u64;
    let mut shift = 0u32;
    loop {
        if *p >= b.len() {
            return None;
        }
        let c = b[*p];
        *p += 1;
        n |= ((c & 0x7f) as u64) << shift;
        if c & 0x80 == 0 {
            return Some(n);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

// ---------------------------------------------------------------- 字典写

pub(crate) struct DictWriter {
    dat: BufWriter<File>,
    idx: Vec<(u64, u32, String)>,
    block: Vec<u8>,
    prev: String,
    off: u64,
    /// 块首键对应的实体序号；u64::MAX = 下一块重新记
    block_first: u64,
    count: u64,
}

impl DictWriter {
    pub(crate) fn new(dir: &Path, kind: Kind) -> Result<Self> {
        let p = dir.join(format!("dict-{}.dat", kind.as_str()));
        Ok(DictWriter {
            dat: BufWriter::with_capacity(1 << 20, File::create(&p)?),
            idx: Vec::new(),
            block: Vec::with_capacity(BLOCK + 256),
            prev: String::new(),
            off: 0,
            block_first: u64::MAX,
            count: 0,
        })
    }

    pub(crate) fn push(&mut self, key: &str) -> Result<()> {
        if self.block_first == u64::MAX {
            self.block_first = self.count;
            self.idx.push((self.off, self.count as u32, key.to_string()));
            self.prev.clear();
        }
        let kb = key.as_bytes();
        let pb = self.prev.as_bytes();
        let mut shared = 0usize;
        let lim = pb.len().min(kb.len()).min(255);
        while shared < lim && pb[shared] == kb[shared] {
            shared += 1;
        }
        // 字节前缀可能停在多字节字符中间，退到字符边界
        while shared > 0 && !key.is_char_boundary(shared) {
            shared -= 1;
        }
        self.block.push(shared as u8);
        self.block.extend_from_slice(&kb[shared..]);
        self.block.push(0);
        self.prev.clear();
        self.prev.push_str(key);
        self.count += 1;
        if self.block.len() >= BLOCK {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        self.dat.write_all(&self.block)?;
        self.off += self.block.len() as u64;
        self.block.clear();
        self.block_first = u64::MAX;
        Ok(())
    }

    pub(crate) fn finish(mut self, dir: &Path, kind: Kind) -> Result<u64> {
        self.flush_block()?;
        self.dat.flush()?;
        let mut ib = Vec::with_capacity(self.idx.len() * 32);
        for (o, no, k) in &self.idx {
            ib.extend_from_slice(&o.to_le_bytes());
            ib.extend_from_slice(&no.to_le_bytes());
            ib.extend_from_slice(&(k.len() as u16).to_le_bytes());
            ib.extend_from_slice(k.as_bytes());
        }
        fs::write(dir.join(format!("dict-{}.idx", kind.as_str())), &ib)?;
        Ok(self.count)
    }
}

// ---------------------------------------------------------------- 字典读

pub struct Dict {
    dat: File,
    /// (块偏移, 块首实体序号, 块首键)
    idx: Vec<(u64, u32, Box<str>)>,
    len: u64,
}

impl Dict {
    pub(crate) fn open(dir: &Path, kind: Kind) -> Result<Self> {
        let dat = File::open(dir.join(format!("dict-{}.dat", kind.as_str())))?;
        let raw = fs::read(dir.join(format!("dict-{}.idx", kind.as_str())))?;
        let mut idx = Vec::with_capacity(raw.len() / 32 + 1);
        let mut p = 0usize;
        while p + 14 <= raw.len() {
            let off = u64::from_le_bytes(raw[p..p + 8].try_into().unwrap());
            p += 8;
            let no = u32::from_le_bytes(raw[p..p + 4].try_into().unwrap());
            p += 4;
            let kl = u16::from_le_bytes(raw[p..p + 2].try_into().unwrap()) as usize;
            p += 2;
            if p + kl > raw.len() {
                break;
            }
            let k = String::from_utf8_lossy(&raw[p..p + kl]).into_owned();
            p += kl;
            idx.push((off, no, k.into_boxed_str()));
        }
        let mut d = Dict { dat, idx, len: 0 };
        if let Some((_, no, _)) = d.idx.last() {
            // 实体总数在 manifest 里更准，这里只做上界
            d.len = *no as u64;
        }
        Ok(d)
    }

    fn read_block(&self, boff: u64, base: &str) -> Result<Vec<String>> {
        let mut buf = vec![0u8; BLOCK + 1024];
        let n = pread(&self.dat, &mut buf, boff)?;
        buf.truncate(n);
        let mut out = Vec::with_capacity(160);
        let mut cur = String::from(base);
        let mut p = 0usize;
        while p < buf.len() {
            let shared = buf[p] as usize;
            p += 1;
            let st = p;
            while p < buf.len() && buf[p] != 0 {
                p += 1;
            }
            if p >= buf.len() {
                break;
            }
            let suffix = String::from_utf8_lossy(&buf[st..p]).into_owned();
            p += 1; // 跳过 0
            let mut keep = shared.min(cur.len());
            while keep > 0 && !cur.is_char_boundary(keep) {
                keep -= 1;
            }
            let mut s = String::with_capacity(keep + suffix.len());
            s.push_str(&cur[..keep]);
            s.push_str(&suffix);
            cur = s.clone();
            out.push(s);
        }
        Ok(out)
    }

    fn block_for_key(&self, key: &str) -> usize {
        if self.idx.is_empty() {
            return 0;
        }
        match self.idx.binary_search_by(|(_, _, k)| k.as_ref().cmp(key)) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        }
    }

    pub fn exact(&self, key: &str) -> Result<Option<u64>> {
        if self.idx.is_empty() {
            return Ok(None);
        }
        let bi = self.block_for_key(key);
        let (off, no, base) = &self.idx[bi];
        for (i, k) in self.read_block(*off, base)?.iter().enumerate() {
            match k.as_str().cmp(key) {
                std::cmp::Ordering::Equal => return Ok(Some(*no as u64 + i as u64)),
                std::cmp::Ordering::Greater => return Ok(None),
                _ => {}
            }
        }
        Ok(None)
    }

    /// 字典块数（清理要按块顺序扫全量键，不能像查询那样二分跳块）
    pub(crate) fn nblocks(&self) -> usize {
        self.idx.len()
    }

    /// 第 i 块解出来的键（按实体序号升序）；块首键由 idx 里的 base 还原。
    /// 注意 `read_block` 会多读 BLOCK+1024 字节，跨进下一块 —— 查询时无所谓，
    /// 但清理要按块逐键数一遍，必须**卡死块边界**，否则同一批键会被数两遍。
    pub(crate) fn block_keys(&self, i: usize) -> Result<Vec<String>> {
        let Some((off, _, base)) = self.idx.get(i) else { return Ok(Vec::new()) };
        let fend = self.dat.metadata().map(|m| m.len()).unwrap_or(0);
        let end = self.idx.get(i + 1).map(|(o, _, _)| *o).unwrap_or(fend).min(fend);
        if end <= *off {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; (end - *off) as usize];
        let n = pread(&self.dat, &mut buf, *off)?;
        buf.truncate(n);
        let mut out = Vec::with_capacity(200);
        let mut cur = base.to_string();
        let mut p = 0usize;
        while p < buf.len() {
            let shared = buf[p] as usize;
            p += 1;
            let st = p;
            while p < buf.len() && buf[p] != 0 {
                p += 1;
            }
            if p >= buf.len() {
                break;
            }
            let suffix = String::from_utf8_lossy(&buf[st..p]).into_owned();
            p += 1;
            let mut keep = shared.min(cur.len());
            while keep > 0 && !cur.is_char_boundary(keep) {
                keep -= 1;
            }
            let mut s = String::with_capacity(keep + suffix.len());
            s.push_str(&cur[..keep]);
            s.push_str(&suffix);
            cur = s.clone();
            out.push(s);
        }
        Ok(out)
    }

    pub fn key_at(&self, idx: u64) -> Result<Option<String>> {
        if self.idx.is_empty() {
            return Ok(None);
        }
        // 按块首实体序号二分
        let bi = match self.idx.binary_search_by(|(_, no, _)| (*no as u64).cmp(&idx)) {
            Ok(i) => i,
            Err(0) => return Ok(None),
            Err(i) => i - 1,
        };
        let (off, no, base) = &self.idx[bi];
        let want = (idx - *no as u64) as usize;
        let keys = self.read_block(*off, base)?;
        Ok(keys.get(want).cloned())
    }

    /// 子串搜索：字典序排不上用场，只能从头扫块。
    /// hits 上限 + 毫秒预算兜住最坏情况 —— 大库上它是兜底，不是主路径。
    pub fn contains(&self, needle: &str, limit: usize, budget_ms: u64) -> Result<Vec<(u64, String)>> {
        let mut out = Vec::new();
        if needle.is_empty() || self.idx.is_empty() {
            return Ok(out);
        }
        let t0 = std::time::Instant::now();
        for (off, no, base) in self.idx.iter() {
            if out.len() >= limit || t0.elapsed().as_millis() as u64 > budget_ms {
                break;
            }
            for (i, k) in self.read_block(*off, base)?.into_iter().enumerate() {
                if k.contains(needle) {
                    out.push((*no as u64 + i as u64, k));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn prefix(&self, p: &str, limit: usize) -> Result<Vec<(u64, String)>> {
        let mut out = Vec::new();
        if self.idx.is_empty() {
            return Ok(out);
        }
        let mut bi = self.block_for_key(p);
        while bi < self.idx.len() && out.len() < limit {
            let (off, no, base) = &self.idx[bi];
            for (i, k) in self.read_block(*off, base)?.into_iter().enumerate() {
                if k.starts_with(p) {
                    out.push((*no as u64 + i as u64, k));
                    if out.len() >= limit {
                        break;
                    }
                } else if k.as_str() > p {
                    // 字典序已经越过前缀范围
                    return Ok(out);
                }
            }
            bi += 1;
        }
        Ok(out)
    }

    /// 找出满足 `matcher` 的键：给了 `prefix` 就只扫该前缀区间（有序字典二分起步），
    /// 否则从头扫全字典；两者都有条数上限和毫秒预算兜底，避免大库上正则扫表卡死。
    pub fn scan_matching(
        &self,
        prefix: Option<&str>,
        limit: usize,
        budget_ms: u64,
        matcher: &(dyn Fn(&str) -> bool + Sync),
    ) -> Result<Vec<(u64, String)>> {
        let mut out = Vec::new();
        if self.idx.is_empty() || limit == 0 {
            return Ok(out);
        }
        let pref = prefix.unwrap_or("");
        let mut bi = if pref.is_empty() { 0 } else { self.block_for_key(pref) };
        let t0 = std::time::Instant::now();
        while bi < self.idx.len() && out.len() < limit {
            if t0.elapsed().as_millis() as u64 > budget_ms {
                break;
            }
            let (off, no, base) = &self.idx[bi];
            for (i, k) in self.read_block(*off, base)?.into_iter().enumerate() {
                if !pref.is_empty() {
                    if !k.starts_with(pref) {
                        if k.as_str() > pref {
                            return Ok(out);
                        }
                        continue; // 起始块里排在前缀之前的键
                    }
                }
                if matcher(&k) {
                    out.push((*no as u64 + i as u64, k));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            bi += 1;
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------- 构建

#[derive(Clone)]
struct Ent {
    kind: u8,
    rec: u32,
    flags: u8,
    /// 来源：低 32 位是行号（表格是 sheet<<24|row），高 32 位在合并时填文件序号
    meta: u64,
    key: Box<str>,
}

struct RunReader {
    r: BufReader<File>,
}

impl RunReader {
    fn new(p: &Path) -> Result<Self> {
        Ok(RunReader { r: BufReader::with_capacity(1 << 20, File::open(p)?) })
    }

    fn next(&mut self) -> Result<Option<Ent>> {
        loop {
            let mut hdr = [0u8; 8];
            match self.r.read_exact(&mut hdr) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e.into()),
            }
            let kind = hdr[0];
            let rec = u32::from_le_bytes(hdr[1..5].try_into().unwrap());
            let flags = hdr[5];
            let kl = u16::from_le_bytes(hdr[6..8].try_into().unwrap()) as usize;
            // 历史 run 文件里可能留着旧版本写下的脏记录（键长超过 u16 上限被截断、
            // 类型字节被写坏）。一条脏记录不该让几十个小时的构建全废：读掉它的键、
            // 数一笔、接着往下读。写侧（write_run）仍然是严格的，新文件不会有这种记录。
            if (kind as usize) >= KIND_COUNT || kl > MAX_KEY_BYTES {
                let mut sink = vec![0u8; kl];
                if self.r.read_exact(&mut sink).is_err() {
                    return Ok(None);
                }
                RUN_DROPPED_ENTS.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let mut kb = vec![0u8; kl];
            if self.r.read_exact(&mut kb).is_err() {
                return Ok(None);
            }
            let key = String::from_utf8_lossy(&kb).into_owned();
            return Ok(Some(Ent { kind, rec, flags, meta: 0, key: key.into_boxed_str() }));
        }
    }
}

/// 从 run 文件里读出来被丢掉的脏实体条数（旧半成品留下的，只影响统计输出）。
static RUN_DROPPED_ENTS: AtomicU64 = AtomicU64::new(0);

/// 实体键的硬上限。run/job 文件用 u16 存键长，超过 65535 会截断长度、把后续记录读歪；
/// 正常实体（姓名/电话/身份证/地址/邮编/经办人）远小于这个上限，超长键一律丢弃。
const MAX_KEY_BYTES: usize = 4096;

/// 清洗一条记录解析出的实体：只保留合法类型、非空且键长不越界的项。
/// 解析器与断点回放都走这里，避免历史 job 缓存里的脏数据把合并阶段带崩。
fn sanitize_ents(ents: &mut Vec<Ent>) {
    ents.retain(|e| {
        (e.kind as usize) < KIND_COUNT
            && !e.key.is_empty()
            && e.key.len() <= MAX_KEY_BYTES
            && e.key.len() <= u16::MAX as usize
    });
}

/// 严格校验过滤，返回 (丢弃身份证数, 丢弃手机号数)。
fn filter_strict_ents(ents: &mut Vec<Ent>, phone_segments: bool) -> (u64, u64) {
    let mut id_drop = 0u64;
    let mut ph_drop = 0u64;
    ents.retain(|e| match e.kind {
        2 => {
            let ok = crate::normalize::id_strict_ok(&e.key);
            if !ok {
                id_drop += 1;
            }
            ok
        }
        1 => {
            let k = &e.key;
            let ok = if k.len() == 11 && k.starts_with('1') {
                if phone_segments {
                    crate::normalize::mobile_segment_ok(k)
                } else {
                    crate::normalize::mobile_strict_ok(k)
                }
            } else {
                true
            };
            if !ok {
                ph_drop += 1;
            }
            ok
        }
        _ => true,
    });
    (id_drop, ph_drop)
}

fn write_run(path: &Path, v: &[Ent]) -> Result<()> {
    let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
    for e in v {
        if (e.kind as usize) >= KIND_COUNT || e.key.len() > u16::MAX as usize {
            anyhow::bail!("run 实体非法：kind={} key_len={}", e.kind, e.key.len());
        }
        w.write_all(&[e.kind])?;
        w.write_all(&e.rec.to_le_bytes())?;
        w.write_all(&[e.flags])?;
        w.write_all(&(e.key.len() as u16).to_le_bytes())?;
        w.write_all(e.key.as_bytes())?;
    }
    w.flush()?;
    Ok(())
}

// ---------- 分段断点：中断后接着跑 ----------
//
// 解析是按 16 MB 分段做的（大文件才切），每段的结果相互独立。
// 把每段解析结果写成一个 job 文件，进程被杀之后重跑：已完成的段直接回放，
// 只重新解析没做完的段 —— 44 GB 的库断在最后十分钟，不至于整晚白跑。
//
// 段结果只在这个库目录里、并且只在「同一份输入 + 同一版解析规则」下有效，
// 所以失效就整目录删掉，绝不会把旧规则的数据混进新库。

fn fnv1a(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x100000001b3);
    }
}

/// 输入集合 + 解析规则 + 切段方式的指纹。任何一项变了，断点全部作废。
/// `metas[i]` = `files[i]` 的 (大小, mtime)，调用方已经 stat 过（一次），这里不再碰磁盘。
fn build_sig(files: &[PathBuf], metas: &[(u64, u64)], opts: &BuildOpts, threads: usize) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    fnv1a(&mut h, b"pii-graph-job-v1");
    fnv1a(&mut h, &crate::parse::PARSE_VERSION.to_le_bytes());
    fnv1a(&mut h, format!("{:?}|{}|{}", opts.format, (threads > 1) as u8, opts.pattern.clone().unwrap_or_default()).as_bytes());
    for (i, f) in files.iter().enumerate() {
        fnv1a(&mut h, f.to_string_lossy().as_bytes());
        if let Some(&(len, mtime)) = metas.get(i) {
            fnv1a(&mut h, &len.to_le_bytes());
            fnv1a(&mut h, &mtime.to_le_bytes());
        }
    }
    h
}

fn mtime_of(md: &fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn job_file(dir: &Path, sig: u64, ord: usize) -> PathBuf {
    dir.join(format!("{:016x}-{:06}.bin", sig, ord))
}

fn write_job(path: &Path, ents: &[Ent], rows: usize) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        w.write_all(b"PJ1\0")?;
        w.write_all(&(rows as u32).to_le_bytes())?;
        for e in ents {
            if (e.kind as usize) >= KIND_COUNT || e.key.len() > u16::MAX as usize {
                anyhow::bail!("job 实体非法：kind={} key_len={}", e.kind, e.key.len());
            }
            w.write_all(&[e.kind, e.flags])?;
            w.write_all(&e.rec.to_le_bytes())?;
            w.write_all(&(e.key.len() as u16).to_le_bytes())?;
            w.write_all(&e.meta.to_le_bytes())?;
            w.write_all(e.key.as_bytes())?;
        }
        w.flush()?;
        w.get_ref().sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

fn read_job(path: &Path) -> Result<(usize, Vec<Ent>)> {
    let b = fs::read(path)?;
    if b.len() < 8 || &b[0..4] != b"PJ1\0" {
        anyhow::bail!("job 文件损坏 {}", path.display());
    }
    let rows = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    let mut p = 8usize;
    let mut ents: Vec<Ent> = Vec::with_capacity(rows * 3);
    while p < b.len() {
        if p + 16 > b.len() {
            anyhow::bail!("job 文件损坏（尾部截断） {}", path.display());
        }
        let kind = b[p];
        let flags = b[p + 1];
        let rec = u32::from_le_bytes(b[p + 2..p + 6].try_into().unwrap());
        let kl = u16::from_le_bytes(b[p + 6..p + 8].try_into().unwrap()) as usize;
        let meta = u64::from_le_bytes(b[p + 8..p + 16].try_into().unwrap());
        p += 16;
        if (kind as usize) >= KIND_COUNT || kl > u16::MAX as usize {
            anyhow::bail!("job 文件损坏（非法记录头） {}", path.display());
        }
        if p + kl > b.len() {
            anyhow::bail!("job 文件截断 {}", path.display());
        }
        let key = std::str::from_utf8(&b[p..p + kl])?.to_string();
        p += kl;
        ents.push(Ent { kind, rec, flags, meta, key: key.into_boxed_str() });
    }
    if p != b.len() {
        anyhow::bail!("job 文件损坏（长度不一致） {}", path.display());
    }
    Ok((rows, ents))
}

/// 流式写 PJ2 job 文件：解析过程中分批落本地 jobs 目录，内存里只留当前批，
/// 不再等整份 100GB 级 SQL 解析完才把全部实体攒在内存里。
const STREAM_JOB_MAGIC: &[u8; 4] = b"PJ2\0";

struct JobStreamWriter {
    path: PathBuf,
    tmp: PathBuf,
    w: Option<BufWriter<File>>,
    finished: bool,
}

impl JobStreamWriter {
    fn create(path: &Path) -> Result<Self> {
        let tmp = path.with_extension("tmp");
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        w.write_all(STREAM_JOB_MAGIC)?;
        // 行数最后回填，先占位
        w.write_all(&0u32.to_le_bytes())?;
        Ok(Self { path: path.to_path_buf(), tmp, w: Some(w), finished: false })
    }

    fn write_chunk(&mut self, ents: &[Ent]) -> Result<()> {
        let w = self.w.as_mut().context("job 流已关闭")?;
        for e in ents {
            if (e.kind as usize) >= KIND_COUNT || e.key.len() > u16::MAX as usize {
                anyhow::bail!("job 实体非法：kind={} key_len={}", e.kind, e.key.len());
            }
            w.write_all(&[e.kind, e.flags])?;
            w.write_all(&e.rec.to_le_bytes())?;
            w.write_all(&(e.key.len() as u16).to_le_bytes())?;
            w.write_all(&e.meta.to_le_bytes())?;
            w.write_all(e.key.as_bytes())?;
        }
        Ok(())
    }

    fn finish(mut self, rows: usize) -> Result<()> {
        let mut w = self.w.take().context("job 流已关闭")?;
        w.flush()?;
        let mut f = w.into_inner().map_err(|e| anyhow::anyhow!("写 job 流失败：{}", e.error()))?;
        f.seek(SeekFrom::Start(4))?;
        f.write_all(&(rows as u32).to_le_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&self.tmp, &self.path)?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for JobStreamWriter {
    fn drop(&mut self) {
        if !self.finished {
            self.w.take();
            let _ = fs::remove_file(&self.tmp);
        }
    }
}

/// PJ1 / PJ2 job 文件流式读：一次只返回一批实体，避免回放/合并时整段载入内存。
struct JobReader {
    r: BufReader<File>,
    rows: usize,
    /// PJ2 在写入前已做过严格校验；PJ1 旧缓存仍需在消费时过滤
    pj2: bool,
    eof: bool,
}

fn read_full_or_eof(r: &mut impl Read, buf: &mut [u8]) -> Result<bool> {
    let mut off = 0usize;
    while off < buf.len() {
        match r.read(&mut buf[off..]) {
            Ok(0) => {
                if off == 0 {
                    return Ok(false);
                }
                anyhow::bail!("job 文件尾部截断");
            }
            Ok(n) => off += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(true)
}

impl JobReader {
    fn open(path: &Path) -> Result<Self> {
        let f = File::open(path)?;
        let mut r = BufReader::with_capacity(1 << 20, f);
        let mut h = [0u8; 8];
        if !read_full_or_eof(&mut r, &mut h)? {
            anyhow::bail!("job 文件损坏 {}", path.display());
        }
        let pj2 = match &h[0..4] {
            b"PJ1\0" => false,
            b"PJ2\0" => true,
            _ => anyhow::bail!("job 文件损坏 {}", path.display()),
        };
        let rows = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
        Ok(Self { r, rows, pj2, eof: false })
    }

    fn rows(&self) -> usize {
        self.rows
    }

    fn is_pj2(&self) -> bool {
        self.pj2
    }

    fn next_chunk(&mut self, max_ents: usize) -> Result<Option<Vec<Ent>>> {
        if self.eof {
            return Ok(None);
        }
        let mut ents: Vec<Ent> = Vec::with_capacity(max_ents.min(4096));
        while ents.len() < max_ents {
            let mut hdr = [0u8; 16];
            if !read_full_or_eof(&mut self.r, &mut hdr)? {
                self.eof = true;
                break;
            }
            let kind = hdr[0];
            let flags = hdr[1];
            let rec = u32::from_le_bytes(hdr[2..6].try_into().unwrap());
            let kl = u16::from_le_bytes(hdr[6..8].try_into().unwrap()) as usize;
            let meta = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
            if (kind as usize) >= KIND_COUNT {
                anyhow::bail!("job 文件损坏（非法类型）");
            }
            let mut kb = vec![0u8; kl];
            if !read_full_or_eof(&mut self.r, &mut kb)? {
                anyhow::bail!("job 文件截断");
            }
            let key = String::from_utf8(kb)?;
            ents.push(Ent { kind, rec, flags, meta, key: key.into_boxed_str() });
        }
        if ents.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ents))
        }
    }
}

fn job_header_rows(path: &Path) -> Result<usize> {
    Ok(JobReader::open(path)?.rows())
}

// ---------- 「解析已完成、只差合并」检查点 ----------
//
// 合并阶段（写字典 / postings / refs）在几十亿条记录上要跑几个钟头，之前只要在这段时间里
// 崩一次（内存、脏数据、误按 Ctrl-C），下次启动就会把 spool 里的 run 文件当半成品删掉，
// 几十个小时的解析从头再来一遍。解析一结束就落一个检查点：下次如果 run 文件都在，
// 直接跳到合并，解析不再重做。

#[derive(Clone)]
struct ParseState {
    jobs: usize,
    runs: usize,
    recno: u64,
    orig_n: u64,
    multi_name: u64,
    multi_id: u64,
}

fn parse_state_path(spool: &Path) -> PathBuf {
    spool.join("parse-done.json")
}

fn save_parse_state(spool: &Path, st: &ParseState) -> Result<()> {
    let p = parse_state_path(spool);
    let tmp = p.with_extension("tmp");
    fs::write(
        &tmp,
        serde_json::to_vec(&json!({
            "jobs": st.jobs,
            "runs": st.runs,
            "recno": st.recno,
            "orig_n": st.orig_n,
            "multi_name": st.multi_name,
            "multi_id": st.multi_id,
        }))?,
    )?;
    fs::rename(&tmp, &p)?;
    Ok(())
}

/// 读检查点并核对 run 文件是否齐全；任何一项对不上就返回 None（老老实实重跑解析）。
fn load_parse_state(spool: &Path, jobs: usize) -> Option<(ParseState, Vec<PathBuf>)> {
    let txt = fs::read(parse_state_path(spool)).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&txt).ok()?;
    let n = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    if n("jobs") as usize != jobs || n("runs") == 0 {
        return None;
    }
    let mut runs: Vec<PathBuf> = fs::read_dir(spool)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|x| x.to_string_lossy())
                .map(|s| s.starts_with("run-") && s.ends_with(".bin"))
                .unwrap_or(false)
        })
        .collect();
    runs.sort();
    if runs.len() != n("runs") as usize {
        return None;
    }
    let st = ParseState {
        jobs: n("jobs") as usize,
        runs: runs.len(),
        recno: n("recno"),
        orig_n: n("orig_n"),
        multi_name: n("multi_name"),
        multi_id: n("multi_id"),
    };
    Some((st, runs))
}

/// 未封代的目录里有多少个已落盘 run（排序+归一化的成果，合并阶段直接用）
fn count_runs(dir: &std::path::Path) -> usize {
    fs::read_dir(dir.join("spool"))
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let s = e.file_name().to_string_lossy().into_owned();
                    s.starts_with("run-") && s.ends_with(".bin")
                })
                .count()
        })
        .unwrap_or(0)
}

fn gen_stamp(name: &str) -> u64 {
    name.strip_prefix("gen-")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

/// 找一个可以接着跑的代目录：未封代（没有 manifest.json）且指纹一致。
/// 指纹对不上的未封代：**盘上有 run 就绝不删**（那可能是几个小时解析的成果），
/// 只在 `--resume-merge` 明确要求时才拿来续跑；盘上一个 run 都没有的空壳才清掉。
fn pick_gen(root: &Path, fresh: &str, sig: u64, want_orphan: bool) -> (String, PathBuf, bool) {
    let mut found: Option<String> = None;
    let mut orphan: Option<(String, usize)> = None;
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("gen-") || name == fresh {
                continue;
            }
            let p = e.path();
            if p.join("manifest.json").exists() {
                continue;
            }
            if crate::parts::gen_dir_active(&p) {
                continue; // 另一个 build 正在写这一代，不能删/不能抢
            }
            let hit = fs::read_to_string(p.join("build.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v.get("sig").and_then(|x| x.as_str()).map(|x| x.to_string()))
                .map(|x| x == format!("{:016x}", sig))
                .unwrap_or(false);
            if hit {
                found = Some(name);
                break;
            }
            let runs = count_runs(&p);
            if runs > 0 {
                // 输入目录后来又冒出新文件、或者已入库的文件变了，指纹就会对不上。
                // 但 run 文件是实打实的解析成果，删了等于白跑几个小时 —— 保留。
                eprintln!(
                    "  保留未封段 {}（{} 个 run 在盘上；指纹对不上不自动复用，需要时加 --resume-merge）",
                    name, runs
                );
                if orphan.as_ref().map(|(n, _)| gen_stamp(&name) > gen_stamp(n)).unwrap_or(true) {
                    orphan = Some((name, runs));
                }
            } else {
                eprintln!("  清掉一个空壳临时段 {}（输入或参数变了，且没有已解析的 run）", name);
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
    if let Some(n) = found {
        let p = root.join(&n);
        return (n, p, false);
    }
    if want_orphan {
        if let Some((n, runs)) = orphan {
            eprintln!(
                "  续跑：指纹对不上，但按 --resume-merge 复用 {} 的 {} 个 run（不再重新解析）",
                n, runs
            );
            let p = root.join(&n);
            return (n, p, true);
        }
    }
    (fresh.to_string(), root.join(fresh), false)
}

struct HeapItem {
    kind: u8,
    key: String,
    rec: u32,
    flags: u8,
    src: usize,
}

impl PartialEq for HeapItem {
    fn eq(&self, o: &Self) -> bool {
        self.kind == o.kind && self.key == o.key && self.rec == o.rec
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.kind
            .cmp(&o.kind)
            .then_with(|| self.key.as_bytes().cmp(o.key.as_bytes()))
            .then_with(|| self.rec.cmp(&o.rec))
    }
}

#[derive(Clone, Copy)]
struct Ref {
    rec: u32,
    kind: u8,
    idx: u32,
}

/// refs 分批落盘后的读侧：每条 12 字节（rec u32 / kind u8 / idx u32 / 3 字节填充），
/// 批内已按记录号排好，所以多路归并一次就能按记录号顺序吐出来。
struct RunRefReader {
    r: BufReader<File>,
}

impl RunRefReader {
    fn new(p: &Path) -> Result<Self> {
        Ok(RunRefReader { r: BufReader::with_capacity(1 << 18, File::open(p)?) })
    }

    fn next(&mut self) -> Result<Option<Ref>> {
        let mut b = [0u8; 12];
        let mut got = 0usize;
        while got < 12 {
            match self.r.read(&mut b[got..])? {
                0 if got == 0 => return Ok(None),
                0 => anyhow::bail!("refs 批次文件被截断"),
                n => got += n,
            }
        }
        Ok(Some(Ref {
            rec: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            kind: b[4],
            idx: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        }))
    }
}

#[derive(Clone)]
pub struct BuildOpts {
    pub dir: PathBuf,
    pub inputs: Vec<PathBuf>,
    pub format: crate::parse::Format,
    pub pattern: Option<String>,
    /// 排序块内存预算（条数），默认 400 万
    pub chunk: usize,
    /// 解析线程数，0 = 自动（min(核数, 8)）
    pub threads: usize,
    /// 网络卷输入是否先暂存到本地盘
    pub stage: crate::stage::StageMode,
    /// 暂存目录
    pub stage_dir: Option<PathBuf>,
    /// 解析前先看文件头 500 KB，跳掉没有可用数据的文件（默认开）
    pub precheck: bool,
    /// 分段结果落盘，中断后接着跑（默认开）
    pub job_cache: bool,
    /// 断点缓存上限（GB）。超了就不再写新分段，只保证前缀连续
    pub job_cache_gb: f64,
    /// 「已经解析好、还没合并进段」的结果最多占多少内存（GB）；0 = 按物理内存自动（RAM/8，夹在 1–8 GB）
    pub mem_gb: f64,
    /// 忽略上次的目录扫描结果，重新遍历、重新预检、重新算大小（默认 false：断点直接接着跑）
    pub rescan: bool,
    /// refs 每批多少条落一次盘（0 = 按内存上限自动）。只给测试用，正常别动
    pub ref_run_rows: usize,
    /// 写 orig.dat（每条记录 8 字节的来源文件序号+行号）。默认不写：终端用户不看来源，
    /// 而它占库容 16%。要 `audit` 追到原文行时才开
    pub orig: bool,
    /// 旧版本留下的半成品没有「解析已完成」检查点，但 run 文件确实都在：强行只做合并。
    /// 只在确认「上次是在合并阶段崩的」时用，别在别的场合乱开
    pub resume_merge: bool,
    /// 严格校验：校验位不过的身份证、号段没分配的手机号，解析出来就丢掉，不落库
    pub strict: bool,
    /// 并行搬运线程数（网络卷 → 本地盘）。单流在 SMB 上只有 10 MB/s，多流能到 3–6 倍
    pub copy_threads: usize,
    /// 号段收紧（默认关）：开了才按"已分配号段表"丢 154/164/194 这类预留号段的号码。
    /// 默认只做结构判定，因为号段一直在增（2026-01 广电 1610），表会过期
    pub phone_segments: bool,
    /// 强制重导：路径里含任一子串的文件即使已经入库也再导一遍（落进新段）。
    /// 用来修旧解析规则落的库——不必 --reset 重跑 800 GB
    pub redo: Vec<String>,
    /// 记录表编码：deflate（块压缩，默认）或 raw（v3 明文 refs.dat）。
    /// 只影响新封的段；老段按各自 manifest 里的 refs_codec 读，混存没问题
    pub refs_codec: RefCodec,
}

pub struct BuildStats {
    pub records: u64,
    pub per_kind: [u64; KIND_COUNT],
    pub edges: u64,
    pub bytes_in: u64,
    pub runs: usize,
    /// 解析耗时、排序落 run 耗时、归并耗时（秒）
    pub t_parse: f64,
    pub t_sort: f64,
    pub t_merge: f64,
    /// 一条记录里出现 ≥2 个姓名 / ≥2 个身份证的条数（串人的直接信号）
    pub multi_name: u64,
    pub multi_id: u64,
}

/// 一个文件 → 逐行解析，回调里拿到 RawRow
/// Ent 的全序：类型 → 键字节 → 记录号，和落 run 时的比较规则完全一致。
fn ent_cmp(a: &Ent, b: &Ent) -> std::cmp::Ordering {
    a.kind
        .cmp(&b.kind)
        .then_with(|| a.key.as_bytes().cmp(b.key.as_bytes()))
        .then_with(|| a.rec.cmp(&b.rec))
}

/// 多线程排序：把切片切成 threads 份各排各的，再从尾部做 k 路归并（pop 取最大值，最后反转）。
/// Ent 持有 Box<str>，不能 Clone 复制，所以归并只能靠 pop 移动。
fn sort_parallel(mut v: Vec<Ent>, threads: usize) -> Vec<Ent> {
    let k = threads.clamp(1, 8);
    if k <= 1 || v.len() < 1_000_000 {
        v.sort_unstable_by(ent_cmp);
        return v;
    }
    let per = (v.len() + k - 1) / k;
    let mut parts: Vec<Vec<Ent>> = Vec::with_capacity(k);
    let mut rest = v;
    while parts.len() + 1 < k && rest.len() > per {
        let tail = rest.split_off(rest.len() - per);
        parts.push(tail);
    }
    parts.push(rest);
    std::thread::scope(|sc| {
        for p in parts.iter_mut() {
            sc.spawn(move || p.sort_unstable_by(ent_cmp));
        }
    });
    let total: usize = parts.iter().map(|p| p.len()).sum();
    let mut out: Vec<Ent> = Vec::with_capacity(total);
    loop {
        let mut pick: Option<usize> = None;
        for (i, p) in parts.iter().enumerate() {
            if let Some(last) = p.last() {
                match pick {
                    None => pick = Some(i),
                    Some(j) => {
                        if ent_cmp(last, parts[j].last().unwrap()) == std::cmp::Ordering::Greater {
                            pick = Some(i);
                        }
                    }
                }
            }
        }
        match pick {
            Some(i) => out.push(parts[i].pop().unwrap()),
            None => break,
        }
    }
    out.reverse();
    out
}

/// 一行文本 → 一条或多条 RawRow。标签式/分隔符式/正则三种走法都在这里收口。
fn handle(
    line: &str,
    ul: bool,
    re: &Option<crate::parse::regexp::RegexParser>,
    dp: &mut crate::parse::delimited::DelimParser,
    f: &mut dyn FnMut(RawRow),
) {
    if line.trim().is_empty() {
        return;
    }
    if let Some(rp) = re {
        if let Some(row) = rp.parse_line(line) {
            f(row);
        }
        return;
    }
    if ul {
        if let Some(row) = crate::parse::labeled::parse_line(line) {
            f(row);
        }
    } else {
        if let Some(row) = dp.feed(line) {
            f(row);
        }
        for row in dp.drain() {
            f(row);
        }
    }
}

/// 一个文件解析方式的定案。按文件定一次，所有线程/所有段共用，
/// 保证并行解析与单线程解析得到完全相同的实体。
/// 要能写进断点缓存（扫描结果落盘），所以带 serde。
#[derive(Clone, serde::Serialize, serde::Deserialize)]
enum Plan {
    Labeled,
    Delimited(u8, Vec<crate::parse::Field>),
    Regex(String),
    /// vCard 多行记录：必须整文件按卡片流着读，不能按字节切段
    Vcf,
    /// 没有可用布局：整段丢弃（不猜）
    None,
}

/// 预检读多少字节：够看清前几行是不是本系统能处理的数据，又不会因为一个几十 GB
/// 的无用文件（压缩包、日志、HTML 报表）而多读。
pub const HEAD_BYTES: u64 = 500 * 1024;

/// 读文件头，切成非空行（最多 `max_lines` 行 / `max_bytes` 字节）。
fn head_lines(path: &Path, max_bytes: u64, max_lines: usize) -> Result<Vec<String>> {
    use crate::parse::decode_bytes;
    let mut sample: Vec<String> = Vec::new();
    let f = File::open(path)?;
    let mut r = BufReader::with_capacity(1 << 16, f.take(max_bytes));
    let mut line = Vec::new();
    while sample.len() < max_lines {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let t = decode_bytes(&line);
        if !t.trim().is_empty() {
            sample.push(t);
        }
    }
    Ok(sample)
}

/// 用一批样例行决定这个文件怎么解析（纯函数，预检与实际解析共用）。
fn plan_from_sample(
    sample: &[String],
    format: crate::parse::Format,
    pattern: &Option<String>,
) -> Result<Plan> {
    use crate::parse::Format;
    if format == Format::Regex {
        let p = pattern
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("--format regex 需要 --pattern"))?;
        return Ok(Plan::Regex(p.clone()));
    }
    if format == Format::Labeled {
        return Ok(Plan::Labeled);
    }
    if format == Format::Vcf {
        return Ok(Plan::Vcf);
    }
    if sample.is_empty() {
        return Ok(Plan::None);
    }
    // vCard：文件头几行里有 BEGIN:VCARD 就按 VCF 走（优先级高于标签式/分隔符）；
    // 显式指定的其它格式（csv/sql/regex）不抢
    if format == Format::Auto
        && sample.iter().take(8).any(|l| crate::parse::vcf::is_vcf_start(l))
    {
        return Ok(Plan::Vcf);
    }
    if format != Format::Delimited
        && crate::parse::count_rows_labeled(sample) > crate::parse::count_rows_delimited(sample)
    {
        return Ok(Plan::Labeled);
    }
    // 分隔符式：把样本喂给一个解析器，让它定案，然后复用这套布局
    let mut dp = crate::parse::delimited::DelimParser::new(None);
    for l in sample {
        dp.feed(l);
        if dp.layout().is_some() {
            break;
        }
    }
    let _ = dp.finish();
    Ok(match dp.layout() {
        Some((d, cols)) => Plan::Delimited(d, cols),
        None => {
            if format == Format::Delimited {
                Plan::None
            } else if crate::parse::count_rows_labeled(sample) > 0 {
                Plan::Labeled
            } else {
                Plan::None
            }
        }
    })
}

/// 看文件头，定这个文件怎么解析（与单线程时的判定完全同一套逻辑）。
fn plan_for_file(
    path: &Path,
    format: crate::parse::Format,
    pattern: &Option<String>,
) -> Result<Plan> {
    use crate::parse::Format;
    if matches!(format, Format::Regex | Format::Labeled) {
        return plan_from_sample(&[], format, pattern);
    }
    let sample = head_lines(path, 64 << 10, 200)?;
    plan_from_sample(&sample, format, pattern)
}

/// 读文件开头 `n` 字节。
fn read_head(path: &Path, n: u64) -> Result<Vec<u8>> {
    let f = File::open(path)?;
    let mut r = BufReader::with_capacity(1 << 16, f.take(n));
    let mut buf = Vec::with_capacity(n.min(1 << 20) as usize);
    r.read_to_end(&mut buf)?;
    Ok(buf)
}

/// 头部是否出现人员字段的字眼（用于判断「是不是带前言的导出文件」）。
fn has_pii_keyword(head: &[u8]) -> bool {
    const KW: [&str; 9] = ["姓名", "身份证", "电话", "手机", "地址", "邮编", "经办", "户口", "单位"];
    let t = crate::parse::decode_bytes(head);
    KW.iter().any(|k| t.contains(k))
}

/// 预检结论：这个文件值不值得读（更值不值得先拷到本地）。
#[derive(Clone, Debug)]
pub struct Verdict {
    pub usable: bool,
    /// 前 500 KB 里真正能落成记录的条数（同一条记录至少 2 个字段）
    pub rows: usize,
    /// 命中了哪几种字段（name / phone / idcard / address / postal / operator）
    pub kinds: u8,
    pub why: String,
}

/// 只看文件头就决定「这个文件有没有我们要的数据」。
///
/// 目的：几十 TB 的目录里混着日志、HTML 报表、压缩包、空表、纯 CREATE TABLE 的
/// 建表脚本 —— 这些文件不值得读一遍，更不值得先拷到本地盘。判定用与正式解析
/// 完全相同的解析器，只是范围限于开头 500 KB，所以不会出现「预检说能处理、
/// 实际一条都解析不出来」的偏差。
pub fn precheck(
    path: &Path,
    format: crate::parse::Format,
    pattern: &Option<String>,
) -> Result<Verdict> {
    use crate::parse::{decode_bytes, Format};

    let skip = |why: String| Verdict { usable: false, rows: 0, kinds: 0, why };

    let len = fs::metadata(path)?.len();
    if len == 0 {
        return Ok(skip("空文件".into()));
    }
    if crate::parse::sheet::is_sheet(path) {
        // 工作簿是二进制容器，文本预检没意义：交给表格解析器，别在这里误杀
        return Ok(Verdict {
            usable: true,
            rows: 0,
            kinds: 0,
            why: "工作簿（预检跳过）".into(),
        });
    }
    if crate::parse::ibd::is_ibd(path) || format == Format::Ibd {
        // MySQL InnoDB 表空间也是二进制；同名 .frm 存在才交给 IBD 解析器
        if crate::parse::ibd::find_frm(path).is_ok() {
            return Ok(Verdict {
                usable: true,
                rows: 0,
                kinds: 0,
                why: "MySQL .ibd（预检跳过）".into(),
            });
        }
        return Ok(skip("缺少同名 .frm，无法解析 .ibd".into()));
    }
    if crate::import::sqlzip::is_sql_zip_path(path) {
        return Ok(Verdict {
            usable: true,
            rows: 0,
            kinds: 0,
            why: "*.sql.zip 压缩 SQL 流（预检跳过）".into(),
        });
    }

    let is_sql = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("sql"))
        .unwrap_or(false);
    let fmt = if format == Format::Auto && is_sql { Format::Sql } else { format };
    // .vcf / .vcard 扩展名直接按 VCF 预检（不依赖内容首行）
    let eff_fmt = if fmt == Format::Auto && crate::parse::vcf::ext_is_vcf(path) {
        Format::Vcf
    } else {
        fmt
    };

    // 先看 500 KB。解析不出数据时，只有「看起来还有下文」才继续往下读：
    //   .sql：dump 开头常是几百 KB 注释/建表语句，数据在 INSERT 里 —— 最多读到 32 MB
    //   vcf：首张卡片可能被超长 PHOTO（base64 折行）撑得很大 —— 最多读到 16 MB
    //   文本：头里出现了姓名/身份证/电话/地址等字眼（说明是带前言的导出文件）—— 最多 4 MB
    // 真正的垃圾文件（日志、说明、空表脚本）不会触发续读，代价就停在 500 KB。
    let mut budget = HEAD_BYTES.min(len).max(1);
    let max_budget = if fmt == Format::Sql {
        32 << 20
    } else if eff_fmt == Format::Vcf {
        16 << 20
    } else {
        4 << 20
    };
    loop {
        let head = read_head(path, budget)?;
        if head.is_empty() {
            return Ok(skip("空文件".into()));
        }
        if head.iter().take(4096).any(|b| *b == 0) {
            return Ok(skip("二进制文件（含 NUL 字节）".into()));
        }

        let mut rows = 0usize;
        let mut kinds: u8 = 0;
        {
            let mut push = |r: RawRow| {
                if r.ents.len() < 2 {
                    return;
                }
                rows += 1;
                for e in &r.ents {
                    kinds |= 1 << (e.kind as u8);
                }
            };
            if fmt == Format::Sql {
                let mut splitter = crate::parse::sql::SqlSplitter::new();
                let mut parser = crate::parse::sql::SqlParser::new();
                for stmt in splitter.push(&head) {
                    for r in parser.parse(&stmt) {
                        push(r);
                    }
                }
            } else {
                let decoded = decode_bytes(&head);
                // VCF 前几百 KB 可能全是折叠的 PHOTO base64 续行：样例行数放宽，
                // 否则只看前 3000 行永远到不了 END:VCARD，会被误判成"认不出数据"
                let looks_vcf = eff_fmt == Format::Vcf
                    || (fmt == Format::Auto
                        && decoded
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            .take(8)
                            .any(crate::parse::vcf::is_vcf_start));
                let cap = if looks_vcf { 200_000 } else { 3000 };
                let sample: Vec<String> = decoded
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .take(cap)
                    .map(|l| l.to_string())
                    .collect();
                let plan = plan_from_sample(&sample, eff_fmt, pattern)?;
                match &plan {
                    Plan::None => {}
                    Plan::Vcf => {
                        let mut vp = crate::parse::vcf::VcfParser::new();
                        for (i, l) in sample.iter().enumerate() {
                            vp.feed_line(l, i as u32 + 1, &mut push);
                        }
                        vp.finish(&mut push);
                    }
                    _ => {
                        let re = match &plan {
                            Plan::Regex(p) => Some(crate::parse::regexp::RegexParser::new(p)?),
                            _ => None,
                        };
                        let mut dp = match &plan {
                            Plan::Delimited(d, cols) => {
                                crate::parse::delimited::DelimParser::from_layout(*d, cols.clone())
                            }
                            _ => crate::parse::delimited::DelimParser::new(None),
                        };
                        let ul = matches!(plan, Plan::Labeled);
                        for l in &sample {
                            handle(l, ul, &re, &mut dp, &mut push);
                        }
                    }
                }
            }
        }

        if rows > 0 {
            return Ok(Verdict {
                usable: true,
                rows,
                kinds,
                why: format!("前 {} 内 {} 行可解析", crate::stage::human_bytes(budget), rows),
            });
        }
        // 没数据：判断还有没有「往下看看」的理由
        let more = if budget >= len || budget >= max_budget {
            false
        } else if fmt == Format::Sql {
            // 看着像 dump 就继续往下找 INSERT（文件本身很短时上面已经因为 budget>=len 停了）
            let low = String::from_utf8_lossy(&head).to_ascii_lowercase();
            low.contains("insert into")
                || low.contains("create table")
                || low.contains("lock tables")
                || low.starts_with("--")
        } else if eff_fmt == Format::Vcf
            || String::from_utf8_lossy(&head).to_ascii_lowercase().contains("begin:vcard")
        {
            // VCF：前 500KB 可能全被第一张卡的 PHOTO base64 占满，继续读
            true
        } else {
            has_pii_keyword(&head)
        };
        if !more {
            break;
        }
        budget = (budget * 4).min(max_budget).min(len);
    }

    Ok(skip(format!(
        "前 {} 内认不出姓名/电话/身份证/地址，或没有一条能提取出 2 个以上字段的记录",
        crate::stage::human_bytes(budget)
    )))
}

/// 解析文本文件的 [start, end) 字节范围，结果直接压进 `out`（记录号从 0 开始，主线程再加偏移）。
/// 返回本段入库记录数。列映射由 `plan` 统一给定，因此可以被任意线程独立调用。
fn rows_of_range(
    path: &Path,
    plan: &Plan,
    start: u64,
    end: u64,
    out: &mut Vec<Ent>,
) -> Result<usize> {
    use crate::parse::{decode_bytes, Format};

    // 起点是否正好压在行首：不是就先丢掉第一个半行
    let mut at_line_start = true;
    if start > 0 {
        let mut f0 = File::open(path)?;
        f0.seek(SeekFrom::Start(start - 1))?;
        let mut one = [0u8; 1];
        f0.read_exact(&mut one)?;
        at_line_start = one[0] == b'\n';
    }

    let mut use_labeled = matches!(plan, Plan::Labeled);

    let mut re = match plan {
        Plan::Regex(p) => Some(crate::parse::regexp::RegexParser::new(p)?),
        _ => None,
    };
    let mut dp = match plan {
        Plan::Delimited(d, cols) => crate::parse::delimited::DelimParser::from_layout(*d, cols.clone()),
        _ => crate::parse::delimited::DelimParser::new(None),
    };
    if matches!(plan, Plan::None | Plan::Vcf) {
        // VCF 是整文件解析（build_jobs 不会把它切段），这里兜底：不按行硬切
        return Ok(0);
    }
    let mut rows = 0usize;
    // 当前行号（1 起）。分段从任意字节开始，行号是段内的近似值；
    // 只要能让用户回到源文件看一眼就够用。
    let ln = std::cell::Cell::new(0u32);

    {
        let mut push = |r: RawRow| {
            if r.ents.len() < 2 {
                return;
            }
            let rec = rows as u32;
            rows += 1;
            let line = if r.line > 0 { r.line as u64 } else { ln.get() as u64 };
            for e in &r.ents {
                out.push(Ent {
                    kind: e.kind as u8,
                    rec,
                    flags: e.flags,
                    meta: line,
                    key: e.key.clone().into_boxed_str(),
                });
            }
        };

        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(start))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut line: Vec<u8> = Vec::new();
        let mut pos = start;
        let mut first = true;
        while pos < end {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 {
                break;
            }
            pos += n as u64;
            if first {
                first = false;
                if !at_line_start {
                    continue;
                }
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            ln.set(ln.get() + 1);
            let s = decode_bytes(&line);
            handle(&s, use_labeled, &re, &mut dp, &mut push);
        }
        if !use_labeled && re.is_none() {
            for row in dp.finish() {
                push(row);
            }
        }
    }
    Ok(rows)
}

fn is_sql_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("sql"))
        .unwrap_or(false)
        || crate::import::sqlzip::is_sql_zip_path(path)
}

fn push_sql_row(r: RawRow, stmt_no: u64, out: &mut Vec<Ent>, rows: &mut usize) {
    if r.ents.len() < 2 {
        return;
    }
    let rec = *rows as u32;
    *rows += 1;
    // 直接移交解析线程已经分配好的 key，避免每条记录再整份 clone 一份字符串；
    // 大 dump 上这能少掉上亿次小分配，明显降低峰值内存和 malloc 碎片。
    for e in r.ents {
        out.push(Ent {
            kind: e.kind as u8,
            rec,
            flags: e.flags,
            meta: stmt_no & 0xffff_ffff,
            key: e.key.into_boxed_str(),
        });
    }
}

type SqlSchema = Arc<std::collections::HashMap<String, Vec<crate::parse::Field>>>;

struct SqlParCoord {
    tx: Option<mpsc::Sender<(u64, SqlSchema, Vec<(u64, String)>)>>,
    rx: mpsc::Receiver<(u64, Vec<(u64, RawRow)>)>,
    max_inflight: usize,
    next_seq: u64,
    next_emit: u64,
    inflight: usize,
    pending: std::collections::HashMap<u64, Vec<(u64, RawRow)>>,
}

impl SqlParCoord {
    fn send_batch(&mut self, schema: &SqlSchema, batch: &mut Vec<(u64, String)>) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let b = std::mem::take(batch);
        let seq = self.next_seq;
        self.next_seq += 1;
        self.tx
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("SQL 并行调度器已关闭"))?
            .send((seq, Arc::clone(schema), b))
            .map_err(|e| anyhow::anyhow!("SQL 并行解析线程提前退出：{e}"))?;
        self.inflight += 1;
        Ok(())
    }

    fn emit_ready(
        &mut self,
        out: &mut Vec<Ent>,
        rows: &mut usize,
        sink: &mut Option<EntSink<'_>>,
    ) -> Result<()> {
        loop {
            let want = self.next_emit;
            match self.pending.remove(&want) {
                Some(list) => {
                    for (no, r) in list {
                        push_sql_row(r, no, out, rows);
                        maybe_flush_ents(out, sink)?;
                    }
                    self.next_emit = want + 1;
                }
                None => break,
            }
        }
        Ok(())
    }

    fn recv_one(
        &mut self,
        out: &mut Vec<Ent>,
        rows: &mut usize,
        sink: &mut Option<EntSink<'_>>,
    ) -> Result<()> {
        match self.rx.recv() {
            Ok((seq, list)) => {
                self.inflight = self.inflight.saturating_sub(1);
                self.pending.insert(seq, list);
                self.emit_ready(out, rows, sink)?;
                Ok(())
            }
            Err(e) => Err(anyhow::anyhow!("SQL 并行解析线程异常退出：{e}")),
        }
    }

    fn finish(
        &mut self,
        out: &mut Vec<Ent>,
        rows: &mut usize,
        sink: &mut Option<EntSink<'_>>,
    ) -> Result<()> {
        while self.inflight > 0 {
            self.recv_one(out, rows, sink)?;
        }
        self.emit_ready(out, rows, sink)?;
        if self.next_emit != self.next_seq {
            anyhow::bail!(
                "SQL 并行解析结果不完整：已输出 {} / {} 批",
                self.next_emit,
                self.next_seq
            );
        }
        Ok(())
    }

    fn close(&mut self) {
        self.tx.take();
    }
}

/// SQL 解析结果流式回调：攒到阈值就把当前批写走并清空 out，避免单文件把实体全攒在内存。
type EntSink<'a> = &'a mut dyn FnMut(&mut Vec<Ent>) -> Result<()>;
// 单批实体数适当收小，多文件并发时减少常驻缓冲
const STREAM_CHUNK_ENTS: usize = 131_072;

fn maybe_flush_ents(out: &mut Vec<Ent>, sink: &mut Option<EntSink<'_>>) -> Result<()> {
    if out.len() >= STREAM_CHUNK_ENTS {
        if let Some(f) = sink.as_deref_mut() {
            f(out)?;
        }
    }
    Ok(())
}

fn final_flush_ents(out: &mut Vec<Ent>, sink: &mut Option<EntSink<'_>>) -> Result<()> {
    if let Some(f) = sink.as_deref_mut() {
        if !out.is_empty() {
            f(out)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn flush_sql_batch(
    coord: &mut SqlParCoord,
    schema: &SqlSchema,
    batch: &mut Vec<(u64, String)>,
    batch_bytes: &mut usize,
    out: &mut Vec<Ent>,
    rows: &mut usize,
    sink: &mut Option<EntSink<'_>>,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    coord.send_batch(schema, batch)?;
    *batch_bytes = 0;
    if coord.inflight >= coord.max_inflight {
        coord.recv_one(out, rows, sink)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_sql_statement(
    stmt: String,
    stmt_no: u64,
    schema_parser: &mut crate::parse::sql::SqlParser,
    schema_arc: &mut SqlSchema,
    coord: &mut SqlParCoord,
    batch: &mut Vec<(u64, String)>,
    batch_bytes: &mut usize,
    out: &mut Vec<Ent>,
    rows: &mut usize,
    sink: &mut Option<EntSink<'_>>,
) -> Result<()> {
    use crate::parse::sql::{classify_stmt, SqlStmtKind};
    match classify_stmt(&stmt) {
        SqlStmtKind::Other => {}
        SqlStmtKind::Create => {
            // 建表语句之后的 INSERT 才使用新表结构；先把之前攒的批次按旧结构发出去
            flush_sql_batch(coord, schema_arc, batch, batch_bytes, out, rows, sink)?;
            schema_parser.parse(&stmt);
            *schema_arc = Arc::new(schema_parser.schema_snapshot());
        }
        SqlStmtKind::Insert => {
            *batch_bytes += stmt.len();
            batch.push((stmt_no, stmt));
            if batch.len() >= 4096 || *batch_bytes >= (4 << 20) {
                flush_sql_batch(coord, schema_arc, batch, batch_bytes, out, rows, sink)?;
            }
        }
    }
    maybe_flush_ents(out, sink)
}

/// 单个大 SQL 文件内部并行解析：主线程顺序切语句并处理 CREATE TABLE，
/// INSERT 按批分发给 worker；每个 worker 用自己的 SqlParser 继续按值学习未知列，
/// 结果按批次序号重新排序，记录号/语句号与单线程解析保持一致。
fn rows_of_sql_parallel(
    path: &Path,
    threads: usize,
    out: &mut Vec<Ent>,
    on_bytes: Option<&dyn Fn(u64)>,
    sink: Option<EntSink<'_>>,
) -> Result<usize> {
    let file = File::open(path).with_context(|| format!("打开失败 {}", path.display()))?;
    rows_of_sql_reader(file, threads, out, on_bytes, sink)
}

/// 直接流式解压 `*.sql.zip`（不落盘 100GB 临时文件），复用同一套 SQL 切分/并行解析
fn rows_of_sql_zip(
    path: &Path,
    threads: usize,
    out: &mut Vec<Ent>,
    on_bytes: Option<&dyn Fn(u64)>,
    sink: Option<EntSink<'_>>,
) -> Result<usize> {
    let (dec, counter, kind) = crate::import::sqlzip::open_stream_counted(path)?;
    let last = std::cell::Cell::new(0u64);
    let progress = |_decompressed: u64| {
        if let Some(f) = on_bytes {
            let cur = counter.load(std::sync::atomic::Ordering::Relaxed);
            let prev = last.get();
            if cur > prev {
                last.set(cur);
                f(cur - prev);
            }
        }
    };
    eprintln!("  🗜 流式解压解析（{}）：{}", kind, path.display());
    let cb: Option<&dyn Fn(u64)> = if on_bytes.is_some() { Some(&progress) } else { None };
    rows_of_sql_reader(dec, threads, out, cb, sink)
}

fn rows_of_sql_reader<R: Read>(
    reader_in: R,
    threads: usize,
    out: &mut Vec<Ent>,
    on_bytes: Option<&dyn Fn(u64)>,
    mut sink: Option<EntSink<'_>>,
) -> Result<usize> {
    use crate::parse::sql::{SqlParser, SqlSplitter};
    if threads <= 1 {
        let mut reader = reader_in;
        let mut splitter = SqlSplitter::new();
        let mut parser = SqlParser::new();
        let mut buf = vec![0u8; 8 << 20];
        let mut rows = 0usize;
        let mut stmt_no = 0u64;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(f) = on_bytes {
                f(n as u64);
            }
            for stmt in splitter.push(&buf[..n]) {
                stmt_no += 1;
                for r in parser.parse(&stmt) {
                    push_sql_row(r, stmt_no, out, &mut rows);
                    maybe_flush_ents(out, &mut sink)?;
                }
            }
        }
        if let Some(s) = splitter.finish() {
            stmt_no += 1;
            for r in parser.parse(&s) {
                push_sql_row(r, stmt_no, out, &mut rows);
                maybe_flush_ents(out, &mut sink)?;
            }
        }
        final_flush_ents(out, &mut sink)?;
        return Ok(rows);
    }
    let workers = threads.saturating_sub(1).max(1);
    let (tx, rx) = mpsc::channel::<(u64, SqlSchema, Vec<(u64, String)>)>();
    let (rtx, rrx) = mpsc::channel::<(u64, Vec<(u64, RawRow)>)>();
    let rx_shared = Arc::new(std::sync::Mutex::new(rx));
    let mut handles = Vec::with_capacity(workers);
    for wi in 0..workers {
        let rx_w = Arc::clone(&rx_shared);
        let rtx_w = rtx.clone();
        match std::thread::Builder::new()
            .name(format!("sql-parse-{wi}"))
            .spawn(move || loop {
                let msg = {
                    let guard = rx_w.lock().unwrap_or_else(|e| e.into_inner());
                    guard.recv()
                };
                let (seq, schema, stmts) = match msg {
                    Ok(x) => x,
                    Err(_) => break,
                };
                let mut parser = SqlParser::from_schema((*schema).clone());
                let mut rows: Vec<(u64, RawRow)> = Vec::new();
                for (no, stmt) in stmts {
                    for r in parser.parse(&stmt) {
                        rows.push((no, r));
                    }
                }
                if rtx_w.send((seq, rows)).is_err() {
                    break;
                }
            }) {
            Ok(h) => handles.push(h),
            Err(e) => {
                coord_cleanup_spawn(tx, rtx, handles);
                anyhow::bail!("启动 SQL 并行解析线程失败：{e}");
            }
        }
    }
    drop(rtx);
    let mut coord = SqlParCoord {
        tx: Some(tx),
        rx: rrx,
        // 只保留刚好喂饱 worker 的在途批次，减少多文件并发时的未消费 RawRow 堆积
        max_inflight: workers + 2,
        next_seq: 0,
        next_emit: 0,
        inflight: 0,
        pending: std::collections::HashMap::new(),
    };
    let mut rows = 0usize;
    let mut stmt_no = 0u64;
    let mut schema_parser = SqlParser::new();
    let mut schema_arc: SqlSchema = Arc::new(schema_parser.schema_snapshot());
    let mut batch: Vec<(u64, String)> = Vec::new();
    let mut batch_bytes = 0usize;

    // 调用方按 8MB 大块读，Read 目标缓冲已经足够大，无需再套一层 8MB BufReader
    let mut reader = reader_in;
    let res = (|| -> Result<()> {
        let mut splitter = SqlSplitter::new();
        let mut buf = vec![0u8; 8 << 20];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(f) = on_bytes {
                f(n as u64);
            }
            for stmt in splitter.push(&buf[..n]) {
                stmt_no += 1;
                process_sql_statement(
                    stmt,
                    stmt_no,
                    &mut schema_parser,
                    &mut schema_arc,
                    &mut coord,
                    &mut batch,
                    &mut batch_bytes,
                    out,
                    &mut rows,
                    &mut sink,
                )?;
            }
        }
        if let Some(stmt) = splitter.finish() {
            stmt_no += 1;
            process_sql_statement(
                stmt,
                stmt_no,
                &mut schema_parser,
                &mut schema_arc,
                &mut coord,
                &mut batch,
                &mut batch_bytes,
                out,
                &mut rows,
                &mut sink,
            )?;
        }
        flush_sql_batch(
            &mut coord,
            &schema_arc,
            &mut batch,
            &mut batch_bytes,
            out,
            &mut rows,
            &mut sink,
        )?;
        coord.finish(out, &mut rows, &mut sink)?;
        final_flush_ents(out, &mut sink)?;
        Ok(())
    })();

    coord.close();
    let mut worker_panicked = false;
    for h in handles {
        if h.join().is_err() {
            worker_panicked = true;
        }
    }
    res?;
    if worker_panicked {
        anyhow::bail!("SQL 并行解析线程异常退出");
    }
    Ok(rows)
}

fn coord_cleanup_spawn(
    tx: mpsc::Sender<(u64, SqlSchema, Vec<(u64, String)>)>,
    rtx: mpsc::Sender<(u64, Vec<(u64, RawRow)>)>,
    handles: Vec<std::thread::JoinHandle<()>>,
) {
    drop(tx);
    drop(rtx);
    for h in handles {
        let _ = h.join();
    }
}

fn rows_of(
    path: &Path,
    format: crate::parse::Format,
    pattern: &Option<String>,
    out: &mut Vec<Ent>,
    // on_bytes：每读进来一块就报一次字节数（SQL dump 是流式读的，进度不能等整个文件结束）
    on_bytes: Option<&dyn Fn(u64)>,
) -> Result<usize> {
    use crate::parse::{decode_bytes, Format};

    let mut rows = 0usize;

    if format == Format::Ibd || crate::parse::ibd::is_ibd(path) {
        let mut dp = crate::parse::delimited::DelimParser::new(Some(b'\t'));
        let re: Option<crate::parse::regexp::RegexParser> = None;
        let mut push = |r: RawRow| {
            if r.ents.len() < 2 {
                return;
            }
            let rec = rows as u32;
            rows += 1;
            let meta = r.line as u64;
            for e in &r.ents {
                out.push(Ent {
                    kind: e.kind as u8,
                    rec,
                    flags: e.flags,
                    meta,
                    key: e.key.clone().into_boxed_str(),
                });
            }
        };
        let st = crate::parse::ibd::for_each_row(path, 0, |rid, vals| {
            let line = crate::parse::ibd::row_to_tsv(vals);
            if line.is_empty() {
                return Ok(true);
            }
            let _ = rid;
            handle(&line, false, &re, &mut dp, &mut push);
            Ok(true)
        })?;
        for r in dp.finish() {
            push(r);
        }
        if let Some(f) = on_bytes {
            f(st.bytes_scanned);
        }
        return Ok(rows);
    }

    if crate::parse::sheet::is_sheet(path) {
        // 表格：meta = sheet << 24 | row，出问题能直接定位到第几个工作表的第几行
        crate::parse::sheet::parse_workbook(path, (0, 0), |si, ridx, r| {
            if r.ents.len() < 2 {
                return;
            }
            let rec = rows as u32;
            rows += 1;
            let meta = (((si as u64) << 24) | ((ridx as u64) & 0xff_ffff)) & 0xffff_ffff;
            for e in &r.ents {
                out.push(Ent {
                    kind: e.kind as u8,
                    rec,
                    flags: e.flags,
                    meta,
                    key: e.key.clone().into_boxed_str(),
                });
            }
        })?;
        return Ok(rows);
    }
    let is_sql = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("sql"))
        .unwrap_or(false);
    let fmt = if format == Format::Auto && is_sql { Format::Sql } else { format };

    let file = File::open(path).with_context(|| format!("打开失败 {}", path.display()))?;

    // vCard / VCF：整文件按 BEGIN:VCARD…END:VCARD 流式解析（不能按字节切块）
    let is_vcf = fmt == Format::Vcf
        || (fmt == Format::Auto
            && (crate::parse::vcf::ext_is_vcf(path) || crate::parse::vcf::head_is_vcf(path)));
    if is_vcf {
        let mut vp = crate::parse::vcf::VcfParser::new();
        let mut reader = BufReader::with_capacity(4 << 20, file);
        let mut buf = vec![0u8; 1 << 20];
        let mut rest: Vec<u8> = Vec::new();
        let mut ln: u32 = 0;
        let push_row = |r: RawRow, out: &mut Vec<Ent>, rows: &mut usize| {
            if r.ents.len() < 2 {
                return;
            }
            let rec = *rows as u32;
            *rows += 1;
            let meta = r.line as u64;
            for e in &r.ents {
                out.push(Ent {
                    kind: e.kind as u8,
                    rec,
                    flags: e.flags,
                    meta,
                    key: e.key.clone().into_boxed_str(),
                });
            }
        };
        loop {
            let n = reader.read(&mut buf)?;
            let done = n == 0;
            if n > 0 {
                rest.extend_from_slice(&buf[..n]);
            }
            let mut from = 0usize;
            while let Some(p) = rest[from..].iter().position(|b| *b == b'\n') {
                let mut end = from + p;
                if end > from && rest[end - 1] == b'\r' {
                    end -= 1;
                }
                let s = decode_bytes(&rest[from..end]);
                ln += 1;
                vp.feed_line(&s, ln, &mut |r| push_row(r, out, &mut rows));
                from += p + 1;
            }
            if n > 0 {
                if let Some(f) = on_bytes {
                    f(n as u64);
                }
            }
            if done {
                if from < rest.len() {
                    let s = decode_bytes(&rest[from..]);
                    ln += 1;
                    vp.feed_line(&s, ln, &mut |r| push_row(r, out, &mut rows));
                }
                break;
            }
            rest.drain(..from);
        }
        vp.finish(&mut |r| push_row(r, out, &mut rows));
        return Ok(rows);
    }

    if fmt == Format::Sql {
        let mut reader = BufReader::with_capacity(8 << 20, file);
        let mut splitter = crate::parse::sql::SqlSplitter::new();
        let mut parser = crate::parse::sql::SqlParser::new();
        let mut buf = vec![0u8; 8 << 20];
        // SQL 的行号按「第几条语句」记，配合 why 能定位到语句
        let mut stmt_no: u64 = 0;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(f) = on_bytes {
                f(n as u64);
            }
            for stmt in splitter.push(&buf[..n]) {
                stmt_no += 1;
                for r in parser.parse(&stmt) {
                    push_sql_row(r, stmt_no, out, &mut rows);
                }
            }
        }
        if let Some(s) = splitter.finish() {
            stmt_no += 1;
            for r in parser.parse(&s) {
                push_sql_row(r, stmt_no, out, &mut rows);
            }
        }
        return Ok(rows);
    }

    // 文本：按 8MB 块解码（UTF-8 失败回落 GB18030），跨块保留半行
    let mut reader = BufReader::with_capacity(8 << 20, file);
    let mut raw = vec![0u8; 8 << 20];
    let mut rest: Vec<u8> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut use_labeled = matches!(fmt, Format::Labeled);
    let mut decided = matches!(fmt, Format::Labeled | Format::Delimited);
    let mut ln: u64 = 0;

    let mut dp = crate::parse::delimited::DelimParser::new(None);
    let mut re = match fmt {
        Format::Regex => {
            Some(crate::parse::regexp::RegexParser::new(
                pattern.as_ref().ok_or_else(|| anyhow::anyhow!("--format regex 需要 --pattern"))?,
            )?)
        }
        _ => None,
    };

    loop {
        let n = reader.read(&mut raw)?;
        let done = n == 0;
        if n > 0 {
            rest.extend_from_slice(&raw[..n]);
        }
        // 切出完整行
        let mut from = 0usize;
        let mut lines: Vec<String> = Vec::new();
        while let Some(p) = rest[from..].iter().position(|b| *b == b'\n') {
            let mut end = from + p;
            if end > from && rest[end - 1] == b'\r' {
                end -= 1;
            }
            lines.push(decode_bytes(&rest[from..end]));
            from = from + p + 1;
        }
        if done {
            if from < rest.len() {
                lines.push(decode_bytes(&rest[from..]));
            }
            rest.clear();
        } else {
            rest.drain(..from);
        }

        // 未定案时把行先攒进 pending：只有攒够 200 行或读到文件尾才定案。
        // 以前这里直接对 lines 决定、决定完只处理 lines，导致「不足 200 行的文件」
        // 在最后一块里一行都发不出去（整份小文件 0 条记录）。
        pending.extend(lines);
        if !decided && (pending.len() >= 200 || done) {
            let sample: Vec<String> = pending.iter().take(200).cloned().collect();
            use_labeled = crate::parse::count_rows_labeled(&sample)
                >= crate::parse::count_rows_delimited(&sample);
            decided = true;
        }
        if decided {
            for l in &pending {
                ln += 1;
                let mut push = |r: RawRow| {
                    if r.ents.len() < 2 {
                        return;
                    }
                    let rec = rows as u32;
                    rows += 1;
                    let meta = if r.line > 0 { r.line as u64 } else { ln };
                    for e in &r.ents {
                        out.push(Ent {
                            kind: e.kind as u8,
                            rec,
                            flags: e.flags,
                            meta,
                            key: e.key.clone().into_boxed_str(),
                        });
                    }
                };
                handle(l, use_labeled, &re, &mut dp, &mut push);
            }
            pending.clear();
        }
        if done {
            break;
        }
    }
    if !use_labeled && re.is_none() {
        for row in dp.finish() {
            if row.ents.len() < 2 {
                continue;
            }
            let rec = rows as u32;
            rows += 1;
            let meta = if row.line > 0 { row.line as u64 } else { ln };
            for e in &row.ents {
                out.push(Ent {
                    kind: e.kind as u8,
                    rec,
                    flags: e.flags,
                    meta,
                    key: e.key.clone().into_boxed_str(),
                });
            }
        }
    }
    Ok(rows)
}


/// 1234567 -> "1,234,567"
fn fmt_num(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::with_capacity(d.len() + d.len() / 3);
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 速度：B/s / KB/s / MB/s / GB/s
fn fmt_speed(bps: f64) -> String {
    if bps <= 0.0 {
        return "0 B/s".into();
    }
    crate::stage::human_bytes(bps as u64) + "/s"
}

/// 时长：9s / 3m12s / 2h05m
pub(crate) fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// 取出 panic 里的文字（&str / String / 其他），用于「跳过但不中断」时的日志。
fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知 panic".to_string()
    }
}

// #region debug-point A:D: report scoped build-stage lifecycle to evidence server
fn debug_stage(event: &str, file: usize, segment: Option<usize>, detail: &str) {
    let message = json!({
        "event": event,
        "file": file,
        "segment": segment,
        "detail": detail
    }).to_string();
    std::thread::spawn(move || {
        let _ = std::net::TcpStream::connect_timeout(
            &"127.0.0.1:7777".parse().unwrap(),
            std::time::Duration::from_millis(200),
        ).and_then(|mut stream| {
            let body = json!({
                "message": format!("[DEBUG] {message}"),
                "hypothesisId": "A",
                "runId": std::env::var("PII_DEBUG_RUN").unwrap_or_else(|_| "pre-fix".into())
            }).to_string();
            stream.set_write_timeout(Some(std::time::Duration::from_millis(200)))?;
            stream.write_all(format!("POST /event HTTP/1.0\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).as_bytes())
        });
    });
}
// #endregion debug-point A:D

/// 一次分段任务：某个输入文件里的一段字节区间（`whole` = 整个文件交给一个线程）。
struct Job {
    ord: usize,
    /// 属于第几个输入文件（暂存槽位按它索引）
    file: usize,
    path: PathBuf,
    start: u64,
    end: u64,
    whole: bool,
    plan: Option<Plan>,
}

/// 按文件大小切段。`sizes` 必须和 `files` 一一对应 —— 走断点时它来自缓存，
/// 不再对网络卷上的每个文件 stat 一遍。
fn build_jobs(files: &[PathBuf], sizes: &[u64], threads: usize, opts: &BuildOpts) -> (Vec<Job>, u64) {
    const TASK_BYTES: u64 = 16 << 20;
    let mut jobs: Vec<Job> = Vec::new();
    let mut bytes_in = 0u64;
    for (fi, path) in files.iter().enumerate() {
        let size = sizes.get(fi).copied().unwrap_or(0);
        bytes_in += size;
        let ext_sql = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("sql"))
            .unwrap_or(false);
        // 表格、SQL dump、VCF 不能按字节切：
        // 一个语句 / 一个工作簿 / 一张 vCard（BEGIN…END 可能跨任意行，还被 PHOTO 折行撑大）是整体
        let ext_vcf = crate::parse::vcf::ext_is_vcf(path);
        let ext_ibd = crate::parse::ibd::is_ibd(path);
        let ext_sql = ext_sql || crate::import::sqlzip::is_sql_zip_path(path);
        let hard_whole = crate::parse::sheet::is_sheet(path) || ext_sql || ext_vcf || ext_ibd;
        if threads > 1 && size > 2 * TASK_BYTES && !hard_whole {
            let plan = match plan_for_file(path, opts.format, &opts.pattern) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("跳过 {}: {e}", path.display());
                    continue;
                }
            };
            if matches!(plan, Plan::Vcf) {
                // 内容嗅探发现是 vCard（哪怕扩展名不是 .vcf）：同样整文件解析，不能切块
                jobs.push(Job {
                    ord: jobs.len(),
                    file: fi,
                    path: path.clone(),
                    start: 0,
                    end: size,
                    whole: true,
                    plan: None,
                });
                continue;
            }
            let mut s0 = 0u64;
            while s0 < size {
                let e0 = (s0 + TASK_BYTES).min(size);
                jobs.push(Job {
                    ord: jobs.len(),
                    file: fi,
                    path: path.clone(),
                    start: s0,
                    end: e0,
                    whole: false,
                    plan: Some(plan.clone()),
                });
                s0 = e0;
            }
        } else {
            jobs.push(Job {
                ord: jobs.len(),
                file: fi,
                path: path.clone(),
                start: 0,
                end: size,
                whole: true,
                plan: None,
            });
        }
    }
    (jobs, bytes_in)
}

// ---------- 扫描结果缓存：中断后重跑不再重新遍历目录 / 预检 / 算大小 ----------

const PLAN_CACHE_VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
struct CacheJob {
    file: usize,
    start: u64,
    end: u64,
    whole: bool,
    plan: Option<Plan>,
}

/// 一次 build 的「扫描 + 预检 + 切段」结果。原来每次重跑都要重新递归遍历输入目录、
/// 逐个文件读前 500 KB 做预检、再 stat 一遍算大小 —— 在网络卷上是几分钟到几十分钟，
/// 而这些东西上一个进程已经算过一遍了。
#[derive(serde::Serialize, serde::Deserialize)]
struct PlanCache {
    v: u32,
    /// 输入指纹（同时写在 <gen>/build.json 里，两边一致才敢用）
    sig: String,
    /// 属于哪一代
    stamp: String,
    files: Vec<String>,
    sizes: Vec<u64>,
    /// 每个文件是否需要先拷到本地盘
    stage: Vec<bool>,
    jobs: Vec<CacheJob>,
    /// 上次切分段时用的线程数。老缓存没有这个字段（0 = 未知），照样能读。
    #[serde(default)]
    threads: u32,
}

/// 缓存的键只看「跟切段有关、又不花 I/O 的输入」：解析器版本、格式/正则、输入路径、
/// 是否多线程、暂存策略。文件本身的清单和大小在缓存里。
fn plan_cache_key(opts: &BuildOpts, threads: usize) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    fnv1a(&mut h, b"pii-graph-plan-v1");
    fnv1a(&mut h, &crate::parse::PARSE_VERSION.to_le_bytes());
    fnv1a(
        &mut h,
        format!(
            "{:?}|{}|{}|{:?}",
            opts.format,
            (threads > 1) as u8,
            opts.pattern.clone().unwrap_or_default(),
            opts.stage
        )
        .as_bytes(),
    );
    for p in &opts.inputs {
        fnv1a(&mut h, p.to_string_lossy().as_bytes());
        fnv1a(&mut h, b"\n");
    }
    h
}

fn save_json_atomic<T: serde::Serialize>(path: &Path, v: &T) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(v)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// 直接沿用上次扫描结果需要的东西
struct Resume {
    files: Vec<PathBuf>,
    sizes: Vec<u64>,
    stage: Vec<bool>,
    jobs: Vec<Job>,
    sig: u64,
    stamp: String,
    /// 上一次用的线程数（老缓存为 0，表示不知道）
    threads: u32,
}

/// 判断能不能跳过扫描和预检：那一代还在、还没建完（没有 manifest.json）、
/// build.json 里的指纹和缓存一致、段号和文件数对得上。全都满足才返回。
fn try_resume(opts: &BuildOpts, key: u64) -> Option<Resume> {
    let path = opts.dir.join(format!("plan-{key:016x}.json"));
    let pc: PlanCache = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
    if pc.v != PLAN_CACHE_VERSION || pc.jobs.is_empty() {
        return None;
    }
    if pc.files.len() != pc.sizes.len() || pc.files.len() != pc.stage.len() {
        return None;
    }
    let gen = opts.dir.join(&pc.stamp);
    if !gen.is_dir() || gen.join("manifest.json").exists() {
        return None; // 那一代没了，或者已经建完了
    }
    let bj: serde_json::Value = serde_json::from_slice(&fs::read(gen.join("build.json")).ok()?).ok()?;
    if bj.get("sig").and_then(|x| x.as_str()) != Some(pc.sig.as_str()) {
        return None;
    }
    let sig = u64::from_str_radix(&pc.sig, 16).ok()?;
    let files: Vec<PathBuf> = pc.files.iter().map(PathBuf::from).collect();
    let mut jobs: Vec<Job> = Vec::with_capacity(pc.jobs.len());
    for (ord, cj) in pc.jobs.iter().enumerate() {
        let p = files.get(cj.file)?.clone();
        if cj.end < cj.start {
            return None;
        }
        jobs.push(Job {
            ord,
            file: cj.file,
            path: p,
            start: cj.start,
            end: cj.end,
            whole: cj.whole,
            plan: cj.plan.clone(),
        });
    }
    Some(Resume {
        files,
        sizes: pc.sizes,
        stage: pc.stage,
        jobs,
        sig,
        stamp: pc.stamp,
        threads: pc.threads,
    })
}

/// 一批实体的真实堆占用估计：Vec 容量 + 每条实体 key（Box<str>）的实际字节。
/// 用它代替"条数 × 常数"：地址这类长键按 32 字节估会被低估一半以上，
/// 账面上"才 2 GB"、实际已经 4 GB，内存上限就形同虚设。
fn ents_bytes(ents: &Vec<Ent>) -> u64 {
    let mut n = (ents.capacity() as u64).saturating_mul(std::mem::size_of::<Ent>() as u64);
    for e in ents {
        n = n.saturating_add(e.key.len() as u64);
    }
    n
}

/// 库里已经进过的文件（每个已封段的 manifest 里记着它吃掉了哪些文件）。
/// 分批导入时用它跳过跑过的批次，重跑同一条命令不会重复导入。
/// 已入库文件指纹 → 当时记录的字节数（老段没这个字段就是 None）。
/// 新段读旁路 `sources.idx`（只有 64 位路径哈希 + 大小，无明文文件名）；
/// 旧段兼容读 manifest.json 里的 files / file_bytes，读取时现算哈希。
pub fn imported_files_sized(
    dir: &Path,
) -> Result<std::collections::HashMap<u64, Option<u64>>> {
    let mut out: std::collections::HashMap<u64, Option<u64>> =
        std::collections::HashMap::new();
    let mut gens: Vec<String> = crate::parts::read_parts(dir)?.into_iter().map(|(_, d)| d).collect();
    if gens.is_empty() {
        let cur = read_current(dir).unwrap_or_default();
        if !cur.is_empty() {
            gens.push(cur);
        }
    }
    for g in gens {
        let gd = dir.join(&g);
        // 新格式：sources.idx（哈希 + 大小）
        if let Ok(txt) = fs::read_to_string(gd.join(SOURCES)) {
            for line in txt.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let mut it = line.split('\t');
                let (Some(h), Some(sz)) = (it.next(), it.next()) else { continue };
                if let Ok(hv) = u64::from_str_radix(h.trim(), 16) {
                    out.insert(hv, sz.trim().parse::<u64>().ok());
                }
            }
            continue;
        }
        // 旧格式：manifest.json 里还有明文文件名，读时现算哈希
        let mp = gd.join("manifest.json");
        let Ok(txt) = fs::read_to_string(&mp) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) else { continue };
        if let Some(arr) = v.get("files").and_then(|x| x.as_array()) {
            for f in arr {
                if let Some(x) = f.as_str() {
                    out.insert(path_fp(Path::new(x)), None);
                }
            }
        }
        if let Some(m) = v.get("file_bytes").and_then(|x| x.as_object()) {
            for (k, val) in m {
                if let Some(n) = val.as_u64() {
                    out.insert(path_fp(Path::new(k)), Some(n));
                }
            }
        }
    }
    Ok(out)
}

pub fn imported_files(dir: &Path) -> Result<std::collections::HashSet<PathBuf>> {
    let mut out: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut gens: Vec<String> = crate::parts::read_parts(dir)?.into_iter().map(|(_, d)| d).collect();
    if gens.is_empty() {
        let cur = read_current(dir).unwrap_or_default();
        if !cur.is_empty() {
            gens.push(cur);
        }
    }
    for g in gens {
        let mp = dir.join(&g).join("manifest.json");
        let Ok(txt) = fs::read_to_string(&mp) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) else { continue };
        if let Some(arr) = v.get("files").and_then(|x| x.as_array()) {
            for f in arr {
                if let Some(x) = f.as_str() {
                    out.insert(PathBuf::from(x));
                }
            }
        }
    }
    Ok(out)
}

/// 隐私清理结果
pub struct ScrubStats {
    pub parts: usize,
    pub files: usize,
    pub skipped: usize,
}

/// 把已封段 `manifest.json` 里的源文件名/路径删掉，改写为旁路 `sources.idx`
/// （只留路径哈希 + 大小，无明文）。幂等；只处理有 manifest.json 的已封段，
/// 未封/正在写的那一代自动跳过。
pub fn scrub(root: &Path) -> Result<ScrubStats> {
    let mut st = ScrubStats { parts: 0, files: 0, skipped: 0 };
    let rd = match fs::read_dir(root) {
        Ok(r) => r,
        Err(_) => return Ok(st),
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("gen-") {
            continue;
        }
        let dir = e.path();
        if !dir.is_dir() {
            continue;
        }
        let mp = dir.join("manifest.json");
        let Ok(txt) = fs::read_to_string(&mp) else { continue };
        let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&txt) else {
            st.skipped += 1;
            continue;
        };
        let raw_files: Vec<String> = v
            .get("files")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let sizes: std::collections::HashMap<String, u64> = v
            .get("file_bytes")
            .and_then(|x| x.as_object())
            .map(|m| m.iter().filter_map(|(k, val)| val.as_u64().map(|n| (k.clone(), n))).collect())
            .unwrap_or_default();
        // 没有旁路文件时，用 manifest 的文件表补写（大小未知就写 "-"，读侧会当成 None）
        let sidecar = dir.join(SOURCES);
        if !sidecar.exists() {
            let mut items: Vec<(String, Option<u64>)> = Vec::new();
            for f in &raw_files {
                items.push((f.clone(), sizes.get(f).copied()));
            }
            if items.is_empty() {
                for (f, sz) in &sizes {
                    items.push((f.clone(), Some(*sz)));
                }
            }
            if !items.is_empty() {
                let mut s = String::new();
                for (f, sz) in &items {
                    let szs = match sz {
                        Some(n) => n.to_string(),
                        None => "-".to_string(),
                    };
                    s.push_str(&format!("{:016x}\t{}\n", path_fp(Path::new(f)), szs));
                }
                let tmp = dir.join(format!(".{SOURCES}.tmp"));
                fs::write(&tmp, s.as_bytes())?;
                fs::rename(&tmp, &sidecar)?;
                st.files += items.len();
            } else if v.get("files").is_some() || v.get("file_bytes").is_some() {
                st.skipped += 1;
            }
        }
        // 重写 manifest：去掉文件名相关字段，补 file_count
        let had = v.get("inputs").is_some() || v.get("files").is_some() || v.get("file_bytes").is_some();
        if had {
            let cnt = v
                .get("file_count")
                .and_then(|x| x.as_u64())
                .unwrap_or(raw_files.len().max(sizes.len()) as u64);
            if let Some(o) = v.as_object_mut() {
                o.remove("inputs");
                o.remove("files");
                o.remove("file_bytes");
                o.insert("file_count".to_string(), serde_json::Value::from(cnt));
            }
            let tmp = dir.join(".manifest.json.tmp");
            fs::write(&tmp, serde_json::to_vec_pretty(&v)?)?;
            fs::rename(&tmp, &mp)?;
        }
        st.parts += 1;
    }
    Ok(st)
}

/// 把待导入的文件按体积切批（纯函数，便于单测）。
/// 单个文件超过上限时它自己一批 —— 文件是解析的最小单位，不能切。
fn split_by_bytes(items: &[(PathBuf, u64)], part_bytes: u64) -> Vec<(Vec<PathBuf>, u64)> {
    let cap = part_bytes.max(1);
    let mut out: Vec<(Vec<PathBuf>, u64)> = Vec::new();
    let mut cur: Vec<PathBuf> = Vec::new();
    let mut cur_b = 0u64;
    for (p, sz) in items {
        if !cur.is_empty() && cur_b + *sz > cap {
            out.push((std::mem::take(&mut cur), cur_b));
            cur_b = 0;
        }
        cur.push(p.clone());
        cur_b += *sz;
    }
    if !cur.is_empty() {
        out.push((cur, cur_b));
    }
    out
}

/// 切批：扫一遍输入 → 去掉已入库的 → 按 `part_bytes` 分组。
/// 一批 = 一次 build = 一个段，所以跑完一批立刻可查，磁盘峰值只跟一批有关。
pub fn plan_batches(
    opts: &BuildOpts,
    part_bytes: u64,
    reset: bool,
) -> Result<Vec<(Vec<PathBuf>, u64)>> {
    let done = if reset {
        std::collections::HashMap::new()
    } else {
        imported_files_sized(&opts.dir)?
    };
    // 先按原始候选做内容去重（同内容只保留一份）；代表文件优先选 --redo 命中或已入库的路径，
    // 避免「A 已入库、本次又混入 A 的拷贝 B」时选了 B 而重复导入。
    let raw = crate::ingest::collect_files_raw(&opts.inputs)?;
    let redo = &opts.redo;
    let rank = |p: &Path| -> i32 {
        if !redo.is_empty() {
            let s = p.to_string_lossy();
            if redo.iter().any(|k| !k.is_empty() && s.contains(k.as_str())) {
                return 0;
            }
        }
        if done.contains_key(&path_fp(p)) {
            1
        } else {
            2
        }
    };
    let dd = crate::import::dedup::dedup_files(raw, Some(&rank))?;
    crate::import::dedup::print_report(&dd);
    let all = dd.kept;
    let mut items: Vec<(PathBuf, u64)> = Vec::with_capacity(all.len());
    let mut changed: Vec<PathBuf> = Vec::new();
    let mut skipped = 0usize;
    let mut redone = 0usize;
    for p in all {
        let sz = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        // --redo：路径命中就无视判重，再导一遍（结果落进新段，旧段不动）
        if !opts.redo.is_empty() {
            let s = p.to_string_lossy();
            if opts.redo.iter().any(|k| !k.is_empty() && s.contains(k.as_str())) {
                redone += 1;
                items.push((p, sz));
                continue;
            }
        }
        if let Some(was) = done.get(&path_fp(&p)) {
            skipped += 1;
            // 只记了名字的老段（was=None）判断不了，跳过但不算"改过"
            if let Some(was) = was {
                if *was != sz {
                    changed.push(p.clone());
                }
            }
            continue;
        }
        items.push((p, sz));
    }
    if redone > 0 {
        eprintln!(
            "  --redo 命中 {} 个文件：按当前解析规则重导（新段与旧段并存，查询取并集）",
            redone
        );
    }
    if skipped > 0 {
        eprintln!("  已入库跳过 {} 个文件（要重导加 --reset 或 --redo <路径子串>）", skipped);
    }
    if !changed.is_empty() {
        eprintln!(
            "  ⚠️ 其中 {} 个文件导入后大小变了（判重只看路径，会跳过它们）：",
            changed.len()
        );
        for p in changed.iter().take(5) {
            eprintln!("     {}", p.display());
        }
        if changed.len() > 5 {
            eprintln!("     …… 还有 {} 个，用 audit 子命令看全量", changed.len() - 5);
        }
    }
    Ok(split_by_bytes(&items, part_bytes))
}

/// 导入完整性核对：把「源目录现在有什么」和「库里记录导入了什么」逐条对齐。
/// 结果的四类各自有明确处置方式，不含猜测。
pub struct Audit {
    /// 源里现在有多少文件 / 字节
    pub input_files: usize,
    pub input_bytes: u64,
    /// 已入库且未见变化
    pub ok: usize,
    /// 已入库、但大小和当初不一样（判重只看路径 → 不会被重导）
    pub changed: Vec<(PathBuf, u64, u64)>,
    /// 已入库，但那段是老代码写的，没记大小 → 无法判断
    pub unknown: usize,
    /// 源里有、库里没有（新增或以前漏掉的；下次 build 会自动补）
    pub missing: Vec<(PathBuf, u64)>,
    /// 库里有、源里已经没有（被删或改名；数据仍可查）。只保留数量——manifest 不再存明文文件名
    pub gone: usize,
}

pub fn audit(db: &Path, inputs: &[PathBuf]) -> Result<Audit> {
    let done = imported_files_sized(db)?;
    let raw = crate::ingest::collect_files_raw(inputs)?;
    let rank = |p: &Path| -> i32 {
        if done.contains_key(&path_fp(p)) {
            0
        } else {
            1
        }
    };
    let dd = crate::import::dedup::dedup_files(raw, Some(&rank))?;
    crate::import::dedup::print_report(&dd);
    let all = dd.kept;
    let mut a = Audit {
        input_files: 0,
        input_bytes: 0,
        ok: 0,
        changed: Vec::new(),
        unknown: 0,
        missing: Vec::new(),
        gone: 0,
    };
    let mut seen: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for p in all {
        let sz = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        a.input_files += 1;
        a.input_bytes += sz;
        let fp = path_fp(&p);
        seen.insert(fp);
        match done.get(&fp) {
            None => a.missing.push((p, sz)),
            Some(None) => a.unknown += 1,
            Some(Some(was)) if *was == sz => a.ok += 1,
            Some(Some(was)) => a.changed.push((p, *was, sz)),
        }
    }
    // 库里有、源里已经没有：只统计数量（manifest 不再存明文文件名，无法再列出名字）
    a.gone = done.keys().filter(|h| !seen.contains(*h)).count();
    Ok(a)
}

/// 清掉上次被信号硬杀时留下的半成品：`jobs/*.tmp`、`spool/*.tmp`。
/// 这些文件不会被续跑复用（只认 `.bin`），却能有几十个 GB —— 实测一次中断留下 43 GB。
/// 只看 10 分钟以前的，避免误删正在并行跑的另一份 build 刚写的临时文件。
fn cleanup_stale_tmp(dir: &std::path::Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut freed = 0u64;
    let now = std::time::SystemTime::now();
    for e in rd.flatten() {
        let p = e.path();
        let name = p.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
        if !name.starts_with("gen-") {
            continue;
        }
        for sub in ["jobs", "spool"] {
            let Ok(files) = fs::read_dir(p.join(sub)) else { continue };
            for f in files.flatten() {
                let fp = f.path();
                if fp.extension().map(|x| x != "tmp").unwrap_or(true) {
                    continue;
                }
                let stale = f
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| now.duration_since(t).ok())
                    .map(|d| d.as_secs() > 600)
                    .unwrap_or(false);
                if stale {
                    let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                    if fs::remove_file(&fp).is_ok() {
                        freed += sz;
                    }
                }
            }
        }
    }
    if freed > 0 {
        eprintln!(
            "  🧹 清掉上次中断留下的半成品 {}（{}/*.tmp，续跑用不到）",
            crate::stage::human_bytes(freed),
            "jobs"
        );
    }
}

pub fn build(opts: &BuildOpts) -> Result<BuildStats> {
    let t_all = std::time::Instant::now();
    fs::create_dir_all(&opts.dir)?;
    cleanup_stale_tmp(&opts.dir);
    // 每次 build 写进一代新的子目录，全部写完后才原子替换 CURRENT。
    // 好处：serve 可以在同一个 --db 上一直跑，不会读到写了一半的文件。
    fs::create_dir_all(&opts.dir)?;
    // 纳秒时间戳 + 存在性探测：多个 build 并行启动也不会撞到同一个 gen-* 目录
    let fresh_stamp = {
        let base = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let mut n = base;
        loop {
            let name = format!("gen-{n}");
            if !opts.dir.join(&name).exists() {
                break name;
            }
            n = n.wrapping_add(1);
        }
    };

    let threads = if opts.threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(8)
    } else {
        opts.threads.max(1)
    };

    // 线程数超过核数没坏处但也没好处，却会把「同时在内存里的段」成倍放大 —— 提醒一句
    if let Ok(par) = std::thread::available_parallelism() {
        if threads > par.get() * 2 {
            eprintln!(
                "  提示：--threads {} 远大于 CPU 核数 {}，解析不会更快，只会同时占更多内存（可用 --mem-gb 限制）",
                threads,
                par.get()
            );
        }
    }

    // ---- 断点：先看有没有「上次扫描+预检+切段」的结果。
    // 有就直接用：不递归遍历输入目录、不读每个文件的前 500 KB、不 stat 一遍算大小。
    // 网络卷上这几步要几分钟到几十分钟，而结果上一个进程已经算好了。
    //
    // 线程数对齐：临时段（还没封的 gen-*）是上一次按某个线程数切好的分段，缓存键里带着
    // 「是否多线程」，改 `--threads` 就可能换键、把已解析的成果全丢掉。所以只要同一个
    // 库、同一批输入还有一个没封段的临时段，就沿用上一次的线程数，别让进度白费。
    let mut threads = threads;
    let mut pkey = plan_cache_key(opts, threads);
    let alt_key = plan_cache_key(opts, if threads > 1 { 1 } else { 2 });
    let mut resumed = if opts.rescan {
        let _ = fs::remove_file(opts.dir.join(format!("plan-{pkey:016x}.json")));
        None
    } else {
        try_resume(opts, pkey)
    };
    // 同一批输入、只是「单线程 / 多线程」这条极性反了：也认，别重新扫描重解析
    if resumed.is_none() && !opts.rescan && alt_key != pkey {
        if let Some(r) = try_resume(opts, alt_key) {
            eprintln!(
                "  发现未封段的临时段 {}（上一次 --threads {}）：沿用它的分段和线程数，不重新扫描",
                r.stamp, r.threads
            );
            if r.threads > 0 {
                threads = r.threads as usize;
            }
            pkey = alt_key;
            resumed = Some(r);
        }
    }
    // 同一个键、线程数写得不一样：分段布局在缓存里已经定死，改线程数只会重解析，直接对齐
    if let Some(r) = &resumed {
        if r.threads > 0 && r.threads as usize != threads {
            eprintln!(
                "  临时段 {} 上次用 --threads {}，本次自动对齐为 {}（分段布局已定，换线程数等于重跑）",
                r.stamp, r.threads, r.threads
            );
            threads = r.threads as usize;
        }
    }
    let plan_cache = opts.dir.join(format!("plan-{pkey:016x}.json"));

    let gen_guard: crate::parts::FileLock;
    let (files, sizes, mut to_stage, jobs, bytes_in, sig, stamp, out, resumed_gen) = match resumed {
        Some(r) => {
            // 清单一来自缓存，就先核一遍「这些文件还是当初那么大吗」。
            // 只 stat、不读内容：1181 个文件在 SMB 上是秒级，而目录遍历+逐个读 500 KB 是分钟级。
            // 大小对不上说明源变了，按旧大小切出来的边界会把行错位到别人的记录里，必须先停。
            let t_v = std::time::Instant::now();
            let mut bad: Option<String> = None;
            for (i, p) in r.files.iter().enumerate() {
                let now = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                if now != r.sizes[i] {
                    bad = Some(format!(
                        "{}：缓存里 {} 字节 → 现在 {} 字节",
                        p.display(),
                        r.sizes[i],
                        now
                    ));
                    break;
                }
            }
            let vs = t_v.elapsed().as_secs_f64();
            if vs >= 2.0 {
                eprintln!("  校验源文件：{} 个 · 用时 {}", r.files.len(), fmt_dur(vs));
            }
            if let Some(msg) = bad {
                anyhow::bail!("源文件在两次构建之间变了，断点不敢用：{msg}\n加 --rescan 重新扫描目录后再建");
            }
            let bytes: u64 = r.sizes.iter().sum();
            println!(
                "  跳过扫描与预检：沿用上次的清单（{} 个文件 · {} · {} 段 · 断点缓存 {}）",
                r.files.len(),
                crate::stage::human_bytes(bytes),
                r.jobs.len(),
                r.stamp
            );
            let out = opts.dir.join(&r.stamp);
            let g = {
                let _life = crate::parts::lock_build_lifecycle(&opts.dir)?;
                crate::parts::acquire_gen_lock(&out)?.ok_or_else(|| {
                    anyhow::anyhow!(
                        "未封段 {} 正被另一个 build 使用，请等它完成或稍后重试",
                        r.stamp
                    )
                })?
            };
            gen_guard = g;
            (r.files, r.sizes, r.stage, r.jobs, bytes, r.sig, r.stamp, out, true)
        }
        None => {
            let mut files = crate::ingest::collect_files_raw(&opts.inputs)?;
            // 大小 / mtime 只 stat 一次，预检、切段、指纹、统计全都用这一份
            let t_meta = std::time::Instant::now();
            let mut metas: Vec<(u64, u64)> = Vec::with_capacity(files.len());
            for (i, p) in files.iter().enumerate() {
                metas.push(match fs::metadata(p) {
                    Ok(m) => (m.len(), mtime_of(&m) as u64),
                    Err(_) => (0, 0),
                });
                if (i + 1) % 200 == 0 || i + 1 == files.len() {
                    eprintln!(
                        "  取大小：{}/{} · 用时 {}",
                        i + 1,
                        files.len(),
                        fmt_dur(t_meta.elapsed().as_secs_f64())
                    );
                }
            }
            // ---- 预检：先看前 500 KB，判不出姓名/电话/身份证/地址的文件直接放弃。
            // 关键是它发生在 stage::plan 之前 —— 无用的文件连本地盘都不会拷。
            if opts.precheck {
                let total = files.len();
                let t_chk = std::time::Instant::now();
                let mut skipped: Vec<(PathBuf, u64, String)> = Vec::new();
                let mut kept: Vec<PathBuf> = Vec::with_capacity(total);
                let mut kept_m: Vec<(u64, u64)> = Vec::with_capacity(total);
                for (i, p) in files.drain(..).enumerate() {
                    let meta = metas.get(i).copied().unwrap_or((0, 0));
                    let size = meta.0;
                    let verdict = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        precheck(&p, opts.format, &opts.pattern)
                    }));
                    match verdict {
                        Ok(Ok(v)) if v.usable => {
                            kept.push(p);
                            kept_m.push(meta);
                        }
                        Ok(Ok(v)) => skipped.push((p, size, v.why)),
                        Ok(Err(e)) => skipped.push((p, size, format!("预检失败：{e}"))),
                        Err(pt) => skipped.push((
                            p,
                            size,
                            format!("预检 panic，已跳过（请反馈该文件）：{}", panic_text(&pt)),
                        )),
                    }
                    if (i + 1) % 50 == 0 || i + 1 == total {
                        eprintln!(
                            "  预检：{}/{} · 保留 {} · 跳过 {} · 用时 {}",
                            i + 1,
                            total,
                            kept.len(),
                            skipped.len(),
                            fmt_dur(t_chk.elapsed().as_secs_f64())
                        );
                    }
                }
                files = kept;
                metas = kept_m;
                for (p, size, why) in &skipped {
                    eprintln!(
                        "  预检跳过 {}（{}）：{}",
                        p.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default(),
                        crate::stage::human_bytes(*size),
                        why
                    );
                }
                if !skipped.is_empty() {
                    let bytes: u64 = skipped.iter().map(|x| x.1).sum();
                    eprintln!(
                        "  预检：跳过 {} / {} 个文件（{} 不读、不拷贝），保留 {} 个",
                        skipped.len(),
                        total,
                        crate::stage::human_bytes(bytes),
                        files.len()
                    );
                }
                if files.is_empty() {
                    anyhow::bail!("预检后没有可处理的文件（全部无法识别；用 --precheck off 强制处理）");
                }
            }
            let sizes: Vec<u64> = metas.iter().map(|x| x.0).collect();
            let to_stage = crate::stage::plan(&files, opts.stage);
            let sig = build_sig(&files, &metas, opts, threads);
            let (stamp, out, forced, resumed_gen, g) = {
                // 选目录 + 创建 + 加锁放在同一个短临界区里，避免并发 build 互相删掉对方的未封段
                let _life = crate::parts::lock_build_lifecycle(&opts.dir)?;
                // 在锁内重新挑一个当前不存在的 fresh 名，避免两个进程恰好撞到同一纳秒
                let mut fresh = fresh_stamp.clone();
                loop {
                    if !opts.dir.join(&fresh).exists() {
                        break;
                    }
                    let n = fresh
                        .strip_prefix("gen-")
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0);
                    fresh = format!("gen-{}", n.wrapping_add(1));
                }
                let (stamp, out, forced) = pick_gen(&opts.dir, &fresh, sig, opts.resume_merge);
                let g = crate::parts::acquire_gen_lock(&out)?.ok_or_else(|| {
                    anyhow::anyhow!("段目录 {} 正被另一个 build 使用", out.display())
                })?;
                let resumed_here = stamp != fresh;
                (stamp, out, forced, resumed_here, g)
            };
            gen_guard = g;
            let (jobs, bytes_in) = build_jobs(&files, &sizes, threads, opts);
            if jobs.is_empty() {
                anyhow::bail!("没有可解析的段（输入为空？）");
            }
            // 扫描结果立刻落盘：下一次中断后重跑就不用再扫了
            let cache = PlanCache {
                v: PLAN_CACHE_VERSION,
                sig: format!("{sig:016x}"),
                stamp: stamp.clone(),
                files: files.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
                sizes: sizes.clone(),
                stage: to_stage.clone(),
                jobs: jobs
                    .iter()
                    .map(|j| CacheJob {
                        file: j.file,
                        start: j.start,
                        end: j.end,
                        whole: j.whole,
                        plan: j.plan.clone(),
                    })
                    .collect(),
                threads: threads as u32,
            };
            if let Err(e) = save_json_atomic(&plan_cache, &cache) {
                eprintln!("  提示：扫描结果缓存写失败（不影响本次构建）：{e}");
            }
            (files, sizes, to_stage, jobs, bytes_in, sig, stamp, out, resumed_gen)
        }
    };
    // 活跃锁跟着本次 build 一直到函数结束（进程退出/panic 也会自动释放）
    let _gen_guard = gen_guard;
    let stage_dir = if to_stage.iter().any(|b| *b) {
        Some(crate::stage::StageDir::new(opts.stage_dir.as_deref())?)
    } else {
        None
    };
    fs::create_dir_all(&out)?;
    let spool = out.join("spool");
    let jobs_dir = out.join("jobs");
    // 上一次解析已经做完、只是合并阶段崩了：spool 里的 run 文件就是成果，不能删，
    // 直接从合并继续（几十个小时的解析不再重做）。
    let merge_resume: Option<(ParseState, Vec<PathBuf>)> = if resumed_gen {
        let mut st = load_parse_state(&spool, jobs.len());
        if st.is_none() && opts.resume_merge {
            // 旧版本没有检查点：run 文件都在就强行按「解析已完成」续跑，
            // 让上一次在合并阶段崩掉的几小时解析不至于白费。
            let mut runs: Vec<PathBuf> = fs::read_dir(&spool)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .map(|x| x.to_string_lossy())
                                .map(|s| s.starts_with("run-") && s.ends_with(".bin"))
                                .unwrap_or(false)
                        })
                        .collect()
                })
                .unwrap_or_default();
            runs.sort();
            if !runs.is_empty() {
                st = Some((
                    ParseState {
                        jobs: jobs.len(),
                        runs: runs.len(),
                        recno: 0,
                        orig_n: 0,
                        multi_name: 0,
                        multi_id: 0,
                    },
                    runs,
                ));
            }
        }
        st
    } else {
        None
    };
    if resumed_gen && merge_resume.is_none() {
        // 盘上有 run 却没有可信的解析检查点：以前这里直接 remove_dir_all，
        // 把几个小时解析的成果当垃圾清了。现在宁可停下让人决定。
        let runs = count_runs(&spool);
        if runs > 0 {
            anyhow::bail!(
                "{} 里有 {} 个 run（解析成果）但没有解析检查点，不敢自动删。\n\
                 想用这些 run 直接合并：重跑同一条命令并加 --resume-merge；\n\
                 想彻底重来：手工删掉 {} 后重跑。",
                spool.display(),
                runs,
                spool.display()
            );
        }
        let _ = fs::remove_dir_all(&spool);
    }
    fs::create_dir_all(&spool)?;
    fs::create_dir_all(&jobs_dir)?;
    fs::write(
        out.join("build.json"),
        serde_json::to_vec(&json!({"sig": format!("{:016x}", sig), "parser": crate::parse::PARSE_VERSION}))?,
    )?;
    if let Some((st, _rs)) = &merge_resume {
        println!(
            "断点续跑：{} 的解析已完成（{} 段 · {} 条记录 · {} 个 run），直接从合并继续",
            stamp,
            fmt_num(st.jobs as u64),
            fmt_num(st.recno),
            fmt_num(st.runs as u64)
        );
        // 别再去网络卷把几百 GB 重新拷一遍：解析已经不需要源文件了
        for b in to_stage.iter_mut() {
            *b = false;
        }
    } else if resumed_gen {
        // 旧计划可能把 *.sql.zip 标记成需要暂存；现在 sql.zip 直接流式解压解析，
        // 续跑时强制关闭暂存，避免又把几十 GB 网络卷文件整份拷到本地
        for (i, p) in files.iter().enumerate() {
            if crate::import::sqlzip::is_sql_zip_path(p) {
                if let Some(b) = to_stage.get_mut(i) {
                    *b = false;
                }
            }
        }
        println!("断点续跑：复用上一代目录 {}（已完成的解析分段直接回放）", stamp);
    }

    let mut chunk: Vec<Ent> = Vec::with_capacity(opts.chunk);
    let mut chunk_bytes: u64 = 0;
    let (mut runs, mut recno): (Vec<PathBuf>, u32) = match &merge_resume {
        Some((st, rs)) => (rs.clone(), st.recno.min(u32::MAX as u64) as u32),
        None => (Vec::new(), 0u32),
    };
    // 每条记录的来源：高 32 位文件序号、低 32 位行号。写进 orig.dat，
    // audit 直接告诉你「这条关联来自哪个文件的第几行」。
    // 来源表按需才写：终端用户不看"这条来自哪个文件第几行"，而它占库容 16%
    // （合并续跑时不能再 create：那会把上一次已经写好的 orig.dat 清空）
    let mut orig_w: Option<BufWriter<File>> = if opts.orig && merge_resume.is_none() {
        Some(BufWriter::with_capacity(1 << 20, File::create(out.join("orig.dat"))?))
    } else {
        None
    };
    let mut orig_n: u64 = merge_resume.as_ref().map(|(s, _)| s.orig_n).unwrap_or(0);
    let mut multi_name: u64 = merge_resume.as_ref().map(|(s, _)| s.multi_name).unwrap_or(0);
    let mut multi_id: u64 = merge_resume.as_ref().map(|(s, _)| s.multi_id).unwrap_or(0);
    let t_begin = std::time::Instant::now();

    let mut spent_sort = std::time::Duration::ZERO;
    let mut flush_chunk = |chunk: &mut Vec<Ent>, runs: &mut Vec<PathBuf>| -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        let t = std::time::Instant::now();
        let sorted = sort_parallel(std::mem::take(chunk), threads);
        // #region debug-point B: observe sorted-run write
        debug_stage("sort-complete", runs.len(), None, "");
        // #endregion debug-point B
        let p = spool.join(format!("run-{:05}.bin", runs.len()));
        write_run(&p, &sorted)?;
        runs.push(p);
        chunk.clear();
        spent_sort += t.elapsed();
        Ok(())
    };

    // ---- 并行解析：各线程独立解析各段，主线程按段序发记录号
    // ---- 哪些分段上次已经解析完了（job 文件在，且指纹一致）
    let mut done_jobs: Vec<bool> = Vec::with_capacity(jobs.len());
    let mut cache_bytes: u64 = 0;
    for j in &jobs {
        let p = job_file(&jobs_dir, sig, j.ord);
        let ok = p.exists();
        if ok {
            cache_bytes += fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        }
        done_jobs.push(ok);
    }
    let done_n = done_jobs.iter().filter(|b| **b).count();


    eprintln!(
        "  开始：{} 个文件 · {} · {} 线程{}",
        files.len(),
        crate::stage::human_bytes(sizes.iter().sum::<u64>()),
        threads,
        if to_stage.iter().any(|b| *b) { " · 网络卷先拷到本地盘" } else { "" }
    );
    eprintln!(
        "  解析线程 {threads}，任务 {} 段{}",
        jobs.len(),
        if done_n > 0 {
            format!(
                "（其中 {done_n} 段上次已完成，直接回放 · 断点缓存 {:.2} GB）",
                cache_bytes as f64 / 1e9
            )
        } else {
            String::new()
        }
    );
    // 分段全部完成的文件，不要再从网络卷拷一遍
    let mut file_left: Vec<usize> = vec![0; files.len()];
    for (i, j) in jobs.iter().enumerate() {
        if !done_jobs[i] {
            file_left[j.file] += 1;
        }
    }
    for (fi, n) in file_left.iter().enumerate() {
        if *n == 0 && fi < to_stage.len() {
            to_stage[fi] = false;
        }
    }

    // ---- 暂存流水线：一个搬运线程提前拷，工作线程搬好一个就开工
    //
    // 以前是"先整份拷完再开始解析"，几十 GB 就要空等几分钟；现在拷贝和处理重叠。
    // 槽位保证：同一个文件的所有分段都等到它的本地副本就绪才读；最后一个分段处理完就删。
    struct Slot {
        st: std::sync::Mutex<Option<Option<Arc<PathBuf>>>>,
        cv: std::sync::Condvar,
    }
    impl Slot {
        fn new() -> Self {
            Slot { st: std::sync::Mutex::new(None), cv: std::sync::Condvar::new() }
        }
        /// 等这个文件落定：Some(本地副本) / None(直读原文件)
        fn wait(&self) -> Option<Arc<PathBuf>> {
            let mut g = self.st.lock().unwrap();
            loop {
                if let Some(v) = g.as_ref() {
                    return v.clone();
                }
                g = self.cv.wait(g).unwrap();
            }
        }
        fn set(&self, v: Option<Arc<PathBuf>>) {
            *self.st.lock().unwrap() = Some(v);
            self.cv.notify_all();
        }
        /// 取走本地副本并标记已回收（后续没人再读它）
        fn take(&self) -> Option<Arc<PathBuf>> {
            let mut g = self.st.lock().unwrap();
            let v = g.as_ref().and_then(|x| x.clone());
            *g = Some(None);
            v
        }
    }
    // 已完成暂存、还没被回收的文件数（本地盘占用上限）
    struct Gate {
        m: std::sync::Mutex<usize>,
        cv: std::sync::Condvar,
    }
    impl Gate {
        fn wait_below(&self, k: usize) {
            let mut g = self.m.lock().unwrap();
            while *g >= k {
                g = self.cv.wait(g).unwrap();
            }
        }
        fn inc(&self) {
            *self.m.lock().unwrap() += 1;
        }
        fn dec(&self) {
            let mut g = self.m.lock().unwrap();
            *g = g.saturating_sub(1);
            self.cv.notify_all();
        }
    }

    // ---- 实时进度：一个后台线程每秒打一行「在干什么 / 多快 / 到哪了 / 还剩多久」
    // ---- 构建期的内存总预算，以及它是怎么分的。
    //
    // 只给"待合并队列"封顶是不够的：真正吃掉内存的有四块，队列只是其中一块。
    // 之前只算队列（而且按 est*32 字节低估了每个键的堆开销），另外三块没人管：
    //   ① 排序缓冲 chunk（攒到 --chunk 条实体才排序落 run，队列的账早释放了）
    //   ② refs 批次（Ref 12 字节 × 最多 4800 万 = 576 MB）
    //   ③ cnt/ck 定长数组 + 字典块缓冲（跟实体总数成正比，跑得越远越大）
    // 结果就是：队列显示只有 138 MB，进程其实已经十几 GB，最后 malloc 在
    // vm_map_enter 失败后报一句 "pointer being freed was not allocated"。
    //
    // 现在按比例切死：队列 55% + 排序缓冲 25% + refs 15%，剩下 5% 留给字典和栈。
    let mem_limit: u64 = {
        let gb = if opts.mem_gb > 0.0 {
            opts.mem_gb
        } else {
            (crate::sys::ram_gb() / 8.0).clamp(1.0, 8.0)
        };
        (gb * 1e9) as u64
    };
    // 预算不能只看「物理内存的几分之一」：机器上还有别的进程（本体 + 浏览器 + 数据库客户端），
    // macOS 的 swap 也不保证能继续长。真正该看的是「空闲物理页 + 可用 swap」，
    // 因为 swap 打满之后，一次 8MB 的预读缓冲分配就足以让 vm_map_enter 失败，
    // 然后 libmalloc 抛一句 "pointer being freed was not allocated" 直接 abort。
    let headroom0 = crate::sys::headroom_bytes();
    let (reclaim0, swap_free0) = crate::sys::headroom_detail();
    let mem_limit = if headroom0 > 0 {
        // 物理可回收量最多拿一半（另一半留给系统、字典扩容、读缓冲和别的进程）；
        // swap 只在真有余额时才当「延长跑道」，最多再加 1/4，避免把 swap 也吃穿。
        // 以前是「余量 - reserve」，而 macOS 的余量只看空闲页，常年只有几百 MB，
        // 于是预算被压到 512 MB、每段解析完就得落盘 —— 构建空转，看着还以为是内存不够。
        let ram_cap = (crate::sys::ram_gb() * 1e9 * 0.5) as u64;
        let phys_cap = (reclaim0 / 2).clamp(512_000_000, ram_cap.max(512_000_000));
        let swap_extra = (swap_free0 / 4).min(2_000_000_000);
        let mut cap = phys_cap.saturating_add(swap_extra).max(512_000_000);
        // swap 快见底：这时候任何一次大分配都可能直接 abort，再收一档
        if swap_free0 > 0 && swap_free0 < 300_000_000 {
            cap /= 2;
        }
        // 只有真的压掉一截才提示：cap 往往只比 mem_limit 小几个百分点，那不是问题
        if cap < mem_limit / 10 * 8 {
            eprintln!(
                "  ⚠️  可用内存偏紧：可回收 {} · swap 剩余 {}，内存预算 {} → {}；\n     \
                 通常是别的进程在占内存（浏览器/虚拟机/另一个构建），关掉它们或加 swap 会快很多；\n     \
                 不会 abort —— 预算不够时解析好的分段直接落盘，边跑边等内存。",
                crate::stage::human_bytes(reclaim0),
                crate::stage::human_bytes(swap_free0),
                crate::stage::human_bytes(mem_limit),
                crate::stage::human_bytes(cap)
            );
        }
        mem_limit.min(cap)
    } else {
        mem_limit
    };
    // 预算还必须扣掉「本进程已经占掉的 footprint」。
    // 以前的账只算系统可回收量：进程自己吃到 76 GB 时，可回收量照样显示几个 GB，
    // 预算就一直是 3.7 GB，谁也没发现它已经比整机物理内存大一倍多。
    let own_cap = ((crate::sys::ram_gb() * 1e9 * 0.65) as u64)
        .saturating_sub(crate::sys::self_mem())
        .max(256_000_000);
    let mem_limit = mem_limit.min(own_cap);
    // 兜底闸的门槛（按 footprint）：物理内存的 60%。macOS 上超过这个数，swap/压缩很快就吃满，
    // 再往上 malloc 会在 vm_map_enter 上失败、报那句误导人的 "pointer being freed was not allocated"；
    // 或者更干脆——被 jetsam 当「最大进程」直接 SIGKILL。
    // 这台机器实测同时跑着虚拟机（46 GB）和一个常驻 serve（33 GB），所以只敢用 60%。
    let rss_soft_limit: u64 = (crate::sys::ram_gb() * 1e9 * 0.6) as u64;
    let queue_limit: u64 = (mem_limit * 55 / 100).max(1 << 20);
    let chunk_budget: u64 = (mem_limit * 25 / 100).max(1 << 20);
    let refs_budget: u64 = (mem_limit * 15 / 100).max(64 << 10);

    struct Prog {
        jobs_done: AtomicUsize,
        bytes_done: AtomicU64,
        recs: AtomicU64,
        copy_files: AtomicUsize,
        copy_bytes: AtomicU64,
        files_done: AtomicUsize,
        /// 解析好但还没合并进段的结果：多少段、占多少字节（内存压力的直接读数）
        queue_segs: AtomicUsize,
        queue_bytes: AtomicU64,
        /// 其中已经落盘、等合并端按需读回的段数
        spilled_segs: AtomicUsize,
        /// 排序缓冲 / refs 批次当前各占多少（预算的另两块，便于一眼看出谁在涨）
        chunk_bytes: AtomicU64,
        refs_bytes: AtomicU64,
        /// 进程真实 RSS（打印线程每轮采一次），worker 用它判断要不要强制落盘
        rss_now: AtomicU64,
        /// 系统余量（空闲物理页 + 可用 swap，打印线程每轮采一次）；0 = 判断不了。
        /// 比 RSS 更早报警：swap 快满时哪怕账面上还有预算也不能再吃了。
        headroom: AtomicU64,
        /// 严格校验丢掉的实体数（身份证 / 手机号）
        id_drop: AtomicU64,
        phone_drop: AtomicU64,
        /// 0 = 拷贝+解析，1 = 合并写段
        phase: AtomicUsize,
        stop: AtomicBool,
    }
    let total_bytes: u64 = jobs.iter().map(|j| j.end - j.start).sum();
    let total_jobs = jobs.len();
    // 上次已经解析完、这次直接回放的段，一开始就算作已完成
    let mut pre_bytes = 0u64;
    for (i, j) in jobs.iter().enumerate() {
        if done_jobs[i] {
            pre_bytes += j.end - j.start;
        }
    }
    let prog = std::sync::Arc::new(Prog {
        jobs_done: AtomicUsize::new(done_n),
        bytes_done: AtomicU64::new(pre_bytes),
        recs: AtomicU64::new(0),
        copy_files: AtomicUsize::new(0),
        copy_bytes: AtomicU64::new(0),
        files_done: AtomicUsize::new(0),
        queue_segs: AtomicUsize::new(0),
        queue_bytes: AtomicU64::new(0),
        spilled_segs: AtomicUsize::new(0),
        chunk_bytes: AtomicU64::new(0),
        refs_bytes: AtomicU64::new(0),
        rss_now: AtomicU64::new(0),
        headroom: AtomicU64::new(headroom0),
        id_drop: AtomicU64::new(0),
        phone_drop: AtomicU64::new(0),
        phase: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
    });

    // 进度线程：即使 build 中途报错也能退出（Drop 里置 stop 再 join）
    struct ProgGuard(std::sync::Arc<Prog>, Option<std::thread::JoinHandle<()>>);
    impl Drop for ProgGuard {
        fn drop(&mut self) {
            self.0.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.1.take() {
                let _ = h.join();
            }
        }
    }
    let file_total = files.len();
    let copy_files_total = to_stage.iter().filter(|b| **b).count();
    let copy_bytes_total: u64 = files
        .iter()
        .enumerate()
        .filter(|(i, _)| to_stage[*i])
        .map(|(_, p)| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .sum();
    let prog_for_thread = prog.clone();
    let heartbeat_path = opts.dir.join("progress.json");
    let heartbeat_gen = out
        .file_name()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mon_handle = std::thread::spawn(move || {
        let p = prog_for_thread;
        let t0 = std::time::Instant::now();
        let mut tick = 0u64;
        let mut low_at = 0u64;      // 上次「内存余量不足」提示的 tick，避免刷屏
        loop {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            if p.stop.load(Ordering::SeqCst) {
                return;
            }
            tick += 1;
            let (free_ram, swap_free) = crate::sys::headroom_detail();
            let headroom = free_ram.saturating_add(swap_free);
            if headroom > 0 {
                p.headroom.store(headroom, Ordering::Relaxed);
            }
            if tick % 5 == 0 {
                crate::sys::relieve_malloc_pressure();
            }
            // 低位报警：swap 快满时 libmalloc 会以 "pointer being freed was not allocated" abort，
            // 那句报错是内存吃穿，不是双重释放。这里提前把空闲页还给系统并提示一次（30 秒最多一次）。
            if headroom > 0 && (headroom < 1_000_000_000 || (swap_free > 0 && swap_free < 300_000_000)) {
                if low_at == 0 || tick - low_at >= 30 {
                    low_at = tick;
                    eprintln!(
                        "  ⚠️  可用内存紧：可回收 {} + swap 剩余 {}（合计 {}）：已把空闲页还给系统、写段放慢，避免 malloc abort",
                        crate::stage::human_bytes(free_ram),
                        crate::stage::human_bytes(swap_free),
                        crate::stage::human_bytes(headroom)
                    );
                }
                crate::sys::relieve_malloc_pressure();
            }
            // 心跳：被打死也不怕 —— 事后看 progress.json 就知道最后死在什么时候、走到哪
            if tick == 1 || tick % 30 == 0 {
                let hb = format!(
                    "{{\"gen\":\"{}\",\"pid\":{},\"pct\":{:.1},\"jobs_done\":{},\"jobs_total\":{},\"records\":{},\"bytes\":{}}}",
                    heartbeat_gen,
                    std::process::id(),
                    if total_bytes > 0 {
                        p.bytes_done.load(Ordering::Relaxed) as f64 / total_bytes as f64 * 100.0
                    } else {
                        0.0
                    },
                    p.jobs_done.load(Ordering::Relaxed),
                    total_jobs,
                    p.recs.load(Ordering::Relaxed),
                    p.bytes_done.load(Ordering::Relaxed)
                );
                let tmp = heartbeat_path.with_extension("json.tmp");
                if fs::write(&tmp, hb.as_bytes()).is_ok() {
                    let _ = fs::rename(&tmp, &heartbeat_path);
                }
            }
            let b = p.bytes_done.load(Ordering::Relaxed);
            let j = p.jobs_done.load(Ordering::Relaxed);
            let r = p.recs.load(Ordering::Relaxed);
            let cb = p.copy_bytes.load(Ordering::Relaxed);
            let cf = p.copy_files.load(Ordering::Relaxed);
            let fd = p.files_done.load(Ordering::Relaxed);
            let secs = t0.elapsed().as_secs_f64().max(1e-3);
            // 用累计平均速度：网络盘一秒内可能只完成一个 16 MB 读，瞬时速度会在 0 和峰值之间跳
            let speed = b as f64 / secs;
            let cspeed = cb as f64 / secs;

            // 解析已经结束、在归并写段：换个说法，别再重复 100% 的解析行
            if p.phase.load(Ordering::Relaxed) == 1 {
                eprintln!(
                    "  ⏱ {} · 合并写段 · {} 段已解析 · {} 条记录 · 正在写字典/postings…",
                    fmt_dur(secs),
                    j,
                    fmt_num(r)
                );
                continue;
            }

            let mut parts: Vec<String> = vec![format!("⏱ {}", fmt_dur(secs))];
            if copy_files_total > 0 && cf < copy_files_total {
                parts.push(format!(
                    "拷贝 完成 {}/{} · {} / {} · 平均 {}",
                    cf,
                    copy_files_total,
                    crate::stage::human_bytes(cb),
                    crate::stage::human_bytes(copy_bytes_total),
                    fmt_speed(cspeed)
                ));
            }
            let pct = if total_bytes > 0 { b as f64 * 100.0 / total_bytes as f64 } else { 100.0 };
            let mut parse_part = format!(
                "解析 {}/{} 段 ({:.1}%) · {} / {} · 平均 {} · {} 条",
                j,
                total_jobs,
                pct,
                crate::stage::human_bytes(b),
                crate::stage::human_bytes(total_bytes),
                fmt_speed(speed),
                fmt_num(r)
            );
            if fd > 0 {
                parse_part.push_str(&format!(" · 完成 {}/{} 文件", fd, file_total));
            }
            if speed > 1.0 && b < total_bytes && secs > 5.0 {
                let eta = (total_bytes - b) as f64 / speed;
                if eta >= 1.0 {
                    parse_part.push_str(&format!(" · 剩余约 {}", fmt_dur(eta)));
                }
            }
            // 内存账：真实 RSS + 三块预算各自的占用。
            // 只报"待合并"是不够的：队列 138 MB 的时候进程可能已经十几 GB 了，
            // 排序缓冲、refs 批次、字典/cnt 数组都不在那笔账里。
            let qs = p.queue_segs.load(Ordering::Relaxed);
            let qb = p.queue_bytes.load(Ordering::Relaxed);
            let sp = p.spilled_segs.load(Ordering::Relaxed);
            // 注意这里是 footprint 而不是 RSS：RSS 会把被压缩/换出的页都漏掉，
            // 出现过「显示 1.0 GB、jetsam 眼里 76 GB」的惨案。
            let rss = crate::sys::self_mem();
            if rss > 0 {
                p.rss_now.store(rss, Ordering::Relaxed);
            }
            if rss > 0 {
                let mut s = format!(
                    " · 占用 {}/{}（footprint · 队列 {} · 块 {} · 引用 {} · 预算 {}）",
                    crate::stage::human_bytes(rss),
                    crate::stage::human_bytes(crate::sys::ram_bytes()),
                    crate::stage::human_bytes(qb),
                    crate::stage::human_bytes(p.chunk_bytes.load(Ordering::Relaxed)),
                    crate::stage::human_bytes(p.refs_bytes.load(Ordering::Relaxed)),
                    crate::stage::human_bytes(mem_limit)
                );
                if qs > 0 && sp > 0 {
                    s.push_str(&format!(" · 待合并 {} 段（落盘 {}）", qs, sp));
                }
                parse_part.push_str(&s);
            } else if qs > 0 {
                parse_part.push_str(&format!(
                    " · 待合并 {} 段 {}",
                    qs,
                    crate::stage::human_bytes(qb)
                ));
            }
            parts.push(parse_part);
            eprintln!("  {}", parts.join(" · "));
        }
    });
    let _prog_guard = ProgGuard(prog.clone(), Some(mon_handle));

    // 合并续跑：解析阶段整个空转，进度上显得出来的数字照旧
    let no_parse = merge_resume.is_some();
    if no_parse {
        prog.jobs_done.store(jobs.len(), Ordering::Relaxed);
        prog.recs.store(recno as u64, Ordering::Relaxed);
        prog.phase.store(1, Ordering::Relaxed);
    }

    let slots: Vec<Slot> = (0..files.len()).map(|_| Slot::new()).collect();
    let remain: Vec<AtomicUsize> = (0..files.len())
        .map(|fi| AtomicUsize::new(jobs.iter().filter(|j| j.file == fi).count()))
        .collect();
    let gate = Gate { m: std::sync::Mutex::new(0), cv: std::sync::Condvar::new() };
    let stage_err: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    // 走断点时目录扫描和大小都来自缓存；真去解析之前顺手核一下这个文件还是不是那个大小，
    // 变了就立刻停 —— 段边界是按旧大小切的，硬解会把字节错位成别人的数据。
    let src_changed: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let stage_mb: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let next = AtomicUsize::new(0);

    // ---- 「解析好、还没合并」的结果占多少内存，必须有上限。
    // 之前是无界队列 + 合并端按段号顺序消费：只要有一段解析慢，后面的段全部堆在队列
    // 和 pending 里等它，16 个线程一路往前囤，实测堆到 28 GB，32 GB 的机器连 swap 一起
    // 打满，随后 malloc 报 "pointer being freed was not allocated" 直接 abort。
    // 现在的策略：账满就把这段的解析结果落到断点文件（本来就是同一份格式），内存里只传
    // 一个 16 字节的占位，合并端需要时再读回来。全程不阻塞、不会和「等某一段才能前进」
    // 的合并顺序互相卡死。
    struct ByteGate {
        m: std::sync::Mutex<u64>,
        limit: u64,
        peak: std::sync::atomic::AtomicU64,
    }
    impl ByteGate {
        /// 装得下就记账并返回 true；装不下返回 false，让调用方改走落盘。
        fn try_hold(&self, n: u64) -> bool {
            let mut g = self.m.lock().unwrap();
            if *g > 0 && *g + n > self.limit {
                return false;
            }
            *g += n;
            self.peak.fetch_max(*g, Ordering::Relaxed);
            true
        }
        /// 落盘也失败时只能硬扛（宁可内存涨也不能丢数据）
        fn add(&self, n: u64) {
            let mut g = self.m.lock().unwrap();
            *g += n;
            self.peak.fetch_max(*g, Ordering::Relaxed);
        }
        fn release(&self, n: u64) {
            let mut g = self.m.lock().unwrap();
            *g = g.saturating_sub(n);
        }
    }
    let mem_gate = ByteGate {
        m: std::sync::Mutex::new(0),
        limit: queue_limit,
        peak: std::sync::atomic::AtomicU64::new(0),
    };
    let mem_gate_ref = &mem_gate;

    let (tx, rx) = mpsc::channel::<(usize, Vec<Ent>, usize, Option<String>, u64, bool, bool)>();
    let jobs_ref = &jobs;
    let done_ref = &done_jobs;
    let jobs_dir_ref = &jobs_dir;
    let job_cache_on = opts.job_cache;
    // 断点缓存上限：只保前缀，超了就停止写新段（磁盘占用可控）
    let job_cache_limit: u64 = (opts.job_cache_gb.max(1.0) * 1e9) as u64;
    let cache_used = std::sync::atomic::AtomicU64::new(cache_bytes);
    let cache_used_ref = &cache_used;
    // 搬运游标放在 scope 外面：它要活到所有搬运线程结束
    let copy_next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| -> Result<()> {
        // 搬运线程：按输入顺序提前拷 AHEAD 个文件
        let slots_ref = &slots;
        let gate_ref = &gate;
        let todo_ref = &to_stage;
        let stage_dir_ref = stage_dir.as_ref();
        let files_ref = &files;
        let err_ref = &stage_err;
        let mb_ref = &stage_mb;
        let prog_opt = Some(prog.clone());
        // 多个搬运线程共用同一个游标：网络卷单流只有 10 MB/s，多流并发才能把链路跑满
        let copy_next_ref = &copy_next;
        let copy_threads = opts.copy_threads.max(1);
        for _ in 0..copy_threads {
        let slots_ref = slots_ref;
        let gate_ref = gate_ref;
        let todo_ref = todo_ref;
        let files_ref = files_ref;
        let err_ref = err_ref;
        let mb_ref = mb_ref;
        let prog_opt = prog_opt.clone();
        scope.spawn(move || loop {
            let fi = copy_next_ref.fetch_add(1, Ordering::SeqCst);
            if fi >= files_ref.len() {
                break;
            }
            {
                if !todo_ref[fi] {
                    slots_ref[fi].set(None);
                    continue;
                }
                gate_ref.wait_below(crate::stage::AHEAD);
                let dir = match stage_dir_ref {
                    Some(d) => d,
                    None => {
                        slots_ref[fi].set(None);
                        continue;
                    }
                };
                let dst = dir.path_for(fi, &files_ref[fi]);
                let fname = files_ref[fi]
                    .file_name()
                    .map(|x| x.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let want = fs::metadata(&files_ref[fi]).map(|m| m.len()).unwrap_or(0);
                eprintln!(
                    "  ↓ 拷贝 [{}/{}] {} · {}",
                    fi + 1,
                    files_ref.len(),
                    fname,
                    crate::stage::human_bytes(want)
                );
                let t_copy = std::time::Instant::now();
                let on_copy = |n: u64| {
                    if let Some(pr) = prog_opt.as_ref() {
                        pr.copy_bytes.fetch_add(n, Ordering::Relaxed);
                    }
                };
                match crate::stage::stage_one(&files_ref[fi], &dst, Some(&on_copy)) {
                    Ok(n) => {
                        mb_ref.fetch_add(n, Ordering::Relaxed);
                        if let Some(pr) = prog_opt.as_ref() {
                            pr.copy_files.fetch_add(1, Ordering::Relaxed);
                        }
                        let secs = t_copy.elapsed().as_secs_f64().max(1e-3);
                        eprintln!(
                            "  ✓ 拷贝 [{}/{}] {} · {} · 用时 {} · {}",
                            fi + 1,
                            files_ref.len(),
                            fname,
                            crate::stage::human_bytes(n),
                            fmt_dur(secs),
                            fmt_speed(n as f64 / secs)
                        );
                        gate_ref.inc();
                        slots_ref[fi].set(Some(Arc::new(dst)));
                    }
                    Err(e) => {
                        *err_ref.lock().unwrap() = Some(e.to_string());
                        slots_ref[fi].set(None);
                    }
                }
            }
        });
        }

        // 单个超大 SQL 文件内部并行：按「未完成的大 SQL 任务数」平分线程预算，避免多个 SQL 同时膨胀线程
        const BIG_SQL_BYTES: u64 = 128 << 20;
        let files_ref_len = files.len();
        for _ in 0..threads.max(1) {
            let tx = tx.clone();
            let next = &next;
            let slots_ref = &slots;
            let remain_ref = &remain;
            let gate_ref = &gate;
            let prog_ref = prog.clone();
            let sizes_ref = &sizes;
            let changed_ref = &src_changed;
            scope.spawn(move || loop {
                // 解析已经做完了（只差合并）：worker 直接退出，别把源文件再读一遍
                if no_parse {
                    break;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= jobs_ref.len() {
                    break;
                }
                // 已经发现源文件变了：后面不用再读，反正这轮结果会被丢掉
                if changed_ref.lock().unwrap().is_some() {
                    break;
                }
                let job = &jobs_ref[i];
                // #region debug-point A:B: record segment before parsing
                if i % 16 == 0 {
                    debug_stage("segment-enter", job.file, Some(job.ord), if job.whole { "whole" } else { "range" });
                }
                // #endregion debug-point A:B
                // 等到这个文件的本地副本就绪（或明确直读）
                let staged = slots_ref[job.file].wait();
                let path: &std::path::Path = match staged.as_deref() {
                    Some(p) => p,
                    None => &job.path,
                };
                let mut ents: Vec<Ent> = Vec::new();
                let mut rows = 0usize;
                let mut err: Option<String> = None;
                let jf = job_file(&jobs_dir_ref, sig, job.ord);
                let mut replayed = false;
                let mut streamed = false;
                if done_ref[i] {
                    // 断点文件只校验头，内容交给合并端流式读取；不再整段载入内存
                    match job_header_rows(&jf) {
                        Ok(r) => {
                            rows = r;
                            replayed = true;
                            streamed = true;
                        }
                        // 断点文件坏了不能当成"这段没数据"，老老实实重新解析
                        Err(e) => eprintln!("  断点文件损坏，重新解析 {}: {e}", jf.display()),
                    }
                }
                let is_zip = crate::import::sqlzip::is_sql_zip_path(&job.path);
                let sql_job = opts.format == crate::parse::Format::Sql
                    || (opts.format == crate::parse::Format::Auto && is_sql_path(&job.path));
                let big_sql = job.end.saturating_sub(job.start) >= BIG_SQL_BYTES;
                let mut jw: Option<JobStreamWriter> = None;
                let read_bytes = AtomicU64::new(0);
                if !replayed {
                    // 真要去解析了才核对大小（回放段压根不碰源文件）
                    if let (Some(&want), Ok(m)) = (sizes_ref.get(job.file), fs::metadata(path)) {
                        if want != 0 && m.len() != want {
                            *changed_ref.lock().unwrap() = Some(format!(
                                "{}：缓存里 {} 字节 → 现在 {} 字节",
                                job.path.display(),
                                want,
                                m.len()
                            ));
                        }
                    }
                }
                if !replayed {
                    // 解析器在几十 TB 的脏数据上难免碰到没覆盖的边界（切片越界、编码异常）。
                    // 一个字节的错误不能带走整轮 build：接住 panic，清掉这条分段里半成品，
                    // 记一笔跳过，剩下的文件继续跑。
                    let on_bytes = |n: u64| {
                        read_bytes.fetch_add(n, Ordering::Relaxed);
                        prog_ref.bytes_done.fetch_add(n, Ordering::Relaxed);
                    };
                    // 按"还没完成的活跃大文件"均分线程预算（余数给前面的文件），
                    // 避免 3 个文件/8 线程只用到 6 线程，或已回放完成的分段占用线程份额
                    let is_big_sql_job = |jx: &Job| -> bool {
                        jx.whole
                            && jx.end.saturating_sub(jx.start) >= BIG_SQL_BYTES
                            && (opts.format == crate::parse::Format::Sql
                                || (opts.format == crate::parse::Format::Auto
                                    && is_sql_path(&jx.path)))
                    };
                    let active_big = jobs_ref
                        .iter()
                        .enumerate()
                        .filter(|(k, jx)| !done_ref[*k] && is_big_sql_job(jx))
                        .count();
                    let par_threads = if active_big > 0 {
                        let active = active_big.min(threads.max(1)).max(1);
                        let mut rank = 0usize;
                        for (k, jx) in jobs_ref.iter().enumerate() {
                            if k == i {
                                break;
                            }
                            if !done_ref[k] && is_big_sql_job(jx) {
                                rank += 1;
                            }
                        }
                        let base = (threads.max(1) / active).max(1);
                        let rem = threads.max(1) % active;
                        if rank < rem {
                            base + 1
                        } else {
                            base
                        }
                    } else {
                        1
                    };
                    let use_stream = job.whole
                        && (is_zip || (sql_job && big_sql && par_threads > 1));
                    if use_stream {
                        match JobStreamWriter::create(&jf) {
                            Ok(w) => jw = Some(w),
                            Err(e) => {
                                eprintln!(
                                    "  流式 job 缓存创建失败，回退内存解析 {}: {e}",
                                    jf.display()
                                );
                            }
                        }
                    }
                    let have_jw = jw.is_some();
                    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut sink_closure = |chunk: &mut Vec<Ent>| -> Result<()> {
                            sanitize_ents(chunk);
                            if opts.strict {
                                let (idk, phk) = filter_strict_ents(chunk, opts.phone_segments);
                                if idk > 0 {
                                    prog_ref.id_drop.fetch_add(idk, Ordering::Relaxed);
                                }
                                if phk > 0 {
                                    prog_ref.phone_drop.fetch_add(phk, Ordering::Relaxed);
                                }
                            }
                            if let Some(w) = jw.as_mut() {
                                w.write_chunk(chunk)?;
                            }
                            chunk.clear();
                            Ok(())
                        };
                        let sink_opt: Option<EntSink> =
                            if have_jw { Some(&mut sink_closure) } else { None };
                        if job.whole {
                            if is_zip {
                                let pt = if big_sql { par_threads } else { 1 };
                                rows_of_sql_zip(path, pt, &mut ents, Some(&on_bytes), sink_opt)
                            } else if sql_job && big_sql && par_threads > 1 {
                                rows_of_sql_parallel(
                                    path,
                                    par_threads,
                                    &mut ents,
                                    Some(&on_bytes),
                                    sink_opt,
                                )
                            } else {
                                rows_of(
                                    path,
                                    opts.format,
                                    &opts.pattern,
                                    &mut ents,
                                    Some(&on_bytes),
                                )
                            }
                        } else {
                            let plan = job.plan.as_ref().unwrap();
                            rows_of_range(path, plan, job.start, job.end, &mut ents)
                        }
                    }));
                    match parsed {
                        Ok(Ok(n)) => rows = n,
                        Ok(Err(e)) => err = Some(e.to_string()),
                        Err(p) => {
                            ents.clear();
                            rows = 0;
                            err = Some(format!(
                                "解析器 panic，已跳过（请把这一行反馈给作者）：{}",
                                panic_text(&p)
                            ));
                        }
                    }
                    if err.is_none() {
                        if let Some(w) = jw.take() {
                            match w.finish(rows) {
                                Ok(()) => {
                                    streamed = true;
                                    if job_cache_on {
                                        cache_used_ref.fetch_add(
                                            fs::metadata(&jf).map(|m| m.len()).unwrap_or(0),
                                            Ordering::Relaxed,
                                        );
                                    }
                                }
                                Err(e) => err = Some(format!("写流式断点失败 {}: {e}", jf.display())),
                            }
                        }
                    }
                    // 解析失败/panic 时 jw 在这里 drop，自动删掉半成品 tmp
                    drop(jw);
                }
                // 解析或断点回放出来的实体，先做通用清洗再进缓存/排序/合并，
                // 保证超长键和非法类型不会写坏 run/job 文件。
                if !streamed {
                    sanitize_ents(&mut ents);
                }
                // ---- 严格校验：不合法的不落库（流式路径已在每批写盘前过滤）。
                if !streamed && opts.strict && !ents.is_empty() {
                    let (id_drop, ph_drop) = filter_strict_ents(&mut ents, opts.phone_segments);
                    if id_drop > 0 {
                        prog_ref.id_drop.fetch_add(id_drop, Ordering::Relaxed);
                    }
                    if ph_drop > 0 {
                        prog_ref.phone_drop.fetch_add(ph_drop, Ordering::Relaxed);
                    }
                }
                // 写完这个分段的结果，下次从这里接着跑。缓存超过上限就不再写，
                // 保证「前缀连续」——续跑永远从第一段未被缓存的地方接上
                if !replayed && !streamed && err.is_none() && job_cache_on {
                    if cache_used_ref.load(Ordering::Relaxed) < job_cache_limit {
                        if write_job(&jf, &ents, rows).is_ok() {
                            cache_used_ref.fetch_add(
                                fs::metadata(&jf).map(|m| m.len()).unwrap_or(0),
                                Ordering::Relaxed,
                            );
                        }
                    }
                }

                // 进度：这个分段已经读+解析完。流式读的字节数在读取时已经报过，这里只补差额。
                // 回放的分段在 Prog 初始化时就已经算进去了，再补一次会出现「10/9 段 (114.5%)」。
                if !replayed {
                    let job_len = job.end - job.start;
                    let reported = read_bytes.load(Ordering::Relaxed).min(job_len);
                    prog_ref.bytes_done.fetch_add(job_len - reported, Ordering::Relaxed);
                    prog_ref.jobs_done.fetch_add(1, Ordering::Relaxed);
                }

                // 这个文件的最后一个分段处理完 → 立刻删掉本地副本，给后面的文件腾地方
                if remain_ref[job.file].fetch_sub(1, Ordering::SeqCst) == 1 {
                    // #region debug-point D: observe local-copy cleanup
                    debug_stage("file-complete", job.file, Some(job.ord), "");
                    // #endregion debug-point D
                    if let Some(p) = slots_ref[job.file].take() {
                        let _ = fs::remove_file(&*p);
                        gate_ref.dec();
                    }
                    let fd = prog_ref.files_done.fetch_add(1, Ordering::Relaxed) + 1;
                    let sz = jobs_ref
                        .iter()
                        .filter(|j| j.file == job.file)
                        .map(|j| j.end - j.start)
                        .sum::<u64>();
                    eprintln!(
                        "  ✓ 文件 {}/{} {} · {}",
                        fd,
                        files_ref_len,
                        job.path.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default(),
                        crate::stage::human_bytes(sz)
                    );
                }
                // 实际占用 = Vec 容量 × 结构体 + 每个键的真实字节
                let mut bytes = if streamed && err.is_none() { 0 } else { ents_bytes(&ents) };
                // 内存账满了：把这段的结果写进断点文件（格式一样，续跑还能用），
                // 内存里只留一个「已落盘」标记，合并端按顺序需要时再读回来。
                let mut spilled = false;
                if streamed && err.is_none() {
                    // 流式路径：实体已经分批写进 PJ2 job 文件，内存中不再保留整段
                    ents = Vec::new();
                    bytes = 0;
                    spilled = true;
                } else {
                    // 第二道闸：预算只覆盖了队列/排序缓冲/refs 三块，字典和 cnt 数组还在长。
                    // RSS 真的逼近物理内存时，不管账面上还有多少余量，一律先落盘。
                    // 另外看系统余量（空闲页 + swap）：它比 RSS 更早报警 ——
                    // swap 一满，下一次 malloc 就会失败成那句 "pointer being freed was not allocated"。
                    let headroom_now = prog_ref.headroom.load(Ordering::Relaxed);
                    let headroom_hot = headroom_now > 0 && headroom_now < 1_200_000_000;
                    let rss_hot =
                        prog_ref.rss_now.load(Ordering::Relaxed) > rss_soft_limit || headroom_hot;
                    // 硬闸：单个分段解析出来的实体超过 256 MB，就先写 job 文件再说。
                    // 之前只看「内存账还有没有余量」，而余量是按单段算的：8 个分段并发时
                    // 每段各自觉得「账上还够」，合起来就是预算的 8 倍，最后被 jetsam 杀掉。
                    // job 文件是断点缓存，写下去不丢信息、续跑还能直接回放，所以这里不需要犹豫。
                    const HARD_SEG_BYTES: u64 = 256 << 20;
                    if bytes > 0 && (bytes > HARD_SEG_BYTES || rss_hot || !mem_gate_ref.try_hold(bytes)) {
                        // 断点文件已经存在（回放段/已经缓存过）就不用再写一遍。
                        // 注意这里不再要求 err.is_none()：解析到一半出错（网络卷读断、
                        // 半截 gzip）的分段同样有几十 GB 已解析实体，必须落到 job 文件里，
                        // 否则它们只能一直躺在内存里等合并端，8 路并发就直接把整机吃穿。
                        let ok = fs::metadata(&jf).is_ok() || write_job(&jf, &ents, rows).is_ok();
                        if ok {
                            cache_used_ref.fetch_add(
                                fs::metadata(&jf).map(|m| m.len()).unwrap_or(0),
                                Ordering::Relaxed,
                            );
                            ents = Vec::new();
                            ents.shrink_to_fit();
                            bytes = 0;
                            spilled = true;
                        } else {
                            // 落盘也失败（磁盘满/只读）：只能硬扛，不能丢数据
                            mem_gate_ref.add(bytes);
                        }
                    }
                }
                prog_ref.queue_segs.fetch_add(1, Ordering::Relaxed);
                if bytes > 0 {
                    prog_ref.queue_bytes.fetch_add(bytes, Ordering::Relaxed);
                } else if spilled {
                    prog_ref.spilled_segs.fetch_add(1, Ordering::Relaxed);
                }
                let streamed_job = streamed && err.is_none();
                if tx.send((job.ord, ents, rows, err, bytes, spilled, streamed_job)).is_err() {
                    break;
                }
                // #region debug-point B: observe ownership transfer
                if i % 16 == 0 {
                    debug_stage("segment-sent", job.file, Some(job.ord), "");
                }
                // #endregion debug-point B
            });
        }
        drop(tx);

        // 按段号顺序合并：段内记录号是局部的，这里统一加偏移，全局顺序与单线程完全一致
        let mut pending: BTreeMap<usize, (Vec<Ent>, usize, u64, bool, bool)> = BTreeMap::new();
        let mut want = 0usize;
        while want < jobs_ref.len() {
            let (ord, ents, rows, err, bytes, spilled, streamed_job) = match rx.recv() {
                Ok(v) => v,
                Err(_) => break,
            };
            if let Some(e) = err {
                eprintln!("跳过 {}: {e}", jobs_ref[ord].path.display());
            }
            pending.insert(ord, (ents, rows, bytes, spilled, streamed_job));
            while let Some((mut ents, mut rows, bytes, spilled, streamed_job)) = pending.remove(&want) {
                let jf = job_file(&jobs_dir_ref, sig, jobs_ref[want].ord);
                let file_bits = (jobs_ref[want].file as u64) << 32;
                let mut last: u64 = u64::MAX;
                let mut nn = 0u32;
                let mut ni = 0u32;
                // 每收到一批实体：加全局记录号/文件位、写原始记录 meta、并维护排序缓冲上限
                let mut absorb_chunk = |mut ce: Vec<Ent>| -> Result<()> {
                    for e in ce.iter_mut() {
                        e.rec += recno;
                        e.meta |= file_bits;
                        // 同一条记录的实体是连续的，取第一个的 meta 就够
                        if e.rec != last as u32 {
                            if nn > 1 {
                                multi_name += 1;
                            }
                            if ni > 1 {
                                multi_id += 1;
                            }
                            nn = 0;
                            ni = 0;
                            if let Some(w) = orig_w.as_mut() {
                                w.write_all(&e.meta.to_le_bytes())?;
                                orig_n += 1;
                            }
                            last = e.rec as u64;
                        }
                        match e.kind {
                            0 => nn += 1,
                            2 => ni += 1,
                            _ => {}
                        }
                    }
                    let b = ents_bytes(&ce);
                    chunk.extend(ce);
                    // 排序缓冲自己也是一块几百 MB~GB 级的常驻内存，必须单独记账、单独设上限
                    chunk_bytes += b;
                    prog.chunk_bytes.store(chunk_bytes, Ordering::Relaxed);
                    if chunk.len() >= opts.chunk || chunk_bytes >= chunk_budget {
                        flush_chunk(&mut chunk, &mut runs)?;
                        chunk_bytes = 0;
                        prog.chunk_bytes.store(0, Ordering::Relaxed);
                    }
                    Ok(())
                };
                if streamed_job {
                    // 流式 job / 断点回放：边读边消费，不把整段实体一次性载入内存
                    let mut jr = JobReader::open(&jf)
                        .with_context(|| format!("读取流式断点失败 {}", jf.display()))?;
                    rows = jr.rows();
                    let pj2 = jr.is_pj2();
                    while let Some(mut ce) = jr.next_chunk(STREAM_CHUNK_ENTS)? {
                        if !pj2 {
                            sanitize_ents(&mut ce);
                            if opts.strict && !ce.is_empty() {
                                let (idk, phk) = filter_strict_ents(&mut ce, opts.phone_segments);
                                if idk > 0 {
                                    prog.id_drop.fetch_add(idk, Ordering::Relaxed);
                                }
                                if phk > 0 {
                                    prog.phone_drop.fetch_add(phk, Ordering::Relaxed);
                                }
                            }
                        }
                        absorb_chunk(ce)?;
                    }
                } else {
                    // 内存账满时这段是落盘的旧格式：按原逻辑读回整段
                    if spilled {
                        match read_job(&jf) {
                            Ok((r, e)) => {
                                rows = r;
                                ents = e;
                            }
                            Err(e) => eprintln!("  读回落盘段失败 {}: {e}", jf.display()),
                        }
                    }
                    // 兜底：旧版本留下的缓存可能没做过严格校验，读回来再挡一次（已过滤的重复过滤无副作用）
                    if opts.strict && !ents.is_empty() {
                        let (id_drop, ph_drop) = filter_strict_ents(&mut ents, opts.phone_segments);
                        if id_drop > 0 {
                            prog.id_drop.fetch_add(id_drop, Ordering::Relaxed);
                        }
                        if ph_drop > 0 {
                            prog.phone_drop.fetch_add(ph_drop, Ordering::Relaxed);
                        }
                    }
                    absorb_chunk(ents)?;
                }
                drop(absorb_chunk);
                recno += rows as u32;
                prog.recs.store(recno as u64, Ordering::Relaxed);
                want += 1;
                // 这段已经进 chunk：内存账还回去（落盘的本来就只占一个标记）
                mem_gate_ref.release(bytes);
                prog.queue_segs.fetch_sub(1, Ordering::Relaxed);
                if bytes > 0 {
                    prog.queue_bytes.fetch_sub(bytes, Ordering::Relaxed);
                }
                if spilled {
                    prog.spilled_segs.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
        Ok(())
    })?;
    // 走断点时目录清单和大小来自缓存：真解析之前已经核过每个文件的大小，
    // 一旦对不上就说明源变了 —— 段边界按旧大小切的，继续下去只会把字节错位，宁可停。
    if let Some(msg) = src_changed.lock().unwrap().clone() {
        anyhow::bail!("源文件在两次构建之间变了，断点不敢用：{msg}\n加 --rescan 重新扫描目录后再建");
    }
    prog.phase.store(1, Ordering::Relaxed);
    let read_s = t_begin.elapsed().as_secs_f64().max(1e-3);
    eprintln!(
        "  ✓ 解析完成：{} 条记录 · {} · 用时 {} · 平均 {}",
        fmt_num(recno as u64),
        crate::stage::human_bytes(bytes_in),
        fmt_dur(read_s),
        fmt_speed(bytes_in as f64 / read_s)
    );
    if opts.strict {
        let idk = prog.id_drop.load(Ordering::Relaxed);
        let phk = prog.phone_drop.load(Ordering::Relaxed);
        if idk > 0 || phk > 0 {
            eprintln!(
                "  严格校验丢弃：身份证 {} 个（校验位/生日/省码不过）· 手机号 {} 个（结构不合法{}）",
                fmt_num(idk),
                fmt_num(phk),
                if opts.phone_segments { "或号段未分配" } else { "" }
            );
        }
    }
    flush_chunk(&mut chunk, &mut runs)?;
    if merge_resume.is_none() {
        // 解析到此结束：落检查点。合并阶段崩了（内存、Ctrl-C、磁盘满）下次直接从合并继续，
        // 不把几十个小时的解析再做一遍。
        let st = ParseState {
            jobs: jobs.len(),
            runs: runs.len(),
            recno: recno as u64,
            orig_n,
            multi_name,
            multi_id,
        };
        if let Err(e) = save_parse_state(&spool, &st) {
            eprintln!("  提示：解析检查点写失败（合并阶段崩了就得重跑解析）：{e}");
        }
    }
    if no_parse {
        println!("  合并续跑：解析已完成（{} 个 run 在盘上），跳过解析直接归并", fmt_num(runs.len() as u64));
    } else {
        eprintln!("  合并写段：{} 个 run · 请稍候…", runs.len());
    }
    if runs.is_empty() {
        anyhow::bail!("没有解析出任何数据（检查 --format / --pattern）");
    }

    // 解析阶段真实耗时 = 从建任务到解析完（含排序，稍后减掉），归并单独计时
    let t_parse_secs = (t_begin.elapsed().as_secs_f64() - spent_sort.as_secs_f64()).max(0.0);
    let t_merge0 = std::time::Instant::now();
    // ---- 多路归并
    let mut dw: Vec<Option<DictWriter>> = Vec::new();
    for k in Kind::ALL {
        dw.push(Some(DictWriter::new(&out, k)?));
    }
    let mut post: Vec<BufWriter<File>> = Vec::new();
    let mut cnt: Vec<Vec<u8>> = vec![Vec::new(); KIND_COUNT];
    // 每 ENT_CK 个实体记一次真实字节偏移（u64）。旧格式是按 count 估长度算的，
    // 从第二个实体起就偏了 —— 那正是"查询出来全是别人"的根因之一。
    let mut ck: Vec<Vec<u8>> = vec![Vec::new(); KIND_COUNT];
    let mut blen = [0u64; KIND_COUNT];
    for k in Kind::ALL {
        post.push(BufWriter::with_capacity(1 << 20, File::create(
            out.join(format!("post-{}.dat", k.as_str())),
        )?));
    }
    // refs 是「哪个实体出现在哪条记录」，条数 = 实体出现次数，几十亿条。
    // 原来一次性 with_capacity(recno*6) 全塞内存，大库直接在这里第二条崩溃。
    // 现在攒够一批就按记录号排好写进 spool，最后多路归并，内存只跟批次大小有关。
    let ref_run_cap: usize = if opts.ref_run_rows > 0 {
        opts.ref_run_rows
    } else {
        // 按预算切：refs_budget / 每条 Ref 的字节数（12），不再固定 4800 万行
        ((refs_budget as usize) / std::mem::size_of::<Ref>().max(1)).clamp(1 << 14, 48 << 20)
    };
    let mut refs: Vec<Ref> = Vec::new();
    let mut ref_runs: Vec<PathBuf> = Vec::new();
    let prog_refs = prog.clone();
    let mut flush_refs = |refs: &mut Vec<Ref>, ref_runs: &mut Vec<PathBuf>| -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        refs.sort_unstable_by_key(|r| r.rec);
        let p = spool.join(format!("ref-{:05}.bin", ref_runs.len()));
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&p)?);
        for r in refs.iter() {
            w.write_all(&r.rec.to_le_bytes())?;
            w.write_all(&[r.kind])?;
            w.write_all(&[0u8; 3])?;
            w.write_all(&r.idx.to_le_bytes())?;
        }
        w.flush()?;
        ref_runs.push(p);
        refs.clear();
        prog_refs.refs_bytes.store(0, Ordering::Relaxed);
        Ok(())
    };
    let mut per_kind = [0u64; KIND_COUNT];

    let mut heap: BinaryHeap<Reverse<HeapItem>> = BinaryHeap::new();
    let mut readers: Vec<RunReader> = Vec::new();
    for (i, p) in runs.iter().enumerate() {
        let mut r = RunReader::new(p)?;
        if let Some(e) = r.next()? {
            heap.push(Reverse(HeapItem {
                kind: e.kind,
                key: e.key.to_string(),
                rec: e.rec,
                flags: e.flags,
                src: i,
            }));
        }
        readers.push(r);
    }

    let mut cur_kind: u8 = 255;
    let mut cur_key = String::new();
    let mut post_buf: Vec<u8> = Vec::new();
    let mut post_n = 0u32;
    let mut prev_rec: u32 = 0;

    let mut merge_tick = 0u64;
    loop {
        // 归并阶段的内存是「字典 + cnt/ck 数组」在长，账面预算管不到。
        // 系统余量见底时先睡一下、让 malloc 把空闲页还给系统，再继续；
        // 否则下一步就是 vm_map_enter 失败 + malloc abort（报错信息会误导成双重释放）。
        merge_tick += 1;
        if merge_tick % 100_000 == 0 {
            let h = prog.headroom.load(Ordering::Relaxed);
            if h > 0 && h < 700_000_000 {
                crate::sys::relieve_malloc_pressure();
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
        let Some(Reverse(it)) = heap.pop() else { break };
        if it.kind != cur_kind || it.key != cur_key {
            if post_n > 0 {
                let k0 = cur_kind as usize;
                post[k0].write_all(&post_buf)?;
                blen[k0] += post_buf.len() as u64;
                put_vu(&mut cnt[k0], post_n as u64);
                per_kind[k0] += 1;
                post_buf.clear();
                post_n = 0;
            }
            cur_kind = it.kind;
            cur_key = it.key.clone();
            prev_rec = 0;
            let k = cur_kind as usize;
            // 新实体的块起点：偏移必须记真实字节数，读的时候才找得回来
            if per_kind[k] % ENT_CK as u64 == 0 {
                ck[k].extend_from_slice(&blen[k].to_le_bytes());
            }
            dw[cur_kind as usize]
                .as_mut()
                .unwrap()
                .push(&it.key)?;
        }
        // 同一条记录里同一个键只算一次（重复出现不重复记边）
        if post_n == 0 || it.rec != prev_rec {
            // 段内按记录号升序，存"增量"而非绝对值（读侧就是按增量累加的）
            let d = it.rec.saturating_sub(prev_rec);
            put_vu(&mut post_buf, d as u64);
            prev_rec = it.rec;
            post_n += 1;
            let idx = per_kind[cur_kind as usize];
            refs.push(Ref { rec: it.rec, kind: it.kind, idx: idx as u32 });
            if refs.len() >= ref_run_cap {
                prog.refs_bytes.store(refs.len() as u64 * 12, Ordering::Relaxed);
                flush_refs(&mut refs, &mut ref_runs)?;
            }
        }
        // 注意：refs 里同一个 (rec,kind,key) 只应出现一次，重复键在 post 层已去重
        if let Some(e) = readers[it.src].next()? {
            heap.push(Reverse(HeapItem {
                kind: e.kind,
                key: e.key.to_string(),
                rec: e.rec,
                flags: e.flags,
                src: it.src,
            }));
        }
    }
    if post_n > 0 {
        let k0 = cur_kind as usize;
        post[k0].write_all(&post_buf)?;
        blen[k0] += post_buf.len() as u64;
        put_vu(&mut cnt[k0], post_n as u64);
        per_kind[k0] += 1;
    }
    for p in post.iter_mut() {
        p.flush()?;
    }
    let run_dropped = RUN_DROPPED_ENTS.swap(0, Ordering::Relaxed);
    if run_dropped > 0 {
        eprintln!(
            "  ⚠️  跳过 {} 条非法实体（run 里早前版本留下的脏记录：类型越界/键超长）",
            fmt_num(run_dropped)
        );
    }
    for (i, k) in Kind::ALL.iter().enumerate() {
        fs::write(out.join(format!("cnt-{}.bin", k.as_str())), &cnt[i])?;
        fs::write(out.join(format!("ck-{}.bin", k.as_str())), &ck[i])?;
        if let Some(w) = dw[i].take() {
            let n = w.finish(&out, *k)?;
            if n != per_kind[i] {
                eprintln!("⚠️  {} 字典 {} 条，实体计数 {}", k.as_str(), n, per_kind[i]);
            }
        }
    }

    // ---- 记录表
    // 小库：refs 还在内存里，直接排序写；大库：分批落过盘，多路归并着写。
    let mut src_refs: Vec<Ref> = {
        if ref_runs.is_empty() {
            refs.sort_unstable_by_key(|r| r.rec);
            std::mem::take(&mut refs)
        } else {
            flush_refs(&mut refs, &mut ref_runs)?;
            Vec::new()
        }
    };
    let _ = &mut src_refs;
    let mut ref_readers: Vec<RunRefReader> = Vec::new();
    let mut ref_heap: BinaryHeap<Reverse<(u32, u8, u32, usize)>> = BinaryHeap::new();
    for (i, p) in ref_runs.iter().enumerate() {
        let mut r = RunRefReader::new(p)?;
        if let Some(x) = r.next()? {
            ref_heap.push(Reverse((x.rec, x.kind, x.idx, i)));
        }
        ref_readers.push(r);
    }
    let mut ref_i = 0usize;
    // 取下一批「按记录号最小」的 ref：先清空内存批，再取归并堆
    macro_rules! take_ref {
        () => {{
            if ref_i < src_refs.len() {
                let v = src_refs[ref_i];
                ref_i += 1;
                Some(v)
            } else if let Some(Reverse((rec, kind, idx, i))) = ref_heap.pop() {
                if let Some(x) = ref_readers[i].next()? {
                    ref_heap.push(Reverse((x.rec, x.kind, x.idx, i)));
                }
                Some(Ref { rec, kind, idx })
            } else {
                None
            }
        }};
    }
    let mut rf = RefBlockWriter::create(&out, opts.refs_codec)?;
    let mut ri = BufWriter::with_capacity(1 << 16, File::create(out.join("refs.idx"))?);
    let mut off = 0u64;
    let mut edges = 0u64;
    let mut nrec = 0u64;
    // 记录号也存增量：这样即便记录号有空档（某条记录一个实体都没落下），
    // 读的时候也能凭记录号精确定位，不会再"按组号当记录号"错位。
    let mut prev_rec_w: u32 = 0;
    let mut max_rec: u32 = 0;
    let mut group: Vec<Ref> = Vec::new();
    let mut look: Option<Ref> = None;
    loop {
        let first = match look.take() {
            Some(v) => Some(v),
            None => take_ref!(),
        };
        let first = match first {
            Some(v) => v,
            None => break,
        };
        let rec = first.rec;
        group.clear();
        group.push(first);
        loop {
            match take_ref!() {
                Some(n) if n.rec == rec => group.push(n),
                other => {
                    look = other;
                    break;
                }
            }
        }
        let n = group.len();
        if nrec % REF_CKPT as u64 == 0 {
            ri.write_all(&off.to_le_bytes())?;
            ri.write_all(&(rec as u64).to_le_bytes())?;
        }
        // 头里的条数是 u8：超过 255 个实体就只写前 255 个，否则读侧会对不上、整条记录串位
        let nw = n.min(255);
        let mut buf = Vec::with_capacity(12 + nw * 6);
        put_vu(&mut buf, rec.saturating_sub(prev_rec_w) as u64);
        prev_rec_w = rec;
        max_rec = max_rec.max(rec);
        buf.push(nw as u8);
        for r in group.iter().take(nw) {
            buf.push(r.kind);
            put_vu(&mut buf, r.idx as u64);
        }
        rf.record(&buf)?;
        off += buf.len() as u64;
        let n64 = n as u64;
        edges += n64 * (n64 - 1) / 2;
        nrec += 1;
    }
    rf.finish()?;
    ri.flush()?;
    src_refs.clear();
    if nrec > 0 && (max_rec as u64) + 1 != nrec {
        eprintln!(
            "  ⚠️  记录号不连续：最大记录号 {}，记录数 {}（差 {}）",
            max_rec,
            nrec,
            max_rec as i64 + 1 - nrec as i64
        );
    }

    // ---- 记录来源表：已经在解析合并时逐条直写（每条 8 字节 = 文件序号<<32 | 行号）
    if let Some(mut w) = orig_w.take() {
        w.flush()?;
    }
    if opts.orig && orig_n != nrec {
        eprintln!("  ⚠️  来源表 {} 条记录，记录表 {} 条（来源信息可能不完整）", orig_n, nrec);
    }

    // ---- 段号分配 + 写 manifest + 登记 PARTS 必须串行：
    // 两个并发 build 若同时 next_part_no 会拿到同一个段号，后写的把先写的从 PARTS 覆盖掉。
    let _parts_guard = crate::parts::lock_parts(&opts.dir)?;
    let part_no = crate::parts::next_part_no(&opts.dir)?;

    // 隐私：manifest.json 只留统计，绝不写源文件名/路径。
    // 判重与审计所需的「已导入哪些文件」改存旁路 sources.idx：
    //   每行 `<路径 FNV64 哈希(16进制)>\t<字节数>`，无明文文件名，
    //   但仍能按路径判重、按大小发现「导入后被改过」。
    let mut sources = String::new();
    for p in &files {
        let sz = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        sources.push_str(&format!("{:016x}\t{}\n", path_fp(p), sz));
    }
    let src_tmp = out.join(format!(".{SOURCES}.tmp"));
    fs::write(&src_tmp, sources.as_bytes())?;
    fs::rename(&src_tmp, out.join(SOURCES))?;

    let manifest = json!({
        "version": 3,
        "part": part_no,
        "records": nrec,
        "max_record": max_rec,
        "entities": per_kind,
        "edges": edges,
        "bytes_in": bytes_in,
        "file_count": files.len(),
        // 记录表编码：老版本读到这里会当未知字段忽略；老段没有这个字段按 raw 处理
        "refs_codec": opts.refs_codec.as_str(),
    });
    fs::write(out.join("manifest.json"), serde_json::to_vec_pretty(&manifest)?)?;

    // ---- 登记成第 part_no 段（PARTS 原子重写），然后原子切换 CURRENT
    //
    // 多段拼装：这一段封好后就是只读的，**老段一个都不删**——查询时并集。
    // CURRENT 依然指向最新一段，是为了"只认 CURRENT 的老版本 / 老脚本"还能读到数据。
    crate::parts::register_part(&opts.dir, &stamp, part_no)?;
    drop(_parts_guard);
    let tmp = opts.dir.join(format!(".{CURRENT}.{stamp}.tmp"));
    fs::write(&tmp, format!("{stamp}\n"))?;
    fs::rename(&tmp, opts.dir.join(CURRENT))?;

    // 只清"没登记进 PARTS 且没有活跃 build 锁"的 gen-* 残段。
    // 并发 build 正在写的段有 .gen.lock 独占锁，必须跳过，绝不能删。
    {
        let _life = crate::parts::lock_build_lifecycle(&opts.dir)?;
        let keep: std::collections::HashSet<String> =
            crate::parts::read_parts(&opts.dir)?.into_iter().map(|(_, d)| d).collect();
        if let Ok(rd) = fs::read_dir(&opts.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if !name.starts_with("gen-") || name == stamp || keep.contains(&name) {
                    continue;
                }
                let p = e.path();
                if crate::parts::gen_dir_active(&p) {
                    continue;
                }
                eprintln!("  清理未登记的残段 {name}");
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
    let _ = fs::remove_dir_all(&spool);
    let _ = fs::remove_dir_all(&jobs_dir);
    let _ = fs::remove_file(&plan_cache);
    for r in runs {
        let _ = fs::remove_file(r);
    }

    Ok(BuildStats {
        records: nrec,
        per_kind,
        edges,
        bytes_in,
        runs: readers.len(),
        t_parse: t_parse_secs,
        t_sort: spent_sort.as_secs_f64(),
        t_merge: t_merge0.elapsed().as_secs_f64(),
        multi_name,
        multi_id,
    })
}
// ---------------------------------------------------------------- 段读取

fn vu_len(mut n: u64) -> usize {
    let mut l = 1;
    while n >= 0x80 {
        n >>= 7;
        l += 1;
    }
    l
}

// ---------------------------------------------------------------- refs 记录表：块压缩
//
// 记录表通常是整段里最大的一坨（本机实测占 80%），而它的字节流高度规整：相邻记录结构一致、
// 记录号 delta 恒为 1、同 kind 的实体号只做小幅递增。实测按 32~64 KB 分块做 deflate，
// 压缩后只剩 2~3%，顺序扫描时解压一次的成本与原来一次 pread 相当。
//
// 格式（codec=deflate）：
//   refs.blk   每块 = deflate(若干条**完整记录**的字节序列)，块边界一定对齐记录边界
//   refs.bix   每块 20 字节：file_off u64 · dec_len u32 · comp_len u32 · rec_n u16 · pad u16
//   refs.idx   不变：每 REF_CKPT 条记录一个 (偏移, 记录号)
//
// 关键约定：refs.idx 里的偏移和读侧游标的 read_pos 一律按「解压后」的逻辑字节计，
// 于是既有的锚点二分、往回跳、顺序扫全都不用改。
pub const REFS_BLK: &str = "refs.blk";
pub const REFS_BIX: &str = "refs.bix";
/// 一块解压后大约这么多字节。块越小随机访问越省，但压缩率会略降（实测 32KB 与 256KB 差 <0.3 个点）
const REF_BLK_TARGET: usize = 32 << 10;
/// 每块 20 字节索引
const BIX_REC: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefCodec {
    /// 明文 refs.dat（v3 及更早的段）
    Raw,
    /// 块压缩 refs.blk + refs.bix
    Deflate,
}

impl RefCodec {
    pub fn as_str(self) -> &'static str {
        match self {
            RefCodec::Raw => "raw",
            RefCodec::Deflate => "deflate",
        }
    }
    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("deflate") {
            RefCodec::Deflate
        } else {
            RefCodec::Raw
        }
    }
}

/// 从段的 manifest 里取编码；老段没有这个字段就是 raw
pub fn ref_codec_of(man: &serde_json::Value) -> RefCodec {
    RefCodec::parse(man.get("refs_codec").and_then(|v| v.as_str()).unwrap_or("raw"))
}

#[derive(Clone, Copy, Default)]
struct BlkIdx {
    file_off: u64,
    dec_len: u32,
    comp_len: u32,
    rec_n: u16,
}

fn deflate_bytes(data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write as _;
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    e.write_all(data)?;
    Ok(e.finish()?)
}

fn inflate_bytes(data: &[u8], dec_len: usize) -> Result<Vec<u8>> {
    let mut d = flate2::read::ZlibDecoder::new(data);
    let mut out = vec![0u8; dec_len];
    d.read_exact(&mut out)
        .with_context(|| format!("refs 块解压失败（期望 {dec_len} 字节）"))?;
    Ok(out)
}

/// 记录表的随机访问源：raw 直接 pread，deflate 先按块解压
pub struct RefSrc {
    codec: RefCodec,
    file: File,
    bix: Vec<BlkIdx>,
    /// 每块起始的逻辑偏移（= 前面各块 dec_len 之和），二分定位用
    log: Vec<u64>,
    /// 逻辑总长度
    pub total: u64,
    /// 解压后的块缓存：展开一个节点的邻居会反复碰同几块
    cache: std::sync::Mutex<VecDeque<(usize, std::sync::Arc<Vec<u8>>)>>,
}

const REF_CACHE_BLOCKS: usize = 32;

impl RefSrc {
    pub fn open(dir: &Path, codec: RefCodec) -> Result<Self> {
        match codec {
            RefCodec::Raw => {
                let file = File::open(dir.join("refs.dat"))?;
                let total = file.metadata().map(|m| m.len()).unwrap_or(0);
                Ok(RefSrc {
                    codec,
                    file,
                    bix: Vec::new(),
                    log: Vec::new(),
                    total,
                    cache: std::sync::Mutex::new(VecDeque::new()),
                })
            }
            RefCodec::Deflate => {
                let file = File::open(dir.join(REFS_BLK))?;
                let raw = fs::read(dir.join(REFS_BIX)).unwrap_or_default();
                if raw.len() % BIX_REC != 0 {
                    anyhow::bail!("{} 长度不是 {BIX_REC} 的整数倍（段损坏？）", REFS_BIX);
                }
                let mut bix = Vec::with_capacity(raw.len() / BIX_REC);
                let mut log = Vec::with_capacity(raw.len() / BIX_REC);
                let mut acc = 0u64;
                for c in raw.chunks_exact(BIX_REC) {
                    let b = BlkIdx {
                        file_off: u64::from_le_bytes(c[0..8].try_into().unwrap()),
                        dec_len: u32::from_le_bytes(c[8..12].try_into().unwrap()),
                        comp_len: u32::from_le_bytes(c[12..16].try_into().unwrap()),
                        rec_n: u16::from_le_bytes(c[16..18].try_into().unwrap()),
                    };
                    log.push(acc);
                    acc += b.dec_len as u64;
                    bix.push(b);
                }
                Ok(RefSrc {
                    codec,
                    file,
                    bix,
                    log,
                    total: acc,
                    cache: std::sync::Mutex::new(VecDeque::new()),
                })
            }
        }
    }

    pub fn codec(&self) -> RefCodec {
        self.codec
    }

    pub fn blocks(&self) -> usize {
        self.bix.len()
    }

    /// 逻辑偏移落在第几块
    fn locate(&self, logical: u64) -> usize {
        match self.log.binary_search(&logical) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        }
    }

    /// 第 i 块解压后的内容（带 LRU：查询热点的邻居展开通常只碰同几块）
    pub fn block_at(&self, i: usize) -> Result<std::sync::Arc<Vec<u8>>> {
        if let Ok(g) = self.cache.lock() {
            if let Some((_, b)) = g.iter().find(|(k, _)| *k == i) {
                return Ok(b.clone());
            }
        }
        let b = *self
            .bix
            .get(i)
            .ok_or_else(|| anyhow::anyhow!("refs 块号越界：{i}"))?;
        let mut comp = vec![0u8; b.comp_len as usize];
        pread_exact(&self.file, &mut comp, b.file_off)?;
        let out = std::sync::Arc::new(inflate_bytes(&comp, b.dec_len as usize)?);
        if let Ok(mut g) = self.cache.lock() {
            while g.len() >= REF_CACHE_BLOCKS {
                g.pop_back();
            }
            g.push_front((i, out.clone()));
        }
        Ok(out)
    }

    /// 从逻辑偏移 logical 起，取出「本块剩余部分」；返回 (块号, 块内容, 块内起点)
    fn slice_from(
        &self,
        logical: u64,
    ) -> Result<Option<(usize, std::sync::Arc<Vec<u8>>, usize)>> {
        if logical >= self.total {
            return Ok(None);
        }
        let i = self.locate(logical);
        let skip = (logical - self.log[i]) as usize;
        let blk = self.block_at(i)?;
        if skip >= blk.len() {
            return Ok(None);
        }
        Ok(Some((i, blk, skip)))
    }

    /// 从逻辑偏移 logical 起，把最多 want 字节读进 out（raw 与 deflate 统一入口，顺序扫描用）
    pub fn read_from(&self, logical: u64, out: &mut Vec<u8>, want: usize) -> Result<usize> {
        match self.codec {
            RefCodec::Raw => {
                let mut chunk = vec![0u8; want];
                let n = pread(&self.file, &mut chunk, logical)?;
                out.extend_from_slice(&chunk[..n]);
                Ok(n)
            }
            RefCodec::Deflate => {
                let Some((_i, blk, skip)) = self.slice_from(logical)? else {
                    return Ok(0);
                };
                let take = (blk.len() - skip).min(want);
                out.extend_from_slice(&blk[skip..skip + take]);
                Ok(take)
            }
        }
    }
}

/// 写侧：按记录边界聚块，deflate 后写 refs.blk，索引写 refs.bix。
/// codec=raw 时退化成原来那个 BufWriter，产出与 v3 完全一致的 refs.dat。
pub struct RefBlockWriter {
    codec: RefCodec,
    dat: BufWriter<File>,
    bix: Option<BufWriter<File>>,
    buf: Vec<u8>,
    rec_n: u16,
    off: u64,
    blocks: u64,
}

impl RefBlockWriter {
    pub fn create(dir: &Path, codec: RefCodec) -> Result<Self> {
        match codec {
            RefCodec::Raw => Ok(RefBlockWriter {
                codec,
                dat: BufWriter::with_capacity(1 << 22, File::create(dir.join("refs.dat"))?),
                bix: None,
                buf: Vec::new(),
                rec_n: 0,
                off: 0,
                blocks: 0,
            }),
            RefCodec::Deflate => Ok(RefBlockWriter {
                codec,
                dat: BufWriter::with_capacity(1 << 22, File::create(dir.join(REFS_BLK))?),
                bix: Some(BufWriter::with_capacity(1 << 16, File::create(dir.join(REFS_BIX))?)),
                buf: Vec::new(),
                rec_n: 0,
                off: 0,
                blocks: 0,
            }),
        }
    }

    /// 追加一条记录（已按 refs 记录序列化好的字节）。块只在记录边界处切。
    pub fn record(&mut self, bytes: &[u8]) -> Result<()> {
        self.buf.extend_from_slice(bytes);
        self.rec_n = self.rec_n.saturating_add(1);
        if self.buf.len() >= REF_BLK_TARGET || self.rec_n == u16::MAX {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        match self.codec {
            RefCodec::Raw => self.dat.write_all(&self.buf)?,
            RefCodec::Deflate => {
                let comp = deflate_bytes(&self.buf)?;
                let bix = self.bix.as_mut().expect("deflate 模式必须有 bix");
                bix.write_all(&self.off.to_le_bytes())?;
                bix.write_all(&(self.buf.len() as u32).to_le_bytes())?;
                bix.write_all(&(comp.len() as u32).to_le_bytes())?;
                bix.write_all(&self.rec_n.to_le_bytes())?;
                bix.write_all(&[0u8; 2])?;
                self.dat.write_all(&comp)?;
                self.off += comp.len() as u64;
                self.blocks += 1;
            }
        }
        self.buf.clear();
        self.rec_n = 0;
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.flush_block()?;
        self.dat.flush()?;
        if let Some(mut b) = self.bix.take() {
            b.flush()?;
        }
        Ok(())
    }

    pub fn blocks(&self) -> u64 {
        self.blocks
    }
}

/// 顺序读整张记录表（clean / verify 这类一次性扫描用）：raw 与 deflate 之上统一成一条字节流。
/// 注意 read 是「已产出的逻辑字节数」，和 refs.idx 里的偏移同一口径。
pub struct RefSeqReader {
    src: RefSrc,
    buf: Vec<u8>,
    p: usize,
    eof: bool,
    pub read: u64,
}

impl RefSeqReader {
    pub fn open(dir: &Path, codec: RefCodec) -> Result<Self> {
        Ok(RefSeqReader {
            src: RefSrc::open(dir, codec)?,
            buf: Vec::new(),
            p: 0,
            eof: false,
            read: 0,
        })
    }

    fn ensure(&mut self, n: usize) -> Result<bool> {
        while self.buf.len() - self.p < n {
            if self.eof {
                return Ok(false);
            }
            if self.p >= (1 << 20) {
                self.buf.drain(..self.p);
                self.p = 0;
            }
            let want = (1 << 16).max(n);
            let from = self.read;
            let got = self.src.read_from(from, &mut self.buf, want)?;
            if got == 0 {
                self.eof = true;
                return Ok(false);
            }
            self.read += got as u64;
        }
        Ok(true)
    }

    pub fn u8(&mut self) -> Result<Option<u8>> {
        if !self.ensure(1)? {
            return Ok(None);
        }
        let b = self.buf[self.p];
        self.p += 1;
        Ok(Some(b))
    }

    pub fn vu(&mut self) -> Result<Option<u64>> {
        let mut n = 0u64;
        let mut shift = 0u32;
        loop {
            let Some(c) = self.u8()? else {
                return Ok(None);
            };
            n |= ((c & 0x7f) as u64) << shift;
            if c & 0x80 == 0 {
                return Ok(Some(n));
            }
            shift += 7;
            if shift > 63 {
                return Ok(None);
            }
        }
    }

    fn u8_raw(&mut self, out: &mut Vec<u8>) -> Result<Option<u8>> {
        let Some(b) = self.u8()? else {
            return Ok(None);
        };
        out.push(b);
        Ok(Some(b))
    }

    fn vu_raw(&mut self, out: &mut Vec<u8>) -> Result<Option<u64>> {
        let mut n = 0u64;
        let mut shift = 0u32;
        loop {
            let Some(c) = self.u8()? else {
                return Ok(None);
            };
            out.push(c);
            n |= ((c & 0x7f) as u64) << shift;
            if c & 0x80 == 0 {
                return Ok(Some(n));
            }
            shift += 7;
            if shift > 63 {
                return Ok(None);
            }
        }
    }

    /// 读一条完整记录，原始字节原样写进 `out`（格式 `[记录号增量][n][(类型, 实体号)×n]`）。
    /// repack 这类「只换容器、不动内容」的搬运靠它，不用重新序列化。
    /// 返回 false 表示到底了（含"残尾"，残尾直接丢，和不完整段的处理一致）。
    pub fn record_raw_into(&mut self, out: &mut Vec<u8>) -> Result<bool> {
        if self.vu_raw(out)?.is_none() {
            return Ok(false);
        }
        let Some(n) = self.u8_raw(out)? else {
            return Ok(false);
        };
        for _ in 0..n {
            if self.u8_raw(out)?.is_none() {
                return Ok(false);
            }
            if self.vu_raw(out)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub struct SegDb {
    pub dir: PathBuf,
    dicts: Vec<Dict>,
    posts: Vec<File>,
    post_len: Vec<u64>,
    counts: Vec<Vec<u32>>,
    ckoff: Vec<Vec<u64>>,
    /// 记录表的数据源：raw 段直接读 refs.dat，deflate 段读 refs.blk 并解压
    refsrc: RefSrc,
    /// (组字节偏移, 该组真实记录号)，每 REF_CKPT 组一条。偏移是**解压后**的逻辑偏移
    refck: Vec<(u64, u64)>,
    pub records: u64,
    /// 最大记录号。clean 只留空档、不重排记录号，
    /// 所以「记录数」≠「最大记录号+1」，越界判断要看它。
    pub max_rec: u64,
    pub per_kind: [u64; KIND_COUNT],
    pub edges: u64,
    pub bytes_in: u64,
    /// 记录来源：orig.dat + manifest 里的文件表（旧库可能没有）
    orig: Option<File>,
    files: Vec<String>,
}

/// 记录表游标：1MB 一块按需读，按记录号前进或跳转
struct RefCursor<'a> {
    db: &'a SegDb,
    buf: Vec<u8>,
    p: usize,
    /// buf[0] 在文件里的绝对偏移
    start_abs: u64,
    /// 下一次从文件读的位置
    read_pos: u64,
    /// 当前组（buf[p] 起）的记录号；pending_delta=false 表示这个记录号来自 refs.idx 锚点
    cur_rec: u64,
    pending_delta: bool,
    eof: bool,
    /// 已经从这个文件读了多少字节（用于在"顺序扫"和"按锚点跳"之间做预算）
    bytes_read: u64,
}

impl<'a> RefCursor<'a> {
    fn new(db: &'a SegDb, rec: u32) -> Self {
        let (off, rec0) = db.ref_anchor(rec);
        RefCursor {
            db,
            buf: Vec::new(),
            p: 0,
            start_abs: off,
            read_pos: off,
            cur_rec: rec0,
            pending_delta: false,
            eof: false,
            bytes_read: 0,
        }
    }

    fn reset(&mut self, rec: u32) {
        let (off, rec0) = self.db.ref_anchor(rec);
        self.buf.clear();
        self.p = 0;
        self.start_abs = off;
        self.read_pos = off;
        self.cur_rec = rec0;
        self.pending_delta = false;
        self.eof = false;
        self.bytes_read = 0;
    }

    fn fill(&mut self) -> Result<bool> {
        if self.eof {
            return Ok(false);
        }
        // 64KB 一块：一次跳转只碰 64KB，而不是 1MB。
        // read_pos 是「解压后」的逻辑偏移：raw 段上它等于文件偏移，deflate 段上由 RefSrc 换算成块号。
        let mut chunk = Vec::with_capacity(1 << 16);
        let n = self.db.refsrc.read_from(self.read_pos, &mut chunk, 1 << 16)?;
        if n == 0 {
            self.eof = true;
            return Ok(false);
        }
        self.read_pos += n as u64;
        self.bytes_read += n as u64;
        self.buf.extend_from_slice(&chunk);
        Ok(true)
    }

    /// 解出一组：(该组的记录号, 实体列表)。文件读完返回 None
    fn next_group(&mut self) -> Result<Option<(u64, Vec<(u8, u32)>)>> {
        loop {
            let mut q = self.p;
            let parsed = (|| -> Option<(u64, Vec<(u8, u32)>, usize)> {
                let d = get_vu_ck(&self.buf, &mut q)?;
                if q >= self.buf.len() {
                    return None;
                }
                let cnt = self.buf[q] as usize;
                q += 1;
                let mut ents = Vec::with_capacity(cnt);
                for _ in 0..cnt {
                    let k = *self.buf.get(q)?;
                    q += 1;
                    let idx = get_vu_ck(&self.buf, &mut q)?;
                    ents.push((k, idx as u32));
                }
                Some((d, ents, q))
            })();
            match parsed {
                Some((d, ents, q2)) => {
                    if self.pending_delta {
                        self.cur_rec += d;
                    } else {
                        self.pending_delta = true;
                    }
                    self.p = q2;
                    if self.p > (4 << 20) {
                        self.buf.drain(..self.p);
                        self.start_abs += self.p as u64;
                        self.p = 0;
                    }
                    return Ok(Some((self.cur_rec, ents)));
                }
                None => {
                    if !self.fill()? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    fn read_at(&mut self, rec: u32) -> Result<Vec<(u8, u32)>> {
        let t = rec as u64;
        // 目标往回跳，或离得太远（>4096 组），直接按锚点重定位
        if t < self.cur_rec || t - self.cur_rec > 4096 {
            self.reset(rec);
        }
        loop {
            let Some((r, ents)) = self.next_group()? else {
                return Ok(Vec::new());
            };
            if r == t {
                return Ok(ents);
            }
            if r > t {
                return Ok(Vec::new());
            }
        }
    }
}

/// 指向"当前生效的那一代"的文件名。build 写完新的一代后原子替换它，
/// 正在跑的 serve 仍然拿着旧一代的文件句柄（unix 下 unlink 也不影响已打开的文件），
/// 于是「边导入边服务」不需要停机，也不会读到写了一半的数据。
pub const CURRENT: &str = "CURRENT";

fn read_current(root: &Path) -> Option<String> {
    fs::read_to_string(root.join(CURRENT))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 目录占用（对外暴露，给 `parts` 子命令算每段大小）
pub fn dir_bytes_pub(p: &Path) -> u64 {
    dir_bytes(p)
}

/// 删掉除当前代之外的所有代 + 早期扁平布局的遗留文件，返回释放的字节数。
///
/// 只在 build 成功、CURRENT 已经指向新代之后调用 —— 这样即便中途磁盘满或被
/// 强杀，旧库也还在，不会出现"reset 完发现没数据"。
pub fn purge_old_gens(root: &Path) -> Result<u64> {
    let keep = read_current(root).unwrap_or_default();
    let mut freed = 0u64;
    let Ok(rd) = fs::read_dir(root) else { return Ok(0) };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let p = e.path();
        if name.starts_with("gen-") && p.is_dir() {
            if name == keep {
                continue;
            }
            freed += dir_bytes(&p);
            let _ = fs::remove_dir_all(&p);
            continue;
        }
        // v2 早期把段文件直接放在库根目录下
        let legacy = name == "manifest.json"
            || name == "CURRENT.tmp"
            || name.starts_with("dict-")
            || name.starts_with("post-")
            || name.starts_with("cnt-")
            || name == "refs.dat"
            || name == "refs.idx"
            || name == REFS_BLK
            || name == REFS_BIX;
        if legacy && p.is_file() {
            freed += e.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = fs::remove_file(&p);
        }
    }
    Ok(freed)
}

fn dir_bytes(p: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(p) else { return 0 };
    rd.flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| if m.is_dir() { 0 } else { m.len() })
        .sum()
}

/// 真正的数据目录：有 CURRENT 就用 <root>/<gen>，否则就是 root 本身（兼容老库）
pub fn data_dir(root: &Path) -> PathBuf {
    match read_current(root) {
        Some(g) => root.join(g),
        None => root.to_path_buf(),
    }
}

/// CURRENT 的指纹（用于 serve 热切换）
pub fn current_stamp(root: &Path) -> String {
    read_current(root).unwrap_or_default()
}

/// 同 current_stamp，但区分「文件不存在」和「读失败」：
/// fd 耗尽时读 CURRENT 会失败，报「不是段库」会把排查带偏
pub fn current_stamp_checked(root: &Path) -> Result<String> {
    match fs::read_to_string(root.join(CURRENT)) {
        Ok(sind) => Ok(sind.trim().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(anyhow::anyhow!("读 {} 失败：{e}", root.join(CURRENT).display())),
    }
}

impl SegDb {
    pub fn open(root: &Path) -> Result<Self> {
        let dir: &Path = &data_dir(root);
        let man: serde_json::Value = serde_json::from_slice(
            &fs::read(dir.join("manifest.json"))
                .with_context(|| format!("不是段目录（缺 manifest.json）: {}", dir.display()))?,
        )?;
        let ver = man["version"].as_u64().unwrap_or(0);
        if ver < 3 {
            anyhow::bail!(
                "库格式 v{ver} 已作废（旧版记录号/偏移编码错误，查询会串人）：请重建，例如 pii-graph build --db {} --input ... --reset",
                root.display()
            );
        }
        let records = man["records"].as_u64().unwrap_or(0);
        let max_rec = man["max_record"]
            .as_u64()
            .unwrap_or_else(|| records.saturating_sub(1));
        let edges = man["edges"].as_u64().unwrap_or(0);
        let bytes_in = man["bytes_in"].as_u64().unwrap_or(0);
        let mut per_kind = [0u64; KIND_COUNT];
        for (i, k) in Kind::ALL.iter().enumerate() {
            per_kind[i] = man["entities"][i].as_u64().unwrap_or(0);
            let _ = k;
        }

        let mut dicts = Vec::new();
        let mut posts = Vec::new();
        let mut post_len: Vec<u64> = Vec::new();
        let mut counts: Vec<Vec<u32>> = Vec::new();
        let mut ckoff: Vec<Vec<u64>> = Vec::new();
        for k in Kind::ALL {
            let d = Dict::open(dir, k)?;
            dicts.push(d);
            let pf = File::open(dir.join(format!("post-{}.dat", k.as_str())))?;
            post_len.push(pf.metadata().map(|m| m.len()).unwrap_or(0));
            posts.push(pf);
            let raw = fs::read(dir.join(format!("cnt-{}.bin", k.as_str()))).unwrap_or_default();
            let mut v = Vec::with_capacity(per_kind[k as usize] as usize);
            let mut p = 0usize;
            while p < raw.len() {
                let c = get_vu(&raw, &mut p);
                v.push(c as u32);
            }
            counts.push(v);
            // 真实字节偏移表：每 ENT_CK 个实体一个 u64
            let rawck = fs::read(dir.join(format!("ck-{}.bin", k.as_str()))).unwrap_or_default();
            let ck: Vec<u64> = rawck
                .chunks_exact(8)
                .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
                .collect();
            if ck.is_empty() && per_kind[k as usize] > 0 {
                anyhow::bail!(
                    "库格式过旧（{} 段缺 ck 偏移表）：旧格式把记录号/偏移算错了，查询会串人。请用 build --reset 重建。",
                    k.as_str()
                );
            }
            ckoff.push(ck);
        }

        let refsrc = RefSrc::open(dir, ref_codec_of(&man))?;
        let rawi = fs::read(dir.join("refs.idx")).unwrap_or_default();
        // 每条 16 字节：(组字节偏移, 该组的真实记录号)
        let refck: Vec<(u64, u64)> = rawi
            .chunks_exact(16)
            .map(|c| {
                (
                    u64::from_le_bytes(c[..8].try_into().unwrap()),
                    u64::from_le_bytes(c[8..].try_into().unwrap()),
                )
            })
            .collect();
        if rawi.len() % 16 != 0 {
            anyhow::bail!("refs.idx 格式过旧：请用 build --reset 重建");
        }

        let orig = fs::File::open(dir.join("orig.dat")).ok();
        let files: Vec<String> = man["files"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        Ok(SegDb {
            dir: dir.to_path_buf(),
            dicts,
            posts,
            post_len,
            counts,
            ckoff,
            refsrc,
            refck,
            records,
            max_rec,
            per_kind,
            edges,
            bytes_in,
            orig,
            files,
        })
    }

    /// 记录来源：返回 (文件路径, 行号)。表格文件的行号是 sheet<<24|row。
    pub fn origin(&self, rec: u32) -> Option<(String, u32)> {
        let f = self.orig.as_ref()?;
        let mut b = [0u8; 8];
        pread_exact(&f, &mut b, rec as u64 * 8).ok()?;
        let v = u64::from_le_bytes(b);
        let fi = (v >> 32) as usize;
        let line = (v & 0xffff_ffff) as u32;
        let path = self.files.get(fi).cloned().unwrap_or_else(|| format!("<文件 #{fi}>"));
        Some((path, line))
    }

    /// 读 post 段从 from 起的最多 want 个字节
    fn read_post_range(&self, kind: usize, from: u64, want: u64) -> Result<Vec<u8>> {
        let end = self.post_len[kind];
        if from >= end {
            return Ok(Vec::new());
        }
        let n = want.min(end - from) as usize;
        let mut buf = vec![0u8; n];
        let got = pread(&self.posts[kind], &mut buf, from)?;
        buf.truncate(got);
        Ok(buf)
    }

    /// 实体的记录号列表（升序）。落盘是"段内增量"，这里累加还原。
    pub fn postings(&self, kind: usize, idx: u64) -> Result<Vec<u32>> {
        let cnt = self.counts[kind].get(idx as usize).copied().unwrap_or(0) as usize;
        if cnt == 0 {
            return Ok(Vec::new());
        }
        let ckpt = (idx as usize) / ENT_CK as usize;
        let start = self
            .ckoff[kind]
            .get(ckpt)
            .copied()
            .unwrap_or(self.post_len[kind]);
        let end = self
            .ckoff[kind]
            .get(ckpt + 1)
            .copied()
            .unwrap_or(self.post_len[kind]);
        let want_ent = (idx as usize) % ENT_CK as usize;
        // 一个检查点窗口通常只有几十 KB；遇到超大实体按 4 倍扩窗重试
        let mut size = (end.saturating_sub(start)).max(1 << 12);
        loop {
            let buf = self.read_post_range(kind, start, size)?;
            let eof = (buf.len() as u64) < size;
            if let Some(v) = self.scan_postings(&buf, ckpt * ENT_CK as usize, want_ent, kind) {
                return Ok(v);
            }
            if eof {
                return Ok(Vec::new());
            }
            size = size.saturating_mul(4);
            if size > (1u64 << 30) {
                return Ok(Vec::new());
            }
        }
    }

    fn scan_postings(
        &self,
        buf: &[u8],
        first_ent: usize,
        want_ent: usize,
        kind: usize,
    ) -> Option<Vec<u32>> {
        let mut p = 0usize;
        let mut e = first_ent;
        let mut step = 0usize;
        loop {
            let cnt = *self.counts[kind].get(e)? as usize;
            let mut prev = 0u64;
            let mut vals = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                prev += get_vu_ck(buf, &mut p)?;
                vals.push(prev as u32);
            }
            if step == want_ent {
                return Some(vals);
            }
            step += 1;
            e += 1;
        }
    }

    pub fn postings_of(&self, id: u64) -> Result<Vec<u32>> {
        self.postings(id_kind(id) as usize, id_idx(id))
    }

    /// 记录号 → (起点字节偏移, 该处记录号)。索引本身带记录号，空档也不会错位。
    fn ref_anchor(&self, rec: u32) -> (u64, u64) {
        let mut lo = 0usize;
        let mut hi = self.refck.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.refck[mid].1 <= rec as u64 {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            (0, 0)
        } else {
            self.refck[lo - 1]
        }
    }

    /// 读若干条记录（recs 升序）。两种策略按代价选：
    /// - 命中少、跨度大（身份证/手机号）：按 refs.idx 锚点逐个跳，4 次命中只碰几次 64KB
    /// - 命中多、跨度小（邮编/常见地址）：从第一个锚点顺序扫一遍，比跳 2 万次便宜得多
    /// 以前固定"一个大窗口一次读完"，跨度超过 256MB 就直接返回空 ——
    /// 表现正是"查身份证没有任何关联数据"。
    fn read_records(&self, recs: &[u32]) -> Result<Vec<Vec<(u8, u32)>>> {
        let n = recs.len();
        let mut out: Vec<Vec<(u8, u32)>> = vec![Vec::new(); n];
        if n == 0 {
            return Ok(out);
        }
        let span = (recs[n - 1] as u64).saturating_sub(recs[0] as u64);
        let jump_cost = (n as u64).saturating_mul(1 << 16);
        let seq_cost = span.saturating_mul(24);
        if jump_cost <= seq_cost {
            let mut cur = RefCursor::new(self, recs[0]);
            for (i, &r) in recs.iter().enumerate() {
                out[i] = cur.read_at(r)?;
            }
            return Ok(out);
        }

        // 顺序扫：预算 768MB，超了就把剩下的改成跳读
        let budget: u64 = 64 << 20;
        let mut cur = RefCursor::new(self, recs[0]);
        let mut i = 0usize;
        while i < n {
            if cur.bytes_read > budget {
                let mut c2 = RefCursor::new(self, recs[i]);
                while i < n {
                    out[i] = c2.read_at(recs[i])?;
                    i += 1;
                }
                break;
            }
            let Some((r, ents)) = cur.next_group()? else { break };
            while i < n && (recs[i] as u64) < r {
                i += 1;
            }
            if i < n && recs[i] as u64 == r {
                out[i] = ents;
                i += 1;
            }
        }
        Ok(out)
    }

    pub fn record(&self, rec: u32) -> Result<Vec<(u8, u32)>> {
        Ok(self.read_records(&[rec])?.pop().unwrap_or_default())
    }

    /// 以记录为桥做一次连接：返回 peer id → 共现次数
    fn co_occur(&self, id: u64, cap: usize) -> Result<(std::collections::HashMap<u64, u32>, usize, bool)> {
        let recs = self.postings_of(id)?;
        let capped = recs.len() > cap;
        let take = recs.len().min(cap);
        let rows = self.read_records(&recs[..take])?;
        let mut counts: std::collections::HashMap<u64, u32> =
            std::collections::HashMap::with_capacity(take * 6);
        for ents in rows {
            let n = ents.len() as u64;
            if n < 2 {
                continue;
            }
            for (k, i) in ents {
                let pid = pack_id(k, i as u64);
                if pid == id {
                    continue;
                }
                *counts.entry(pid).or_insert(0) += 1;
            }
        }
        Ok((counts, take, capped))
    }

    fn rec_of(&self, id: u64) -> Option<NodeRec> {
        let kind = id_kind(id);
        let idx = id_idx(id);
        if kind as usize >= KIND_COUNT {
            return None;
        }
        let key = self.dicts[kind as usize].key_at(idx).ok()??;
        let hits = self.counts[kind as usize].get(idx as usize).copied().unwrap_or(0) as u64;
        Some(NodeRec { kind, hits, deg: [0; KIND_COUNT], value: key })
    }

    /// 段内序号 → 键串。拼装层靠它把"一个 ID"还原成 key，再去别的段里找同名成员。
    pub fn key_of(&self, kind: u8, idx: u64) -> Result<Option<String>> {
        match self.dicts.get(kind as usize) {
            Some(d) => d.key_at(idx),
            None => Ok(None),
        }
    }

    pub fn get_node(&self, id: u64) -> Result<Option<NodeRec>> {
        let Some(mut rec) = self.rec_of(id) else { return Ok(None) };
        let (deg, _) = self.deg_of(id, 300)?;
        rec.deg = deg;
        rec.hits = self.counts[id_kind(id) as usize]
            .get(id_idx(id) as usize)
            .copied()
            .unwrap_or(0) as u64;
        Ok(Some(rec))
    }

    pub fn find_exact(&self, kind: Kind, key: &str) -> Result<Option<(u64, NodeRec)>> {
        let d = &self.dicts[kind as usize];
        let Some(idx) = d.exact(key)? else { return Ok(None) };
        let id = pack_id(kind as u8, idx);
        let Some(rec) = self.rec_of(id) else { return Ok(None) };
        Ok(Some((id, rec)))
    }

    /// 子串兜底搜索（前缀没命中时用），按 hits 降序
    pub fn contains(&self, kind: Kind, needle: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        let d = &self.dicts[kind as usize];
        let mut out = Vec::new();
        for (idx, key) in d.contains(needle, limit.max(1) * 4, 250)? {
            let id = pack_id(kind as u8, idx);
            let hits = self.counts[kind as usize].get(idx as usize).copied().unwrap_or(0) as u64;
            out.push((
                id,
                NodeRec { kind: kind as u8, hits, deg: [0; KIND_COUNT], value: key },
            ));
        }
        out.sort_by(|a, b| b.1.hits.cmp(&a.1.hits));
        out.truncate(limit);
        Ok(out)
    }

    pub fn prefix(&self, kind: Kind, p: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        let d = &self.dicts[kind as usize];
        let mut out = Vec::new();
        for (idx, key) in d.prefix(p, limit * 8)? {
            let id = pack_id(kind as u8, idx);
            let hits = self.counts[kind as usize].get(idx as usize).copied().unwrap_or(0) as u64;
            out.push((
                id,
                NodeRec { kind: kind as u8, hits, deg: [0; KIND_COUNT], value: key },
            ));
        }
        out.sort_by(|a, b| b.1.hits.cmp(&a.1.hits));
        out.truncate(limit);
        Ok(out)
    }

    /// 按任意条件扫描字典（正则/前缀+筛选合成的判断都走这里）。
    /// 给定 `prefix` 时走有序字典的前缀区间；否则全字典扫并有时间预算。
    pub fn scan_matching(
        &self,
        kind: Kind,
        prefix: Option<&str>,
        limit: usize,
        matcher: &(dyn Fn(&str) -> bool + Sync),
    ) -> Result<Vec<(u64, NodeRec)>> {
        let d = &self.dicts[kind as usize];
        let cap = limit.max(1).saturating_mul(8).max(64);
        let keys = d.scan_matching(prefix, cap, 1500, matcher)?;
        let mut out: Vec<(u64, NodeRec)> = Vec::with_capacity(keys.len());
        for (idx, key) in keys {
            let id = pack_id(kind as u8, idx);
            let hits = self.counts[kind as usize].get(idx as usize).copied().unwrap_or(0) as u64;
            out.push((
                id,
                NodeRec { kind: kind as u8, hits, deg: [0; KIND_COUNT], value: key },
            ));
        }
        out.sort_by(|a, b| b.1.hits.cmp(&a.1.hits));
        out.truncate(limit);
        Ok(out)
    }

    pub fn deg_of(&self, id: u64, cap: usize) -> Result<([u32; KIND_COUNT], bool)> {
        // 度数只用来给前端判断"这个节点还值不值得点开"，不需要精确到个位数

        let (counts, _, capped) = self.co_occur(id, cap)?;
        let mut deg = [0u32; KIND_COUNT];
        for (pid, _) in counts.iter().take(1200) {
            let k = id_kind(*pid) as usize;
            if k < KIND_COUNT {
                deg[k] = deg[k].saturating_add(1);
            }
        }
        Ok((deg, capped))
    }

    pub fn neighbors_grouped(
        &self,
        id: u64,
        per_kind: usize,
        scan_cap: usize,
    ) -> Result<(std::collections::HashMap<u8, Vec<Neighbor>>, u32)> {
        let (counts, _scanned, _) = self.co_occur(id, scan_cap)?;
        let total = counts.len() as u32;
        let mut bucket: std::collections::HashMap<u8, Vec<(u64, u32)>> = Default::default();
        let mut pairs: Vec<(u64, u32)> = counts.into_iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1));
        pairs.truncate(3000);
        for (pid, w) in pairs {
            bucket.entry(id_kind(pid)).or_default().push((pid, w));
        }
        let mut groups: std::collections::HashMap<u8, Vec<Neighbor>> = Default::default();
        for (kind, mut list) in bucket {
            list.sort_by(|a, b| b.1.cmp(&a.1));
            list.truncate(per_kind.max(1));
            let mut out = Vec::with_capacity(list.len());
            for (pid, w) in list {
                let Some(rec) = self.rec_of(pid) else { continue };
                // 这里过去对每个邻居都跑一次 co_occur 求精确度数，
                // 展开 3 层时要跑上万次，一次查询两分钟。度数只用于前端判断
                // "还要不要点开"，用记录数近似即可；点开时再算精确值。
                let mut deg = [0u32; KIND_COUNT];
                deg[rec.kind as usize] = rec.hits.min(u32::MAX as u64) as u32;
                let capped = false;
                out.push(Neighbor {
                    id: pid,
                    kind: rec.kind,
                    value: rec.value,
                    hits: rec.hits,
                    deg: deg.iter().copied().fold(0u32, u32::saturating_add),
                    deg_by_kind: deg,
                    weight: w,
                    flags: 0,
                    capped,
                });
            }
            groups.insert(kind, out);
        }
        Ok((groups, total))
    }

    pub fn neighbors(
        &self,
        id: u64,
        kind_filter: Option<u8>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Neighbor>, u32)> {
        let (counts, _scanned, _) = self.co_occur(id, 20_000)?;
        let total = counts.len() as u32;
        let mut pairs: Vec<(u64, u32)> = counts.into_iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1));
        pairs.truncate(3000);
        let mut out = Vec::new();
        for (pid, w) in pairs.into_iter().skip(offset) {
            if out.len() >= limit {
                break;
            }
            let Some(rec) = self.rec_of(pid) else { continue };
            if let Some(kf) = kind_filter {
                if rec.kind != kf {
                    continue;
                }
            }
            let (deg, capped) = self.deg_of(pid, 300)?;
            out.push(Neighbor {
                id: pid,
                kind: rec.kind,
                value: rec.value,
                hits: rec.hits,
                deg: deg.iter().copied().fold(0u32, u32::saturating_add),
                deg_by_kind: deg,
                weight: w,
                flags: 0,
                capped,
            });
        }
        Ok((out, total))
    }

    /// 库自检：post 段编码、refs 段编码、以及"实体的命中记录里真的有这个实体"。
    /// 查询串人这类问题，跑一遍 verify 就能当场看见。
    pub fn verify(&self, sample: usize) -> Result<()> {
        println!("库：{}", self.dir.display());
        println!("  记录 {}  实体 {:?}  边 {}", self.records, self.per_kind, self.edges);

        // ---- post 段：顺序解码所有实体，检查记录号严格递增且不越界
        for k in Kind::ALL {
            let ki = k as usize;
            let mut off = 0u64;
            let mut buf = vec![0u8; 1 << 24];
            let mut ents = 0usize;
            let mut bad_order = 0u64;
            let mut bad_range = 0u64;
            let mut truncated = 0u64;
            let mut carry: Vec<u8> = Vec::new();
            loop {
                let n = pread(&self.posts[ki], &mut buf, off)?;
                if n == 0 {
                    break;
                }
                off += n as u64;
                let mut data = std::mem::take(&mut carry);
                data.extend_from_slice(&buf[..n]);
                let mut p = 0usize;
                loop {
                    if ents >= self.counts[ki].len() {
                        break;
                    }
                    let cnt = self.counts[ki][ents] as usize;
                    let mut prev = 0u64;
                    let mut ok = true;
                    let mut q = p;
                    for j in 0..cnt {
                        match get_vu_ck(&data, &mut q) {
                            Some(d) => {
                                prev += d;
                                if prev > self.max_rec {
                                    bad_range += 1;
                                }
                                if j > 0 && d == 0 {
                                    bad_order += 1;
                                }
                            }
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        break;
                    }
                    p = q;
                    ents += 1;
                }
                carry.extend_from_slice(&data[p..]);
                // 上限不能写死：真实库里存在"一个值占了全段 96%"的热点实体
                // （某个姓名/电话有 2.6 亿条命中，光 delta 流就几百 MB），
                // 死上限会把这种段误判成截断。按当前实体的命中数给额度。
                let need = self.counts[ki].get(ents).map(|c| *c as usize).unwrap_or(0);
                let cap = need.saturating_mul(10).saturating_add(8 << 20).min(1 << 30);
                if carry.len() > cap {
                    truncated += 1;
                    break;
                }
            }
            if ents != self.counts[ki].len() || bad_order > 0 || bad_range > 0 {
                println!(
                    "  ❌ {} 段：解出 {}/{} 个实体，顺序异常 {}，记录号越界 {}（上限 {}）",
                    k.as_str(),
                    ents,
                    self.counts[ki].len(),
                    bad_order,
                    bad_range,
                    self.max_rec
                );
            } else {
                println!(
                    "  ✅ {} 段：{} 个实体，记录号全部递增且 <= {}",
                    k.as_str(),
                    ents,
                    self.max_rec
                );
            }
            let _ = truncated;
        }

        // ---- refs 段：组数、记录号
        {
            let mut off = 0u64;
            let want_hint: usize = 1 << 24;
            let mut buf: Vec<u8> = Vec::new();
            let mut carry: Vec<u8> = Vec::new();
            let mut groups = 0u64;
            let mut cur = 0u64;
            let mut max_rec = 0u64;
            let mut bad = 0u64;
            loop {
                buf.clear();
                let n = self.refsrc.read_from(off, &mut buf, want_hint)?;
                if n == 0 {
                    break;
                }
                off += n as u64;
                let mut data = std::mem::take(&mut carry);
                data.extend_from_slice(&buf[..n]);
                let mut p = 0usize;
                loop {
                    let mut q = p;
                    let Some(d) = get_vu_ck(&data, &mut q) else { break };
                    if q >= data.len() {
                        break;
                    }
                    let cnt = data[q] as usize;
                    q += 1;
                    let mut ok = true;
                    for _ in 0..cnt {
                        if q >= data.len() {
                            ok = false;
                            break;
                        }
                        q += 1; // 实体类型
                        if get_vu_ck(&data, &mut q).is_none() {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                    if groups == 0 {
                        if d != 0 {
                            cur = d;
                        }
                    } else {
                        cur += d;
                    }
                    max_rec = max_rec.max(cur);
                    groups += 1;
                    if cur > self.max_rec {
                        bad += 1;
                    }
                    p = q;
                }
                carry.extend_from_slice(&data[p..]);
                if carry.len() > 8 << 20 {
                    break;
                }
            }
            if groups != self.records || bad > 0 {
                println!(
                    "  ❌ 记录表：{} 组（manifest 说 {}），记录号越界 {}，最大记录号 {}（上限 {}）",
                    groups, self.records, bad, max_rec, self.max_rec
                );
            } else {
                println!("  ✅ 记录表：{} 组，最大记录号 {}", groups, max_rec);
            }
        }

        // ---- 抽样交叉核对：实体的每条命中记录里，必须真的有这个实体
        let mut checked = 0usize;
        let mut wrong = 0usize;
        for k in Kind::ALL {
            let ki = k as usize;
            let total = self.counts[ki].len();
            if total == 0 {
                continue;
            }
            let step = (total / sample.max(1)).max(1);
            let mut i = 0usize;
            while i < total && checked < sample * KIND_COUNT {
                if self.counts[ki][i] > 0 {
                    let mut recs = self.postings(ki, i as u64)?;
                    recs.truncate(64);
                    for r in recs {
                        checked += 1;
                        let ents = self.record(r)?;
                        if !ents.iter().any(|(kk, ii)| *kk == k as u8 && *ii as u64 == i as u64) {
                            wrong += 1;
                        }
                    }
                }
                i += step;
            }
        }
        if wrong > 0 {
            println!("  ❌ 抽样核对：{checked} 条关联里有 {wrong} 条对不上（记录里没有这个实体）");
        } else {
            println!("  ✅ 抽样核对：{checked} 条关联全部对得上");
        }
        Ok(())
    }

    pub fn stats(&self) -> Result<serde_json::Value> {
        let mut per_kind = serde_json::Map::new();
        for (i, k) in Kind::ALL.iter().enumerate() {
            per_kind.insert(k.as_str().to_string(), json!(self.per_kind[i]));
        }
        let size = dir_size(&self.dir).unwrap_or(0);
        Ok(json!({
            "engine": "seg-v2",
            "records": self.records,
            "nodes": self.per_kind.iter().sum::<u64>(),
            "edges": self.edges,
            "per_kind": per_kind,
            "bytes_in": self.bytes_in,
            "bytes_on_disk": size,
            "ratio": if self.bytes_in > 0 { size as f64 / self.bytes_in as f64 } else { 0.0 },
        }))
    }
}

fn dir_size(p: &Path) -> Result<u64> {
    let mut n = 0u64;
    for e in fs::read_dir(p)? {
        let e = e?;
        let m = e.metadata()?;
        if m.is_file() {
            n += m.len();
        }
    }
    Ok(n)
}

impl crate::store::GraphStore for SegDb {
    fn get_node(&self, id: u64) -> Result<Option<NodeRec>> {
        SegDb::get_node(self, id)
    }
    fn find_exact(&self, kind: Kind, key: &str) -> Result<Option<(u64, NodeRec)>> {
        SegDb::find_exact(self, kind, key)
    }
    fn contains(&self, kind: Kind, needle: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        SegDb::contains(self, kind, needle, limit)
    }
    fn prefix(&self, kind: Kind, p: &str, limit: usize) -> Result<Vec<(u64, NodeRec)>> {
        SegDb::prefix(self, kind, p, limit)
    }
    fn deg_of(&self, id: u64, cap: usize) -> Result<([u32; KIND_COUNT], bool)> {
        SegDb::deg_of(self, id, cap)
    }
    fn neighbors_grouped(
        &self,
        id: u64,
        per_kind: usize,
        scan_cap: usize,
    ) -> Result<(std::collections::HashMap<u8, Vec<Neighbor>>, u32)> {
        SegDb::neighbors_grouped(self, id, per_kind, scan_cap)
    }
    fn neighbors(
        &self,
        id: u64,
        kind_filter: Option<u8>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Neighbor>, u32)> {
        SegDb::neighbors(self, id, kind_filter, limit, offset)
    }
    fn stats(&self) -> Result<serde_json::Value> {
        SegDb::stats(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pii-seg-test-{name}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn run_reader_skips_dirty_records_and_parse_state_roundtrips() {
        // 一、run 文件里的脏记录（类型越界 / 键超长）只丢那一条，后面的照读
        let d = tmp("dirtyrun");
        let p = d.join("run-00000.bin");
        let rec = |kind: u8, key: &str| {
            let mut v = vec![kind];
            v.extend_from_slice(&7u32.to_le_bytes());
            v.push(0);
            v.extend_from_slice(&(key.len() as u16).to_le_bytes());
            v.extend_from_slice(key.as_bytes());
            v
        };
        let mut raw = Vec::new();
        raw.extend_from_slice(&rec(3, "示例市示例区示例路1号"));
        raw.extend_from_slice(&rec(129, "坏类型"));
        raw.extend_from_slice(&rec(1, &"9".repeat(MAX_KEY_BYTES + 8)));
        raw.extend_from_slice(&rec(1, "13900001234"));
        fs::write(&p, &raw).unwrap();
        {
            let mut r = RunReader::new(&p).unwrap();
            let mut keys = Vec::new();
            while let Some(e) = r.next().unwrap() {
                keys.push((e.kind, e.key.to_string()));
            }
            assert_eq!(keys.len(), 2, "{keys:?}");
            assert_eq!(keys[0].0, 3);
            assert_eq!(keys[1], (1u8, "13900001234".to_string()));
            assert!(RUN_DROPPED_ENTS.load(Ordering::Relaxed) >= 2);
        }

        // 二、解析检查点：run 齐全才认，少一个就老老实实重跑解析
        let spool = d.join("spool");
        fs::create_dir_all(&spool).unwrap();
        fs::write(spool.join("run-00000.bin"), &raw).unwrap();
        fs::write(spool.join("run-00001.bin"), &raw).unwrap();
        assert!(load_parse_state(&spool, 9).is_none(), "没有检查点不能续跑");
        let st = ParseState { jobs: 9, runs: 2, recno: 12345, orig_n: 0, multi_name: 3, multi_id: 4 };
        save_parse_state(&spool, &st).unwrap();
        let (got, runs) = load_parse_state(&spool, 9).expect("检查点应能读回来");
        assert_eq!((got.jobs, got.runs, got.recno, got.multi_id), (9, 2, 12345, 4));
        assert_eq!(runs.len(), 2);
        assert!(load_parse_state(&spool, 10).is_none(), "段数对不上不能续跑");
        fs::remove_file(spool.join("run-00001.bin")).unwrap();
        assert!(load_parse_state(&spool, 9).is_none(), "run 缺一个就不能续跑");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn sanitize_and_bad_job_are_safe() {
        let mut ents = vec![
            Ent { kind: 3, rec: 1, flags: 0, meta: 0, key: "正常地址".into() },
            Ent { kind: 3, rec: 1, flags: 0, meta: 0, key: "长".repeat(MAX_KEY_BYTES + 1).into() },
            Ent { kind: 129, rec: 1, flags: 0, meta: 0, key: "坏类型".into() },
        ];
        sanitize_ents(&mut ents);
        assert_eq!(ents.len(), 1);
        assert_eq!(&*ents[0].key, "正常地址");

        // 旧格式 job 文件里截断的超长键会让记录读歪；必须识别成损坏并触发重新解析
        let d = tmp("badjob");
        let p = d.join("bad.bin");
        let mut raw = b"PJ1\0".to_vec();
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&[3, 0]);
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u16.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&[129, 0]);
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u16.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        fs::write(&p, raw).unwrap();
        assert!(read_job(&p).is_err());
    }

    #[test]
    fn stream_job_writer_reader_roundtrip() {
        let d = tmp("streamjob");
        let p = d.join("x.bin");
        let ents = vec![
            Ent { kind: 0, rec: 0, flags: 1, meta: 7, key: "张三".into() },
            Ent { kind: 2, rec: 0, flags: 0, meta: 7, key: "510104199001011230".into() },
            Ent { kind: 3, rec: 1, flags: 0, meta: 9, key: "四川省成都市".into() },
        ];
        let mut w = JobStreamWriter::create(&p).unwrap();
        w.write_chunk(&ents[..2]).unwrap();
        w.write_chunk(&ents[2..]).unwrap();
        w.finish(2).unwrap();
        assert_eq!(job_header_rows(&p).unwrap(), 2);
        assert!(!p.with_extension("tmp").exists());
        let mut r = JobReader::open(&p).unwrap();
        assert!(r.is_pj2());
        assert_eq!(r.rows(), 2);
        let c1 = r.next_chunk(2).unwrap().unwrap();
        assert_eq!(c1.len(), 2);
        assert_eq!(&*c1[0].key, "张三");
        assert_eq!(c1[0].meta, 7);
        let c2 = r.next_chunk(2).unwrap().unwrap();
        assert_eq!(c2.len(), 1);
        assert_eq!(c2[0].rec, 1);
        assert!(r.next_chunk(2).unwrap().is_none());
        // 未 finish 的 writer 不能留下可回放的 job 文件
        let p2 = d.join("y.bin");
        {
            let mut w2 = JobStreamWriter::create(&p2).unwrap();
            w2.write_chunk(&ents[..1]).unwrap();
        }
        assert!(!p2.exists());
        assert!(!p2.with_extension("tmp").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn precheck_separates_junk_from_data() {
        use crate::parse::Format;
        let d = std::env::temp_dir().join("pii-precheck-test");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let junk = d.join("a.log");
        fs::write(&junk, "2026-12-12 10:00:01 INFO service started\n").unwrap();
        let data = d.join("b.txt");
        fs::write(
            &data,
            "张伟|510104199001011234|13900000001|四川省成都市青羊区示例路1号1栋1单元101室\n",
        )
        .unwrap();
        let ddl = d.join("c.sql");
        fs::write(&ddl, "CREATE TABLE t (id int, name varchar(20));\n").unwrap();
        // Navicat 风格：注释块在 CREATE TABLE 前面（曾导致整段被丢掉）
        let navicat = d.join("d.sql");
        fs::write(
            &navicat,
            "/*\n Navicat Premium Data Transfer\n*/\nCREATE TABLE `t` (`name` varchar(20), `phone` varchar(20));\nINSERT INTO `t` VALUES ('赵六','13800138000');\n",
        )
        .unwrap();

        assert!(!precheck(&junk, Format::Auto, &None).unwrap().usable);
        assert!(precheck(&data, Format::Auto, &None).unwrap().usable);
        assert!(!precheck(&ddl, Format::Auto, &None).unwrap().usable);
        let v = precheck(&navicat, Format::Auto, &None).unwrap();
        assert!(v.usable, "Navicat dump 应可解析：{}", v.why);
        assert_eq!(v.rows, 1);
    }

    #[test]
    fn vcf_auto_detected_and_never_byte_split() {
        use crate::parse::Format;
        let d = tmp("vcf");
        let p = d.join("contacts.vcf");
        let vcf = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:;赵六;;;\r\nFN:赵六\r\nTEL:13800001111\r\nADR:;;示例路1号;成都市;四川省;610000;China\r\nEND:VCARD\r\n";
        fs::write(&p, vcf).unwrap();
        let v = precheck(&p, Format::Auto, &None).unwrap();
        assert!(v.usable, "VCF 预检应可用：{}", v.why);
        assert!(v.rows >= 1);
        let mut ents: Vec<Ent> = Vec::new();
        let n = rows_of(&p, Format::Auto, &None, &mut ents, None).unwrap();
        assert_eq!(n, 1);
        assert!(ents.iter().any(|e| e.kind == 0 && &*e.key == "赵六"), "{:?}", ents.iter().map(|e| (e.kind, &*e.key)).collect::<Vec<_>>());
        assert!(ents.iter().any(|e| e.kind == 1 && &*e.key == "13800001111"));
        assert!(ents.iter().any(|e| e.kind == 3 && e.key.contains("四川省")));

        // 首张卡片被超长 PHOTO（折叠 base64）撑满前 500KB：预检不能因为只看前 3000 行就误判不可用
        let big = d.join("photo_first.vcf");
        let mut s = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:吴九\r\nTEL:13700001234\r\nPHOTO;ENCODING=b;TYPE=JPEG:");
        for i in 0..20_000 {
            s.push_str("QUJDREVGR0g=");
            if i % 5 == 4 {
                s.push_str("\r\n ");
            }
        }
        s.push_str("\r\nEND:VCARD\r\n");
        fs::write(&big, s).unwrap();
        let v2 = precheck(&big, Format::Auto, &None).unwrap();
        assert!(v2.usable, "首张卡带超长 PHOTO 的 VCF 预检不应误杀：{}", v2.why);

        // 大 VCF 不能被按字节切段：用假造的大小（64MB）验证 build_jobs 只生成一个 whole job
        let plan = plan_for_file(&p, Format::Auto, &None).unwrap();
        assert!(matches!(plan, Plan::Vcf), "应识别为 VCF");
        let opts = BuildOpts {
            dir: std::path::PathBuf::from("/tmp/pg-vcf-test"),
            inputs: vec![p.clone()],
            format: Format::Auto,
            pattern: None,
            chunk: 0,
            threads: 8,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: false,
            job_cache_gb: 0.0,
            mem_gb: 0.0,
            rescan: false,
            ref_run_rows: 0,
            orig: false,
            resume_merge: false,
            strict: false,
            copy_threads: 1,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        };
        let (jobs, _bytes) = build_jobs(&[p], &[64 << 20], 8, &opts);
        assert_eq!(jobs.len(), 1, "VCF 必须整文件解析，不能被切段");
        assert!(jobs[0].whole, "VCF job 必须是 whole");
    }

    #[test]
    fn batches_split_by_bytes() {
        let p = |n: &str| PathBuf::from(format!("/tmp/{n}"));
        // 空输入
        assert!(split_by_bytes(&[], 10).is_empty());
        // 10/10/10 切成每批 ≤ 10：三个文件谁也装不下别人
        let items = vec![(p("a"), 4), (p("b"), 4), (p("c"), 4)];
        let b = split_by_bytes(&items, 10);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].0.len(), 2);
        assert_eq!(b[0].1, 8);
        assert_eq!(b[1].0.len(), 1);
        // 单个文件超过上限：自己一批，不会被切碎
        let items = vec![(p("big"), 100), (p("s"), 1)];
        let b = split_by_bytes(&items, 10);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].0.len(), 1);
        assert_eq!(b[0].1, 100);
        // 刚好等于上限时不提前切断（避免每批只有一个文件）
        let items = vec![(p("x"), 5), (p("y"), 5)];
        let b = split_by_bytes(&items, 10);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].1, 10);
        // --part-bytes 0 走 u64::MAX：全部塞进一批，但依旧过判重（不被绕过）
        let items = vec![(p("m"), 1u64 << 40), (p("n"), 1u64 << 40)];
        let b = split_by_bytes(&items, u64::MAX);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].0.len(), 2);
    }

    #[test]
    fn plan_cache_without_threads_still_reads() {
        // 老缓存（还没有 threads 字段）必须照样能读，否则升级一次就把断点全废掉
        let j = r#"{"v":1,"sig":"cf0852c010466c97","stamp":"gen-1",
                    "files":[],"sizes":[],"stage":[],"jobs":[]}"#;
        let pc: PlanCache = serde_json::from_str(j).unwrap();
        assert_eq!(pc.threads, 0, "缺字段时按 0=未知 处理");
        assert_eq!(pc.stamp, "gen-1");
    }

    #[test]
    fn plan_key_only_cares_about_multi_thread() {
        // 缓存键只区分「单线程 / 多线程」两极：同极性换线程数不会换键，
        // 所以 --threads 8 -> 12 仍然能续跑；1 <-> N 由 build 里的极性回退兜住。
        let base = |threads: usize| BuildOpts {
            dir: std::path::PathBuf::from("/tmp/pg-key-test"),
            inputs: vec![std::path::PathBuf::from("/tmp/in")],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 0,
            threads,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: true,
            job_cache: true,
            job_cache_gb: 16.0,
            mem_gb: 0.0,
            rescan: false,
            ref_run_rows: 0,
            orig: false,
            resume_merge: false,
            strict: true,
            copy_threads: 4,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        };
        assert_eq!(plan_cache_key(&base(8), 8), plan_cache_key(&base(12), 12));
        assert_ne!(plan_cache_key(&base(1), 1), plan_cache_key(&base(8), 8));
    }

    #[test]
    fn small_file_is_not_dropped() {
        // 回归：不足 200 行的文件以前一条记录都发不出来（等样本永远等不满 200 行）
        let d = tmp("small");
        let p = d.join("x.txt");
        let mut s = String::new();
        for i in 0..5 {
            s.push_str(&format!(
                "赵六{}|5101041990010{:04}|1390000{:04}|示例路12号3栋2单元501号\n",
                i, i, i
            ));
        }
        fs::write(&p, s).unwrap();
        let mut ents: Vec<Ent> = Vec::new();
        let rows = rows_of(&p, crate::parse::Format::Auto, &None, &mut ents, None).unwrap();
        assert_eq!(rows, 5, "小文件的行被吞了");
        assert!(ents.iter().all(|e| e.meta > 0), "每行都要带来源行号");
    }

    #[test]
    fn strict_mode_drops_bad_ids_and_unallocated_phones() {
        // 严格校验：脏身份证/未分配号段的手机号不落库；同时默认不写 orig.dat。
        // 合法号码是算出来的（GB 11643 校验位），不是随手编的。
        let d = tmp("strict");
        let f1 = d.join("a.txt");
        let f2 = d.join("b.txt");
        let good_id = "510104195503078218";
        let bad_id = "510104195503078219"; // 只差校验位
        let good_ph = "13900000001";
        // 154 是工信部预留号段，但号段表会过期（2026-01 广电刚拿到 1610），
        // 所以默认按结构放行；只有 --phone-segments on 才收紧
        let spare_ph = "15400000001";
        fs::write(
            &f1,
            format!("示例强|{good_id}|{good_ph}|示例市示例区示例路1号\n示例弱|{bad_id}|{spare_ph}|示例市示例区示例路2号\n"),
        )
        .unwrap();
        fs::write(&f2, format!("示例丙|{good_id}|{good_ph}|示例市示例区示例路3号\n")).unwrap();

        let db = d.join("db");
        let st = build(&BuildOpts {
            dir: db.clone(),
            inputs: vec![f1, f2],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 1 << 20,
            threads: 2,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: true,
            job_cache_gb: 16.0,
            rescan: false,
            mem_gb: 1.0,
            ref_run_rows: 0,
            orig: false,
            resume_merge: false,
            strict: true,
            copy_threads: 4,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        })
        .unwrap();
        // 行本身不删（姓名、地址还是真的），只把非法的字段丢掉
        assert_eq!(st.records, 3, "行数不变，脏的只是那两个字段");
        let seg = SegDb::open(&db).unwrap();
        let (good_ref, _) = seg.find_exact(Kind::IdCard, good_id).unwrap().unwrap();
        assert_eq!(seg.postings_of(good_ref).unwrap().len(), 2, "合法身份证应挂在两行上");
        assert!(seg.find_exact(Kind::IdCard, bad_id).unwrap().is_none(), "校验位不对的身份证不该入库");
        assert!(seg.find_exact(Kind::Phone, good_ph).unwrap().is_some());
        assert!(
            seg.find_exact(Kind::Phone, spare_ph).unwrap().is_some(),
            "预留号段结构合法，默认要留下（号段表会过期，不能当硬过滤器）"
        );
        assert!(seg.find_exact(Kind::Name, "示例弱").unwrap().is_some(), "姓名本身合法，要留下");
        // 默认不写来源表：省 16% 空间
        assert!(!db.join(current_stamp(&db)).join("orig.dat").exists());

        // 显式收紧时才按号段表丢：同一个文件、同一份数据
        let db2 = d.join("db_seg");
        build(&BuildOpts {
            dir: db2.clone(),
            inputs: vec![d.join("a.txt"), d.join("b.txt")],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 1 << 20,
            threads: 2,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: true,
            job_cache_gb: 16.0,
            rescan: false,
            mem_gb: 1.0,
            ref_run_rows: 0,
            orig: false,
            resume_merge: false,
            strict: true,
            copy_threads: 2,
            phone_segments: true,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        })
        .unwrap();
        let seg2 = SegDb::open(&db2).unwrap();
        assert!(seg2.find_exact(Kind::Phone, spare_ph).unwrap().is_none(), "收紧后预留号段要丢");
        assert!(seg2.find_exact(Kind::Phone, good_ph).unwrap().is_some());
    }

    #[test]
    fn addr_digits_survive_into_entities() {
        let d = tmp("addr");
        let p = d.join("y.txt");
        let mut s = String::new();
        for i in 0..5 {
            s.push_str(&format!(
                "赵六{}|5101041990010{:04}|1390000{:04}|成都市青羊区示例路12-3号3栋2单元501号\n",
                i, i, i
            ));
        }
        fs::write(&p, s).unwrap();
        let mut ents: Vec<Ent> = Vec::new();
        rows_of(&p, crate::parse::Format::Auto, &None, &mut ents, None).unwrap();
        let addrs: Vec<String> = ents
            .iter()
            .filter(|e| e.kind == Kind::Address as u8)
            .map(|e| e.key.to_string())
            .collect();
        assert_eq!(addrs.len(), 5, "{:?}", addrs);
        assert!(addrs.iter().all(|a| a == "成都市青羊区示例路12-3号3栋2单元501号"), "{:?}", addrs);
    }

    fn build_names(name: &str, names: &[&str]) -> SegDb {
        let d = tmp(name);
        let p = d.join("x.txt");
        let mut s = String::new();
        for n in names {
            s.push_str(&format!(
                "{}|510104199001011234|13900000001|示例市示例区示例路1号
",
                n
            ));
        }
        fs::write(&p, &s).unwrap();
        let db = d.join("db");
        build(&BuildOpts {
            dir: db.clone(),
            inputs: vec![p],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 1 << 20,
            threads: 2,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: true,
            job_cache_gb: 16.0,
            rescan: false,
            mem_gb: 1.0,
            ref_run_rows: 0,
            // 测试数据用的是"看着像身份证"的合成字面量（校验位大多不过），
            // 所以单测里关掉严格校验；严格校验本身另有专门的用例
            orig: false,
            resume_merge: false,
            strict: false,
            copy_threads: 1,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        })
        .unwrap();
        SegDb::open(&db).unwrap()
    }

    #[test]
    fn name_search_is_exact_first() {
        // 回归：查「示例甲」曾把「示例甲一」「示例甲二」这些前缀相近的姓名一起当命中，
        // 于是图里同时冒出好几个"看着像但不是"的人。
        let db = build_names(
            "exact-name",
            &["示例甲", "示例甲一", "示例甲二", "示例乙"],
        );
        let hits = crate::graph::search(&db, "示例甲", Some(Kind::Name), 8).unwrap();
        let labels: Vec<&str> = hits.iter().map(|h| h.label.as_str()).collect();
        assert_eq!(labels, vec!["示例甲"], "精确命中时不该带出前缀相近的姓名");
        assert_eq!(hits[0].match_, crate::graph::MATCH_EXACT);

        // 库里没有的姓名就是没有，不许拿前缀/子串凑数
        let none = crate::graph::search(&db, "示例甲三", Some(Kind::Name), 8).unwrap();
        assert!(none.is_empty(), "查到不存在的人：{:?}", none.len());
    }

    #[test]
    fn name_search_falls_back_to_prefix_and_says_so() {
        let db = build_names("prefix-name", &["示例丙丁"]);
        let hits = crate::graph::search(&db, "示例丙", Some(Kind::Name), 8).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].label, "示例丙丁");
        assert_eq!(hits[0].match_, crate::graph::MATCH_PREFIX, "退回前缀时必须标明是近似结果");
    }

    #[test]
    fn postings_and_records_roundtrip() {
        // 回归：post 段曾把"绝对记录号"按"增量"读、偏移按 count 估长度算，
        // 于是第 2 条命中起全部指向别人的记录（查询串人的根因）。
        let d = tmp("roundtrip");
        let p = d.join("x.txt");
        let mut s = String::new();
        for i in 0..2600u32 {
            let phone = if i % 260 == 0 {
                "13900000001".to_string()
            } else {
                format!("137{:08}", i)
            };
            s.push_str(&format!(
                "张{}|5101041990010{:04}|{}|成都市青羊区示例路{}号
",
                i, i % 10000, phone, i
            ));
        }
        fs::write(&p, s).unwrap();
        let db = d.join("db");
        let st = build(&BuildOpts {
            dir: db.clone(),
            inputs: vec![p.clone()],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 1 << 20,
            threads: 2,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: true,
            job_cache_gb: 16.0,
            rescan: false,
            mem_gb: 0.000001,
            ref_run_rows: 512,
            orig: false,
            resume_merge: false,
            strict: false,
            copy_threads: 1,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        })
        .unwrap();
        assert_eq!(st.records, 2600);
        let db = SegDb::open(&db).unwrap();
        let (pid, _) = db.find_exact(Kind::Phone, "13900000001").unwrap().unwrap();
        let recs = db.postings_of(pid).unwrap();
        let want: Vec<u32> = (0..2600u32).filter(|i| i % 260 == 0).collect();
        assert_eq!(recs, want, "电话的命中记录号不对");

        // 每个命中记录里必须真的是这个电话，且姓名/地址/身份证同源
        for &r in &recs {
            let ents = db.record(r).unwrap();
            let keys: Vec<(u8, String)> = ents
                .iter()
                .map(|(k, i)| (*k, db.dicts[*k as usize].key_at(*i as u64).unwrap().unwrap()))
                .collect();
            assert!(
                keys.iter().any(|(k, v)| *k == Kind::Phone as u8 && v == "13900000001"),
                "记录 {} 里没有这个电话：{:?}",
                r,
                keys
            );
            let name = keys.iter().find(|(k, _)| *k == Kind::Name as u8).unwrap();
            let addr = keys.iter().find(|(k, _)| *k == Kind::Address as u8).unwrap();
            assert!(addr.1.ends_with(&format!("路{}号", r)), "记录 {} 串到了别人：{:?}", r, keys);
            assert_eq!(name.1, format!("张{}", r));
        }
        // 邻居也必须是同一条记录里的
        let nb = db.neighbors_grouped(pid, 100, 500).unwrap();
        let names = nb.0.get(&(Kind::Name as u8)).map(|v| v.len()).unwrap_or(0);
        assert_eq!(names, want.len(), "邻居数量不对");
    }

    #[test]
    fn stats_cache_counts_unique_idcard_and_phone() {
        let d = tmp("stats-cache");
        let p = d.join("x.txt");
        let s = "张三|510104199001011230|13900000009|四川省成都市示例路1号\n\
                 李四|510111195506080384|13900000008|四川省成都市示例路2号\n\
                 王五|510104199001011230|13900000008|四川省成都市示例路3号\n";
        fs::write(&p, s).unwrap();
        let db = d.join("db");
        build(&BuildOpts {
            dir: db.clone(),
            inputs: vec![p],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 1 << 20,
            threads: 1,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: true,
            job_cache_gb: 16.0,
            rescan: false,
            mem_gb: 0.000001,
            ref_run_rows: 0,
            orig: false,
            resume_merge: false,
            strict: false,
            copy_threads: 1,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        })
        .unwrap();
        use crate::store::GraphStore;
        let parts = crate::parts::PartsDb::open(&db).unwrap();
        let wait_ready = |parts: &crate::parts::PartsDb| -> serde_json::Value {
            let t0 = std::time::Instant::now();
            loop {
                let v = parts.stats().unwrap();
                if v["unique_pending"] == false {
                    return v;
                }
                assert!(t0.elapsed() < std::time::Duration::from_secs(10), "后台统计超时");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        // 首次无缓存：统计接口不阻塞，立即返回 pending，后台线程算完写缓存
        let v0 = parts.stats().unwrap();
        assert_eq!(v0["unique_pending"], true, "无缓存时应立即返回更新中");
        let v = wait_ready(&parts);
        assert_eq!(v["unique_idcard"], 2, "3 行里只有 2 个不同身份证");
        assert_eq!(v["unique_phone"], 2, "3 行里只有 2 个不同手机号");
        assert!(v["nodes"].as_u64().unwrap() > 0, "节点数不能是 0");
        assert!(db.join(crate::parts::STATS_CACHE).exists(), "统计缓存应写入库根目录");
        // 等后台线程做完 REFRESHING 清理，避免紧接着的旧缓存覆盖撞上清理窗口
        std::thread::sleep(std::time::Duration::from_millis(50));

        // 缓存被改动/段指纹过期：先把旧值带 pending 展示，后台重算后再更新
        let cp = db.join(crate::parts::STATS_CACHE);
        let mut cache: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cp).unwrap()).unwrap();
        cache["stamp"] = serde_json::json!("stale");
        cache["unique_idcard"] = serde_json::json!(999);
        fs::write(&cp, serde_json::to_vec(&cache).unwrap()).unwrap();
        let v2 = parts.stats().unwrap();
        assert_eq!(v2["unique_pending"], true, "指纹过期应立即标记更新中");
        assert_eq!(v2["unique_idcard"], 999, "更新期间先展示上次缓存");
        let v3 = wait_ready(&parts);
        assert_eq!(v3["unique_idcard"], 2, "后台重算完成后应更新为新数字");
    }

    #[test]
    fn concurrent_builds_different_inputs_same_db_do_not_clobber() {
        let d = tmp("concurrent");
        let a = d.join("a.txt");
        let b = d.join("b.txt");
        fs::write(
            &a,
            "张三|510104199001011230|13900000009|四川省成都市示例路1号\n\
             李四|510111195506080384|13900000008|四川省成都市示例路2号\n",
        )
        .unwrap();
        fs::write(
            &b,
            "王五|51010419900101123X|13900000007|四川省成都市示例路3号\n\
             赵六|510104198211300351|13900000006|四川省成都市示例路4号\n",
        )
        .unwrap();
        let db = d.join("db");
        let mk = |input: PathBuf| BuildOpts {
            dir: db.clone(),
            inputs: vec![input],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 1 << 20,
            threads: 1,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: true,
            job_cache_gb: 16.0,
            rescan: false,
            mem_gb: 0.000001,
            ref_run_rows: 0,
            orig: false,
            resume_merge: false,
            strict: false,
            copy_threads: 1,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: RefCodec::Deflate,
        };
        let (r1, r2) = std::thread::scope(|s| {
            let h1 = s.spawn(|| build(&mk(a)));
            let h2 = s.spawn(|| build(&mk(b)));
            (h1.join().unwrap(), h2.join().unwrap())
        });
        let s1 = r1.expect("build A 失败");
        let s2 = r2.expect("build B 失败");
        assert_eq!(s1.records + s2.records, 4);
        let parts = crate::parts::PartsDb::open(&db).unwrap();
        assert_eq!(parts.parts.len(), 2, "两个并发 build 必须各自登记一段，不能互相覆盖");
        assert_eq!(parts.records, 4);
        let gens = fs::read_dir(&db)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("gen-") && e.path().is_dir()
            })
            .count();
        assert_eq!(gens, 2, "两个未封/已封段都应保留，不能被对方当残段清掉");
        let list = crate::parts::read_parts(&db).unwrap();
        let nums: Vec<u8> = list.iter().map(|(n, _)| *n).collect();
        assert_eq!(nums, vec![0, 1], "段号不能重复");
    }

    #[test]
    fn sql_parallel_matches_sequential() {
        let d = tmp("sql_par");
        let p = d.join("big.sql");
        let mut s = String::new();
        s.push_str("CREATE TABLE `AC01` (`AAC001` varchar(20), `AAC002` varchar(20), `AAC003` varchar(20), `AAC004` varchar(100));\n");
        // >8192 条 INSERT，确保触发多个并行批次
        for i in 0..9000 {
            s.push_str(&format!(
                "INSERT INTO `AC01` VALUES ('{:06}', '510104199001011230', '张三', '13900000001', '四川省成都市青羊区示例路1号');\n",
                i
            ));
        }
        fs::write(&p, &s).unwrap();

        let mut seq_out = Vec::new();
        let nr = rows_of(&p, crate::parse::Format::Sql, &None, &mut seq_out, None).unwrap();
        let mut par_out = Vec::new();
        let np = rows_of_sql_parallel(&p, 4, &mut par_out, None, None).unwrap();
        assert_eq!(nr, 9000);
        assert_eq!(np, nr, "并行解析行数与串行不一致");
        let norm = |v: &[Ent]| -> Vec<(u8, u32, u64, String)> {
            v.iter()
                .map(|e| (e.kind, e.rec, e.meta, e.key.to_string()))
                .collect()
        };
        assert_eq!(norm(&par_out), norm(&seq_out), "并行与串行实体结果不一致");
        assert!(par_out.iter().any(|e| e.kind == crate::model::Kind::IdCard as u8));
        assert!(par_out.iter().any(|e| e.kind == crate::model::Kind::Name as u8));
    }

    /// 把整张记录表按顺序读成一条字节流（raw / deflate 都过 RefSeqReader）
    fn refs_whole(dir: &std::path::Path, codec: RefCodec) -> Vec<u8> {
        let mut r = RefSeqReader::open(dir, codec).unwrap();
        let mut out = Vec::new();
        while let Some(b) = r.u8().unwrap() {
            out.push(b);
        }
        out
    }

    /// CURRENT 指的段目录
    fn cur_seg(db: &std::path::Path) -> PathBuf {
        let cur = fs::read_to_string(db.join("CURRENT")).unwrap();
        db.join(cur.trim())
    }

    #[test]
    fn refs_deflate_matches_raw_and_clean_survives() {
        // 记录表换编码必须是纯容器变化：raw 与 deflate 读出来逐字节相同，
        // 而且 clean 按原编码重写之后还能读、内容不变
        let d = tmp("refs-codec");
        let p = d.join("x.txt");
        let mut s = String::new();
        for i in 0..3000u32 {
            // 最后一条故意用占位姓名「无」：clean 会把它当垃圾清掉，
            // 用它把 clean 的重写路径真正跑起来（否则 clean 直接跳过、测不到写侧）
            let name = if i == 2999 { "无".to_string() } else { format!("张{i}") };
            s.push_str(&format!(
                "{}|5101041990{:06}|137{:08}|四川省成都市示例路{}号\n",
                name, i, i, i
            ));
        }
        fs::write(&p, s).unwrap();

        let mk = |db: PathBuf, codec: RefCodec| BuildOpts {
            dir: db,
            inputs: vec![p.clone()],
            format: crate::parse::Format::Auto,
            pattern: None,
            chunk: 1 << 20,
            threads: 2,
            stage: crate::stage::StageMode::Off,
            stage_dir: None,
            precheck: false,
            job_cache: true,
            job_cache_gb: 16.0,
            rescan: false,
            mem_gb: 0.000001,
            ref_run_rows: 512,
            orig: false,
            resume_merge: false,
            strict: false,
            copy_threads: 1,
            phone_segments: false,
            redo: Vec::new(),
            refs_codec: codec,
        };

        let db_raw = d.join("dbraw");
        let db_def = d.join("dbdef");
        build(&mk(db_raw.clone(), RefCodec::Raw)).unwrap();
        build(&mk(db_def.clone(), RefCodec::Deflate)).unwrap();

        let want = refs_whole(&cur_seg(&db_raw), RefCodec::Raw);
        let got = refs_whole(&cur_seg(&db_def), RefCodec::Deflate);
        assert!(!want.is_empty());
        assert_eq!(want, got, "deflate 与 raw 的记录表内容必须逐字节一致");

        let sd = cur_seg(&db_def);
        assert!(!sd.join("refs.dat").exists(), "deflate 段不该再写明文 refs.dat");
        let blk = fs::metadata(sd.join(REFS_BLK)).unwrap().len();
        // 测试语料全是互不相同的实体，熵拉满，压不到线上那种 2~3%，只要确实变小即可
        assert!(blk < want.len() as u64, "块压缩没生效：{} vs {}", blk, want.len());
        let man: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(sd.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(man["refs_codec"], "deflate");

        // 查询路径（refs.idx 锚点起步 + 跨块前进）两种编码结果一致
        let q = |db: &PathBuf| {
            let g = SegDb::open(db).unwrap();
            let (pid, _) = g.find_exact(Kind::Phone, "13700000007").unwrap().unwrap();
            let recs = g.postings_of(pid).unwrap();
            let lens: Vec<usize> = recs.iter().map(|r| g.record(*r).unwrap().len()).collect();
            (g.records, recs, lens)
        };
        assert_eq!(q(&db_raw), q(&db_def));

        // clean 清 name：必须按 deflate 重写记录表且重写后还能正常读
        let mut kinds = [false; KIND_COUNT];
        kinds[Kind::Name as usize] = true;
        let opts = crate::clean::CleanOpts {
            db: db_def.clone(),
            parts: Vec::new(),
            kinds,
            dry_run: false,
            keep_old: false,
            force: true,
        };
        crate::clean::run(&opts).unwrap();
        let after = refs_whole(&cur_seg(&db_def), RefCodec::Deflate);
        assert_ne!(after, want, "clean 没真正重写记录表（脏姓名没被清掉）");
        assert!(!cur_seg(&db_def).join("refs.dat").exists(), "clean 写出了明文 refs.dat，manifest 会与文件不符");
        let g = SegDb::open(&db_def).unwrap();
        assert_eq!(g.records, 3000, "clean 不该丢记录号");
        assert!(
            g.find_exact(Kind::Name, "无").unwrap().is_none(),
            "脏姓名「无」没被清掉"
        );
        let (pid, _) = g.find_exact(Kind::Phone, "13700000007").unwrap().unwrap();
        assert!(!g.postings_of(pid).unwrap().is_empty(), "clean 后仍应能按电话查到记录");
    }
}
