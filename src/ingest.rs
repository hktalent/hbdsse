//! 摄取管线：按磁盘分组的多线程解析 → 单线程批量写库。
//!
//! 三个关键点：
//! 1. **文件级 + 字节级断点**：每个文件记录「已消费到第几字节 / 处理了多少行」，
//!    进程被 kill -9 后重跑，从上次断点 seek 继续，不重头来。
//! 2. **按磁盘分组并行**：每块物理盘（st_dev）默认并发 2 个读线程，
//!    SSD 可调到 4~8；机械盘别超过 2，否则寻道把顺序读拖成随机读。
//! 3. **批量事务**：攒够 `--batch` 个键才提交一次，内存只跟 batch 有关。
//!
//! 断点只在「已落盘的数据」之后推进：worker 发来的 Ckpt 一定在同批 flush 里写入，
//! 且 flush 会先把已收到的行写完再写断点，所以断点永远不会跑到数据前面。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use redb::ReadableTable;

use crate::model::{Kind, RawRow};
use crate::parse::delimited::DelimParser;
use crate::parse::labeled;
use crate::parse::regexp::RegexParser;
use crate::parse::sql::{SqlParser, SqlSplitter};
use crate::parse::{decode_bytes, Format};
use crate::store::{
    pack_ids, pack_recs, post_chunk_key, unpack_recs, FP, POST, POSTM, POST_CHUNK, REC,adj_key, eid, vidx_key, EdgeRec, NodeRec, ADJ, META, NODES, SALT_MAX, VIDX};

#[derive(Clone, Debug)]
pub struct IngestOpts {
    pub db: PathBuf,
    pub inputs: Vec<PathBuf>,
    pub format: Format,
    pub pattern: Option<String>,
    /// 0 = 自动（= per_disk * 磁盘数，受 CPU 核数约束）
    pub workers: usize,
    /// 每块物理磁盘的并发读线程数
    pub per_disk: usize,
    pub batch: usize,
    pub limit: Option<u64>,
    pub resume: bool,
    /// 断点落盘间隔（秒）
    pub ckpt_secs: u64,
    /// true = 每批都 fsync（最安全，最慢）；false = 只有断点/收尾 fsync
    pub durable_immediate: bool,
}

pub struct Summary {
    pub records: u64,
    pub nodes: u64,
    pub edges: u64,
    pub files: usize,
    pub errors: u64,
    pub bytes: u64,
    pub elapsed: Duration,
    pub resumed_files: usize,
    /// 被指纹去重丢弃的记录数（同一条数据被重复写入）
    pub dups: u64,
    /// 因断点标记「已完成」而整份跳过的文件数
    pub skipped_files: usize,
    /// 读到 0 行的文件（格式没认出来 / 空文件）——排查「数据是不是漏了」的第一现场
    pub empty_files: Vec<(String, u64)>,
}

/// 单文件断点
#[derive(Clone, Copy, Debug, Default)]
struct Ckpt {
    offset: u64,
    rows: u64,
    size: u64,
    mtime: i64,
    done: bool,
}

impl Ckpt {
    fn encode(&self) -> [u8; 33] {
        let mut b = [0u8; 33];
        b[0..8].copy_from_slice(&self.offset.to_le_bytes());
        b[8..16].copy_from_slice(&self.rows.to_le_bytes());
        b[16..24].copy_from_slice(&self.size.to_le_bytes());
        b[24..32].copy_from_slice(&self.mtime.to_le_bytes());
        b[32] = self.done as u8;
        b
    }
    fn decode(b: &[u8]) -> Option<Ckpt> {
        if b.len() < 33 {
            return None;
        }
        Some(Ckpt {
            offset: u64::from_le_bytes(b[0..8].try_into().ok()?),
            rows: u64::from_le_bytes(b[8..16].try_into().ok()?),
            size: u64::from_le_bytes(b[16..24].try_into().ok()?),
            mtime: i64::from_le_bytes(b[24..32].try_into().ok()?),
            done: b[32] != 0,
        })
    }
}

#[derive(Clone, Debug)]
struct FileTask {
    path: PathBuf,
    size: u64,
    mtime: i64,
    start: u64,
}

enum Msg {
    Batch(Vec<RawRow>),
    Ckpt { key: String, ck: Ckpt },
    Done { key: String, ck: Ckpt, errs: u64 },
}

pub fn run(opts: IngestOpts) -> Result<Summary> {
    let t0 = Instant::now();
    let store = crate::store::Store::open(&opts.db)?;
    let db = Arc::new(store.db);

    // 库比页缓存还大的时候，redb 在 commit 阶段要把脏页从磁盘读回来算校验和，
    // 速度会从一个正常值掉到 1/5~1/10（实测 17 GB 库 + 3.8 GB 常驻 → 0.2 MB/s）。
    // 这种事必须显式喊出来，否则只会看到「莫名其妙越来越慢」。
    let db_bytes = std::fs::metadata(opts.db.join("graph.redb"))
        .map(|m| m.len())
        .unwrap_or(0);
    let cap = crate::store::cache_mb() as u64 * 1024 * 1024;
    if cap > 0 && db_bytes > cap * 6 / 10 {
        let gb = |b: u64| b as f64 / 1e9;
        eprintln!(
            "⚠️  库 {:.1} GB 已经接近/超过页缓存 {:.1} GB，commit 会反复把脏页读回来，速度会掉一个量级。",
            gb(db_bytes),
            gb(cap)
        );
        eprintln!("   现在能做的：① 关掉其它吃内存的程序（虚拟机、浏览器、编辑器），让缓存真正装得下库；");
        eprintln!("   ② PII_CACHE_MB=<可用内存-4G> 重跑；③ 把语料按目录分成几个 ≤ 缓存大小的库分别导；");
        eprintln!("   ④ 根治要把落库方式换成「先排序再建索引」（见 README 的 Where the time actually goes）。");
    }

    let files = collect_files(&opts.inputs)?;
    if files.is_empty() {
        anyhow::bail!("没有找到输入文件: {:?}", opts.inputs);
    }

    let ckpt_prefix = format!("ckpt:v{}:", crate::parse::PARSE_VERSION);
    let mut stale: Vec<String> = Vec::new();
    let saved: HashMap<String, Ckpt> = {
        let r = db.begin_read()?;
        let t = r.open_table(META)?;
        let mut m = HashMap::new();
        for item in t.range("ckpt:".."ckpt:\u{10FFFF}")? {
            let (k, v) = item?;
            if !k.value().starts_with(ckpt_prefix.as_str()) {
                stale.push(k.value().to_string());
                continue;
            }
            if let Some(c) = Ckpt::decode(v.value()) {
                m.insert(k.value().to_string(), c);
            }
        }
        m
    };

    if !stale.is_empty() {
        // 解析规则变了：旧断点作废，整份文件重新解析一遍
        if let Ok(w) = db.begin_write() {
            if let Ok(mut t) = w.open_table(META) {
                for k in &stale {
                    let _ = t.remove(k.as_str());
                }
            }
            let _ = w.commit();
        }
        println!("解析规则已升级，作废 {} 个旧断点（这些文件会重新解析）", stale.len());
    }
    if !saved.is_empty() {
        let done_n = saved.values().filter(|c| c.done).count();
        println!("断点表：{} 个文件的进度已记录（其中 {} 个已完成）", saved.len(), done_n);
    }
    let mut queues: HashMap<u64, Vec<FileTask>> = HashMap::new();
    let mut total_bytes = 0u64;
    let mut resumed_files = 0usize;
    let mut skipped = 0usize;
    let mut skipped_bytes = 0u64;

    for p in &files {
        let md = match std::fs::metadata(p) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("跳过（无法读取）{}: {e}", p.display());
                continue;
            }
        };
        let key = format!("{}{}", ckpt_prefix, p.display());
        let size = md.len();
        let mtime = mtime_of(&md);
        let dev = dev_of(&md);
        let mut start = 0u64;
        if opts.resume {
            if let Some(c) = saved.get(&key) {
                if c.size == size && c.mtime == mtime {
                    if c.done {
                        skipped += 1;
                        skipped_bytes += size;
                        continue;
                    }
                    // *.sql.zip 是压缩流，无法按解压前字节偏移 seek，中断后从头解压
                    if c.offset > 0 && !crate::import::sqlzip::is_sql_zip_path(p) {
                        start = c.offset;
                        resumed_files += 1;
                    }
                }
            }
        }
        total_bytes += size;
        queues.entry(dev).or_default().push(FileTask { path: p.clone(), size, mtime, start });
    }

    let dev_count = queues.len().max(1);
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let per_disk = opts.per_disk.max(1);
    let per_dev = if opts.workers > 0 {
        // --workers 是总线程数，显式给了就照给，不再被 per_disk 截断（旧版会悄悄砍到 per_disk）
        (opts.workers / dev_count).max(1)
    } else {
        (per_disk).min((cpus / dev_count).max(1))
    };

    println!(
        "输入：{} 个文件 / {:.2} GB（跳过已完成 {} 个 / {:.2} GB）",
        files.len(),
        total_bytes as f64 / 1e9,
        skipped,
        skipped_bytes as f64 / 1e9
    );
    println!(
        "并行：磁盘 {} 块 × 每盘 {} 线程 = {} 线程（CPU {} 核）",
        dev_count,
        per_dev,
        dev_count * per_dev,
        cpus
    );
    if resumed_files > 0 {
        println!("断点：{} 个文件从中间继续", resumed_files);
    }

    let (tx, rx) = sync_channel::<Msg>(per_dev * dev_count * 2 + 4);
    let flush_at = opts.batch.max(10_000);
    let ckpt_secs = opts.ckpt_secs.max(1);
    let limit = Arc::new(AtomicU64::new(opts.limit.unwrap_or(u64::MAX)));
    let limit_on = opts.limit.is_some();
    let opts = Arc::new(opts);

    let opts_inner = opts.clone();
    let writer_db = db.clone();
    let writer_limit = limit.clone();
    let writer = std::thread::spawn(move || -> Result<(u64, u64, u64, u64, u64, u64, Vec<(String, u64)>)> {
        let mut w = Writer::new(writer_db, flush_at, total_bytes, !opts_inner.durable_immediate);
        let mut errors = 0u64;
        let mut empty: Vec<(String, u64)> = Vec::new();
        while let Ok(msg) = rx.recv() {
            match msg {
                Msg::Batch(rows) => {
                    if limit_on {
                        let _ = writer_limit.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                            Some(v.saturating_sub(rows.len() as u64))
                        });
                    }
                    w.add_rows(&rows)?;
                }
                Msg::Ckpt { key, ck } => {
                    w.ckpts.insert(key, ck);
                    // 断点必须落盘，否则 kill -9 之后断点仍是旧的：
                    // 先把当前批刷进库，再提交断点（同一事务，断点不会跑到数据前面）
                    w.flush()?;
                }
                Msg::Done { key, ck, errs } => {
                    errors += errs;
                    if ck.rows == 0 {
                        empty.push((key.clone(), ck.size));
                    }
                    w.ckpts.insert(key, ck);
                    w.flush()?;
                }
            }
        }
        let (created, edges) = w.flush()?;
        Ok((w.total_records, created, edges, w.bytes_done(), errors, w.dups_total, empty))
    });

    let queues = Arc::new(Mutex::new(queues));
    let devs: Vec<u64> = {
        let q = queues.lock().unwrap();
        q.keys().copied().collect()
    };
    let mut handles = Vec::new();
    for dev in devs {
        for _ in 0..per_dev {
            let queues = queues.clone();
            let tx: SyncSender<Msg> = tx.clone();
            let opts = opts.clone();
            let limit = limit.clone();
            handles.push(std::thread::spawn(move || loop {
                let task = {
                    let mut q = queues.lock().unwrap();
                    match q.get_mut(&dev).and_then(|v| v.pop()) {
                        Some(t) => t,
                        None => break,
                    }
                };
                if limit.load(Ordering::Relaxed) == 0 {
                    continue;
                }
                parse_file(&task, &opts, &tx, &limit, ckpt_secs, limit_on);
            }));
        }
    }
    drop(tx);

    for h in handles {
        let _ = h.join();
    }
    let (records, nodes, edges, bytes, errors, dups, empty) =
        writer.join().map_err(|_| anyhow::anyhow!("写库线程崩溃"))??;

    Ok(Summary {
        records,
        nodes,
        edges,
        files: files.len(),
        errors,
        bytes,
        elapsed: t0.elapsed(),
        skipped_files: skipped,
        empty_files: empty,
        resumed_files,
        dups,
    })
}

fn mtime_of(md: &std::fs::Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.mtime()
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        0
    }
}

fn dev_of(md: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        0
    }
}

fn fmt_num(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.chars().rev().collect()
}

/// 只做目录遍历与后缀过滤，不做内容去重；需要去重的调用方用 `collect_files`。
pub fn collect_files_raw(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let t0 = std::time::Instant::now();
    let mut last = std::time::Instant::now();
    for p in inputs {
        if p.is_dir() {
            walk(p, &mut out, t0, &mut last)?;
        } else if p.is_file() {
            out.push(p.clone());
        }
    }
    out.sort();
    if !out.is_empty() {
        eprintln!(
            "  ✓ 扫描完成：{} 个候选文件 · 用时 {}",
            out.len(),
            crate::seg::fmt_dur(t0.elapsed().as_secs_f64())
        );
    }
    Ok(out)
}

/// 收集输入文件并做内容去重：多个 `--input` 下同内容（含同名拷贝）只保留一份。
pub fn collect_files(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let raw = collect_files_raw(inputs)?;
    let st = crate::import::dedup::dedup_files(raw, None)?;
    crate::import::dedup::print_report(&st);
    Ok(st.kept)
}

/// 目录很深、文件很多时，遍历本身就要几分钟。每 2 秒报一次「已经找到多少」，
/// 让人知道它没卡死，而不是盯着一个静止的屏幕猜。
fn walk(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    t0: std::time::Instant,
    last: &mut std::time::Instant,
) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        if p.is_dir() {
            if junk_dir(&p) {
                continue;
            }
            walk(&p, out, t0, last)?;
        } else if p.is_file() {
            if supported(&p) {
                out.push(p);
                if last.elapsed().as_secs_f64() >= 2.0 {
                    *last = std::time::Instant::now();
                    eprintln!(
                        "  扫描：已找到 {} 个文件 · 用时 {} · {}",
                        out.len(),
                        crate::seg::fmt_dur(t0.elapsed().as_secs_f64()),
                        dir.display()
                    );
                }
            }
        }
    }
    Ok(())
}

/// 只收这些后缀；其余（图片、压缩包、可执行文件…）直接跳过，避免把二进制当文本解析
/// 共享盘里混着的开发残留：整棵树跳过，别拿它当语料。
/// 命中就跳过，不做"看一下内容"的猜测——这些目录里的东西对人名/电话没有一点价值。
fn junk_dir(p: &Path) -> bool {
    let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name.starts_with('.') {
        return true; // .git / .m2 / .Trash / .Spotlight-V100 / $RECYCLE.BIN 之类
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "node_modules" | "__macosx" | "library" | "caches" | "vendor" | "target" | "dist" | "build"
    )
}

fn supported(p: &Path) -> bool {
    // 隐藏文件（.DS_Store / .localized / ._xxx 资源分支）不是语料
    if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
        if name.starts_with('.') {
            return false;
        }
    }
    match p.extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()) {
        None => true, // 无扩展名的纯文本也收
        // .dmp 由 expand_inputs 统一抽取成 TSV 目录，目录遍历时不再当普通文本收
        Some(e) if e == "dmp" => false,
        Some(e) => crate::import::is_supported_extension(&e),
    }
}

/// Excel / ODS：没有字节偏移可续，用 (sheet<<32 | row) 当断点
fn parse_sheet_file(
    task: &FileTask,
    tx: &SyncSender<Msg>,
    ckpt_secs: u64,
    limit: &Arc<AtomicU64>,
    limit_on: bool,
) {
    let path = &task.path;
    let key = format!("ckpt:v{}:{}", crate::parse::PARSE_VERSION, path.display());
    let from = ((task.start >> 32) as u32, (task.start & 0xffff_ffff) as u32);
    let mut rows = 0u64;
    let mut errs = 0u64;
    let mut batch: Vec<RawRow> = Vec::with_capacity(4096);
    let mut last_ck = Instant::now();
    let mut cur = (from.0, from.1);

    let res = crate::parse::sheet::parse_workbook(path, from, |si, ri, row| {
        rows += 1;
        cur = (si, ri + 1);
        batch.push(row);
        if batch.len() >= 4096 {
            let v = std::mem::take(&mut batch);
            let _ = tx.send(Msg::Batch(v));
            batch = Vec::with_capacity(4096);
        }
        // 周期性落断点：先冲批，再报 (sheet, 下一行)，保证断点不跑到数据前面
        if last_ck.elapsed() >= Duration::from_secs(ckpt_secs) {
            if !batch.is_empty() {
                let _ = tx.send(Msg::Batch(std::mem::take(&mut batch)));
                batch = Vec::with_capacity(4096);
            }
            let _ = tx.send(Msg::Ckpt {
                key: key.clone(),
                ck: Ckpt {
                    offset: ((si as u64) << 32) | (ri as u64 + 1),
                    rows,
                    size: task.size,
                    mtime: task.mtime,
                    done: false,
                },
            });
            last_ck = Instant::now();
        }
    });

    if !batch.is_empty() {
        let _ = tx.send(Msg::Batch(std::mem::take(&mut batch)));
    }
    let _ = limit_on;
    let _ = limit;
    match res {
        Ok((s, r, n)) => {
            cur = (s, r);
            let off = ((cur.0 as u64) << 32) | cur.1 as u64;
            if n == 0 {
                eprintln!("警告：{} 解析出 0 条记录（列可能没认出来，或用 --format 手工指定）", path.display());
            }
            let ck = Ckpt { offset: off, rows, size: task.size, mtime: task.mtime, done: true };
            let _ = tx.send(Msg::Ckpt { key: key.clone(), ck });
        }
        Err(e) => {
            eprintln!("表格解析失败 {}: {e:#}", path.display());
            errs += 1;
            let off = ((cur.0 as u64) << 32) | cur.1 as u64;
            let ck = Ckpt { offset: off, rows, size: task.size, mtime: task.mtime, done: false };
            let _ = tx.send(Msg::Ckpt { key: key.clone(), ck });
        }
    }
    // 让汇总端拿到这个文件的记录数与错误数（表格路径没有字节进度，done 仅表示无错）
    let ok = errs == 0;
    let _ = tx.send(Msg::Done {
        key: key.clone(),
        ck: Ckpt {
            offset: ((cur.0 as u64) << 32) | cur.1 as u64,
            rows,
            size: task.size,
            mtime: task.mtime,
            done: ok,
        },
        errs,
    });
}

/// MySQL InnoDB .ibd：通过 .frm 解出列值 → 按 TSV 喂给统一的 DelimParser / PII 识别。
fn parse_ibd_file(
    task: &FileTask,
    tx: &SyncSender<Msg>,
    ckpt_secs: u64,
    limit: &Arc<AtomicU64>,
    limit_on: bool,
) {
    let path = &task.path;
    let key = format!("ckpt:v{}:{}", crate::parse::PARSE_VERSION, path.display());
    let mut rows = 0u64;
    let mut batch: Vec<RawRow> = Vec::with_capacity(4096);
    let mut last_ck = Instant::now();
    let mut delim = DelimParser::new(Some(b'\t'));
    let mut send = |b: &mut Vec<RawRow>| {
        if !b.is_empty() {
            let v = std::mem::take(b);
            let _ = tx.send(Msg::Batch(v));
            *b = Vec::with_capacity(4096);
        }
    };
    let mut stopped = false;
    let res = crate::parse::ibd::for_each_row(path, 0, |_ri, row| {
        let line = crate::parse::ibd::row_to_tsv(row);
        if !line.is_empty() {
            if let Some(r) = delim.feed(&line) {
                rows += 1;
                batch.push(r);
            }
            for r in delim.drain() {
                rows += 1;
                batch.push(r);
            }
        }
        if batch.len() >= 4096 {
            send(&mut batch);
        }
        if last_ck.elapsed() >= Duration::from_secs(ckpt_secs) {
            let _ = tx.send(Msg::Ckpt {
                key: key.clone(),
                ck: Ckpt {
                    offset: task.size,
                    rows,
                    size: task.size,
                    mtime: task.mtime,
                    done: false,
                },
            });
            last_ck = Instant::now();
        }
        if limit_on && limit.load(Ordering::Relaxed) == 0 {
            stopped = true;
            return Ok(false);
        }
        Ok(true)
    });
    for r in delim.finish() {
        rows += 1;
        batch.push(r);
    }
    send(&mut batch);
    match res {
        Ok(st) => {
            if st.rows == 0 {
                eprintln!("警告：{} 没有解析出记录（.frm 是否同名？）", path.display());
            }
            let done = !stopped;
            let _ = tx.send(Msg::Ckpt {
                key: key.clone(),
                ck: Ckpt {
                    offset: if done { task.size } else { 0 },
                    rows,
                    size: task.size,
                    mtime: task.mtime,
                    done,
                },
            });
            let _ = tx.send(Msg::Done {
                key,
                ck: Ckpt {
                    offset: if done { task.size } else { 0 },
                    rows,
                    size: task.size,
                    mtime: task.mtime,
                    done,
                },
                errs: 0,
            });
        }
        Err(e) => {
            eprintln!("IBD 解析失败 {}: {e:#}", path.display());
            let _ = tx.send(Msg::Done {
                key,
                ck: Ckpt { offset: 0, rows, size: task.size, mtime: task.mtime, done: false },
                errs: 1,
            });
        }
    }
}

/// 是不是明显的分隔符格式（一行里至少 2 个 ASCII 分隔符）
fn looks_delimited(s: &str) -> bool {
    crate::parse::looks_delimited(s)
}

fn is_sql(path: &Path) -> bool {
    crate::import::sqlzip::is_sql_zip_path(path)
        || matches!(
            path.extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()),
            Some(ref e) if e == "sql"
        )
}

/// `*.sql.zip`：直接流式解压进 SQL 解析器（不落盘解压缓存）
fn parse_sql_zip_file(
    task: &FileTask,
    tx: &SyncSender<Msg>,
    ckpt_secs: u64,
    limit: &Arc<AtomicU64>,
    limit_on: bool,
) {
    let path = &task.path;
    let key = format!("ckpt:v{}:{}", crate::parse::PARSE_VERSION, path.display());
    let mut rows = 0u64;
    let mut errs = 0u64;
    let mut batch: Vec<RawRow> = Vec::with_capacity(4096);
    let mut send = |b: &mut Vec<RawRow>| {
        if !b.is_empty() {
            let v = std::mem::take(b);
            let _ = tx.send(Msg::Batch(v));
            *b = Vec::with_capacity(4096);
        }
    };
    let (dec, kind) = match crate::import::sqlzip::open_stream(path) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("打开 SQL.ZIP 失败 {}: {e:#}", path.display());
            let _ = tx.send(Msg::Done {
                key,
                ck: Ckpt { offset: 0, rows: 0, size: task.size, mtime: task.mtime, done: false },
                errs: 1,
            });
            return;
        }
    };
    eprintln!("  🗜 流式解压解析（{}）：{}", kind, path.display());
    let mut reader = BufReader::with_capacity(8 << 20, dec);
    let mut splitter = SqlSplitter::new();
    let mut parser = SqlParser::new();
    let mut buf = vec![0u8; 8 << 20];
    let mut last_ck = Instant::now();
    let mut stopped = false;
    'outer: loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                eprintln!("SQL.ZIP 解压读取失败 {}: {e:#}", path.display());
                errs += 1;
                break;
            }
        };
        for stmt in splitter.push(&buf[..n]) {
            for r in parser.parse(&stmt) {
                rows += 1;
                batch.push(r);
                if batch.len() >= 4096 {
                    send(&mut batch);
                    if limit_on && limit.load(Ordering::Relaxed) == 0 {
                        stopped = true;
                        break 'outer;
                    }
                }
            }
        }
        if last_ck.elapsed() >= Duration::from_secs(ckpt_secs) {
            let _ = tx.send(Msg::Ckpt {
                key: key.clone(),
                ck: Ckpt { offset: 0, rows, size: task.size, mtime: task.mtime, done: false },
            });
            last_ck = Instant::now();
        }
    }
    if !stopped {
        if let Some(last) = splitter.finish() {
            for r in parser.parse(&last) {
                rows += 1;
                batch.push(r);
            }
        }
    }
    send(&mut batch);
    let done = !stopped && errs == 0;
    let _ = tx.send(Msg::Done {
        key,
        ck: Ckpt {
            offset: if done { task.size } else { 0 },
            rows,
            size: task.size,
            mtime: task.mtime,
            done,
        },
        errs,
    });
}

fn parse_file(
    task: &FileTask,
    opts: &IngestOpts,
    tx: &SyncSender<Msg>,
    limit: &Arc<AtomicU64>,
    ckpt_secs: u64,
    limit_on: bool,
) {
    let path = &task.path;
    let key = format!("ckpt:v{}:{}", crate::parse::PARSE_VERSION, path.display());
    match crate::import::route(path, opts.format) {
        crate::import::Route::Sheet => {
            parse_sheet_file(task, tx, ckpt_secs, limit, limit_on);
            return;
        }
        crate::import::Route::Ibd => {
            parse_ibd_file(task, tx, ckpt_secs, limit, limit_on);
            return;
        }
        crate::import::Route::Dmp => {
            eprintln!(
                "{} 是 Oracle DMP：请给 build/ingest 加 --only-dmp（会自动抽取为 TSV 再导入）",
                path.display()
            );
            return;
        }
        _ => {}
    }
    if crate::import::sqlzip::is_sql_zip_path(path) {
        parse_sql_zip_file(task, tx, ckpt_secs, limit, limit_on);
        return;
    }
    let fmt = if opts.format == Format::Auto && is_sql(path) { Format::Sql } else { opts.format };

    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("打开失败 {}: {e}", path.display());
            return;
        }
    };
    if task.start > 0 && f.seek(SeekFrom::Start(task.start)).is_err() {
        eprintln!("定位失败 {}（文件变了？从头重跑）", path.display());
        if f.seek(SeekFrom::Start(0)).is_err() {
            return;
        }
    }

    let mut rows = 0u64;
    let mut errs = 0u64;
    let mut consumed = task.start;
    let mut last_ck = Instant::now();
    let mut batch: Vec<RawRow> = Vec::with_capacity(4096);
    let mut send = |b: &mut Vec<RawRow>| {
        if !b.is_empty() {
            let v = std::mem::take(b);
            let _ = tx.send(Msg::Batch(v));
            *b = Vec::with_capacity(4096);
        }
    };
    let ck = |off: u64, rows: u64| Ckpt {
        offset: off,
        rows,
        size: task.size,
        mtime: task.mtime,
        done: off >= task.size,
    };
    let stop = |limit: &Arc<AtomicU64>| limit_on && limit.load(Ordering::Relaxed) == 0;

    // vCard / VCF：整文件流式解析（记录跨行，不能按字节切）
    let is_vcf = fmt == Format::Vcf
        || (fmt == Format::Auto
            && (crate::parse::vcf::ext_is_vcf(path) || crate::parse::vcf::head_is_vcf(path)));
    if is_vcf {
        let mut reader = BufReader::with_capacity(4 << 20, f);
        let mut vp = crate::parse::vcf::VcfParser::new();
        let mut raw: Vec<u8> = Vec::new();
        let mut ln: u32 = 0;
        loop {
            raw.clear();
            let n = match reader.read_until(b'\n', &mut raw) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => {
                    errs += 1;
                    break;
                }
            };
            consumed += n as u64;
            ln += 1;
            let s = decode_bytes(&raw);
            {
                let mut push = |r: RawRow| {
                    rows += 1;
                    batch.push(r);
                };
                vp.feed_line(&s, ln, &mut push);
            }
            if batch.len() >= 4096 {
                send(&mut batch);
                if stop(limit) {
                    break;
                }
            }
        }
        {
            let mut push = |r: RawRow| {
                rows += 1;
                batch.push(r);
            };
            vp.finish(&mut push);
        }
        send(&mut batch);
        let done = consumed >= task.size;
        let _ = tx.send(Msg::Done {
            key,
            ck: ck(if done { task.size } else { consumed }, rows),
            errs,
        });
        return;
    }

    match fmt {
        Format::Sql => {
            let mut reader = BufReader::with_capacity(8 << 20, f);
            let mut splitter = SqlSplitter::new();
            let mut parser = SqlParser::new();
            let mut buf = vec![0u8; 8 << 20];
            'outer: loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        eprintln!("读失败 {}: {e}", path.display());
                        errs += 1;
                        break;
                    }
                };
                consumed += n as u64;
                for stmt in splitter.push(&buf[..n]) {
                    for r in parser.parse(&stmt) {
                        rows += 1;
                        batch.push(r);
                        if batch.len() >= 4096 {
                            send(&mut batch);
                            if stop(limit) {
                                break 'outer;
                            }
                        }
                    }
                }
                if last_ck.elapsed() >= Duration::from_secs(ckpt_secs) {
                    // 只把「已完整切分」的字节算进度
                    let off = consumed.saturating_sub(splitter.pending_len() as u64);
                    let _ = tx.send(Msg::Ckpt { key: key.clone(), ck: ck(off, rows) });
                    last_ck = Instant::now();
                }
            }
            if let Some(last) = splitter.finish() {
                for r in parser.parse(&last) {
                    rows += 1;
                    batch.push(r);
                }
                consumed = consumed.max(task.size.min(consumed));
            }
        }
        Format::Regex => {
            let re = match &opts.pattern {
                Some(p) => match RegexParser::new(p) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("{e}");
                        return;
                    }
                },
                None => {
                    eprintln!("--format regex 需要同时给 --pattern");
                    return;
                }
            };
            let mut reader = BufReader::with_capacity(4 << 20, f);
            let mut buf: Vec<u8> = Vec::with_capacity(4096);
            loop {
                buf.clear();
                let n = match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => {
                        errs += 1;
                        break;
                    }
                };
                consumed += n as u64;
                let s = decode_bytes(&buf);
                if let Some(r) = re.parse_line(&s) {
                    rows += 1;
                    batch.push(r);
                    if batch.len() >= 4096 {
                        send(&mut batch);
                        if stop(limit) {
                            break;
                        }
                    }
                }
                if last_ck.elapsed() >= Duration::from_secs(ckpt_secs) {
                    let _ = tx.send(Msg::Ckpt { key: key.clone(), ck: ck(consumed, rows) });
                    last_ck = Instant::now();
                }
            }
        }
        _ => {
            let mut reader = BufReader::with_capacity(4 << 20, f);
            let mut delim = DelimParser::new(None);
            let mut buf: Vec<u8> = Vec::with_capacity(4096);

            // 文件级嗅探：抽最多 2000 行做「试解析」，谁成功的行多用谁。
            // 只看前 8 行的标签个数很容易被表头/备注行带偏，而判定会作用于整个文件，
            // 一旦选错，整份文件都按错的方式切，数据静默丢失。
            let mut use_labeled = fmt == Format::Labeled;
            if fmt == Format::Auto && task.start == 0 {
                let mut head_lines: Vec<String> = Vec::new();
                while head_lines.len() < 2000 {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            consumed += n as u64;
                            let s = decode_bytes(&buf);
                            if !s.trim().is_empty() {
                                head_lines.push(s);
                            }
                        }
                        Err(_) => break,
                    }
                }
                // 前 2000 行是要真正入库的；中段/尾段只参与判定，不能重复入库
                let head_count = head_lines.len();
                // 再取中段、尾段各 300 行投票：同一份文件前后段格式也可能不一样
                let after_head = consumed;
                if task.size > 4 << 20 {
                    for frac in [0.35f64, 0.70, 0.95] {
                        let off = (task.size as f64 * frac) as u64;
                        if off >= after_head
                            && reader.seek(std::io::SeekFrom::Start(off)).is_ok()
                        {
                            let mut take = 0;
                            while take < 300 {
                                buf.clear();
                                match reader.read_until(b'\n', &mut buf) {
                                    Ok(0) => break,
                                    Ok(_) => {
                                        let s = decode_bytes(&buf);
                                        if !s.trim().is_empty() {
                                            head_lines.push(s);
                                            take += 1;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                    }
                    let _ = reader.seek(std::io::SeekFrom::Start(after_head));
                }
                use_labeled = crate::parse::pick_labeled(&head_lines);
                let la = crate::parse::count_rows_labeled(&head_lines);
                let de = crate::parse::count_rows_delimited(&head_lines);
                println!(
                    "嗅探：{} → {}（样本 {} 行，标签式成 {} / 分隔符成 {}）",
                    path.display(),
                    if use_labeled { "标签式" } else { "分隔符" },
                    head_lines.len(),
                    la,
                    de
                );
                // 试解析用的是临时实例，正式解析要重新喂一遍，避免状态串味
                let mut d2 = DelimParser::new(None);
                for s in head_lines.iter().take(head_count) {
                    let mut got: Vec<crate::model::RawRow> = Vec::new();
                    if let Some(r) = d2.feed(s) {
                        got.push(r);
                    }
                    got.extend(d2.drain());
                    let picked: Vec<crate::model::RawRow> = if use_labeled {
                        match labeled::parse_line(s) {
                            Some(r) => vec![r],
                            None => got,
                        }
                    } else {
                        got
                    };
                    for r in picked {
                        rows += 1;
                        batch.push(r);
                        if batch.len() >= 4096 {
                            send(&mut batch);
                        }
                    }
                }
                delim = d2;
            } else if fmt == Format::Auto {
                // 续传：用断点后的几行重新判断一次类型（成本极低）
                buf.clear();
                let _ = reader.read_until(b'\n', &mut buf);
                if !buf.is_empty() {
                    consumed += buf.len() as u64;
                    let s = decode_bytes(&buf);
                    use_labeled = labeled::looks_labeled(&s);
                    let r = if use_labeled { labeled::parse_line(&s) } else { delim.feed(&s) };
                    if let Some(r) = r {
                        rows += 1;
                        batch.push(r);
                    }
                }
            }

            loop {
                buf.clear();
                let n = match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => {
                        errs += 1;
                        break;
                    }
                };
                consumed += n as u64;
                let s = decode_bytes(&buf);
                // 分隔符解析器有跨行状态，每行都要喂；标签式解析无状态，可以按行择优。
                let mut got: Vec<crate::model::RawRow> = Vec::new();
                if let Some(r) = delim.feed(&s) {
                    got.push(r);
                }
                got.extend(delim.drain());
                let l = labeled::parse_line(&s);
                let picked: Vec<crate::model::RawRow> = if use_labeled {
                    match l {
                        Some(r) => vec![r],
                        // 这一行不像标签式：退回分隔符结果，别整行丢掉
                        None => got,
                    }
                } else if !got.is_empty() {
                    got
                } else {
                    l.into_iter().collect()
                };
                if !picked.is_empty() {
                    rows += picked.len() as u64;
                    batch.extend(picked);
                }
                if batch.len() >= 4096 {
                    send(&mut batch);
                    if stop(limit) {
                        break;
                    }
                }
                if last_ck.elapsed() >= Duration::from_secs(ckpt_secs) {
                    let _ = tx.send(Msg::Ckpt { key: key.clone(), ck: ck(consumed, rows) });
                    last_ck = Instant::now();
                }
            }

            // 文件读完了：把分隔符解析器预热缓冲里剩余的行吐出来（小文件全靠这一步）
            for r in delim.finish() {
                rows += 1;
                batch.push(r);
            }
        }
    }
    send(&mut batch);

    let done = consumed >= task.size;
    let _ = tx.send(Msg::Done {
        key,
        ck: ck(if done { task.size } else { consumed }, rows),
        errs,
    });
}

/// ---------------- 写库 ----------------
///
/// 批量内用「驻留表（interner）」把字符串换成 u32 下标：
/// 一行的 7 个实体只做一次哈希 + 一次比较，边表里只存 (u32,u32)，
/// 避免每行几十次 String clone —— 这是导入速度的大头。

struct Interner {
    kinds: Vec<u8>,
    vals: Vec<String>,
    hits: Vec<u64>,
    map: std::collections::HashMap<(u8, u64), u32>,
}

impl Interner {
    fn with_capacity(n: usize) -> Self {
        Interner {
            kinds: Vec::with_capacity(n),
            vals: Vec::with_capacity(n),
            hits: Vec::with_capacity(n),
            map: std::collections::HashMap::with_capacity(n),
        }
    }

    #[inline]
    fn intern(&mut self, kind: u8, v: &str) -> u32 {
        let h = crate::store::fnv1a64(0xcbf29ce484222325, v.as_bytes());
        if let Some(&i) = self.map.get(&(kind, h)) {
            if self.vals[i as usize] == v {
                return i;
            }
        }
        let i = self.vals.len() as u32;
        self.vals.push(v.to_string());
        self.kinds.push(kind);
        self.hits.push(0);
        self.map.insert((kind, h), i);
        i
    }

    fn len(&self) -> usize {
        self.vals.len()
    }

    fn clear(&mut self) {
        self.kinds.clear();
        self.vals.clear();
        self.hits.clear();
        self.map.clear();
    }
}

struct Writer {
    db: Arc<redb::Database>,
    it: Interner,
    /// 每条记录包含的实体（驻留下标），扁平存放
    rec_off: Vec<u32>,
    rec_ids: Vec<u32>,
    rows_buf: u64,
    total_records: u64,
    flush_at: usize,
    created_total: u64,
    edges_total: u64,
    dups_total: u64,
    ckpts: HashMap<String, Ckpt>,
    offsets: HashMap<String, u64>,
    total_bytes: u64,
    started: Instant,
    last_report: Instant,
    last_flush: Instant,
    /// true = 普通批次提交不 fsync（Eventual），只有断点/收尾提交才 fsync
    eventual: bool,
}

impl Writer {
    fn new(db: Arc<redb::Database>, flush_at: usize, total_bytes: u64, eventual: bool) -> Self {
        Writer {
            db,
            it: Interner::with_capacity(1 << 16),
            rec_off: Vec::new(),
            rec_ids: Vec::new(),
            rows_buf: 0,
            total_records: 0,
            flush_at,
            created_total: 0,
            edges_total: 0,
            dups_total: 0,
            ckpts: HashMap::new(),
            offsets: HashMap::new(),
            total_bytes,
            started: Instant::now(),
            last_report: Instant::now(),
            last_flush: Instant::now(),
            eventual,
        }
    }

    fn bytes_done(&self) -> u64 {
        self.offsets.values().copied().sum()
    }

    fn add_rows(&mut self, rows: &[RawRow]) -> Result<()> {
        let mut idx: [u32; 24] = [0; 24];
        for row in rows {
            self.rows_buf += 1;
            self.total_records += 1;
            self.rec_off.push(self.rec_ids.len() as u32);
            let mut n = 0usize;
            for e in &row.ents {
                if n >= 24 {
                    break;
                }
                let i = self.it.intern(e.kind as u8, &e.key);
                if !idx[..n].contains(&i) {
                    idx[n] = i;
                    n += 1;
                }
            }
            for p in 0..n {
                self.rec_ids.push(idx[p]);
                self.it.hits[idx[p] as usize] += 1;
            }
        }
        if self.it.len() >= self.flush_at || self.last_flush.elapsed() >= Duration::from_secs(10) {
            let dur = if self.eventual {
                redb::Durability::Eventual
            } else {
                redb::Durability::Immediate
            };
            self.flush_with(dur)?;
        }
        Ok(())
    }

    fn report(&mut self) {
        if self.last_report.elapsed() < Duration::from_secs(5) {
            return;
        }
        let el = self.started.elapsed().as_secs_f64();
        let done = self.bytes_done() as f64 / 1e6;
        let rate = done / el.max(1e-3);
        let eta = if rate > 0.01 {
            ((self.total_bytes as f64 / 1e6) - done).max(0.0) / rate
        } else {
            0.0
        };
        if done < 1.0 {
            // 只处理表格时没有字节进度（xls/xlsx 是容器），按行数报速率，不瞎估 ETA
            eprintln!(
                "[{:>6.1}s] 记录 {} · 节点 {} · {:.0} 条/秒",
                el,
                fmt_num(self.total_records),
                fmt_num(self.created_total),
                self.total_records as f64 / el.max(1e-3)
            );
        } else {
            eprintln!(
                "[{:>6.1}s] 记录 {} · 节点 {} · {:.0} MB · {:.1} MB/s · 预计还需 {:.1} 分钟",
                el,
                fmt_num(self.total_records),
                fmt_num(self.created_total),
                done,
                rate,
                eta / 60.0
            );
        }
        self.last_report = Instant::now();
    }

    fn flush(&mut self) -> Result<(u64, u64)> {
        self.flush_with(redb::Durability::Immediate)
    }

    /// `Eventual` = 不 fsync，交给内核刷；断点那次必须用 Immediate，否则断点可能先落盘
    fn flush_with(&mut self, dur: redb::Durability) -> Result<(u64, u64)> {
        if self.it.len() == 0 && self.rec_off.is_empty() && self.ckpts.is_empty() {
            return Ok((self.created_total, self.edges_total));
        }
        let mut created = 0u64;
        let mut edges_new = 0u64;
        let mut dup_total = 0u64;

        // 关键：redb 是 B 树，随机键插入会把页面缓存打穿（写放大到 4KB/键）。
        // 所以这里把所有键**按哈希值排序后再读写**，让同一批按键顺序落页。
        let n = self.it.len();
        let mut h0: Vec<u64> = self
            .it
            .vals
            .iter()
            .enumerate()
            .map(|(i, v)| eid(self.it.kinds[i], 0, v))
            .collect();
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_unstable_by_key(|&i| h0[i as usize]);
        h0.clear();

        let mut ids: Vec<u64> = vec![0; n];
        let mut recs: HashMap<u64, NodeRec> = HashMap::with_capacity(n);
        let mut fresh: Vec<(u64, u8, String)> = Vec::new();

        let mut w = self.db.begin_write()?;
        w.set_durability(dur);
        {
            let mut nodes_t = w.open_table(NODES)?;
            let mut rec_t = w.open_table(REC)?;
            let mut fp_t = w.open_table(FP)?;
            let mut post_t = w.open_table(POST)?;
            let mut postm_t = w.open_table(POSTM)?;
            let mut vidx_t = w.open_table(VIDX)?;
            let mut meta_t = w.open_table(META)?;

            // 1) 解析 ID（含碰撞探测）：按 hash 顺序读，页命中率最高
            for &i in &order {
                let i = i as usize;
                let kind = self.it.kinds[i];
                let val = &self.it.vals[i];
                let mut found: Option<(u64, NodeRec)> = None;
                let mut free_id = None;
                for salt in 0..SALT_MAX {
                    let id = eid(kind, salt, val);
                    match nodes_t.get(id.to_be_bytes().as_slice())? {
                        None => {
                            free_id = Some(id);
                            break;
                        }
                        Some(g) => {
                            if let Some(r) = NodeRec::decode(g.value()) {
                                if r.value == *val && r.kind == kind {
                                    found = Some((id, r));
                                    break;
                                }
                            }
                        }
                    }
                }
                match found {
                    Some((id, _rec)) => {
                        // 已存在的实体不改写 NODES：hits 在查询期由 POSTM 现算。
                        // 这一条省掉「每批×每个实体一次随机页写」，导入越到后面收益越大。
                        ids[i] = id;
                    }
                    None => {
                        let id = free_id.unwrap_or_else(|| eid(kind, 0, val));
                        recs.insert(
                            id,
                            NodeRec {
                                kind,
                                hits: self.it.hits[i],
                                deg: [0; crate::model::KIND_COUNT],
                                value: val.clone(),
                            },
                        );
                        ids[i] = id;
                        created += 1;
                        fresh.push((id, kind, val.clone()));
                    }
                }
            }

            // 2) 前缀索引：按 (kind, value) 排序后写入。
            //    注意：这里不能拿 vidx_key() 的比较结果排序——那会为每次比较生成一个 String，
            //    几十万条新实体的排序就变成几百万次 malloc（实测占写线程 17% 的时间）。
            fresh.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.as_str().cmp(b.2.as_str())));
            let mut kind_cnt: [u64; crate::model::KIND_COUNT] = [0; crate::model::KIND_COUNT];
            for (id, kind, val) in &fresh {
                vidx_t.insert(vidx_key(*kind, val).as_str(), &id.to_be_bytes()[..])?;
                kind_cnt[*kind as usize] += 1;
            }
            for (k, c) in kind_cnt.iter().enumerate() {
                if *c == 0 {
                    continue;
                }
                let mk = format!("cnt:{}", Kind::from_u8(k as u8).as_str());
                let prev = meta_t
                    .get(mk.as_str())?
                    .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
                    .unwrap_or(0);
                meta_t.insert(mk.as_str(), &(prev + c).to_le_bytes()[..])?;
            }
            drop(fresh);

            // 3) 记录表：记录号 -> 实体列表（记录号连续，写入天然顺序）
            let base64 = meta_t
                .get("cnt:records")?
                .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
                .unwrap_or(0);
            if base64 > u32::MAX as u64 {
                anyhow::bail!("记录数超过 u32 上限（{}），需要扩展记录号位宽", base64);
            }
            let base = base64 as u32;
            let n_rows = self.rec_off.len();
            let mut rid = base;
            let mut dup = 0u64;
            let mut batch_fp: std::collections::HashSet<u64> =
                std::collections::HashSet::with_capacity(n_rows);
            let mut new_fps: Vec<u64> = Vec::with_capacity(n_rows);
            let mut links: Vec<(u64, u32)> = Vec::with_capacity(self.rec_ids.len());
            for i in 0..n_rows {
                let a = self.rec_off[i] as usize;
                let b = if i + 1 < n_rows { self.rec_off[i + 1] as usize } else { self.rec_ids.len() };
                // 记录内部实体按 ID 排序：既让指纹与字段顺序无关，也让编码更整齐
                let mut ids_here: Vec<u64> = Vec::with_capacity(b - a);
                for &k in &self.rec_ids[a..b] {
                    ids_here.push(ids[k as usize]);
                }
                ids_here.sort_unstable();

                // 幂等：同一条记录（同样的实体集合）只保留第一次。
                // 先用内存集合拦批内重复，再不落库、最后统一按指纹排序写入。
                let fp64 = crate::store::rec_fingerprint(&ids_here);
                if batch_fp.contains(&fp64) {
                    dup += 1;
                    continue;
                }
                if fp_t.get(fp64.to_be_bytes().as_slice())?.is_some() {
                    dup += 1;
                    continue;
                }
                batch_fp.insert(fp64);
                new_fps.push(fp64);

                for &eid in &ids_here {
                    links.push((eid, rid));
                }
                let cur = rid;
                rid += 1;
                rec_t.insert(cur.to_le_bytes().as_slice(), pack_ids(&ids_here).as_slice())?;
            }

            // 3b) 指纹统一落库（批内已用 HashSet 去重，直接顺序写；
            //     曾经试过先排序再写，实测没有收益却多一次 O(n log n)）
            for f in &new_fps {
                fp_t.insert(f.to_be_bytes().as_slice(), &[][..])?;
            }

            // 4) 倒排（分块追加）：只读改最后一块，热点实体不再整条重写
            links.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            let mut i = 0usize;
            while i < links.len() {
                let eid0 = links[i].0;
                let mut j = i;
                while j < links.len() && links[j].0 == eid0 {
                    j += 1;
                }
                let (mut chunk, mut fill) = match postm_t.get(eid0.to_be_bytes().as_slice())? {
                    Some(g) => {
                        let b = g.value();
                        (
                            u16::from_be_bytes([b[0], b[1]]),
                            u16::from_be_bytes([b[2], b[3]]) as usize,
                        )
                    }
                    None => (0u16, 0usize),
                };
                // 取出当前尾块
                let mut buf: Vec<u32> = if fill > 0 {
                    match post_t.get(post_chunk_key(eid0, chunk).as_slice())? {
                        Some(g) => unpack_recs(g.value()),
                        None => Vec::with_capacity(POST_CHUNK),
                    }
                } else {
                    Vec::with_capacity(POST_CHUNK)
                };
                for k in i..j {
                    let rid = links[k].1;
                    if buf.last() == Some(&rid) {
                        continue;
                    }
                    if fill >= POST_CHUNK {
                        post_t.insert(post_chunk_key(eid0, chunk).as_slice(), pack_recs(&buf).as_slice())?;
                        chunk = chunk.wrapping_add(1);
                        fill = 0;
                        buf.clear();
                    }
                    buf.push(rid);
                    fill += 1;
                }
                if fill > 0 {
                    post_t.insert(post_chunk_key(eid0, chunk).as_slice(), pack_recs(&buf).as_slice())?;
                    let mut m = [0u8; 4];
                    m[..2].copy_from_slice(&chunk.to_be_bytes());
                    m[2..].copy_from_slice(&(fill as u16).to_be_bytes());
                    postm_t.insert(eid0.to_be_bytes().as_slice(), &m[..])?;
                }
                edges_new += (j - i) as u64;
                i = j;
            }
            drop(links);

            // 4.5) 节点：按 ID 排序后顺序写入
            let mut nv: Vec<(u64, NodeRec)> = recs.into_iter().collect();
            nv.sort_unstable_by_key(|x| x.0);
            for (id, rec) in &nv {
                nodes_t.insert(id.to_be_bytes().as_slice(), rec.encode().as_slice())?;
            }
            drop(nv);

            // 5) 计数
            let prev_edges = meta_t
                .get("cnt:links")?
                .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
                .unwrap_or(0);
            meta_t.insert("cnt:links", &(prev_edges + edges_new).to_le_bytes()[..])?;
            let prev_rec = meta_t
                .get("cnt:records")?
                .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
                .unwrap_or(0);
            // 只累计真正落库（去重后）的记录数
            meta_t.insert("cnt:records", &(prev_rec + (rid - base) as u64).to_le_bytes()[..])?;
            let prev_dup = meta_t
                .get("cnt:dups")?
                .map(|g| u64::from_le_bytes(g.value()[..8].try_into().unwrap_or([0; 8])))
                .unwrap_or(0);
            meta_t.insert("cnt:dups", &(prev_dup + dup).to_le_bytes()[..])?;

            dup_total = dup;

            // 6) 断点与数据同事务提交：断点永远不跑到数据前面
            for (k, c) in self.ckpts.iter() {
                meta_t.insert(k.as_str(), &c.encode()[..])?;
                self.offsets.insert(k.clone(), c.offset);
            }
        }
        w.commit()?;

        self.created_total += created;
        self.edges_total += edges_new;
        self.dups_total += dup_total;
        self.it.clear();
        self.rec_off.clear();
        self.rec_ids.clear();
        self.rows_buf = 0;
        self.ckpts.clear();
        self.last_flush = Instant::now();
        self.report();
        Ok((self.created_total, self.edges_total))
    }
}
