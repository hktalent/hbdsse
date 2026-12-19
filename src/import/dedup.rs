//! 多个输入之间的内容去重。
//!
//! 场景：`--input dir1 dir2` 里各自有一份同名（通常也同大小）的拷贝，例如
//! `a/ac01.csv` 与 `b/ac01.csv`、两份 65GB 的 SQL dump、或者同一批 Excel。
//! 只看路径指纹会把它们当成两个不同文件各导一遍，记录和实体都会重复。
//!
//! 策略（与格式无关，txt/sql/csv/xls/ibd...统一生效）：
//!   1. 同一路径重复出现（同一个 --input 传了两遍、目录重复遍历）直接去掉；
//!   2. 按文件大小分组，只有「同大小且至少两个」的候选才计算内容指纹；
//!      绝大多数大小唯一的文件不做任何额外读取；
//!   3. 内容指纹相同（完整文件字节流哈希）判定为副本，只保留一个代表文件：
//!      优先保留 rank 更优的（如已入库的路径 / --redo 命中的路径），其次按路径排序稳定选第一个；
//!   4. 同名同大小但内容不同：全部保留，只提示，绝不误跳。

use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct DuplicateGroup {
    /// 保留的那一份
    pub kept: PathBuf,
    /// 被判定为完全相同副本而跳过的路径
    pub copies: Vec<PathBuf>,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct DedupStats {
    pub kept: Vec<PathBuf>,
    pub duplicate_groups: Vec<DuplicateGroup>,
    pub skipped_copies: usize,
    pub skipped_bytes: u64,
    /// 同名同大小但内容不同的分组数（这些文件全部保留）
    pub same_name_diff_content: usize,
    /// 同一路径重复出现的次数（已直接去掉）
    pub repeated_paths: usize,
}

/// 完整内容的 128 位指纹（两个独立 64 位混合，流式读取，不把大文件读进内存）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentFp {
    pub size: u64,
    pub h1: u64,
    pub h2: u64,
}

fn hash_update(h1: &mut u64, h2: &mut u64, data: &[u8]) {
    const FNV_PRIME: u64 = 0x1000_0000_01b3;
    const MIX: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut i = 0usize;
    while i + 8 <= data.len() {
        let v = u64::from_le_bytes([
            data[i],
            data[i + 1],
            data[i + 2],
            data[i + 3],
            data[i + 4],
            data[i + 5],
            data[i + 6],
            data[i + 7],
        ]);
        *h1 = (*h1 ^ v).wrapping_mul(FNV_PRIME);
        *h2 = (*h2)
            .wrapping_add(v.wrapping_mul(MIX))
            .rotate_left(31)
            ^ *h1;
        i += 8;
    }
    while i < data.len() {
        let b = data[i] as u64;
        *h1 = (*h1 ^ b).wrapping_mul(FNV_PRIME);
        *h2 = (*h2 ^ b).wrapping_mul(FNV_PRIME);
        i += 1;
    }
}

pub fn content_fp(path: &Path) -> Result<ContentFp> {
    let mut f = File::open(path).with_context(|| format!("打开失败 {}", path.display()))?;
    let mut h1 = 0xcbf2_9ce4_8422_2325u64;
    let mut h2 = 0x243f_6a88_85a3_08d3u64;
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hash_update(&mut h1, &mut h2, &buf[..n]);
    }
    Ok(ContentFp { size, h1, h2 })
}

fn lower_name(p: &Path) -> String {
    p.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// `rank(p)` 越小越优先被保留（例如 0=--redo 命中、1=已入库、2=普通）。
pub fn dedup_files(
    files: Vec<PathBuf>,
    rank: Option<&dyn Fn(&Path) -> i32>,
) -> Result<DedupStats> {
    // 1) 同一路径（含同一目录被传两遍）去重
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(files.len());
    let mut uniq: Vec<PathBuf> = Vec::with_capacity(files.len());
    let mut repeated_paths = 0usize;
    for p in files {
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            uniq.push(p);
        } else {
            repeated_paths += 1;
        }
    }

    // 2) 按大小分组；只有大小相同的候选才需要算内容指纹
    let mut by_size: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    let mut stat_failed: Vec<PathBuf> = Vec::new();
    for p in uniq {
        match std::fs::metadata(&p) {
            Ok(m) => by_size.entry(m.len()).or_default().push(p),
            Err(e) => {
                eprintln!("  ⚠️ 去重取大小失败，保留 {}：{e}", p.display());
                stat_failed.push(p);
            }
        }
    }

    let mut kept: Vec<PathBuf> = Vec::new();
    let mut duplicate_groups: Vec<DuplicateGroup> = Vec::new();
    let mut skipped_copies = 0usize;
    let mut skipped_bytes = 0u64;
    let mut same_name_diff_content = 0usize;

    for (size, mut group) in by_size {
        if group.len() == 1 {
            kept.push(group.pop().unwrap());
            continue;
        }
        group.sort();
        let names: HashSet<String> = group.iter().map(|p| lower_name(p)).collect();
        let all_same_name = names.len() == 1;

        // 计算每个文件的内容指纹；读失败的文件不参与去重、原样保留
        let mut by_fp: HashMap<ContentFp, Vec<PathBuf>> = HashMap::new();
        let mut unreadable: Vec<PathBuf> = Vec::new();
        for p in group {
            match content_fp(&p) {
                Ok(fp) => by_fp.entry(fp).or_default().push(p),
                Err(e) => {
                    eprintln!("  ⚠️ 去重读取内容失败，保留 {}：{e}", p.display());
                    unreadable.push(p);
                }
            }
        }
        let clusters = by_fp.len() + unreadable.len();
        if all_same_name && clusters > 1 {
            same_name_diff_content += 1;
        }

        for (_fp, mut members) in by_fp {
            if members.len() == 1 {
                kept.push(members.pop().unwrap());
                continue;
            }
            members.sort();
            // rank 越小越优先；同 rank 按路径排序，保证每次运行选中的代表一致
            let best_idx = if let Some(r) = rank {
                members
                    .iter()
                    .enumerate()
                    .min_by_key(|(i, p)| (r(p), *i))
                    .map(|(i, _)| i)
                    .unwrap_or(0)
            } else {
                0
            };
            let kept_path = members.remove(best_idx);
            skipped_copies += members.len();
            skipped_bytes += size * members.len() as u64;
            kept.push(kept_path.clone());
            duplicate_groups.push(DuplicateGroup {
                kept: kept_path,
                copies: members,
                size,
            });
        }
        kept.extend(unreadable);
    }
    kept.extend(stat_failed);
    kept.sort();
    duplicate_groups.sort_by(|a, b| a.kept.cmp(&b.kept));

    Ok(DedupStats {
        kept,
        duplicate_groups,
        skipped_copies,
        skipped_bytes,
        same_name_diff_content,
        repeated_paths,
    })
}

/// 把去重结果打到 stderr；没有发现副本/同名异内容时不刷屏。
pub fn print_report(st: &DedupStats) {
    if st.skipped_copies == 0 && st.same_name_diff_content == 0 && st.repeated_paths == 0 {
        return;
    }
    if st.repeated_paths > 0 {
        eprintln!("  文件去重：忽略 {} 个重复路径（同一文件被多次指定）", st.repeated_paths);
    }
    if st.skipped_copies > 0 {
        eprintln!(
            "  ⧉ 文件去重：跳过 {} 个内容完全相同的副本（节省 {}），保留 {} 个文件",
            st.skipped_copies,
            crate::stage::human_bytes(st.skipped_bytes),
            st.kept.len()
        );
        for g in st.duplicate_groups.iter().take(8) {
            let mut sample = g.copies[0].display().to_string();
            if g.copies.len() > 1 {
                sample.push_str(&format!(" 等 {} 个", g.copies.len()));
            }
            eprintln!(
                "     保留 {}  ← 跳过副本：{}（{}）",
                g.kept.display(),
                sample,
                crate::stage::human_bytes(g.size)
            );
        }
        if st.duplicate_groups.len() > 8 {
            eprintln!("     …… 其余 {} 组副本省略", st.duplicate_groups.len() - 8);
        }
    }
    if st.same_name_diff_content > 0 {
        eprintln!(
            "  ⚠️ 同名同大小但内容不同：{} 组（全部保留，不会误当副本跳过）",
            st.same_name_diff_content
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "pii-dedup-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn same_name_same_content_is_deduped() {
        let d = tmp("same");
        let a = d.join("a").join("data.csv");
        let b = d.join("b").join("data.csv");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        let content = "姓名,身份证\n张三,510104199001011230\n".repeat(100);
        std::fs::write(&a, &content).unwrap();
        std::fs::write(&b, &content).unwrap();
        let st = dedup_files(vec![a.clone(), b.clone()], None).unwrap();
        assert_eq!(st.kept, vec![a.clone()], "应只保留排序靠前的一份");
        assert_eq!(st.skipped_copies, 1);
        assert_eq!(st.duplicate_groups.len(), 1);
        assert_eq!(st.duplicate_groups[0].copies, vec![b]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn same_name_same_size_different_content_keeps_both() {
        let d = tmp("diff");
        let a = d.join("a").join("data.csv");
        let b = d.join("b").join("data.csv");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(&a, "AAAA").unwrap();
        std::fs::write(&b, "BBBB").unwrap();
        let st = dedup_files(vec![a.clone(), b.clone()], None).unwrap();
        assert_eq!(st.kept.len(), 2);
        assert_eq!(st.skipped_copies, 0);
        assert_eq!(st.same_name_diff_content, 1, "同名同大小不同内容要提示");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn same_content_different_name_is_deduped_by_size_group() {
        let d = tmp("rename");
        let a = d.join("a.txt");
        let b = d.join("b.sql");
        std::fs::write(&a, "SELECT 1;".repeat(50)).unwrap();
        std::fs::write(&b, "SELECT 1;".repeat(50)).unwrap();
        let st = dedup_files(vec![a.clone(), b.clone()], None).unwrap();
        assert_eq!(st.kept.len(), 1);
        assert_eq!(st.skipped_copies, 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rank_prefers_already_imported_path() {
        let d = tmp("rank");
        let a = d.join("a").join("x.xls");
        let b = d.join("b").join("x.xls");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(&a, "same-bytes").unwrap();
        std::fs::write(&b, "same-bytes").unwrap();
        let rank = |p: &Path| -> i32 {
            if p == b {
                0
            } else {
                1
            }
        };
        let st = dedup_files(vec![a, b.clone()], Some(&rank)).unwrap();
        assert_eq!(st.kept, vec![b]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
