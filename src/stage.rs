//! 把网络卷上的输入搬到本地盘再解析 —— 按文件流水线做，不是一次性全搬。
//!
//! `/Volumes/...` 下的共享目录、SMB/AFP 挂载，读大文件时的随机小读（每次 4 KB）要过网络，
//! 解析器又是"边读边切行"的形态，于是吞吐被 RTT 拖到几 MB/s。整份顺序拷到本地 SSD，
//! 拷贝是顺序大块读（内核会预读），随后解析读本地盘，通常快一个数量级。
//!
//! 设计要点：
//! - **判定按单个文件**：只有单个文件超过 [`SINGLE_MAX_BYTES`] 才不搬（几百 GB 的单文件搬不动），
//!   不再按整个目录总量一刀切 —— 处理本来就是逐个文件进行的。
//! - **流水线**：拷贝线程提前搬若干个文件，解析线程搬好一个就开工，拷贝和处理重叠进行。
//! - **磁盘占用有界**：同时最多有 [`AHEAD`] 个文件躺在本地盘，处理完立刻删。

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// 单个文件的暂存上限：超过它就不再搬（几百 GB 的单文件搬到本地通常也放不下）
pub const SINGLE_MAX_BYTES: u64 = 500 * 1024 * 1024 * 1024;
/// 预读几个文件（= 流水线深度，也是本地盘的占用上限）
pub const AHEAD: usize = 4;
const BUF: usize = 8 << 20;

/// 这个路径是不是挂在网络/外置卷上（macOS 的 `/Volumes/xxx`）
pub fn is_volume_path(p: &Path) -> bool {
    p.starts_with("/Volumes") || p.starts_with("/mnt") || p.starts_with("/media")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StageMode {
    Auto,
    On,
    Off,
}

impl StageMode {
    pub fn parse(s: &str) -> Option<StageMode> {
        match s {
            "auto" => Some(StageMode::Auto),
            "on" | "yes" | "true" | "1" => Some(StageMode::On),
            "off" | "no" | "false" | "0" => Some(StageMode::Off),
            _ => None,
        }
    }
}

/// 暂存目录的 RAII 守卫：不管 build 成功还是失败，退出时都清掉。
pub struct StageDir {
    pub dir: PathBuf,
}

impl StageDir {
    pub fn new(custom: Option<&Path>) -> Result<Self> {
        // 每个 StageDir 实例独立子目录：同一进程多线程或不同进程并发 build 不互相覆盖暂存文件
        static STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tag = format!("{}-{}", std::process::id(), seq);
        let dir = match custom {
            Some(d) => d.join(format!("pii-graph-stage-{tag}")),
            None => std::env::temp_dir().join(format!("pii-graph-stage-{tag}")),
        };
        fs::create_dir_all(&dir).with_context(|| format!("无法创建暂存目录 {}", dir.display()))?;
        cleanup_stale(&dir);
        Ok(StageDir { dir })
    }

    /// 第 idx 个输入在本地的落地名（带序号避免重名；顺序与输入一致）
    pub fn path_for(&self, idx: usize, src: &Path) -> PathBuf {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "input.bin".to_string());
        self.dir.join(format!("{idx:04}-{name}"))
    }
}

impl Drop for StageDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// 清掉别的进程留下的暂存目录：只有在「里面所有文件都超过 12 小时没被写过」时才删。
/// 正在拷贝的文件 mtime 每秒都在变，所以不会误删并发运行中的目录。
/// 被 kill -9 的运行来不及走 Drop，那些副本（可能有几十 GB）就靠这里回收。
fn cleanup_stale(mine: &Path) {
    const STALE_SECS: u64 = 12 * 3600;
    let base = std::env::temp_dir();
    let Ok(rd) = fs::read_dir(&base) else { return };
    let now = std::time::SystemTime::now();
    for e in rd.flatten() {
        let p = e.path();
        if p == mine || !p.is_dir() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
        if !name.starts_with("pii-graph-stage-") {
            continue;
        }
        let mut newest = 0u64;
        let mut freed = 0u64;
        let mut fresh = false;
        if let Ok(inside) = fs::read_dir(&p) {
            for f in inside.flatten() {
                let Ok(m) = f.metadata() else { continue };
                freed += m.len();
                let ts = m
                    .modified()
                    .ok()
                    .and_then(|t| now.duration_since(t).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                newest = newest.max(ts);
                if ts < STALE_SECS {
                    fresh = true;
                    break;
                }
            }
        }
        if !fresh && newest >= STALE_SECS {
            if fs::remove_dir_all(&p).is_ok() {
                eprintln!("  暂存：回收上次被中断的 {}（{}）", p.display(), human_bytes(freed));
            }
        }
    }
}

pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

/// 逐个文件决定要不要搬，返回与 `files` 等长的标记。
///
/// - `off`：全不搬
/// - `on`：全搬（超过单文件上限的除外）
/// - `auto`：只搬 `/Volumes`、`/mnt`、`/media` 上的
pub fn plan(files: &[PathBuf], mode: StageMode) -> Vec<bool> {
    if mode == StageMode::Off {
        return vec![false; files.len()];
    }
    let force = mode == StageMode::On;
    let mut todo = Vec::with_capacity(files.len());
    let mut skipped_big = 0usize;
    let mut skipped_sqlzip = 0usize;
    let mut total = 0u64;
    for p in files {
        if crate::import::sqlzip::is_sql_zip_path(p) {
            // *.sql.zip 是流式解压进 SQL 解析器：解析本身就可以边读边解压，
            // 先整份拷到本地只会多一遍 100GB 级磁盘写入并推迟首条记录产出
            skipped_sqlzip += 1;
            todo.push(false);
            continue;
        }
        if !(force || is_volume_path(p)) {
            todo.push(false);
            continue;
        }
        let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        if size > SINGLE_MAX_BYTES {
            eprintln!(
                "  不暂存（单文件 {} > 上限 {}）：{}",
                human_bytes(size),
                human_bytes(SINGLE_MAX_BYTES),
                p.display()
            );
            skipped_big += 1;
            todo.push(false);
        } else {
            total += size;
            todo.push(true);
        }
    }
    if skipped_sqlzip > 0 {
        eprintln!(
            "  暂存：{skipped_sqlzip} 个 *.sql.zip 直接流式解压解析（不拷本地盘）"
        );
    }
    let n = todo.iter().filter(|b| **b).count();
    if n > 0 {
        eprintln!(
            "  暂存：{n} 个文件走本地盘流水线（共 {}，同时最多 {} 个，处理完即删）{}",
            human_bytes(total),
            AHEAD,
            if skipped_big > 0 {
                format!("，{skipped_big} 个超大文件直读")
            } else {
                String::new()
            }
        );
    }
    todo
}

/// 拷一个文件（顺序大块读 + 8 MB 写缓冲）
pub fn stage_one(src: &Path, dst: &Path, on_bytes: Option<&dyn Fn(u64)>) -> Result<u64> {
    let mut r = File::open(src).with_context(|| format!("读不了 {}", src.display()))?;
    let f = File::create(dst).with_context(|| {
        format!(
            "写不了暂存文件 {}（暂存盘满了？用 --stage off 直读，或 --stage-dir 换盘）",
            dst.display()
        )
    })?;
    let mut w = BufWriter::with_capacity(BUF, f);
    let mut buf = vec![0u8; BUF];
    let mut tot = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n])?;
        tot += n as u64;
        if let Some(f) = on_bytes {
            f(n as u64);
        }
    }
    w.flush()?;
    Ok(tot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_volume_paths() {
        assert!(is_volume_path(Path::new("/Volumes/share/sg1/a.txt")));
        assert!(!is_volume_path(Path::new("/path/to/sg1/a.txt")));
    }

    #[test]
    fn off_mode_stages_nothing() {
        let f = vec![PathBuf::from("/Volumes/x/a.txt"), PathBuf::from("/tmp/b.txt")];
        assert_eq!(plan(&f, StageMode::Off), vec![false, false]);
    }

    #[test]
    fn decision_is_per_file() {
        let f = vec![PathBuf::from("/tmp/b.txt")];
        assert_eq!(plan(&f, StageMode::Auto), vec![false]);
        assert_eq!(plan(&f, StageMode::On), vec![true]);
    }

    #[test]
    fn copies_bytes() {
        let d = std::env::temp_dir().join("pii-stage-test");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let src = d.join("a.txt");
        fs::write(&src, b"hello").unwrap();
        let stage = StageDir::new(Some(&d.join("st"))).unwrap();
        let dst = stage.path_for(3, &src);
        assert_eq!(stage_one(&src, &dst, None).unwrap(), 5);
        assert_eq!(fs::read(&dst).unwrap(), b"hello");
    }
}