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

/// 「还能安全再吃多少内存」= 可回收物理页（free + speculative + purgeable + inactive/2）
/// + 可用 swap（字节）。0 = 判断不了。
///
/// 这个数比 RSS 更贴近真实的危险线：macOS 上 swap 一旦被占满，下一次 `vm_map_enter`
/// 就会失败，而 libmalloc 会把它报成
/// `malloc: *** error for object 0x…: pointer being freed was not allocated` 然后 abort。
/// 那句话是**内存吃穿**，不是双重释放 —— 所以构建过程要盯着这个余量，而不是只盯自己的 RSS。
pub fn headroom_bytes() -> u64 {
    let (free_ram, swap_free) = headroom_detail();
    free_ram.saturating_add(swap_free)
}

/// (空闲物理内存, 可用 swap)，字节；拿不到的项为 0。
#[cfg(target_os = "macos")]
pub fn headroom_detail() -> (u64, u64) {
    // 页面大小
    let psize: u64 = std::process::Command::new("sysctl")
        .args(["-n", "hw.pagesize"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(4096);
    let swap_free = std::process::Command::new("sysctl")
        .args(["-n", "vm.swapusage"])
        .output()
        .ok()
        .map(|o| parse_swap_free(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(0);
    let Ok(o) = std::process::Command::new("vm_stat").output() else {
        return (0, swap_free);
    };
    let s = String::from_utf8_lossy(&o.stdout);
    let (mut free, mut spec, mut purge, mut inact) = (0u64, 0u64, 0u64, 0u64);
    for line in s.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let n: u64 = v.trim().trim_end_matches('.').parse().unwrap_or(0);
        let k = k.trim();
        if k.starts_with("Pages free") {
            free = n;
        } else if k.starts_with("Pages speculative") {
            spec = n;
        } else if k.starts_with("Pages purgeable") {
            purge = n;
        } else if k.starts_with("Pages inactive") {
            inact = n;
        }
    }
    // 只统计 `vm.page_free_count` 会严重低估 macOS 的可用内存：真正空闲的页常年只有几百 MB，
    // 而 speculative / purgeable / inactive 在压力下都能立刻回收（inactive 动辄几个 GB）。
    // inactive 里既有文件页（随时可丢）也有已经换出的匿名页（swap 满了就换不回来），
    // 所以只按一半计入 —— 保守，但不会像只看 free 那样误报「余量只剩几百 MB」并让构建空转。
    let reclaim_pages = free
        .saturating_add(spec)
        .saturating_add(purge)
        .saturating_add(inact / 2);
    (reclaim_pages.saturating_mul(psize), swap_free)
}

#[cfg(target_os = "linux")]
pub fn headroom_detail() -> (u64, u64) {
    let mut avail = 0u64;
    if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1024;
            }
        }
    }
    let mut swap_free = 0u64;
    if let Ok(s) = std::fs::read_to_string("/proc/swaps") {
        for line in s.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 4 {
                swap_free += f[3].parse::<u64>().unwrap_or(0) * 1024;
            }
        }
    }
    (avail, swap_free)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn headroom_detail() -> (u64, u64) {
    (0, 0)
}

/// 解析 `sysctl -n vm.swapusage` 里的 `free = 888.00M`。
/// 输出长这样：`total = 13312.00M  used = 12424.00M  free = 888.00M  (encrypted)`
fn parse_swap_free(s: &str) -> u64 {
    let Some(i) = s.find("free") else { return 0 };
    let rest = s[i + 4..].trim_start_matches([' ', '=']);
    let num: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v: f64 = num.parse().unwrap_or(0.0);
    let unit = rest[num.len()..].trim_start().chars().next().unwrap_or('M');
    let mul = match unit {
        'G' | 'g' => 1e9,
        'K' | 'k' => 1e3,
        _ => 1e6,
    };
    (v * mul) as u64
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

    #[test]
    fn swap_free_is_parsed() {
        // 真实输出：total = 13312.00M  used = 12424.00M  free = 888.00M  (encrypted)
        let s = "total = 13312.00M  used = 12424.00M  free = 888.00M  (encrypted)";
        assert_eq!(parse_swap_free(s), 888_000_000);
        assert_eq!(parse_swap_free("total = 2.00G  used = 1.00G  free = 1.00G"), 1_000_000_000);
        assert_eq!(parse_swap_free("没有这个字段"), 0);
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

/// 当前进程的物理 footprint（字节）—— **这才是 macOS jetsam 判死的依据**。
///
/// `ps -o rss=` 只统计真正驻留的页：被压缩进 compressor 的匿名页、已经换出的页都不算。
/// 于是出现过这样的事：进度行显示「内存 1.0 GB」，jetsam 报告里这个进程是 76 GB，
/// 系统按「最大进程」把它 SIGKILL 掉，而程序自己一直以为还有 3.7 GB 预算。
/// `proc_pid_rusage(RUSAGE_INFO_V4)` 给出的 `ri_phys_footprint` 就是活动监视器/内核口径。
#[cfg(target_os = "macos")]
pub fn phys_footprint() -> u64 {
    extern "C" {
        fn proc_pid_rusage(pid: libc::c_int, flavor: libc::c_int, buffer: *mut libc::c_void)
            -> libc::c_int;
    }
    const RUSAGE_INFO_V4: libc::c_int = 4;
    // 结构体字段：uuid[16] 之后依次 user_time, system_time, pkg_idle_wkups,
    // interrupt_wkups, pageins, wired_size, resident_size, phys_footprint …
    // 用一块足够大的字节缓冲接住（v4 约 300 字节），只读第 8 个 u64，
    // 避免为了一个数把整份 rusage_info_v4 抄进代码、抄错字段顺序又踩越界。
    let mut buf = [0u64; 96];
    let rc = unsafe {
        proc_pid_rusage(
            std::process::id() as libc::c_int,
            RUSAGE_INFO_V4,
            buf.as_mut_ptr() as *mut libc::c_void,
        )
    };
    if rc != 0 {
        return 0;
    }
    // buf[0..2] 是 16 字节 uuid，所以 ri_phys_footprint 落在第 (16+7*8)/8 = 9 个 u64
    buf[9]
}

#[cfg(not(target_os = "macos"))]
pub fn phys_footprint() -> u64 {
    rss_bytes()
}

/// 进程真实内存占用：优先 footprint，取不到再退回 RSS。
pub fn self_mem() -> u64 {
    let f = phys_footprint();
    if f > 0 {
        f
    } else {
        rss_bytes()
    }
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
