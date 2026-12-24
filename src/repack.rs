//! 就地重压段的记录表：只换 refs 的容器，不动字典/倒排/记录号。
//!
//! 段里 80% 上下的字节是 `refs.dat`（一条源行一组 `[记录号增量][n][(类型, 实体号)×n]`）。
//! 它极其规整，deflate 能压到 2~3%；但段一旦封好就是只读的，`clean` 又只按原编码重写，
//! 所以老段想变压缩，需要单独走一遍「读 refs → 写 refs.blk」。
//!
//! 做法刻意保守：
//! - **段目录、段名、PARTS、CURRENT 全不动**，只替换 refs 三件（`refs.dat` ↔ `refs.blk`+`refs.bix`）。
//!   记录表内的偏移是"解压后逻辑偏移"，所以 `refs.idx` 一个字节都不用改。
//! - 新文件先写在段内 `.repack/` 里，落位顺序保证**任何时刻崩溃，读侧看到的一对都是自洽的**：
//!   升级（→deflate）先落 blk/bix、再改 manifest、最后删 refs.dat；
//!   还原（→raw）先落 refs.dat、再改 manifest、最后删 blk/bix。
//! - 原地替换时正在跑的 `serve` 还握着旧 `refs.dat` 的 fd，数据不变所以照常能读；
//!   但要**重启 serve**，空间才真正还给系统（macOS unlink 不释放仍被打开的 inode）。

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::parts;
use crate::seg::{self, RefBlockWriter, RefCodec, RefSeqReader};

pub struct RepackOpts {
    pub db: PathBuf,
    /// 只处理这些段目录名；空 = 全部已登记段
    pub parts: Vec<String>,
    /// 目标编码
    pub codec: RefCodec,
    /// 只算不写
    pub dry_run: bool,
    /// 并行段数（每段一条 zlib 流，内存几十 KB）
    pub jobs: usize,
    /// 只修 manifest 的 max_record（不换编码、不动数据文件）
    pub fix_max_rec: bool,
}

pub struct Stat {
    pub part: String,
    pub before: u64,
    pub after: u64,
    pub records: u64,
    pub skipped: bool,
    pub secs: f64,
}

fn refs_size(dir: &Path) -> u64 {
    ["refs.dat", seg::REFS_BLK, seg::REFS_BIX]
        .iter()
        .map(|f| fs::metadata(dir.join(f)).map(|m| m.len()).unwrap_or(0))
        .sum()
}

fn write_manifest(dir: &Path, mut man: serde_json::Value, codec: RefCodec) -> Result<()> {
    man["refs_codec"] = serde_json::Value::String(codec.as_str().to_string());
    let txt = serde_json::to_string_pretty(&man)?;
    let tmp = dir.join("manifest.json.repack-tmp");
    fs::write(&tmp, txt)?;
    fs::rename(&tmp, dir.join("manifest.json"))?;
    Ok(())
}

fn varint(b: &[u8], p: &mut usize) -> Option<u64> {
    let mut n = 0u64;
    let mut shift = 0u32;
    while *p < b.len() {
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
    None
}

/// 记录表真实的最后一个记录号：refs.idx 最后一个检查点给出「某组偏移 + 该组记录号」，
/// 从那里扫到文件尾（最多 1024 组）就够了，不用扫整段。
/// 早期几个大段的 manifest 把 max_record 写成了「记录数-1」，而记录号有空洞、
/// 真实最大值更大 —— 这个低估会让越界判断把尾部记录当非法，查询直接读不到。
fn true_max_rec(dir: &Path, codec: RefCodec) -> Result<Option<u64>> {
    let idx = fs::read(dir.join("refs.idx")).unwrap_or_default();
    if idx.is_empty() {
        return Ok(None);
    }
    if idx.len() % 16 != 0 {
        anyhow::bail!("refs.idx 长度不是 16 的整数倍，段可能损坏");
    }
    let c = idx.chunks_exact(16).last().unwrap();
    let off = u64::from_le_bytes(c[..8].try_into().unwrap());
    let rec0 = u64::from_le_bytes(c[8..].try_into().unwrap());

    let src = seg::RefSrc::open(dir, codec)?;
    let mut buf: Vec<u8> = Vec::new();
    let mut p = off;
    loop {
        let n = src.read_from(p, &mut buf, 1 << 16)?;
        if n == 0 {
            break;
        }
        p += n as u64;
    }

    let mut q = 0usize;
    let mut cur = rec0;
    let mut last = rec0;
    let mut first = true;
    while q < buf.len() {
        let start = q;
        let Some(d) = varint(&buf, &mut q) else { break };
        let Some(&n) = buf.get(q) else { break };
        q += 1;
        let mut ok = true;
        for _ in 0..n {
            if buf.get(q).is_none() {
                ok = false;
                break;
            }
            q += 1;
            if varint(&buf, &mut q).is_none() {
                ok = false;
                break;
            }
        }
        if !ok {
            q = start;
            break;
        }
        if !first {
            cur = cur.saturating_add(d);
        }
        first = false;
        last = cur;
    }
    Ok(Some(last))
}

/// 修 manifest 的 max_record（只改这一个字段，不动任何数据文件）
pub fn fix_max_rec(opts: &RepackOpts) -> Result<Vec<(String, u64, u64)>> {
    let _gate = parts::lock_build_gate(&opts.db, true)?;
    let mut list = parts::list_or_seed(&opts.db)?;
    if !opts.parts.is_empty() {
        let want: Vec<&str> = opts.parts.iter().map(|s| s.as_str()).collect();
        list.retain(|(_, d)| want.iter().any(|w| d.contains(w)));
    }
    let mut out = Vec::new();
    for (_, name) in list {
        let dir = opts.db.join(&name);
        let man_txt = match fs::read_to_string(dir.join("manifest.json")) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let mut man: serde_json::Value = serde_json::from_str(&man_txt)?;
        let codec = seg::ref_codec_of(&man);
        // 早期段的 manifest 里根本没有 max_record 这个字段，加载时按「记录数-1」兜底，
        // 于是记录号有空洞的段会把尾部记录判成越界。这里补的是**缺字段**的段。
        let old = man["max_record"].as_u64();
        let Some(real) = true_max_rec(&dir, codec)? else { continue };
        if let Some(o) = old {
            if real <= o {
                continue;
            }
        }
        println!(
            "  · {} max_record {} → {}",
            name,
            old.map(|v| v.to_string()).unwrap_or_else(|| "缺失（按记录数-1 兜底）".into()),
            real
        );
        if !opts.dry_run {
            man["max_record"] = serde_json::Value::from(real);
            let txt = serde_json::to_string_pretty(&man)?;
            let tmp = dir.join("manifest.json.maxrec-tmp");
            fs::write(&tmp, txt)?;
            fs::rename(&tmp, dir.join("manifest.json"))?;
        }
        out.push((name, old.unwrap_or(0), real));
    }
    Ok(out)
}

fn repack_one(dir: &Path, target: RefCodec, dry_run: bool) -> Result<Stat> {
    let t0 = Instant::now();
    let man_txt = fs::read_to_string(dir.join("manifest.json"))
        .with_context(|| format!("读不到 {}", dir.join("manifest.json").display()))?;
    let man: serde_json::Value = serde_json::from_str(&man_txt)?;
    let cur = seg::ref_codec_of(&man);
    let before = refs_size(dir);
    let name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    if cur == target {
        return Ok(Stat { part: name, before, after: before, records: 0, skipped: true, secs: 0.0 });
    }

    if dry_run {
        // 干跑：按当前段实测的压缩比估算（规整段 3% 上下，这里给 5% 保守值）
        let est = (before as f64 * 0.05) as u64;
        return Ok(Stat { part: name, before, after: est, records: 0, skipped: false, secs: 0.0 });
    }

    let tmp = dir.join(".repack");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;

    let mut r = RefSeqReader::open(dir, cur)?;
    let mut w = RefBlockWriter::create(&tmp, target)?;
    let mut rec = Vec::with_capacity(64);
    let mut n = 0u64;
    loop {
        rec.clear();
        if !r.record_raw_into(&mut rec)? {
            break;
        }
        w.record(&rec)?;
        n += 1;
    }
    w.finish()?;

    match target {
        RefCodec::Deflate => {
            fs::rename(tmp.join(seg::REFS_BLK), dir.join(seg::REFS_BLK))?;
            fs::rename(tmp.join(seg::REFS_BIX), dir.join(seg::REFS_BIX))?;
            write_manifest(dir, man, target)?;
            let _ = fs::remove_file(dir.join("refs.dat"));
        }
        RefCodec::Raw => {
            fs::rename(tmp.join("refs.dat"), dir.join("refs.dat"))?;
            write_manifest(dir, man, target)?;
            let _ = fs::remove_file(dir.join(seg::REFS_BLK));
            let _ = fs::remove_file(dir.join(seg::REFS_BIX));
        }
    }
    let _ = fs::remove_dir_all(&tmp);

    Ok(Stat {
        part: name,
        before,
        after: refs_size(dir),
        records: n,
        skipped: false,
        secs: t0.elapsed().as_secs_f64(),
    })
}

pub fn run(opts: &RepackOpts) -> Result<Vec<Stat>> {
    if !opts.db.is_dir() {
        anyhow::bail!("{} 不是库目录", opts.db.display());
    }
    if opts.fix_max_rec {
        // 只修 max_record：不碰数据文件，几毫秒一段
        let fixed = fix_max_rec(opts)?;
        if fixed.is_empty() {
            println!("所有段的 max_record 都与记录表一致，无需修改");
        } else {
            println!(
                "\n{} max_record 已修：{} 段{}",
                if opts.dry_run { "可修" } else { "修好" },
                fixed.len(),
                if opts.dry_run { "（干跑，没落盘）" } else { "。重启 serve 后生效" }
            );
        }
        return Ok(Vec::new());
    }

    // 独占 build 总闸：repack 期间不允许别处再往库里封段
    let _gate = parts::lock_build_gate(&opts.db, true)?;

    let mut list = parts::list_or_seed(&opts.db)?;
    if !opts.parts.is_empty() {
        let want: Vec<&str> = opts.parts.iter().map(|s| s.as_str()).collect();
        list.retain(|(_, d)| want.iter().any(|w| d.contains(w)));
    }
    if list.is_empty() {
        anyhow::bail!("{} 下没有可处理的段", opts.db.display());
    }

    let dirs: Vec<PathBuf> = list.iter().map(|(_, d)| opts.db.join(d)).collect();
    let target = opts.codec;
    let dry = opts.dry_run;
    let jobs = opts.jobs.max(1).min(dirs.len());

    // 先按段大小从大到小排：大段先吃 CPU，尾部的碎段用来抹平收尾
    let mut order: Vec<(u64, usize)> = dirs
        .iter()
        .enumerate()
        .map(|(i, d)| (refs_size(d), i))
        .collect();
    order.sort_by(|a, b| b.0.cmp(&a.0));

    let queue = Mutex::new(order.into_iter().map(|(_, i)| i).collect::<Vec<_>>());
    let out: Mutex<Vec<(usize, Stat)>> = Mutex::new(Vec::new());
    let done_bytes = AtomicU64::new(0);
    let total_bytes: u64 = dirs.iter().map(|d| refs_size(d)).sum();

    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| loop {
                let idx = { queue.lock().unwrap().pop() };
                let Some(i) = idx else { break };
                let d = &dirs[i];
                match repack_one(d, target, dry) {
                    Ok(st) => {
                        done_bytes.fetch_add(st.before, Ordering::Relaxed);
                        let d1 = done_bytes.load(Ordering::Relaxed);
                        let pct = if total_bytes > 0 { d1 as f64 * 100.0 / total_bytes as f64 } else { 100.0 };
                        if st.skipped {
                            println!("  · {} 已经是 {}，跳过", st.part, target.as_str());
                        } else if dry {
                            println!(
                                "  · {} 记录表 {:.2} GB → 约 {:.2} GB（干跑）",
                                st.part,
                                st.before as f64 / 1e9,
                                st.after as f64 / 1e9
                            );
                        } else {
                            println!(
                                "  ✓ {} 记录表 {:.2} GB → {:.3} GB（{:.1}%，{} 条，{:.0}s）· 总进度 {:.0}%",
                                st.part,
                                st.before as f64 / 1e9,
                                st.after as f64 / 1e9,
                                if st.before > 0 { st.after as f64 * 100.0 / st.before as f64 } else { 0.0 },
                                st.records,
                                st.secs,
                                pct
                            );
                        }
                        out.lock().unwrap().push((i, st));
                    }
                    Err(e) => {
                        eprintln!("  ✗ {} 失败：{e:#}", d.display());
                    }
                }
            });
        }
    });

    let mut v = out.into_inner().unwrap();
    v.sort_by_key(|(i, _)| *i);
    Ok(v.into_iter().map(|(_, s)| s).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pii-repack-test-{name}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn build_raw(db: &Path, input: &Path) {
        let opts = seg::BuildOpts {
            dir: db.to_path_buf(),
            inputs: vec![input.to_path_buf()],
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
            refs_codec: RefCodec::Raw,
        };
        seg::build(&opts).unwrap();
    }

    fn seg_dir(db: &Path) -> PathBuf {
        db.join(fs::read_to_string(db.join("CURRENT")).unwrap().trim())
    }

    fn refs_whole(dir: &Path, codec: RefCodec) -> Vec<u8> {
        let mut r = RefSeqReader::open(dir, codec).unwrap();
        let mut out = Vec::new();
        while let Some(b) = r.u8().unwrap() {
            out.push(b);
        }
        out
    }

    #[test]
    fn repack_roundtrip_keeps_refs_bytes_and_queries() {
        // raw 段 → repack 成 deflate → 再 repack 回 raw：记录表字节必须一路不变，
        // 段名/PARTS/CURRENT 也不许动（否则 serve 的 2 秒热加载会对不上）
        let d = tmp("roundtrip");
        let p = d.join("x.txt");
        let mut s = String::new();
        for i in 0..1500u32 {
            s.push_str(&format!(
                "张{}|5101041990{:06}|137{:08}|四川省成都市示例路{}号\n",
                i, i, i, i
            ));
        }
        fs::write(&p, s).unwrap();
        let db = d.join("db");
        build_raw(&db, &p);

        let cur_before = fs::read_to_string(db.join("CURRENT")).unwrap();
        let parts_before = fs::read(db.join("PARTS")).ok();
        let dir = seg_dir(&db);
        let want = refs_whole(&dir, RefCodec::Raw);
        assert!(!want.is_empty());

        let run = |codec: RefCodec| {
            let st = run(&RepackOpts {
                db: db.clone(),
                parts: Vec::new(),
                codec,
                dry_run: false,
                jobs: 2,
                fix_max_rec: false,
            })
            .unwrap();
            assert_eq!(st.len(), 1);
            assert!(!st[0].skipped);
        };

        run(RefCodec::Deflate);
        assert!(!dir.join("refs.dat").exists(), "压完还留着明文 refs.dat");
        assert_eq!(refs_whole(&dir, RefCodec::Deflate), want, "压完记录表内容变了");
        let man: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(man["refs_codec"], "deflate");
        assert_eq!(man["records"], 1500);

        run(RefCodec::Raw);
        assert!(!dir.join(seg::REFS_BLK).exists(), "还原完还留着 refs.blk");
        assert_eq!(refs_whole(&dir, RefCodec::Raw), want, "还原后记录表内容变了");

        assert_eq!(fs::read_to_string(db.join("CURRENT")).unwrap(), cur_before, "repack 不该换段");
        assert_eq!(fs::read(db.join("PARTS")).ok(), parts_before, "repack 不该动段清单");

        // 已经是对齐编码时直接跳过（不走重写）
        let st = super::run(&RepackOpts {
            db: db.clone(),
            parts: Vec::new(),
            codec: RefCodec::Raw,
            dry_run: false,
            jobs: 1,
            fix_max_rec: false,
        })
        .unwrap();
        assert_eq!(st.len(), 1);
        assert!(st[0].skipped, "已经是 raw，应跳过而不是重写");

        // 查得到东西（def 段跑过一轮后又还原，段仍可用）
        let g = seg::SegDb::open(&db).unwrap();
        assert_eq!(g.records, 1500);
        let (pid, _) = g.find_exact(Kind::Phone, "13700000007").unwrap().unwrap();
        assert_eq!(g.postings_of(pid).unwrap(), vec![7]);
    }
}
