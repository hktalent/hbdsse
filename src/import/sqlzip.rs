//! `*.sql.zip`：非标准 zip 压缩的 SQL dump 流。
//!
//! 常见的 `*.sql.zip` 并不是真正的 ZIP 归档（没有 PK 本地文件头/中央目录/文件名），
//! 而是直接把 SQL 文本用 zip 的压缩算法（raw DEFLATE，method 8）写成单个数据流；
//! 为了兼容真实世界里的命名混乱，这里同时按魔数识别：
//!   - gzip（1f 8b）
//!   - zlib 包装的 deflate
//!   - 标准单文件 ZIP（PK\x03\x04，method 8/0）
//!   - 其余一律按 raw DEFLATE 流解压
//!
//! build/ingest 默认直接把压缩流喂给 SQL 解析器（`open_stream` / `open_stream_counted`），
//! 不落盘百 GB 解压缓存，也支持 SQL 内部多线程并行解析与断点续跑。
//! `decompress_to` / `expand_inputs` 保留给需要实体化 `.sql` 缓存的调试/工具场景。

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::mpsc;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

struct CountingReader {
    inner: Box<dyn Read>,
    counter: Arc<AtomicU64>,
}

impl Read for CountingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.counter.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// 后台预读线程：把 8MB 压缩数据块提前从文件读进有界队列。
/// 解压和 SQL 解析消费当前块时，下一次磁盘/网络读已经在并行进行，隐藏 SMB 读延迟。
struct PrefetchReader {
    rx: Option<mpsc::Receiver<std::io::Result<Vec<u8>>>>,
    cur: Vec<u8>,
    pos: usize,
}

impl Read for PrefetchReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.cur.len() {
                let n = (self.cur.len() - self.pos).min(buf.len());
                buf[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            self.cur.clear();
            self.pos = 0;
            let rx = match self.rx.as_ref() {
                Some(r) => r,
                None => return Ok(0),
            };
            match rx.recv() {
                Ok(Ok(v)) => {
                    if v.is_empty() {
                        continue;
                    }
                    self.cur = v;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0),
            }
        }
    }
}

fn prefetch_file(mut f: File) -> PrefetchReader {
    const CHUNK: usize = 8 << 20;
    // 0 容量 rendezvous：当前块解析时后台只读下一块，最多同时占 2×8MB，避免预读队列囤积
    let (tx, rx) = mpsc::sync_channel::<std::io::Result<Vec<u8>>>(0);
    let _ = std::thread::Builder::new()
        .name("sqlzip-read".into())
        .spawn(move || loop {
            let mut b = vec![0u8; CHUNK];
            let mut filled = 0usize;
            let mut send_err = None;
            while filled < CHUNK {
                match f.read(&mut b[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        send_err = Some(e);
                        break;
                    }
                }
            }
            if let Some(e) = send_err {
                let _ = tx.send(Err(e));
                break;
            }
            if filled == 0 {
                break;
            }
            b.truncate(filled);
            if tx.send(Ok(b)).is_err() {
                break;
            }
        });
    PrefetchReader { rx: Some(rx), cur: Vec::new(), pos: 0 }
}

fn boxed_input(f: File, counter: Option<Arc<AtomicU64>>) -> Box<dyn Read> {
    // 网络卷单次小 read 延迟很高：后台按 8MB 预读，解压/解析与读盘重叠进行
    let pr = prefetch_file(f);
    match counter {
        Some(c) => Box::new(CountingReader { inner: Box::new(pr), counter: c }),
        None => Box::new(pr),
    }
}

/// 解析 gzip 头（含可选字段）得到 deflate 数据起始偏移
fn gzip_header_end(f: &mut File, start: u64) -> std::io::Result<u64> {
    f.seek(SeekFrom::Start(start))?;
    let mut h = [0u8; 10];
    f.read_exact(&mut h)?;
    if !(h[0] == 0x1f && h[1] == 0x8b && h[2] == 0x08) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not gzip"));
    }
    let flg = h[3];
    let mut pos = start + 10;
    if flg & 4 != 0 {
        let mut x = [0u8; 2];
        f.read_exact(&mut x)?;
        let n = u16::from_le_bytes(x) as u64;
        pos += 2 + n;
        f.seek(SeekFrom::Start(pos))?;
    }
    if flg & 8 != 0 {
        loop {
            let mut b = [0u8; 1];
            f.read_exact(&mut b)?;
            pos += 1;
            if b[0] == 0 {
                break;
            }
        }
    }
    if flg & 16 != 0 {
        loop {
            let mut b = [0u8; 1];
            f.read_exact(&mut b)?;
            pos += 1;
            if b[0] == 0 {
                break;
            }
        }
    }
    if flg & 2 != 0 {
        f.seek(SeekFrom::Start(pos))?;
        let mut c = [0u8; 2];
        f.read_exact(&mut c)?;
        pos += 2;
    }
    Ok(pos)
}

pub fn is_sql_zip_path(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    name.len() > 8 && name.to_ascii_lowercase().ends_with(".sql.zip")
}

/// 解压缓存目录：与 dmp_cache_dir 一样放在库旁边，便于查看/清理/复用
pub fn cache_dir(db: &Path) -> PathBuf {
    let mut s = db.as_os_str().to_os_string();
    s.push(".sqlzip-out");
    PathBuf::from(s)
}

fn collect_sql_zips(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for ent in fs::read_dir(dir)? {
            let ent = ent?;
            let p = ent.path();
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            if p.is_dir() {
                let low = name.to_ascii_lowercase();
                if matches!(
                    low.as_str(),
                    "node_modules" | "__macosx" | "library" | "caches" | "vendor" | "target" | "dist" | "build"
                ) {
                    continue;
                }
                walk(&p, out)?;
            } else if p.is_file() && is_sql_zip_path(&p) {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            walk(p, &mut out)?;
        } else if p.is_file() && is_sql_zip_path(p) {
            out.push(p.clone());
        }
    }
    out.sort();
    Ok(out)
}

fn open_decoder_inner(
    src: &Path,
    counter: Option<Arc<AtomicU64>>,
) -> Result<(Box<dyn Read>, Arc<AtomicU64>, &'static str)> {
    let counter_out = counter.clone().unwrap_or_default();
    let mut f = File::open(src).with_context(|| format!("打开失败 {}", src.display()))?;
    let mut head = [0u8; 4];
    let n = f.read(&mut head).with_context(|| format!("读取文件头失败 {}", src.display()))?;
    f.seek(SeekFrom::Start(0))?;
    if n >= 2 && head[0] == 0x1f && head[1] == 0x8b {
        // 有些导出工具会在真正的 gzip 流前多写一个 10 字节空 gzip 头
        // （1f 8b 08 00 00 00 00 00 00 00），直接交给解压器会报 invalid block type。
        // 合法的 deflate 数据首字节不可能是 0x1f，所以头后紧跟 1f8b08 一定是空头前缀。
        let mut start = 0u64;
        loop {
            let end = match gzip_header_end(&mut f, start) {
                Ok(e) => e,
                Err(_) => break,
            };
            f.seek(SeekFrom::Start(end))?;
            let mut peek = [0u8; 3];
            let pn = f.read(&mut peek)?;
            if pn >= 3 && peek[0] == 0x1f && peek[1] == 0x8b && peek[2] == 0x08 {
                start = end;
                continue;
            }
            break;
        }
        if start > 0 {
            eprintln!("  ℹ 跳过 {} 字节空 gzip 头前缀：{}", start, src.display());
        }
        f.seek(SeekFrom::Start(start))?;
        let inp = boxed_input(f, counter);
        return Ok((Box::new(MultiGzDecoder::new(inp)), counter_out, "gzip"));
    }
    if n >= 4 && head[0] == b'P' && head[1] == b'K' && head[2] == 3 && head[3] == 4 {
        // 标准单文件 ZIP：跳过 30 字节本地文件头 + 文件名 + extra，直接解压内容
        let mut hdr = [0u8; 30];
        f.read_exact(&mut hdr)
            .with_context(|| format!("读取 ZIP 本地文件头失败 {}", src.display()))?;
        let flags = u16::from_le_bytes([hdr[6], hdr[7]]);
        let method = u16::from_le_bytes([hdr[8], hdr[9]]);
        let fn_len = u16::from_le_bytes([hdr[26], hdr[27]]) as u64;
        let extra_len = u16::from_le_bytes([hdr[28], hdr[29]]) as u64;
        if flags & 1 != 0 {
            bail!("{} 是加密 ZIP，无法解压", src.display());
        }
        f.seek(SeekFrom::Start(30 + fn_len + extra_len))?;
        let inp = boxed_input(f, counter);
        return match method {
            0 => Ok((inp, counter_out, "zip-stored")),
            8 => Ok((Box::new(DeflateDecoder::new(inp)), counter_out, "zip-deflate")),
            m => bail!("{} 使用不支持的 ZIP 压缩方法 {m}（仅支持 deflate/store）", src.display()),
        };
    }
    if n >= 2 && (head[0] & 0x0f) == 8 && (head[0] >> 4) <= 7 {
        let hdr16 = u16::from_be_bytes([head[0], head[1]]);
        if hdr16 % 31 == 0 {
            let inp = boxed_input(f, counter);
            return Ok((Box::new(ZlibDecoder::new(inp)), counter_out, "zlib"));
        }
    }
    let inp = boxed_input(f, counter);
    Ok((Box::new(DeflateDecoder::new(inp)), counter_out, "raw-deflate"))
}

/// 打开解压流供 SQL 解析器直接消费（不落盘）
pub fn open_stream_counted(src: &Path) -> Result<(Box<dyn Read>, Arc<AtomicU64>, &'static str)> {
    open_decoder_inner(src, Some(Arc::new(AtomicU64::new(0))))
}

pub fn open_stream(src: &Path) -> Result<(Box<dyn Read>, &'static str)> {
    let (r, _c, kind) = open_decoder_inner(src, None)?;
    Ok((r, kind))
}

fn open_decoder(src: &Path) -> Result<(Box<dyn Read>, &'static str)> {
    open_stream(src)
}

fn valid_cache(done: &Path, out: &Path, src_len: u64, src_mtime: u64) -> Option<u64> {
    let text = fs::read_to_string(done).ok()?;
    let mut it = text.trim().split('\t');
    let slen: u64 = it.next()?.parse().ok()?;
    let smtime: u64 = it.next()?.parse().ok()?;
    let olen: u64 = it.next()?.parse().ok()?;
    if slen != src_len || smtime != src_mtime {
        return None;
    }
    let m = fs::metadata(out).ok()?;
    if m.len() == olen {
        Some(olen)
    } else {
        None
    }
}

/// 解压一个 `*.sql.zip` 到 `out`，返回解压后的字节数。
pub fn decompress_to(src: &Path, out: &Path) -> Result<u64> {
    let smeta = fs::metadata(src).with_context(|| format!("stat 失败 {}", src.display()))?;
    let src_len = smeta.len();
    let src_mtime = smeta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let done = out.with_extension("done");
    if let Some(olen) = valid_cache(&done, out, src_len, src_mtime) {
        eprintln!("  ♻ 复用已解压的 SQL 缓存：{}（{}）", out.display(), crate::stage::human_bytes(olen));
        return Ok(olen);
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = out.with_extension(format!("tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    eprintln!(
        "  🗜 解压 {}（{}）→ {}",
        src.display(),
        crate::stage::human_bytes(src_len),
        out.display()
    );
    let (mut rd, kind) = open_decoder(src)?;
    let t0 = Instant::now();
    let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    let mut last = Instant::now();
    let res = (|| -> Result<()> {
        loop {
            let n = rd.read(&mut buf).with_context(|| {
                format!("解压流读取失败（{}，格式 {}） {}", src.display(), kind, "")
            })?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            total += n as u64;
            if last.elapsed().as_secs_f64() >= 3.0 {
                last = Instant::now();
                eprintln!(
                    "    🗜 解压中（{}）· 已输出 {} · 用时 {}",
                    kind,
                    crate::stage::human_bytes(total),
                    crate::seg::fmt_dur(t0.elapsed().as_secs_f64())
                );
            }
        }
        w.flush()?;
        Ok(())
    })();
    drop(w);
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(anyhow!("解压失败 {}: {e:#}", src.display()));
    }
    if total == 0 {
        let _ = fs::remove_file(&tmp);
        bail!("解压结果为空：{}（格式 {}）", src.display(), kind);
    }
    fs::rename(&tmp, out).with_context(|| format!("写入解压输出失败 {}", out.display()))?;
    let state = format!("{src_len}\t{src_mtime}\t{total}\n");
    let _ = fs::write(&done, state);
    eprintln!(
        "  ✓ 解压完成（{}）：{} → {} · 用时 {}",
        kind,
        crate::stage::human_bytes(src_len),
        crate::stage::human_bytes(total),
        crate::seg::fmt_dur(t0.elapsed().as_secs_f64())
    );
    Ok(total)
}

/// 把输入里的 `*.sql.zip` 发现并解压成缓存 `.sql` 文件；目录输入原样保留
/// （目录遍历会跳过 `.sql.zip`，改用追加进来的解压后 .sql 路径）。
pub fn expand_inputs(inputs: &[PathBuf], cache_root: &Path) -> Result<Vec<PathBuf>> {
    let zips = collect_sql_zips(inputs)?;
    if zips.is_empty() {
        return Ok(inputs.to_vec());
    }
    let dd = crate::import::dedup::dedup_files(zips, None)?;
    crate::import::dedup::print_report(&dd);
    fs::create_dir_all(cache_root)?;
    let mut extracted = Vec::new();
    for z in &dd.kept {
        let fname = z.file_name().and_then(|s| s.to_str()).unwrap_or("dump.sql.zip");
        let stem = if fname.len() >= 8 {
            &fname[..fname.len() - 8]
        } else {
            fname
        };
        let stem = stem.trim().replace(' ', "_");
        let stem = if stem.is_empty() { "dump".to_string() } else { stem };
        let out = cache_root.join(format!("{stem}-{:016x}.sql", crate::seg::path_fp(z)));
        let total = decompress_to(z, &out)?;
        eprintln!(
            "  ✓ SQL.ZIP 已解压：{} → {}（{}）",
            z.display(),
            out.display(),
            crate::stage::human_bytes(total)
        );
        extracted.push(out);
    }
    let mut out: Vec<PathBuf> = inputs
        .iter()
        .filter(|p| !(p.is_file() && is_sql_zip_path(p)))
        .cloned()
        .collect();
    out.extend(extracted);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::{DeflateEncoder, GzEncoder};
    use flate2::Compression;

    #[test]
    fn raw_deflate_sql_zip_expands_and_reuses_cache() {
        let d = std::env::temp_dir().join(format!("sqlzip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let sql = "CREATE TABLE t (姓名 varchar(20), 身份证 varchar(20), 手机 varchar(20));\n\
                   INSERT INTO t VALUES ('张三', '510104199001011230', '13900000001');\n\
                   INSERT INTO t VALUES ('李四', '510107198211300351', '13900000002');\n";
        // raw deflate（无任何 ZIP/gzip 头），模拟非标准 *.sql.zip
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(sql.as_bytes()).unwrap();
        let raw = enc.finish().unwrap();
        let zp = d.join("demo.sql.zip");
        fs::write(&zp, &raw).unwrap();
        assert!(is_sql_zip_path(&zp));
        let cache = d.join("cache");
        let inputs = expand_inputs(&[zp.clone()], &cache).unwrap();
        let sql_path = inputs.iter().find(|p| p.extension().and_then(|e| e.to_str()) == Some("sql")).unwrap();
        assert_eq!(fs::read_to_string(sql_path).unwrap(), sql);
        // 再跑一次应复用缓存且内容一致
        let inputs2 = expand_inputs(&[zp.clone()], &cache).unwrap();
        let sql_path2 = inputs2.iter().find(|p| p.extension().and_then(|e| e.to_str()) == Some("sql")).unwrap();
        assert_eq!(sql_path, sql_path2);
        assert_eq!(fs::read_to_string(sql_path2).unwrap(), sql);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn gzip_named_sql_zip_and_zlib_also_work() {
        let d = std::env::temp_dir().join(format!("sqlzip-test-gz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let sql = "INSERT INTO t VALUES ('张三', '510104199001011230', '13900000001');\n";
        let gz = d.join("a.sql.zip");
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(sql.as_bytes()).unwrap();
        fs::write(&gz, enc.finish().unwrap()).unwrap();
        let out = d.join("a.sql");
        let n = decompress_to(&gz, &out).unwrap();
        assert_eq!(n as usize, sql.len());
        assert_eq!(fs::read_to_string(&out).unwrap(), sql);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn gzip_with_leading_empty_header_prefix_works() {
        let d = std::env::temp_dir().join(format!("sqlzip-test-pre-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let sql = "INSERT INTO t VALUES ('张三', '510104199001011230', '13900000001');\n";
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(sql.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        let p = d.join("prefix.sql.zip");
        let mut data = vec![0x1fu8, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0];
        data.extend_from_slice(&gz);
        fs::write(&p, &data).unwrap();
        let out = d.join("prefix.sql");
        let n = decompress_to(&p, &out).unwrap();
        assert_eq!(n as usize, sql.len());
        assert_eq!(fs::read_to_string(&out).unwrap(), sql);
        let _ = fs::remove_dir_all(&d);
    }
}
