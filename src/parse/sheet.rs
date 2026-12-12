//! Excel / ODS 解析：xls / xlsx / xlsm / xlsb / ods。
//!
//! 走 calamine（纯 Rust，不需要 Office）。每个工作表：
//!   1) 前几行找表头（能认出 ≥3 个已知列名就直接用，支持列序任意）；
//!   2) 认不出表头就按内容嗅探列类型（身份证/电话/地址/姓名…）；
//!   3) 逐行组装成统一记录，交给写库线程。
//!
//! 断点：表格是二进制容器，没有「字节偏移」可续，这里用
//! `offset = (sheet_index << 32) | row_index` 作为断点，天然可续。

use std::path::Path;

use anyhow::{Context, Result};
use calamine::{open_workbook_auto, Data, Reader};

use super::delimited::{looks_like_person_name, sniff_columns_voted};
use super::{map_header, row_from_fields, Field};
use crate::model::{RawRow, KIND_COUNT};

/// 把单元格变成字符串；数字型去掉无意义的小数点
/// 累计「11 位以上的数字单元格」个数。
///
/// 语料约定全是文本，出现这种单元格说明表格里把电话/身份证按数字存过 ——
/// 这是精度丢失的唯一来源，必须在导入时就能看见，而不是等查出来全是错的人。
static BIG_NUMERIC_CELLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cell_text(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().to_string(),
        Data::Float(f) => {
            // f64 只有 53 位尾数（≈9.007e15）。超过这个范围的整数已经没法精确表示，
            // Excel 里一个 18 位身份证号读出来就是四舍五入后的值（末几位变成 0 或
            // 0128 之类）。这种值绝对不能当身份证/电话用：不同的人会塌缩成同一个
            // 字符串，图上就把毫无关系的人连成一片。宁可丢掉，也不能污染关联。
            if f.abs() > 9_007_199_254_740_992.0 {
                BIG_NUMERIC_CELLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return String::new();
            }
            if f.abs() >= 1e11 {
                BIG_NUMERIC_CELLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0 {
                format!("{}", *f as i64)
            } else {
                format!("{f}")
            }
        }
        Data::Int(i) => {
            if (*i as f64).abs() >= 1e11 {
                BIG_NUMERIC_CELLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            format!("{i}")
        }
        Data::Bool(b) => if *b { "1".into() } else { "0".into() },
        Data::DateTime(dt) => format!("{}", dt.as_f64()),
        Data::DateTimeIso(s) => s.clone(),
        Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("#ERR:{e:?}"),
    }
}

fn row_texts(row: &[Data]) -> Vec<String> {
    row.iter().map(cell_text).collect()
}

/// 表头是否能被识别（返回列映射；识别不出返回 None）
fn header_fields(vals: &[String]) -> Option<Vec<Field>> {
    let mapped: Vec<Field> = vals.iter().map(|v| map_header(v)).collect();
    let known = mapped
        .iter()
        .filter(|f| !matches!(f, Field::Unknown | Field::Ignore))
        .count();
    if known >= 3 {
        Some(mapped)
    } else {
        None
    }
}

/// 解析一个工作簿，从 `from`（sheet 下标, 行号）开始逐行回调。
/// 返回值：最后停在的 (sheet, row)，供调用方记断点。
pub fn parse_workbook<F>(path: &Path, from: (u32, u32), mut on_row: F) -> Result<(u32, u32, u64)>
where
    F: FnMut(u32, u32, RawRow),
{
    let num0 = BIG_NUMERIC_CELLS.load(std::sync::atomic::Ordering::Relaxed);
    let mut wb = open_workbook_auto(path)
        .with_context(|| format!("打开表格失败: {}", path.display()))?;
    let names = wb.sheet_names().to_owned();
    let mut emitted = 0u64;
    let mut last = from;

    for (si, name) in names.iter().enumerate() {
        let si = si as u32;
        if si < from.0 {
            continue;
        }
        let range = match wb.worksheet_range(name) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("跳过工作表 {name}: {e}");
                continue;
            }
        };
        // 不把整张表复制一份：只在内存里留前 8 行做表头/嗅探判断，其余按迭代器走
        let mut iter = range.rows();
        let mut head: Vec<Vec<String>> = Vec::new();
        let mut exhausted = false;
        for _ in 0..8 {
            match iter.next() {
                Some(r) => head.push(row_texts(r)),
                None => {
                    exhausted = true;
                    break;
                }
            }
        }
        if head.is_empty() {
            continue;
        }

        // 表头：前 5 行里找一行能认出 ≥3 个已知列名
        let mut header: Option<(usize, Vec<Field>)> = None;
        for (i, vals) in head.iter().take(5).enumerate() {
            if vals.iter().all(|v| v.is_empty()) {
                continue;
            }
            if let Some(f) = header_fields(vals) {
                header = Some((i, f));
                break;
            }
        }

        let start_row = if si == from.0 { from.1 as usize } else { 0 };
        let (skip, fields) = match header {
            Some((i, f)) => (i + 1, Some(f)),
            None => (start_row, None),
        };

        let begin = start_row.max(skip);

        // ---- 先攒一段样本（最多 200 行），按「整列多数投票」定列类型
        //
        // 以前是逐单元格 sniff：任何 2–4 个汉字都会被判成姓名，于是「工作单位」列的
        // 「青羊分局」「金牛分局」也成了人名 —— 查一个手机号会冒出两个姓名，一个真的
        // 一个单位的。逐单元格猜没有上下文，必然出错；列类型必须按整列统计来定。
        const SAMPLE_ROWS: usize = 200;
        let mut sample: Vec<Vec<String>> = Vec::with_capacity(SAMPLE_ROWS);
        let mut idx = begin;
        while idx < head.len() && sample.len() < SAMPLE_ROWS {
            let vals = std::mem::take(&mut head[idx]);
            sample.push(vals);
            idx += 1;
        }
        if !exhausted {
            while sample.len() < SAMPLE_ROWS {
                match iter.next() {
                    Some(vals) => sample.push(row_texts(vals)),
                    None => break,
                }
            }
        }

        let width = sample
            .iter()
            .map(|r| r.len())
            .max()
            .unwrap_or(0)
            .max(fields.as_ref().map(|f| f.len()).unwrap_or(0));
        let voted = sniff_columns_voted(&sample, width);
        let mut cols: Vec<Field> = Vec::with_capacity(width);
        for i in 0..width {
            let hdr = fields.as_ref().and_then(|f| f.get(i)).copied().unwrap_or(Field::Unknown);
            // 表头认出来的说了算；表头缺失/认不出才用整列投票的结果
            cols.push(if matches!(hdr, Field::Unknown) { voted[i] } else { hdr });
        }
        let cols_empty = cols.iter().all(|f| matches!(f, Field::Unknown | Field::Ignore));

        let mut emit_row = |vals: Vec<String>, idx: usize| {
            if !vals.iter().any(|v| !v.is_empty()) {
                return;
            }
            let mut pairs: Vec<(Field, String)> = Vec::with_capacity(vals.len());
            let mut has_name = false;
            let mut unknown: Vec<(usize, &String)> = Vec::new();
            for (i, v) in vals.iter().enumerate() {
                if v.trim().is_empty() {
                    continue;
                }
                match cols.get(i).copied().unwrap_or(Field::Unknown) {
                    Field::Ignore => {}
                    Field::Unknown => unknown.push((i, v)),
                    f => {
                        if matches!(f, Field::Name | Field::Family) {
                            has_name = true;
                        }
                        pairs.push((f, v.clone()));
                    }
                }
            }
            // 整列没定出类型的列：只在「这一行还没有姓名」时，才把像人名的值补成姓名。
            // 这样既救得回没有表头的姓名列，也不会把单位/备注混进人名。
            if !has_name {
                if let Some((_, v)) = unknown.iter().find(|(_, v)| looks_like_person_name(v)) {
                    pairs.push((Field::Name, v.to_string()));
                }
            }
            for row in crate::parse::rows_of(&pairs, 0) {
                if row.ents.len() >= 2 {
                    on_row(si, idx as u32, row);
                    emitted += 1;
                }
            }
        };

        if cols_empty {
            // 一列都没认出来（纯文本表、说明页）：整张表跳过，不要产出垃圾记录
            eprintln!("跳过工作表 {name}: 认不出任何人员字段");
            continue;
        }

        let mut row_idx = begin;
        for vals in sample {
            emit_row(vals, row_idx);
            row_idx += 1;
            last = (si, row_idx as u32);
        }
        if !exhausted {
            for vals in iter {
                emit_row(row_texts(vals), row_idx);
                row_idx += 1;
                last = (si, row_idx as u32);
            }
        }
        let _ = KIND_COUNT;
    }
    let big = BIG_NUMERIC_CELLS.load(std::sync::atomic::Ordering::Relaxed) - num0;
    if big > 0 {
        eprintln!(
            "  {}: {big} 个 11 位以上的数字单元格（表格按数字存了电话/身份证，值可能已被四舍五入）；文本格式导出可避免",
            path.display()
        );
    }
    Ok((last.0, last.1, emitted))
}

/// 是否是表格类文件
pub fn is_sheet(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("xls") | Some("xlsx") | Some("xlsm") | Some("xlsb") | Some("ods") | Some("xlsb")
    )
}
