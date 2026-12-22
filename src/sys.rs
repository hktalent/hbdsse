//! 平台相关的窄接口：Windows 没有 `FileExt::read_at`，只有 `seek_read`；
//! 这里收敛成一个函数，避免 `#[cfg(unix)]` 散落到存储层。

use std::fs::File;
use std::io;

/// 从 `off` 处读最多 `buf.len()` 字节，返回实际读到的长度（0 = 文件尾）。
#[cfg(unix)]
pub fn pread(f: &File, buf: &mut [u8], off: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    f.read_at(buf, off)
}

/// Windows 的 `seek_read` 语义与 POSIX `pread` 一致（不改文件游标）。
#[cfg(windows)]
pub fn pread(f: &File, buf: &mut [u8], off: u64) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    f.seek_read(buf, off)
}

/// 读满整个 `buf`；短读按 `UnexpectedEof` 处理。
pub fn pread_exact(f: &File, buf: &mut [u8], off: u64) -> io::Result<()> {
    let mut done = 0usize;
    while done < buf.len() {
        match pread(f, &mut buf[done..], off + done as u64) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "pread 短读：文件被截断？",
                ))
            }
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// 物理内存（字节）；拿不到就返回 0。用来给「同时在内存里的解析结果」设上限 ——
/// 32 GB 的机器上 16 个线程各抱着一两百 MB 待合并的段，几十分钟就能把内存吃干净，
/// 到时候 malloc 会以一句莫名其妙的 "pointer being freed was not allocated" 直接 abort。
pub fn ram_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    {
        if let Ok(o) = std::process::Command::new("sysctl").args(["-n", "hw.memsize"]).output() {
            return String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(0);
        }
        0
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
            for line in s.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    let kb: u64 = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    return kb * 1024;
                }
            }
        }
        0
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        0
    }
}

/// 物理内存 GB（浮点，便于打印）；拿不到时按 8 GB 保守估计。
pub fn ram_gb() -> f64 {
    let b = ram_bytes();
    if b == 0 {
        8.0
    } else {
        b as f64 / (1024.0 * 1024.0 * 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn pread_matches_offsets() {
        let dir = std::env::temp_dir().join(format!("pii-sys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.bin");
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(b"0123456789abcdef").unwrap();
        drop(f);

        let f = std::fs::File::open(&p).unwrap();
        let mut b = [0u8; 4];
        assert_eq!(pread_exact(&f, &mut b, 4).unwrap(), ());
        assert_eq!(&b, b"4567");
        let mut big = [0u8; 8];
        assert!(pread_exact(&f, &mut big, 12).is_err(), "越过文件尾必须报短读");
        let _ = std::fs::remove_file(&p);
    }
}

/// 当前进程常驻内存（字节）。macOS/Linux 都用 `ps`：一次构建只打印几十次，够便宜，
/// 比引入 libc/unsafe 去调 proc_pidinfo 更省事，也更好解释。
pub fn rss_bytes() -> u64 {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output();
    let Ok(o) = out else { return 0 };
    let t = String::from_utf8_lossy(&o.stdout);
    let kb: u64 = t.trim().parse().unwrap_or(0);
    kb * 1024
}

/// macOS：通知 malloc 把已经释放的空闲页还给系统。
/// 大 SQL 流式解析会产生海量短命的小字符串/Vec，malloc 会囤着空闲页导致 RSS 虚高；
/// 系统本身内存紧张时，RSS 虚高加上 swap 接近打满会触发 vm_map_enter 失败，
/// 随后 malloc 报 "pointer being freed was not allocated" 直接 abort。
#[cfg(target_os = "macos")]
pub fn relieve_malloc_pressure() {
    extern "C" {
        fn malloc_default_zone() -> *mut libc::c_void;
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
    }
    unsafe {
        let z = malloc_default_zone();
        if !z.is_null() {
            let _ = malloc_zone_pressure_relief(z, 0);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn relieve_malloc_pressure() {}

/// 目录所在卷的可用字节数。用 `df -k`：macOS / Linux 都自带，省一个平台分支。
pub fn free_bytes(p: &std::path::Path) -> Option<u64> {
    // 目标目录可能还没建（build 才创建），往上找第一个存在的祖先
    let mut probe = p.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            return None;
        }
    }
    let out = std::process::Command::new("df").arg("-k").arg(&probe).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    let line = txt.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    // 两边第 4 列都是 Available（1024 字节块）
    cols.get(3)?.parse::<u64>().ok().map(|kb| kb.saturating_mul(1024))
}
