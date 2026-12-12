//! 把网络卷上的输入先搬到本地盘再解析。
//!
//! `/Volumes/...` 下的共享目录、SMB/AFP 挂载，读大文件时的随机小读（每次 4 KB）要过网络，
//! 解析器又是"边读边切行"的形态，于是吞吐被 RTT 拖到几 MB/s。整份顺序拷到本地 SSD，
//! 拷贝是顺序大块读（内核会预读），随后解析读本地盘，通常快一个数量级。
//!
//! 只在**整份能放下**时才搬：几十 TB 的语料不可能整体暂存，那种情况老老实实直读。

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// 自动暂存的体积上限（超过就直读，避免把本地盘写满）
const AUTO_MAX_BYTES: u64 = 500 * 1024 * 1024 * 1024;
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

/// 暂存目录的 RAII 守卫：不管 build 成功还是失败，退出时都清掉，别把几十 GB 留在 /tmp。
pub struct Staged {
    pub files: Vec<PathBuf>,
    pub dir: Option<PathBuf>,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(d) = &self.dir {
            let _ = fs::remove_dir_all(d);
        }
    }
}

fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

/// 决定要不要搬、搬去哪儿，然后搬。
///
/// - `mode=off` 或者没有网络卷：原样返回
/// - `mode=auto` 且总量超过 500 GB：不搬（打一行提示）
/// - 拷贝失败：报错并提示用 `--stage off`，绝不静默降级（否则用户以为提速了其实没有）
pub fn prepare(files: &[PathBuf], mode: StageMode, dir: Option<&Path>) -> Result<Staged> {
    let none = Staged { files: Vec::new(), dir: None };
    if mode == StageMode::Off || files.is_empty() {
        return Ok(none);
    }
    // on = 无条件暂存（本地慢盘/机械盘、NFS 挂在不寻常路径上也能用）
    let force = mode == StageMode::On;
    let total: u64 = files
        .iter()
        .filter(|p| force || is_volume_path(p))
        .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
        .sum();
    if total == 0 {
        return Ok(none);
    }
    if !force && total > AUTO_MAX_BYTES {
        eprintln!(
            "  跳过暂存：网络卷输入共 {}，超过 {} 的自动上限（几十 TB 的语料不可能整体搬到本地盘）",
            human(total),
            human(AUTO_MAX_BYTES)
        );
        return Ok(none);
    }

    let dir = dir
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| std::env::temp_dir().join(format!("pii-graph-stage-{}", std::process::id())));
    fs::create_dir_all(&dir).with_context(|| format!("无法创建暂存目录 {}", dir.display()))?;

    eprintln!("  暂存：输入 {} → 本地盘 {}（目录 {}）", human(total), human(total), dir.display());
    let t0 = std::time::Instant::now();
    let done = std::sync::atomic::AtomicU64::new(0);
    // 4 路并发拷贝：SMB 单流常被窗口/延迟卡住，多流能吃到链路带宽
    let lanes = 4usize.min(files.len()).max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Option<PathBuf>, u64, Option<anyhow::Error>)>();
    {
        let files_ref = &files;
        let done_ref = &done;
        let tx_ref = &tx;
        let next_ref = &next;
        let dir_ref = &dir;
        std::thread::scope(|scope| {
            for _ in 0..lanes {
                scope.spawn(move || loop {
                    let i = next_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if i >= files_ref.len() {
                        break;
                    }
                    let src = &files_ref[i];
                    if !force && !is_volume_path(src) {
                        let _ = tx_ref.send((i, Some(src.clone()), 0, None));
                        continue;
                    }
                    let name = src
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "input.bin".to_string());
                    // 不同子目录可能重名，加序号前缀
                    let dst = dir_ref.join(format!("{:04}-{}", i, name));
                    match copy_file(src, &dst) {
                        Ok(n) => {
                            let acc = done_ref.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
                            let el = t0.elapsed().as_secs_f64().max(0.001);
                            eprintln!(
                                "    [{}/{}] {}  {}/s（累计）",
                                i + 1,
                                files_ref.len(),
                                name,
                                human((acc as f64 / el) as u64)
                            );
                            let _ = tx_ref.send((i, Some(dst), n, None));
                        }
                        Err(e) => {
                            let _ = tx_ref.send((i, None, 0, Some(e)));
                        }
                    }
                });
            }
        });
    }
    drop(tx);
    let mut out: Vec<Option<PathBuf>> = vec![None; files.len()];
    let mut errs: Vec<anyhow::Error> = Vec::new();
    for (i, p, _, e) in rx.iter() {
        if let Some(e) = e {
            errs.push(e);
        } else {
            out[i] = p;
        }
    }
    if let Some(e) = errs.into_iter().next() {
        return Err(e);
    }
    let out: Vec<PathBuf> = out.into_iter().map(|p| p.expect("全部赋值")).collect();
    let total_done = done.load(std::sync::atomic::Ordering::Relaxed);
    let secs = t0.elapsed().as_secs_f64().max(0.001);
    eprintln!(
        "  暂存完成：{}，耗时 {:.1}s（{}/s，{lanes} 路）",
        human(total_done),
        secs,
        human((total_done as f64 / secs) as u64)
    );
    Ok(Staged { files: out, dir: Some(dir) })
}

fn copy_file(src: &Path, dst: &Path) -> Result<u64> {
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
    fn off_mode_is_a_no_op() {
        let s = prepare(&[PathBuf::from("/Volumes/x/a.txt")], StageMode::Off, None).unwrap();
        assert!(s.dir.is_none());
        assert!(s.files.is_empty());
    }
}