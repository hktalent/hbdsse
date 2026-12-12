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
