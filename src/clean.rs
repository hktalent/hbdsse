//! 非重建的脏数据清理：不重新解析源文件、不重建整库，直接把已封段里的
//! 「非法身份证 / 非法手机号（可选：脏姓名）」摘掉，并把段原子替换掉。
//!
//! 为什么要单独一个命令：脏值是**解析规则**留下的，源文件本身没问题。
//! `build --reset` 要把几百 GB 重新解析一遍（十几小时），而这里只做三件事：
//!
//! 1. 扫字典（dict-*.dat/.idx），把不合格的键从字典里剔除 → 实体序号整体重排；
//! 2. 扫记录表（refs.dat/refs.idx），丢掉指向被剔除实体的引用；
//! 3. 只重写被清理的那几类的倒排（post-*.dat / cnt-*.bin / ck-*.bin）。
//!
//! 关键取舍（都很重要，改之前先想清楚）：
//!   - **记录号保持原样**，只允许空缺。refs.idx 存的是「组偏移 + 该组真实记录号」，
//!     所以空前缀/空档不会让读侧串位。这样 orig.dat 也能原样留着。
//!   - 某条记录只有在**一个实体都不剩**时才整条丢掉。只掉到 1 个实体就留着：
//!     单实体记录产生 0 条边，既不连线也不影响别人，却能避免牵连
//!     "没被清理的那几类" 的倒排 —— 否则就得把 6 类全部重写一遍。
//!   - 没被清理的类，字典/倒排/计数/偏移表整文件复制，不动一个字节。
//!
//! 磁盘：先写到同盘的 `<db>/.clean-<段>-<时间戳>/`，成功后 `rename` 换位，
//! 峰值空间 ≈ 被清理那几类的体积之和（远小于整段）。换位的窗口只有两次 rename。

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use serde_json::json;

use crate::model::{Kind, KIND_COUNT};
use crate::normalize;
use crate::seg::{self, Dict, DictWriter};

/// 一条记录里最多写 255 个引用（u8 计数）—— 与写段时一致
const MAX_GROUP: usize = 255;
/// 记录存活位图按多少条一组扩容
const BITS_CHUNK: usize = 1 << 20;

// ---------------------------------------------------------------- 判定规则

/// 手机/电话：11 位必须是真手机；0 开头必须是合法区号座机；
/// 7~8 位裸数字沿用导入侧口径（日期形态不算）；其余一律算脏。
pub fn phone_ok(k: &str) -> bool {
    let b = k.as_bytes();
    if b.is_empty() || !b.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    // 11 位以 1 开头才是手机；0 开头的 11 位是带区号的座机（02886661232）
    if k.len() == 11 && normalize::mobile_strict_ok(k) {
        return true;
    }
    if normalize::landline_ok(k) {
        return true;
    }
    if (7..=8).contains(&k.len()) {
        return !normalize::date_like8(k);
    }
    false
}

/// 身份证：18 位校验位 + 生日 + 省码；15 位折成 18 位后同理
pub fn idcard_ok(k: &str) -> bool {
    normalize::id_strict_ok(k)
}

/// 姓名里明显的垃圾：带数字、太短、纯符号、字段名/民族名/占位词
const JUNK_NAMES: &[&str] = &[
    "身份证", "身份证号", "证件号", "姓名", "名字", "无", "空", "未知", "不详", "暂无", "测试",
    "待定", "汉族", "民族", "性别", "男", "女", "批量生成", "机电工程", "null", "none", "nan",
];

pub fn name_ok(k: &str) -> bool {
    let t = k.trim();
    if t.chars().count() < 2 {
        return false;
    }
    if t.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let low = t.to_ascii_lowercase();
    if JUNK_NAMES.contains(&low.as_str()) || JUNK_NAMES.contains(&t) {
        return false;
    }
    // 纯标点/空白
    t.chars().any(|c| c.is_alphanumeric())
}

/// 脏值的形态标签（长度 + 首位），只用于干跑报表，绝不带出值本身
fn shape_of(kind: u8, k: &str) -> String {
    let digits = !k.is_empty() && k.bytes().all(|c| c.is_ascii_digit());
    if !digits {
        return format!("非纯数字·{} 位", k.chars().count());
    }
    let n = k.len();
    if kind == Kind::Phone as u8 {
        format!("{n} 位·{} 开头", &k[..1])
    } else if kind == Kind::IdCard as u8 {
        format!("{n} 位·{} 开头", &k[..1])
    } else {
        format!("{n} 位")
    }
}

fn keep_key(kind: u8, key: &str) -> bool {
    match kind {
        k if k == Kind::Phone as u8 => phone_ok(key),
        k if k == Kind::IdCard as u8 => idcard_ok(key),
        k if k == Kind::Name as u8 => name_ok(key),
        _ => true,
    }
}

// ---------------------------------------------------------------- 选项与结果

pub struct CleanOpts {
    pub db: PathBuf,
    /// 只处理这些段目录名；空 = 所有已封段（有 manifest.json 的）
    pub parts: Vec<String>,
    /// 要清哪几类（下标同 Kind）
    pub kinds: [bool; KIND_COUNT],
    pub dry_run: bool,
    pub keep_old: bool,
    pub force: bool,
}

impl CleanOpts {
    pub fn kinds_from(s: &str) -> Result<[bool; KIND_COUNT]> {
        let mut on = [false; KIND_COUNT];
        for raw in s.split(',') {
            let t = raw.trim();
            if t.is_empty() {
                continue;
            }
            let k = match t {
                "name" | "姓名" => Kind::Name,
                "phone" | "电话" | "手机" | "手机号" => Kind::Phone,
                "idcard" | "id" | "身份证" => Kind::IdCard,
                "address" | "地址" => Kind::Address,
                "postal" | "邮编" => Kind::Postal,
                "agent" | "机构" => Kind::Agent,
                other => anyhow::bail!("不认识的类型 {other}（可用 name/phone/idcard/address/postal/agent）"),
            };
            on[k as usize] = true;
        }
        if !on.iter().any(|x| *x) {
            anyhow::bail!("--kinds 不能为空");
        }
        Ok(on)
    }
}

#[derive(Clone, Default)]
pub struct PartStat {
    pub part: String,
    pub keys_old: [u64; KIND_COUNT],
    pub keys_new: [u64; KIND_COUNT],
    pub records_old: u64,
    pub records_new: u64,
    pub refs_old: u64,
    pub refs_new: u64,
    pub max_rec: u64,
    pub edges_old: u64,
    pub edges_new: u64,
    pub bytes_old: u64,
    pub bytes_new: u64,
    pub secs: f64,
    pub skipped: Option<String>,
}

impl PartStat {
    pub fn dropped(&self, k: usize) -> u64 {
        self.keys_old[k].saturating_sub(self.keys_new[k])
    }
    pub fn dropped_total(&self) -> u64 {
        (0..KIND_COUNT).map(|k| self.dropped(k)).sum()
    }
}

// ---------------------------------------------------------------- 顺序读缓冲

/// 给 varint 流用的顺序读缓冲：比 `BufReader` 少一层 `read_exact`，
/// refs.dat 动辄几十 GB、几十亿个 varint，这里省下的是真时间。
struct Feed {
    f: File,
    buf: Vec<u8>,
    p: usize,
    n: usize,
    eof: bool,
    read: u64,
}

impl Feed {
    fn open(p: &Path, cap: usize) -> Result<Self> {
        let f = File::open(p).with_context(|| format!("打开失败：{}", p.display()))?;
        Ok(Feed { f, buf: vec![0u8; cap], p: 0, n: 0, eof: false, read: 0 })
    }

    #[inline]
    fn fill(&mut self) -> Result<bool> {
        if self.eof {
            return Ok(false);
        }
        loop {
            match self.f.read(&mut self.buf) {
                Ok(0) => {
                    self.eof = true;
                    self.p = 0;
                    self.n = 0;
                    return Ok(false);
                }
                Ok(k) => {
                    self.p = 0;
                    self.n = k;
                    self.read += k as u64;
                    return Ok(true);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    #[inline]
    fn u8(&mut self) -> Result<Option<u8>> {
        if self.p >= self.n && !self.fill()? {
            return Ok(None);
        }
        let b = self.buf[self.p];
        self.p += 1;
        Ok(Some(b))
    }

    /// varint（LEB128）；流到头返回 None
    #[inline]
    fn vu(&mut self) -> Result<Option<u64>> {
        let mut n = 0u64;
        let mut shift = 0u32;
        let mut got_any = false;
        loop {
            let Some(c) = self.u8()? else {
                if got_any {
                    anyhow::bail!("varint 被截断：文件读到一半就没了");
                }
                return Ok(None);
            };
            got_any = true;
            n |= ((c & 0x7f) as u64) << shift;
            if c & 0x80 == 0 {
                return Ok(Some(n));
            }
            shift += 7;
            if shift > 63 {
                anyhow::bail!("varint 超过 64 位，文件已损坏");
            }
        }
    }
}

// ---------------------------------------------------------------- 序号重排表

/// 被清掉的实体 + 「某序号之前一共掉了多少个」的前缀表。
/// 位图 8 亿实体也才 100 MB，前缀表每 4096 个实体一个 u32，几乎不占内存。
struct Remap {
    n_old: u64,
    dropped: Vec<u64>,
    prefix: Vec<u32>,
    n_dropped: u64,
}

impl Remap {
    fn new() -> Self {
        Remap { n_old: 0, dropped: Vec::new(), prefix: Vec::new(), n_dropped: 0 }
    }

    fn mark_dropped(&mut self, idx: u64) {
        let w = (idx / 64) as usize;
        if w >= self.dropped.len() {
            self.dropped.resize(w + 1, 0);
        }
        self.dropped[w] |= 1u64 << (idx % 64);
        self.n_dropped += 1;
    }

    fn is_dropped(&self, idx: u64) -> bool {
        let w = (idx / 64) as usize;
        match self.dropped.get(w) {
            Some(v) => (v >> (idx % 64)) & 1 == 1,
            None => false,
        }
    }

    /// 旧序号 → 新序号（已被清掉的返回 None）。
    /// 前缀表按 64 个实体一个采样（正好对齐位图的一个字），
    /// 同一个字里idx之前掉的个数用 popcount 现算 —— 这样不占内存也不会算错。
    fn map(&self, idx: u64) -> Option<u64> {
        if idx >= self.n_old || self.is_dropped(idx) {
            return None;
        }
        let w = (idx / 64) as usize;
        let before = self.prefix.get(w).copied().unwrap_or(0) as u64;
        let bits = self.dropped.get(w).copied().unwrap_or(0);
        let mask = (1u64 << (idx % 64)) - 1;
        let within = (bits & mask).count_ones() as u64;
        Some(idx - before - within)
    }

    /// 扫描时每 64 个实体记一次「此前已掉了多少」
    fn tick(&mut self, idx: u64) {
        if idx % 64 == 0 {
            self.prefix.push(self.n_dropped as u32);
        }
    }

    fn n_new(&self) -> u64 {
        self.n_old - self.n_dropped
    }
}

// ---------------------------------------------------------------- 记录存活位图

struct Bits {
    v: Vec<u64>,
    n: u64,
}

impl Bits {
    fn new(hint: u64) -> Self {
        let words = ((hint.max(1024) as usize) / 64) + BITS_CHUNK / 64;
        Bits { v: vec![0; words], n: 0 }
    }

    fn set(&mut self, rec: u32) {
        let w = (rec as usize) / 64;
        if w >= self.v.len() {
            self.v.resize(w + BITS_CHUNK / 64, 0);
        }
        self.v[w] |= 1u64 << (rec % 64);
        if rec as u64 + 1 > self.n {
            self.n = rec as u64 + 1;
        }
    }

    fn get(&self, rec: u32) -> bool {
        let w = (rec as usize) / 64;
        match self.v.get(w) {
            Some(v) => (v >> (rec % 64)) & 1 == 1,
            None => false,
        }
    }
}

// ---------------------------------------------------------------- 主流程

pub fn run(opts: &CleanOpts) -> Result<Vec<PartStat>> {
    let names = pick_parts(&opts.db, &opts.parts)?;
    if names.is_empty() {
        anyhow::bail!("{} 下没有可清的段", opts.db.display());
    }
    let mut out = Vec::new();
    for name in names {
        let dir = opts.db.join(&name);
        let t0 = Instant::now();
        let mut st = clean_part(opts, &name, &dir).with_context(|| format!("清理 {name} 失败"))?;
        st.secs = t0.elapsed().as_secs_f64();
        out.push(st);
    }
    Ok(out)
}

fn pick_parts(db: &Path, want: &[String]) -> Result<Vec<String>> {
    if !want.is_empty() {
        return Ok(want.to_vec());
    }
    let mut v: Vec<String> = Vec::new();
    for e in fs::read_dir(db).with_context(|| format!("打不开 {}", db.display()))?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("gen-") && e.path().is_dir() {
            v.push(name);
        }
    }
    v.sort();
    Ok(v)
}

fn human(b: u64) -> String {
    crate::stage::human_bytes(b)
}

fn clean_part(opts: &CleanOpts, name: &str, dir: &Path) -> Result<PartStat> {
    let mut st = PartStat { part: name.to_string(), ..Default::default() };
    let mp = dir.join("manifest.json");
    if !mp.exists() {
        st.skipped = Some("没有 manifest.json（未封段/残段），跳过".into());
        return Ok(st);
    }
    let man: serde_json::Value = serde_json::from_slice(&fs::read(&mp)?)?;
    if man["version"].as_u64().unwrap_or(0) < 3 {
        st.skipped = Some("库格式过旧（<v3），只能重建".into());
        return Ok(st);
    }
    st.records_old = man["records"].as_u64().unwrap_or(0);
    st.edges_old = man["edges"].as_u64().unwrap_or(0);
    st.bytes_old = seg::dir_bytes_pub(dir);
    for (i, k) in Kind::ALL.iter().enumerate() {
        st.keys_old[i] = man["entities"][i].as_u64().unwrap_or(0);
        let _ = k;
    }

    // ---- 1) 扫字典，决定去留
    let mut remaps: Vec<Option<Remap>> = (0..KIND_COUNT).map(|_| None).collect();
    for (ki, k) in Kind::ALL.iter().enumerate() {
        if !opts.kinds[ki] {
            st.keys_new[ki] = st.keys_old[ki];
            continue;
        }
        let d = Dict::open(dir, *k)?;
        let mut r = Remap::new();
        let mut old_idx: u64 = 0;
        for bi in 0..d.nblocks() {
            let keys = d.block_keys(bi)?;
            for key in keys {
                r.tick(old_idx);
                if !keep_key(*k as u8, &key) {
                    r.mark_dropped(old_idx);
                }
                old_idx += 1;
            }
        }
        r.n_old = old_idx;
        st.keys_new[ki] = r.n_new();
        eprintln!(
            "  · {} 字典 {} 个值，要清掉 {}",
            k.as_str(),
            r.n_old,
            r.n_dropped
        );
        if opts.dry_run && r.n_dropped > 0 {
            // 只报形态分布（长度/首位），不打印任何值本身
            let mut shapes: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
            let d2 = Dict::open(dir, *k)?;
            let mut old_idx2: u64 = 0;
            for bi in 0..d2.nblocks() {
                for key in d2.block_keys(bi)? {
                    if r.is_dropped(old_idx2) {
                        *shapes.entry(shape_of(*k as u8, &key)).or_insert(0) += 1;
                    }
                    old_idx2 += 1;
                }
            }
            let mut v: Vec<(String, u64)> = shapes.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            for (sh, c) in v.iter().take(6) {
                eprintln!(
                    "      {sh}：{c}（{:.0}%）",
                    *c as f64 * 100.0 / r.n_dropped as f64
                );
            }
        }
        remaps[ki] = Some(r);
    }

    if opts.dry_run {
        // 干跑只看字典：倒排/记录表不动，给出"每个类会掉多少值"
        return Ok(st);
    }
    if !opts.kinds.iter().any(|x| *x) {
        st.skipped = Some("没有要清的类".into());
        return Ok(st);
    }
    if (0..KIND_COUNT).all(|i| st.keys_new[i] == st.keys_old[i]) {
        st.skipped = Some("没有不合格的值，什么都不用做".into());
        return Ok(st);
    }

    // ---- 2) 准备临时目录 + 空间检查
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let tmp = opts.db.join(format!(".clean-{name}-{ts}"));
    if tmp.exists() {
        fs::remove_dir_all(&tmp)?;
    }
    fs::create_dir_all(&tmp)?;
    // 峰值 ≈ 字典 + refs + 被清理那几类的倒排；给 3% 余量
    let need = est_need(dir, &opts.kinds)?;
    let free = free_bytes(&opts.db).unwrap_or(u64::MAX);
    if free < need + need / 32 && !opts.force {
        let _ = fs::remove_dir_all(&tmp);
        anyhow::bail!(
            "空间不够：需要约 {}，{} 上只剩 {}。腾出空间，或加 --force 硬写（可能写满盘）",
            human(need),
            opts.db.display(),
            human(free)
        );
    }
    eprintln!(
        "  · 临时目录 {}（预计占 {}，可用 {}）",
        tmp.display(),
        human(need),
        human(free)
    );

    let res = rewrite(opts, dir, &tmp, name, &man, &remaps, &mut st);
    if let Err(e) = res {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    st.bytes_new = seg::dir_bytes_pub(&tmp);

    // ---- 3) 换位：旧段先挪开，新段顶上，再删旧的
    let old = opts.db.join(format!(".old-{name}-{ts}"));
    fs::rename(dir, &old).with_context(|| format!("挪开旧段失败：{}", dir.display()))?;
    if let Err(e) = fs::rename(&tmp, dir) {
        // 换不上去就把旧的放回来，别把库留在半空
        let _ = fs::rename(&old, dir);
        let _ = fs::remove_dir_all(&tmp);
        return Err(e).with_context(|| format!("新段就位失败，已回滚：{}", dir.display()));
    }
    if opts.keep_old {
        eprintln!("  · 旧段留在 {}", old.display());
    } else if let Err(e) = fs::remove_dir_all(&old) {
        eprintln!("  ⚠️  旧段删不掉（{}），手工删一下：{}", e, old.display());
    }
    Ok(st)
}

/// 估算重写要占多少：字典 + refs + 被清理类的倒排/计数/偏移
fn est_need(dir: &Path, kinds: &[bool; KIND_COUNT]) -> Result<u64> {
    let mut n = 0u64;
    for k in Kind::ALL {
        let on = kinds[k as usize];
        let files: Vec<String> = if on {
            vec![
                format!("dict-{}.dat", k.as_str()),
                format!("dict-{}.idx", k.as_str()),
                format!("post-{}.dat", k.as_str()),
                format!("cnt-{}.bin", k.as_str()),
                format!("ck-{}.bin", k.as_str()),
            ]
        } else {
            Vec::new()
        };
        for f in files {
            n += fs::metadata(dir.join(&f)).map(|m| m.len()).unwrap_or(0);
        }
    }
    // 记录表可能是 raw（refs.dat）也可能是块压缩（refs.blk + refs.bix），按实际存在的统计
    for f in ["refs.dat", "refs.idx", seg::REFS_BLK, seg::REFS_BIX] {
        n += fs::metadata(dir.join(f)).map(|m| m.len()).unwrap_or(0);
    }
    Ok(n)
}

/// 同盘可用空间（字节）。拿不到就返回 None，调用方按"够用"处理。
fn free_bytes(p: &Path) -> Option<u64> {
    let out = std::process::Command::new("df").arg("-Pk").arg(p).output().ok()?;
    let txt = String::from_utf8_lossy(&out.stdout);
    let line = txt.lines().nth(1)?;
    let kb: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(kb * 1024)
}

fn rewrite(
    _opts: &CleanOpts,
    dir: &Path,
    tmp: &Path,
    name: &str,
    man: &serde_json::Value,
    remaps: &[Option<Remap>],
    st: &mut PartStat,
) -> Result<()> {
    // ---- 字典：被清理的类重写，其余复制
    for (ki, k) in Kind::ALL.iter().enumerate() {
        match &remaps[ki] {
            None => {
                for f in [format!("dict-{}.dat", k.as_str()), format!("dict-{}.idx", k.as_str())] {
                    copy_file(&dir.join(&f), &tmp.join(&f))?;
                }
            }
            Some(r) => {
                let d = Dict::open(dir, *k)?;
                let mut w = DictWriter::new(tmp, *k)?;
                let mut old_idx: u64 = 0;
                for bi in 0..d.nblocks() {
                    for key in d.block_keys(bi)? {
                        if !r.is_dropped(old_idx) {
                            w.push(&key)?;
                        }
                        old_idx += 1;
                    }
                }
                let n = w.finish(tmp, *k)?;
                if n != r.n_new() {
                    anyhow::bail!(
                        "{} 字典重写后 {} 个值，和算出来的 {} 对不上（字典损坏？）",
                        k.as_str(),
                        n,
                        r.n_new()
                    );
                }
            }
        }
    }

    // ---- 记录表：按记录号顺序扫，过滤掉指向被清实体的引用
    let mut live = Bits::new(st.records_old);
    // 记录表按原段的编码重写：raw 段继续 raw，deflate 段继续 deflate，
    // 否则 manifest 说一套、文件里是另一套，读侧会直接解析崩
    let refs_codec = seg::ref_codec_of(man);
    let (recs_new, refs_new, edges_new, max_rec) =
        rewrite_refs(dir, tmp, remaps, &mut live, refs_codec)?;
    st.records_new = recs_new;
    st.refs_new = refs_new;
    st.edges_new = edges_new;
    st.max_rec = max_rec;

    // ---- 倒排：被清理的类按存活记录过滤；其余整文件复制
    for (ki, k) in Kind::ALL.iter().enumerate() {
        let tag = k.as_str();
        let post = format!("post-{tag}.dat");
        let cnt = format!("cnt-{tag}.bin");
        let ck = format!("ck-{tag}.bin");
        match &remaps[ki] {
            None => {
                for f in [post, cnt, ck] {
                    copy_file(&dir.join(&f), &tmp.join(&f))?;
                }
            }
            Some(r) => rewrite_postings(dir, tmp, *k, r, &live, &post, &cnt, &ck)?,
        }
    }

    // ---- 原样搬过去的东西
    for f in ["sources.idx", "orig.dat", "build.json"] {
        let p = dir.join(f);
        if p.exists() {
            copy_file(&p, &tmp.join(f))?;
        }
    }

    // ---- manifest：统计换成新的，其余字段（inputs/file_count/part/bytes_in）照抄
    let mut v = man.clone();
    if let Some(o) = v.as_object_mut() {
        o.insert("records".into(), json!(st.records_new));
        // 记录号是"保持原样、只留空档"，所以最大记录号要单独存一份给自检/越界判断用
        o.insert("max_record".into(), json!(st.max_rec));
        o.insert("edges".into(), json!(st.edges_new));
        let ent: Vec<u64> = (0..KIND_COUNT).map(|i| st.keys_new[i]).collect();
        o.insert("entities".into(), json!(ent));
        o.insert("cleaned".into(), json!(true));
        let mut dropped = serde_json::Map::new();
        for (i, k) in Kind::ALL.iter().enumerate() {
            if st.dropped(i) > 0 {
                dropped.insert(k.as_str().to_string(), json!(st.dropped(i)));
            }
        }
        o.insert("clean_dropped".into(), serde_json::Value::Object(dropped));
        o.insert("clean_of".into(), json!(name));
    }
    let mt = tmp.join(".manifest.json.tmp");
    fs::write(&mt, serde_json::to_vec_pretty(&v)?)?;
    fs::rename(&mt, tmp.join("manifest.json"))?;
    Ok(())
}

fn copy_file(from: &Path, to: &Path) -> Result<()> {
    let mut r = File::open(from).with_context(|| format!("打开失败：{}", from.display()))?;
    let mut w = BufWriter::with_capacity(1 << 22, File::create(to)?);
    std::io::copy(&mut r, &mut w)?;
    w.flush()?;
    Ok(())
}

/// 重写 refs.dat/refs.idx。返回 (记录数, 引用数, 边数)。
/// 记录号保持原样；只有「一个实体都不剩」的记录才整条消失（留下空档）。
fn rewrite_refs(
    dir: &Path,
    tmp: &Path,
    remaps: &[Option<Remap>],
    live: &mut Bits,
    codec: seg::RefCodec,
) -> Result<(u64, u64, u64, u64)> {
    let mut fed = seg::RefSeqReader::open(dir, codec)?;
    let mut rf = seg::RefBlockWriter::create(tmp, codec)?;
    let mut ri = BufWriter::with_capacity(1 << 20, File::create(tmp.join("refs.idx"))?);
    let mut off: u64 = 0;
    let mut prev_rec: u64 = 0;
    let mut last_rec: u64 = 0;
    let mut nrec: u64 = 0;
    let mut nref: u64 = 0;
    let mut edges: u64 = 0;
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    let mut keep: Vec<(u8, u32)> = Vec::with_capacity(64);
    let t0 = Instant::now();
    loop {
        let Some(d) = fed.vu()? else { break };
        let rec = prev_rec + d;
        prev_rec = rec;
        let Some(n) = fed.u8()? else {
            anyhow::bail!("refs.dat 记录 {rec} 的条数被截断");
        };
        keep.clear();
        for _ in 0..n {
            let Some(kind) = fed.u8()? else {
                anyhow::bail!("refs.dat 记录 {rec} 的引用被截断");
            };
            let Some(idx) = fed.vu()? else {
                anyhow::bail!("refs.dat 记录 {rec} 的实体号被截断");
            };
            let new_idx = match remaps.get(kind as usize).and_then(|x| x.as_ref()) {
                None => Some(idx),
                Some(r) => r.map(idx),
            };
            if let Some(ni) = new_idx {
                if ni > u32::MAX as u64 {
                    anyhow::bail!("实体号溢出");
                }
                keep.push((kind, ni as u32));
            }
        }
        if keep.is_empty() {
            continue; // 整条都是脏的：这条记录消失（记录号留空档）
        }
        if rec > u32::MAX as u64 {
            anyhow::bail!("记录号超过 u32：库太大了，需要换格式");
        }
        if nrec % seg::REF_CKPT as u64 == 0 {
            ri.write_all(&off.to_le_bytes())?;
            ri.write_all(&rec.to_le_bytes())?;
        }
        let nw = keep.len().min(MAX_GROUP);
        buf.clear();
        seg::put_vu(&mut buf, rec.saturating_sub(last_rec));
        last_rec = rec;
        buf.push(nw as u8);
        for (k, i) in keep.iter().take(nw) {
            buf.push(*k);
            seg::put_vu(&mut buf, *i as u64);
        }
        rf.record(&buf)?;
        off += buf.len() as u64;
        nrec += 1;
        nref += nw as u64;
        let g = nw as u64;
        edges += g * (g.saturating_sub(1)) / 2;
        live.set(rec as u32);
        if nrec % 20_000_000 == 0 {
            eprintln!(
                "  · 记录表：{} 条 · 读 {} · {}s",
                nrec,
                human(fed.read),
                t0.elapsed().as_secs()
            );
        }
    }
    rf.finish()?;
    ri.flush()?;
    Ok((nrec, nref, edges, last_rec))
}

fn rewrite_postings(
    dir: &Path,
    tmp: &Path,
    k: Kind,
    r: &Remap,
    live: &Bits,
    post: &str,
    cnt: &str,
    ckname: &str,
) -> Result<()> {
    let tag = k.as_str();
    let mut fcnt = Feed::open(&dir.join(cnt), 1 << 20)?;
    let mut fpost = Feed::open(&dir.join(post), 1 << 23)?;
    let mut wpost = BufWriter::with_capacity(1 << 22, File::create(tmp.join(post))?);
    let mut wcnt = BufWriter::with_capacity(1 << 20, File::create(tmp.join(cnt))?);
    let mut ck: Vec<u8> = Vec::new();
    let mut cntbuf: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut blen: u64 = 0;
    let mut new_idx: u64 = 0;
    let mut buf: Vec<u8> = Vec::with_capacity(128);
    let mut kept_refs: u64 = 0;
    let t0 = Instant::now();
    for old_idx in 0..r.n_old {
        let Some(c) = fcnt.vu()? else {
            anyhow::bail!("{tag} 计数表在实体 {old_idx} 处提前结束");
        };
        let keep_ent = !r.is_dropped(old_idx);
        if keep_ent && new_idx % seg::ENT_CK == 0 {
            ck.extend_from_slice(&blen.to_le_bytes());
        }
        buf.clear();
        let mut prev_in: u32 = 0;
        let mut prev_out: u32 = 0;
        let mut kept: u32 = 0;
        for _ in 0..c {
            let Some(d) = fpost.vu()? else {
                anyhow::bail!("{tag} 倒排在实体 {old_idx} 处提前结束");
            };
            let rec = prev_in.saturating_add(d as u32);
            prev_in = rec;
            if live.get(rec) {
                seg::put_vu(&mut buf, (rec - prev_out) as u64);
                prev_out = rec;
                kept += 1;
            }
        }
        if keep_ent {
            wpost.write_all(&buf)?;
            blen += buf.len() as u64;
            seg::put_vu(&mut cntbuf, kept as u64);
            if cntbuf.len() >= 1 << 16 {
                wcnt.write_all(&cntbuf)?;
                cntbuf.clear();
            }
            kept_refs += kept as u64;
            new_idx += 1;
            if new_idx % 50_000_000 == 0 {
                eprintln!(
                    "  · {tag} 倒排：{new_idx} 个实体 · 读 {} · {}s",
                    human(fpost.read),
                    t0.elapsed().as_secs()
                );
            }
        }
    }
    wpost.flush()?;
    wcnt.write_all(&cntbuf)?;
    wcnt.flush()?;
    fs::write(tmp.join(ckname), &ck)?;
    if new_idx != r.n_new() {
        anyhow::bail!("{tag} 倒排重写后 {} 个实体，和字典的 {} 对不上", new_idx, r.n_new());
    }
    eprintln!("  · {tag} 倒排重写完成：{} 个实体 · {} 条引用", new_idx, kept_refs);
    Ok(())
}

/// `last_rec` 是 refs 写侧的游标（放在函数外的自由变量不优雅，这里挂个静态不划算，
/// 所以 rewrite_refs 里用局部变量名 last_rec 上的 `mut` 绑定）
#[allow(non_upper_case_globals)]
const _UNUSED: () = ();
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phones_that_are_real_survive() {
        for k in ["13900001234", "19900001234", "02886661232", "01088886666", "12345678"] {
            assert!(phone_ok(k), "{k} 应当保留");
        }
    }

    #[test]
    fn truncated_and_date_phones_go() {
        // 9~10 位（被截断的号码）、8 位日期、软编码
        for k in ["123456789", "1000002961", "99991231", "20050428", "019307595", "abc", ""] {
            assert!(!phone_ok(k), "{k} 应当清掉");
        }
    }

    #[test]
    fn idcards_need_checksum() {
        for k in ["510104195503078218", "510104198211300351", "510104199001011230"] {
            assert!(idcard_ok(k), "{k} 应当保留");
        }
        for k in ["51010000000000", "123456789012345678", "51010419550307821", ""] {
            assert!(!idcard_ok(k), "{k} 应当清掉");
        }
    }

    #[test]
    fn names_with_digits_or_placeholders_go() {
        for k in ["张一", "欧阳示例", "李示例"] {
            assert!(name_ok(k), "{k} 应当保留");
        }
        for k in ["身份证", "汉族", "张22", "0", "", "  ", "null"] {
            assert!(!name_ok(k), "{k} 应当清掉");
        }
    }

    #[test]
    fn remap_drops_both_before_and_inside_the_word() {
        let mut r = Remap::new();
        r.n_old = 10_000;
        let dropped = [3u64, 70, 4096, 5000];
        // 模拟扫描：同一趟里 tick + 标记
        for i in 0..10_000u64 {
            r.tick(i);
            if dropped.contains(&i) {
                r.mark_dropped(i);
            }
        }
        assert_eq!(r.map(0), Some(0));
        assert_eq!(r.map(3), None);
        // 第 10 个实体前面掉了 1 个（第 3 个）
        assert_eq!(r.map(10), Some(9));
        assert_eq!(r.map(70), None);
        assert_eq!(r.map(71), Some(69));
        assert_eq!(r.map(4096), None);
        assert_eq!(r.map(5000), None);
        assert_eq!(r.map(5001), Some(4997));
        assert_eq!(r.n_new(), 9_996);
    }
}
