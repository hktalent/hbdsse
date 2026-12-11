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

use super::delimited::sniff_columns;
use super::{map_header, row_from_fields, Field};
use crate::model::{RawRow, KIND_COUNT};

/// 把单元格变成字符串；数字型去掉无意义的小数点
fn cell_text(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().to_string(),
        Data::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{}", *f as i64)
            } else {
                format!("{f}")
            }
        }
        Data::Int(i) => format!("{i}"),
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

        // 没有表头：用第一行数据嗅探列（18 位证号 / 11 位手机 / 含「省市区路」的地址 / 2~4 字姓名）
        let sniffed = if fields.is_none() {
            let sample = head.get(skip).cloned().unwrap_or_default();
            Some(sniff_columns(&sample))
        } else {
            None
        };

        let begin = start_row.max(skip);
        let cols: Vec<Field> = match (&fields, &sniffed) {
            (Some(f), _) => f.clone(),
            (None, Some(s)) => s.clone(),
            _ => Vec::new(),
        };

        // 先把 head 里已读的 8 行过一遍，再继续用迭代器
        let mut idx = begin;
        let mut emit_row = |vals: Vec<String>, idx: usize| {
            if vals.iter().any(|v| !v.is_empty()) {
                let mut pairs: Vec<(Field, String)> = Vec::with_capacity(vals.len());
                for (i, v) in vals.iter().enumerate() {
                    let f = cols.get(i).copied().unwrap_or(Field::Unknown);
                    if matches!(f, Field::Ignore) {
                        continue;
                    }
                    if f == Field::Unknown {
                        let guess = sniff_columns(&[v.clone()]);
                        pairs.push((guess.first().copied().unwrap_or(Field::Unknown), v.clone()));
                    } else {
                        pairs.push((f, v.clone()));
                    }
                }
                if let Some(row) = row_from_fields(&pairs) {
                    if row.ents.len() >= 2 {
                        on_row(si, idx as u32, row);
                        emitted += 1;
                    }
                }
            }
        };

        while idx < head.len() {
            let vals = std::mem::take(&mut head[idx]);
            emit_row(vals, idx);
            idx += 1;
            last = (si, idx as u32);
        }
        if !exhausted {
            for vals in iter {
                let vals = row_texts(vals);
                emit_row(vals, idx);
                idx += 1;
                last = (si, idx as u32);
            }
        }
        let _ = KIND_COUNT;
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
