//! MySQL InnoDB `.ibd` 单表空间直接读取。
//!
//! 不依赖 mysqld / ibd2sdi，也不把 3 GB 的表先转成 SQL：
//!   - 从同名 `.frm` 读取列名、类型、长度、是否 NOT NULL、主键列；
//!   - 跳页顺序扫描 clustered index 的叶子页（PAGE_LEVEL=0 且 INDEX_ID 等于根页）；
//!   - 按 InnoDB COMPACT/DYNAMIC 记录格式解出列值（支持 VARCHAR / DATETIME2 / NEWDECIMAL）；
//!   - 每行交给上层做 PII 识别，与 CSV/TSV 共用同一套入库链路。
//!
//! 当前覆盖：MySQL 5.6+ 16 KB 页、单列主键或无主键（隐藏 DB_ROW_ID）。
//! 多列主键会按表序第一列定位，但隐藏列位置仍按单主键处理；解析前会校验列数/长度。

use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const PAGE_SIZE: usize = 16384;
const FIL_PAGE_INDEX: u16 = 17855;
const INFIMUM_ORIGIN: usize = 99;
const SUPREMUM_ORIGIN: usize = 112;

#[derive(Clone, Debug)]
pub struct ColMeta {
    pub name: String,
    /// 0x0f VARCHAR / 0x12 DATETIME2 / 0xf6 NEWDECIMAL ...
    pub typ: u8,
    pub max_bytes: u16,
    /// .frm 记录的 pack offset，用来推导固定宽列（decimal）的真实字节数
    pub pack_off: u16,
    pub not_null: bool,
    /// 固定宽度（字节）；VARCHAR 为 None
    pub fixed_width: Option<usize>,
    /// 变长长度前缀占几字节（1 或 2）
    pub len_width: usize,
}

#[derive(Clone, Debug)]
pub struct TableSchema {
    pub cols: Vec<ColMeta>,
    /// 单列主键在 cols 中的下标；无主键 = None（InnoDB 隐藏 DB_ROW_ID 6 字节）
    pub pk: Option<usize>,
    pub nullable: Vec<usize>,
    pub bitmap_bytes: usize,
}

#[derive(Clone, Debug, Default)]
pub struct IbdStats {
    pub rows: u64,
    pub leaf_pages: u64,
    pub bytes_scanned: u64,
}

pub fn is_ibd(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("ibd"))
        .unwrap_or(false)
}

/// 在 `.ibd` 同目录里找同名 `.frm`（大小写不敏感，如 ac01.ibd <-> AC01.frm）。
pub fn find_frm(ibd: &Path) -> Result<PathBuf> {
    let dir = ibd.parent().unwrap_or_else(|| Path::new("."));
    let stem = ibd
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("无法取得 .ibd 文件名：{}", ibd.display()))?;
    let mut frm_candidates = Vec::new();
    for ent in std::fs::read_dir(dir).with_context(|| format!("读取目录失败 {}", dir.display()))? {
        let ent = ent?;
        let p = ent.path();
        let is_frm = p
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.eq_ignore_ascii_case("frm"))
            .unwrap_or(false);
        if !is_frm {
            continue;
        }
        let pstem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if pstem.eq_ignore_ascii_case(stem) {
            return Ok(p);
        }
        frm_candidates.push(p);
    }
    if frm_candidates.len() == 1 {
        return Ok(frm_candidates.remove(0));
    }
    bail!(
        "找不到与 {} 同名的 .frm 表结构文件（MySQL 5.6 的 .ibd 需要 .frm 提供列定义）",
        ibd.display()
    )
}

fn ascii_ident_ok(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$')
}

/// 解析 .frm 中的列名链（MySQL 5.6 会把列名放在一个或多个连续块中）。
fn find_name_chains(b: &[u8]) -> Vec<(usize, Vec<String>)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 4 < b.len() {
        // 每个列名条目：u8 field_no（列块从 4 开始）+ u16 BE len（含结尾 NUL）+ name\0
        if b[i] == 4 {
            let mut p = i;
            let mut names = Vec::new();
            while p + 4 < b.len() {
                let ln = u16::from_be_bytes([b[p + 1], b[p + 2]]) as usize;
                if !(2..=64).contains(&ln) || p + 3 + ln > b.len() {
                    break;
                }
                let raw = &b[p + 3..p + 3 + ln];
                if *raw.last().unwrap() != 0 {
                    break;
                }
                let name = &raw[..ln - 1];
                if !ascii_ident_ok(name) {
                    break;
                }
                if let Ok(s) = std::str::from_utf8(name) {
                    names.push(s.to_string());
                    p += 3 + ln;
                } else {
                    break;
                }
            }
            if !names.is_empty() {
                out.push((p, names));
                i = p;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn decimal_width_from_display(display: u16) -> usize {
    // frm 里 DECIMAL(15,0) 的显示长度是 16（含符号位），实际存储 7 字节：
    // 每 9 位 4 字节，余数按 1-2/3-4/5-6/7-9 位分别占 1/2/3/4 字节。
    let digits = display.saturating_sub(1).max(1) as usize;
    let rem = digits % 9;
    (digits / 9) * 4
        + match rem {
            0 => 0,
            1 | 2 => 1,
            3 | 4 => 2,
            5 | 6 => 3,
            _ => 4,
        }
}

fn parse_primary_key(frm: &[u8], names: &[String]) -> Option<usize> {
    let p = frm.windows(7).position(|w| w == b"PRIMARY")?;
    let rest = &frm[p + 7..];
    let mut i = 0usize;
    while i < rest.len() && (rest[i] == 0xff || rest[i] == 0x01 || rest[i] == 0x00 || rest[i] == b' ') {
        i += 1;
    }
    let end = rest[i..]
        .iter()
        .position(|c| *c == 0xff || *c == 0 || *c == 0x01)
        .map(|x| i + x)
        .unwrap_or(rest.len());
    let tok = std::str::from_utf8(&rest[i..end]).ok()?;
    names.iter().position(|n| n.eq_ignore_ascii_case(tok))
}

pub fn parse_frm(frm: &Path) -> Result<TableSchema> {
    let b = std::fs::read(frm).with_context(|| format!("读取 .frm 失败 {}", frm.display()))?;
    if b.len() < 64 || b[0] != 0xfe || b[1] != 0x01 {
        bail!("{} 不是 MySQL .frm 文件（魔数不匹配）", frm.display());
    }
    let chains = find_name_chains(&b);
    let names: Vec<String> = chains
        .iter()
        .flat_map(|(_, ns)| ns.iter().cloned())
        .collect();
    if names.is_empty() {
        bail!("{} 中没解析出列名", frm.display());
    }
    let meta_start = chains.last().map(|(e, _)| *e).unwrap_or(0);
    if meta_start + names.len() * 17 > b.len() {
        bail!("{} 列元数据区越界（列数 {}）", frm.display(), names.len());
    }
    let mut raw_meta = Vec::with_capacity(names.len());
    for i in 0..names.len() {
        let p = meta_start + i * 17;
        let r = &b[p..p + 17];
        let max_bytes = u16::from_le_bytes([r[3], r[4]]);
        let pack_off = u16::from_le_bytes([r[5], r[6]]);
        let not_null = (r[9] & 0x40) != 0;
        let typ = r[13];
        raw_meta.push((max_bytes, pack_off, not_null, typ));
    }
    let pk = parse_primary_key(&b, &names);
    let mut cols = Vec::with_capacity(names.len());
    for i in 0..names.len() {
        let (max_bytes, pack_off, not_null, typ) = raw_meta[i];
        let (fixed_width, len_width) = match typ {
            // MYSQL_TYPE_VARCHAR / VAR_STRING / STRING
            15 | 253 | 254 => {
                // 经验证：utf8 VARCHAR(100)=300 字节仍用 1 字节长度；只有字符数上限 >255
                // 才需要 2 字节。按 utf8 3 字节/字符估算，阈值 765。
                let lw = if max_bytes > 765 { 2 } else { 1 };
                (None, lw)
            }
            // MYSQL_TYPE_DATETIME2
            18 => (Some(5), 1),
            // MYSQL_TYPE_TIMESTAMP2 / TIME2 / DATE / YEAR
            17 => (Some(4), 1),
            19 => (Some(3), 1),
            10 | 14 => (Some(3), 1),
            13 => (Some(1), 1),
            // MYSQL_TYPE_NEWDECIMAL
            246 => {
                let w = if i + 1 < names.len() {
                    let nxt = raw_meta[i + 1].1;
                    let d = nxt.saturating_sub(pack_off) as usize;
                    if d > 0 && d <= 16 {
                        d
                    } else {
                        decimal_width_from_display(max_bytes)
                    }
                } else {
                    decimal_width_from_display(max_bytes)
                };
                (Some(w), 1)
            }
            // 常见定长整数/浮点
            1 => (Some(1), 1),
            2 => (Some(2), 1),
            3 => (Some(4), 1),
            4 => (Some(4), 1),
            5 => (Some(8), 1),
            8 => (Some(8), 1),
            9 => (Some(3), 1),
            // MYSQL_TYPE_TIMESTAMP (老格式 4 字节)
            7 => (Some(4), 1),
            _ => bail!(
                "{} 列 {} 使用了暂未支持的 MySQL 类型 0x{:02x}",
                frm.display(),
                names[i],
                typ
            ),
        };
        cols.push(ColMeta {
            name: names[i].clone(),
            typ,
            max_bytes,
            pack_off,
            not_null,
            fixed_width,
            len_width,
        });
    }
    let nullable: Vec<usize> = cols
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.not_null)
        .map(|(i, _)| i)
        .collect();
    let bitmap_bytes = (nullable.len() + 7) / 8;
    Ok(TableSchema { cols, pk, nullable, bitmap_bytes })
}

fn decode_datetime2(raw: &[u8]) -> String {
    if raw.len() < 5 {
        return String::new();
    }
    let mut v: u64 = 0;
    for b in &raw[..5] {
        v = (v << 8) | *b as u64;
    }
    v &= 0x7f_ffff_ffff;
    let ym = (v >> 22) as u32;
    if ym == 0 {
        return String::new();
    }
    let year = ym / 13;
    let month = ym % 13;
    if month == 0 || month > 12 {
        return String::new();
    }
    let day = ((v >> 17) & 31) as u32;
    let hour = ((v >> 12) & 31) as u32;
    let minute = ((v >> 6) & 63) as u32;
    let sec = (v & 63) as u32;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{sec:02}")
}

fn decode_int(raw: &[u8], typ: u8) -> String {
    match typ {
        // MySQL 整数在 .frm 里无符号标记未必可靠；这里只用于非 PII 列展示，按无符号解。
        1 => raw.first().map(|v| v.to_string()).unwrap_or_default(),
        2 if raw.len() >= 2 => u16::from_be_bytes([raw[0], raw[1]]).to_string(),
        3 | 4 if raw.len() >= 4 => {
            u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]).to_string()
        }
        8 if raw.len() >= 8 => {
            u64::from_be_bytes(raw[..8].try_into().unwrap()).to_string()
        }
        _ => String::new(),
    }
}

fn row_from_page(schema: &TableSchema, page: &[u8], origin: usize, max_origin: usize) -> Result<Vec<String>> {
    let n = schema.cols.len();
    if origin < 5 || origin >= page.len() || origin > max_origin {
        bail!("记录 origin 越界: {origin}");
    }
    let hdr = origin - 5;
    let nbm = schema.bitmap_bytes;
    if hdr < nbm {
        bail!("记录头前缀越界: origin={origin}");
    }
    let bm = &page[hdr - nbm..hdr];
    let mut nulls = vec![false; n];
    for (j, &ci) in schema.nullable.iter().enumerate() {
        let byte_idx = nbm - 1 - (j / 8);
        if bm[byte_idx] & (1u8 << (j % 8)) != 0 {
            nulls[ci] = true;
        }
    }
    // 变长字段长度数组紧挨在 null bitmap 之前，按列逆序存放
    let mut nlb = 0usize;
    for (ci, c) in schema.cols.iter().enumerate() {
        if c.fixed_width.is_none() && !nulls[ci] {
            nlb += c.len_width;
        }
    }
    if hdr < nbm + nlb {
        bail!("记录长度数组越界: origin={origin}");
    }
    let mut lp = hdr - nbm - nlb;
    let mut lens = vec![0usize; n];
    for ci in (0..n).rev() {
        let c = &schema.cols[ci];
        if c.fixed_width.is_some() || nulls[ci] {
            continue;
        }
        if c.len_width == 1 {
            lens[ci] = page[lp] as usize;
            lp += 1;
        } else {
            lens[ci] = u16::from_be_bytes([page[lp], page[lp + 1]]) as usize;
            lp += 2;
        }
    }
    let mut cur = origin;
    let mut vals = vec![String::new(); n];
    // 数据顺序：有主键时先存主键列，紧跟隐藏 DB_TRX_ID(6)+DB_ROLL_PTR(7)，
    // 再按表顺序存其余列；无主键时先 6+6+7=19 字节隐藏列（含 DB_ROW_ID）。
    let mut order: Vec<usize> = Vec::with_capacity(n);
    if let Some(pk) = schema.pk {
        order.push(pk);
        order.extend((0..n).filter(|i| *i != pk));
    } else {
        order.extend(0..n);
        cur += 19;
    }
    for (oi, ci) in order.into_iter().enumerate() {
        let c = &schema.cols[ci];
        if nulls[ci] {
            // COMPACT 记录里 NULL 字段（定长/变长）都不占数据区
            vals[ci].clear();
        } else if let Some(w) = c.fixed_width {
            if cur + w > max_origin {
                bail!("字段 {} 越过记录边界: origin={origin} cur={cur} w={w}", c.name);
            }
            let raw = &page[cur..cur + w];
            cur += w;
            vals[ci] = match c.typ {
                18 => decode_datetime2(raw),
                1 | 2 | 3 | 4 | 8 => decode_int(raw, c.typ),
                // NEWDECIMAL 等暂不转文本：不参与 PII 识别，留空避免产生误报
                _ => String::new(),
            };
        } else {
            let ln = lens[ci];
            if cur + ln > max_origin {
                bail!("字段 {} 越过记录边界: origin={origin} cur={cur} len={ln}", c.name);
            }
            let raw = &page[cur..cur + ln];
            cur += ln;
            vals[ci] = String::from_utf8_lossy(raw)
                .trim_end_matches('\0')
                .to_string();
        }
        if schema.pk.is_some() && oi == 0 {
            cur += 13; // 隐藏 DB_TRX_ID(6) + DB_ROLL_PTR(7)
            if cur > max_origin {
                bail!("隐藏列越过记录边界: origin={origin}");
            }
        }
    }
    Ok(vals)
}

/// 逐行读取 .ibd 中的用户列值（列顺序与 .frm 一致，NULL 为空串）。
/// `max_rows = 0` 表示不限；每行通过 `cb(row_idx, row)` 回调，回调返回 Ok(false) 可提前停止。
pub fn for_each_row<F>(path: &Path, max_rows: u64, mut cb: F) -> Result<IbdStats>
where
    F: FnMut(u64, &[String]) -> Result<bool>,
{
    let frm_path = find_frm(path)?;
    let schema = parse_frm(&frm_path)?;
    let file = File::open(path).with_context(|| format!("打开 .ibd 失败 {}", path.display()))?;
    let file_len = file.metadata()?.len();
    if file_len < PAGE_SIZE as u64 * 4 {
        bail!("{} 太小，不像完整 .ibd", path.display());
    }
    let mut rd = BufReader::with_capacity(4 << 20, file);
    // 读根页（page 3）拿 clustered index 的 index_id
    rd.seek(SeekFrom::Start(3u64 * PAGE_SIZE as u64))?;
    let mut page3 = vec![0u8; PAGE_SIZE];
    rd.read_exact(&mut page3)?;
    let root_type = u16::from_be_bytes([page3[24], page3[25]]);
    if root_type != FIL_PAGE_INDEX {
        bail!(
            "{} 第 3 页不是 INDEX 页（type={root_type}），暂不支持非 InnoDB 或压缩页格式",
            path.display()
        );
    }
    let idx_id = u64::from_be_bytes(page3[66..74].try_into().unwrap());
    rd.seek(SeekFrom::Start(0))?;

    let mut stats = IbdStats::default();
    let mut page = vec![0u8; PAGE_SIZE];
    let n_pages = (file_len / PAGE_SIZE as u64) as usize;
    for pg in 0..n_pages {
        rd.read_exact(&mut page)?;
        stats.bytes_scanned += PAGE_SIZE as u64;
        let typ = u16::from_be_bytes([page[24], page[25]]);
        if typ != FIL_PAGE_INDEX {
            continue;
        }
        let level = u16::from_be_bytes([page[64], page[65]]);
        let page_idx_id = u64::from_be_bytes(page[66..74].try_into().unwrap());
        if level != 0 || page_idx_id != idx_id {
            continue;
        }
        let nrecs = u16::from_be_bytes([page[54], page[55]]) as usize;
        if nrecs == 0 {
            continue;
        }
        stats.leaf_pages += 1;
        let first_off = u16::from_be_bytes([page[97], page[98]]) as usize;
        let mut origin = INFIMUM_ORIGIN + first_off;
        for _ in 0..nrecs {
            if origin < 5 || origin >= PAGE_SIZE {
                break;
            }
            if origin + 8 <= PAGE_SIZE && &page[origin..origin + 8] == b"supremum" {
                break;
            }
            if origin == SUPREMUM_ORIGIN {
                break;
            }
            let next_off = u16::from_be_bytes([page[origin - 2], page[origin - 1]]) as usize;
            if next_off == 0 {
                break;
            }
            let next_origin = origin.saturating_add(next_off);
            // 记录数据/前缀一定落在下一页前缀之前；上限用下一页头起始安全值
            let max_origin = if next_origin >= 17 { next_origin - 5 } else { PAGE_SIZE };
            let row = row_from_page(&schema, &page, origin, max_origin.min(PAGE_SIZE))
                .with_context(|| format!("{} 页 {} 记录 {} 解析失败", path.display(), pg, stats.rows))?;
            let rid = stats.rows;
            stats.rows += 1;
            if max_rows > 0 && stats.rows >= max_rows {
                let _ = cb(rid, &row)?;
                return Ok(stats);
            }
            if !cb(rid, &row)? {
                return Ok(stats);
            }
            if next_origin <= origin {
                break;
            }
            origin = next_origin;
        }
    }
    Ok(stats)
}

/// 把一行值拼成 TSV（内部字段里的 \t/\r/\n 压成空格，避免破坏列对齐）。
pub fn row_to_tsv(row: &[String]) -> String {
    let mut s = String::new();
    for (i, v) in row.iter().enumerate() {
        if i > 0 {
            s.push('\t');
        }
        for ch in v.chars() {
            if ch == '\t' || ch == '\r' || ch == '\n' {
                s.push(' ');
            } else {
                s.push(ch);
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datetime_decode_known() {
        // 1968-07-23 00:00:00（AC01 真实样本）
        let raw = [0x98, 0xfd, 0xee, 0x00, 0x00];
        assert_eq!(decode_datetime2(&raw), "1968-07-23 00:00:00");
    }

    #[test]
    fn decimal_width() {
        assert_eq!(decimal_width_from_display(16), 7);
        assert_eq!(decimal_width_from_display(7), 3);
    }
}
