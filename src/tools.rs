//! 运维小工具：批量改文件的「修改时间」和「创建时间」。
//!
//! 为什么单独做一个命令：导出/拷贝回来的样本文件时间戳五花八门，
//! 排查「文件是不是新的」时希望它们统一到某个时间点；
//! macOS 的 `touch` 只能改 mtime/atime，创建时间要靠 `SetFile`（Xcode 附带）
//! 或 `setattrlist(ATTR_CMN_CRTIME)`，所以这里直接调系统调用，不依赖外部工具。
//!
//! 用法：`pii-graph tools --date "1970-01-10 00:13:33" --input a.txt b.txt`

use anyhow::{bail, Context, Result};
use std::ffi::CString;
use std::path::{Path, PathBuf};

pub struct SetTimeOpts {
    /// 目标时间，本地时区：`YYYY-MM-DD[ HH:MM[:SS]]`
    pub date: String,
    /// 要改的文件（可多个）
    pub inputs: Vec<PathBuf>,
    /// 只打印将要改成什么，不落盘
    pub dry_run: bool,
}

pub fn set_times(opts: &SetTimeOpts) -> Result<()> {
    if opts.inputs.is_empty() {
        bail!("--input 没给文件。例：pii-graph tools --date \"2020-01-01 00:00:00\" --input a.txt b.txt");
    }
    let secs = parse_date(&opts.date)
        .with_context(|| format!("时间格式认不出来：{}", opts.date))?;
    let shown = format_local(secs);
    println!(
        "目标时间：{}（本地时区，epoch {}）{}",
        shown,
        secs,
        if opts.dry_run { " · 演练模式，不修改" } else { "" }
    );

    let mut ok = 0usize;
    let mut bad: Vec<(PathBuf, String)> = Vec::new();
    for p in &opts.inputs {
        match one(p, secs, opts.dry_run) {
            Ok((mtime_before, birth_before, birth_ok)) => {
                ok += 1;
                println!(
                    "✓ {}\n    修改 {} → {}\n    创建 {} → {}{}",
                    p.display(),
                    fmt_opt(mtime_before),
                    shown,
                    fmt_opt(birth_before),
                    shown,
                    if birth_ok { "" } else { "（创建时间未改动：本机文件系统不支持或权限不足）" }
                );
            }
            Err(e) => {
                println!("✗ {}：{}", p.display(), e);
                bad.push((p.clone(), e.to_string()));
            }
        }
    }
    println!("\n共 {} 个 · 成功 {} · 失败 {}", opts.inputs.len(), ok, bad.len());
    if !bad.is_empty() {
        bail!("{} 个文件没改成", bad.len());
    }
    Ok(())
}

fn fmt_opt(v: Option<i64>) -> String {
    match v {
        Some(s) if s > 0 => format_local(s),
        _ => "（无）".to_string(),
    }
}

fn one(p: &Path, secs: i64, dry_run: bool) -> Result<(Option<i64>, Option<i64>, bool)> {
    let meta = std::fs::metadata(p).with_context(|| "读不到文件信息")?;
    let mtime_before = mtime_of(&meta);
    let birth_before = birth_of(&meta);
    if dry_run {
        return Ok((mtime_before, birth_before, true));
    }
    let (birth_ok, mtime_after, birth_after) = apply(p, secs)?;
    // 回读校验：改没改上去以文件系统回读为准，不信系统调用返回值
    let mut note = Ok(());
    if mtime_after != Some(secs) {
        note = Err(anyhow::anyhow!("修改时间没写进去（回读 {}）", fmt_opt(mtime_after)));
    }
    note?;
    Ok((mtime_before, birth_before, birth_ok && birth_after == Some(secs)))
}

/// 给其它模块（如保存导出图片的 API）复用：把单个文件的创建/修改/访问时间设为 epoch 秒。
/// 返回 (创建时间是否成功, 回读的 mtime, 回读的创建时间)。
pub fn set_file_time(p: &Path, secs: i64) -> Result<(bool, Option<i64>, Option<i64>)> {
    apply(p, secs)
}

/// 返回：(创建时间是否成功, 回读的 mtime, 回读的创建时间)
fn apply(p: &Path, secs: i64) -> Result<(bool, Option<i64>, Option<i64>)> {
    let c = CString::new(path_bytes(p)).with_context(|| "路径里有 NUL 字节")?;
    let t = libc::timespec {
        tv_sec: secs as libc::time_t,
        tv_nsec: 0,
    };
    // 一次把创建/修改/访问时间都设掉。缓冲区顺序按属性位从低到高：
    // CRTIME(0x200) → MODTIME(0x400) → ACCTIME(0x1000)
    let mut al: libc::attrlist = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_CRTIME | libc::ATTR_CMN_MODTIME | libc::ATTR_CMN_ACCTIME,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let buf = [t, t, t];
    let rc = unsafe {
        libc::setattrlist(
            c.as_ptr(),
            &mut al as *mut libc::attrlist as *mut libc::c_void,
            buf.as_ptr() as *mut libc::c_void,
            std::mem::size_of_val(&buf),
            0,
        )
    };
    let birth_ok = rc == 0;
    if !birth_ok {
        // 创建时间设不上（老文件系统/非本人文件）时至少别把 mtime 也丢了
        let ts = [t, t]; // atime, mtime
        let rc2 =
            unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), ts.as_ptr(), 0) };
        if rc2 != 0 {
            bail!("改时间失败：{}", std::io::Error::last_os_error());
        }
    }
    let meta = std::fs::metadata(p).with_context(|| "改完读不到文件信息")?;
    Ok((birth_ok, mtime_of(&meta), birth_of(&meta)))
}

fn mtime_of(m: &std::fs::Metadata) -> Option<i64> {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        Some(m.st_mtime())
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::os::unix::fs::MetadataExt;
        Some(m.mtime())
    }
}

fn birth_of(m: &std::fs::Metadata) -> Option<i64> {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        let b = m.st_birthtime();
        if b > 0 {
            Some(b)
        } else {
            None
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = m;
        None
    }
}

#[cfg(unix)]
fn path_bytes(p: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(p: &Path) -> Vec<u8> {
    p.to_string_lossy().into_owned().into_bytes()
}

/// `YYYY-MM-DD[ HH:MM[:SS]]` / `YYYY-MM-DDTHH:MM:SS` → epoch 秒（本地时区）
pub fn parse_date(s: &str) -> Result<i64> {
    let s = s.trim();
    if s.is_empty() {
        bail!("时间是空的");
    }
    let (dpart, tpart) = match s.find([' ', 'T', 't']) {
        Some(i) => (&s[..i], s[i + 1..].trim()),
        None => (s, ""),
    };
    let d: Vec<i64> = dpart
        .split('-')
        .map(|x| x.parse::<i64>().map_err(|_| anyhow::anyhow!("日期段不是数字：{x}")))
        .collect::<Result<_>>()?;
    if d.len() != 3 {
        bail!("日期要写成 YYYY-MM-DD");
    }
    let (mut hh, mut mm, mut ss) = (0i64, 0i64, 0i64);
    if !tpart.is_empty() {
        let t: Vec<i64> = tpart
            .split(':')
            .map(|x| x.parse::<i64>().map_err(|_| anyhow::anyhow!("时间段不是数字：{x}")))
            .collect::<Result<_>>()?;
        if t.len() < 2 || t.len() > 3 {
            bail!("时间要写成 HH:MM 或 HH:MM:SS");
        }
        hh = t[0];
        mm = t[1];
        ss = if t.len() == 3 { t[2] } else { 0 };
    }
    let (y, mo, da) = (d[0], d[1], d[2]);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        bail!("月/日超出范围：{mo}/{da}");
    }
    if !(0..=23).contains(&hh) || !(0..=59).contains(&mm) || !(0..=59).contains(&ss) {
        bail!("时/分/秒超出范围：{hh}:{mm}:{ss}");
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (y - 1900) as libc::c_int;
    tm.tm_mon = (mo - 1) as libc::c_int;
    tm.tm_mday = da as libc::c_int;
    tm.tm_hour = hh as libc::c_int;
    tm.tm_min = mm as libc::c_int;
    tm.tm_sec = ss as libc::c_int;
    tm.tm_isdst = -1; // 让 mktime 自己判夏令时
    let secs = unsafe { libc::mktime(&mut tm) };
    if secs == -1 {
        bail!("mktime 算不出这个时间");
    }
    // 归一化回读：1970-02-30 这种会被 mktime 顺延成 3 月 2 日，必须当错误。
    // mktime 会原地把 tm 归一化，所以要和入参 y/mo/da/hh/mm/ss 比较，不能和 tm 比。
    let back = local_tm(secs);
    if back.tm_year != (y - 1900) as libc::c_int
        || back.tm_mon != (mo - 1) as libc::c_int
        || back.tm_mday != da as libc::c_int
        || back.tm_hour != hh as libc::c_int
        || back.tm_min != mm as libc::c_int
        || back.tm_sec != ss as libc::c_int
    {
        bail!("日期不存在（会被顺延成 {}）", format_local(secs));
    }
    Ok(secs as i64)
}

fn local_tm(secs: i64) -> libc::tm {
    let t = secs as libc::time_t;
    let mut out: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut out);
    }
    out
}

/// epoch 秒 → 本地时区 `YYYY-MM-DD HH:MM:SS`
pub fn format_local(secs: i64) -> String {
    let tm = local_tm(secs);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_roundtrip() {
        for s in ["1970-01-10 00:13:33", "2011-05-27 09:08:07", "2020-02-29 23:59:59"] {
            let t = parse_date(s).unwrap();
            assert_eq!(format_local(t), s);
        }
        // 只给日期 = 当天 00:00:00；T 分隔也认
        assert_eq!(format_local(parse_date("2000-01-01").unwrap()), "2000-01-01 00:00:00");
        assert_eq!(
            format_local(parse_date("2000-01-01T12:34").unwrap()),
            "2000-01-01 12:34:00"
        );
    }

    #[test]
    fn rejects_impossible_dates() {
        assert!(parse_date("1970-13-01").is_err());
        assert!(parse_date("1970-02-30").is_err());
        assert!(parse_date("1970-01-10 24:00:00").is_err());
        assert!(parse_date("").is_err());
        assert!(parse_date("1970/01/10").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn applies_both_times_to_file() {
        let p = std::env::temp_dir().join(format!("pii-tools-{}.txt", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        let want = parse_date("1970-01-10 00:13:33").unwrap();
        let (birth_ok, mtime, birth) = apply(&p, want).unwrap();
        assert_eq!(mtime, Some(want), "mtime 没写进去");
        // APFS 上创建时间应当能改；改不动就至少不能崩，但要如实报告
        if birth_ok {
            assert_eq!(birth, Some(want), "创建时间回读不一致");
        }
        let _ = std::fs::remove_file(&p);
    }
}
