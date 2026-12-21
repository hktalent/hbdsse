//! 统一数据导入抽象层。
//!
//! 把「文件格式」和「该格式的具体实现」分开：
//!   - `Family` 是逻辑格式（关系型 SQL dump、分隔文本、表格、vCard、Oracle DMP、InnoDB .ibd…）；
//!   - `ImplSpec` 是某一种格式下的具体实现（CSV / TSV / 竖线、MySQL / Oracle / 通用 SQL、
//!     xls / xlsx / xlsb / ods、vCard 2.1 / 3.0、DMP v9 / v10、InnoDB compact / dynamic）。
//!
//! 同一个 Family 可以注册任意多个实现，按扩展名/优先级自动选择；以后新增一种方言或
//! 新容器格式，只需在 `IMPLS` 里加一条描述并在对应解析器里分派，不用再改 ingest/seg
//! 里的 if-else 链。ingest（redb 库）、build（分段库）、scan（诊断）共用这里的判定。

use anyhow::{anyhow, bail, Result};
use std::path::{Path, PathBuf};

use crate::parse::Format;

pub mod dedup;
pub mod sqlzip;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Labeled,
    Delimited,
    Sql,
    Regex,
    Vcf,
    Sheet,
    Dmp,
    Ibd,
}

impl Family {
    pub fn as_str(self) -> &'static str {
        match self {
            Family::Labeled => "labeled",
            Family::Delimited => "delimited",
            Family::Sql => "sql",
            Family::Regex => "regex",
            Family::Vcf => "vcf",
            Family::Sheet => "sheet",
            Family::Dmp => "dmp",
            Family::Ibd => "ibd",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Family::Labeled => "标签式文本",
            Family::Delimited => "分隔文本",
            Family::Sql => "SQL 数据文件",
            Family::Regex => "自定义正则",
            Family::Vcf => "vCard 名片",
            Family::Sheet => "Excel / ODS 表格",
            Family::Dmp => "Oracle DMP 导出",
            Family::Ibd => "MySQL InnoDB .ibd",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ImplSpec {
    pub id: &'static str,
    pub family: Family,
    pub extensions: &'static [&'static str],
    /// 数值越大越优先（同扩展名多实现时）
    pub priority: u8,
    pub description: &'static str,
}

/// 导入实现注册表：每种格式至少注册两种实现，便于按方言/版本细分与灰度替换。
pub const IMPLS: &[ImplSpec] = &[
    ImplSpec { id: "delimited.csv", family: Family::Delimited, extensions: &["csv"], priority: 90, description: "逗号分隔，带引号转义" },
    ImplSpec { id: "delimited.tsv", family: Family::Delimited, extensions: &["tsv"], priority: 90, description: "Tab 分隔" },
    ImplSpec { id: "delimited.psv", family: Family::Delimited, extensions: &["psv"], priority: 85, description: "竖线/分号分隔" },
    ImplSpec { id: "delimited.generic", family: Family::Delimited, extensions: &["dsv", "dat", "log", "lst", "data"], priority: 50, description: "自动嗅探分隔符" },
    ImplSpec { id: "sql.mysql", family: Family::Sql, extensions: &["sql"], priority: 100, description: "MySQL dump：反引号标识符 + 批量 INSERT" },
    ImplSpec { id: "sql.oracle", family: Family::Sql, extensions: &["sql"], priority: 90, description: "Oracle/ANSI dump：双引号标识符 + INSERT INTO ... VALUES" },
    ImplSpec { id: "sql.generic", family: Family::Sql, extensions: &["sql", "ddl"], priority: 50, description: "通用 SQL INSERT 解析兜底" },
    ImplSpec { id: "sql.sqlzip", family: Family::Sql, extensions: &["sql.zip"], priority: 110, description: "*.sql.zip：非标准压缩数据流（raw deflate / gzip / zlib / 单文件 zip）" },
    ImplSpec { id: "labeled.zh", family: Family::Labeled, extensions: &["txt", "log"], priority: 80, description: "姓名/身份证/电话/地址 中文键值文本" },
    ImplSpec { id: "labeled.auto", family: Family::Labeled, extensions: &[], priority: 40, description: "无扩展名文本自动嗅探" },
    ImplSpec { id: "regex.named", family: Family::Regex, extensions: &[], priority: 60, description: "用户自定义命名捕获组" },
    ImplSpec { id: "regex.auto", family: Family::Regex, extensions: &[], priority: 30, description: "用户自定义正则兼容模式" },
    ImplSpec { id: "vcf.vcard21", family: Family::Vcf, extensions: &["vcf", "vcard"], priority: 100, description: "vCard 2.1" },
    ImplSpec { id: "vcf.vcard3", family: Family::Vcf, extensions: &["vcf", "vcard"], priority: 90, description: "vCard 3.0/4.0" },
    ImplSpec { id: "sheet.xls", family: Family::Sheet, extensions: &["xls"], priority: 100, description: "Legacy Excel BIFF (xls)" },
    ImplSpec { id: "sheet.xlsx", family: Family::Sheet, extensions: &["xlsx", "xlsm"], priority: 100, description: "Excel OOXML (xlsx/xlsm)" },
    ImplSpec { id: "sheet.xlsb", family: Family::Sheet, extensions: &["xlsb"], priority: 100, description: "Excel 二进制 OOXML (xlsb)" },
    ImplSpec { id: "sheet.ods", family: Family::Sheet, extensions: &["ods"], priority: 100, description: "OpenDocument 表格" },
    ImplSpec { id: "dmp.oracle_exp_v10", family: Family::Dmp, extensions: &["dmp"], priority: 100, description: "Oracle Data Pump / exp v10" },
    ImplSpec { id: "dmp.oracle_exp_v9", family: Family::Dmp, extensions: &["dmp"], priority: 80, description: "Oracle exp v9 兼容" },
    ImplSpec { id: "ibd.innodb_compact", family: Family::Ibd, extensions: &["ibd"], priority: 100, description: "InnoDB COMPACT / DYNAMIC 16KB 页" },
    ImplSpec { id: "ibd.innodb_dynamic", family: Family::Ibd, extensions: &["ibd"], priority: 90, description: "InnoDB DYNAMIC 行格式" },
    ImplSpec { id: "text.plain", family: Family::Delimited, extensions: &[], priority: 10, description: "无扩展名纯文本" },
];

pub fn impls_for(family: Family) -> Vec<&'static ImplSpec> {
    IMPLS.iter().filter(|s| s.family == family).collect()
}

pub fn all_impls() -> &'static [ImplSpec] {
    IMPLS
}

pub fn family_from_format(f: Format) -> Option<Family> {
    match f {
        Format::Auto => None,
        Format::Labeled => Some(Family::Labeled),
        Format::Delimited => Some(Family::Delimited),
        Format::Sql => Some(Family::Sql),
        Format::Regex => Some(Family::Regex),
        Format::Vcf => Some(Family::Vcf),
        Format::Ibd => Some(Family::Ibd),
        Format::Dmp => Some(Family::Dmp),
    }
}

/// 根据 `--format` 或扩展名选具体实现；同一格式多个实现按 priority 从高到低返回第一个匹配。
pub fn resolve_impl(path: &Path, forced: Format) -> Option<&'static ImplSpec> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    if let Some(fam) = family_from_format(forced) {
        // 扩展名匹配的优先，其次该格式任意实现
        let mut cands: Vec<&'static ImplSpec> =
            IMPLS.iter().filter(|s| s.family == fam).collect();
        cands.sort_by_key(|s| std::cmp::Reverse(s.priority));
        if let Some(e) = ext.as_deref() {
            if let Some(hit) = cands.iter().find(|s| s.extensions.contains(&e)) {
                return Some(*hit);
            }
        }
        return cands.into_iter().next();
    }
    resolve_by_ext(path)
}

pub fn resolve_by_ext(path: &Path) -> Option<&'static ImplSpec> {
    if sqlzip::is_sql_zip_path(path) {
        return IMPLS.iter().find(|s| s.id == "sql.sqlzip");
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    if ext == "sql" {
        // 扩展名相同：按方言优先级（mysql > oracle > generic）；具体语句兼容由 SqlParser 处理
        let mut c: Vec<&'static ImplSpec> = IMPLS
            .iter()
            .filter(|s| s.family == Family::Sql && s.extensions.contains(&ext.as_str()))
            .collect();
        c.sort_by_key(|s| std::cmp::Reverse(s.priority));
        return c.into_iter().next();
    }
    let mut hits: Vec<&'static ImplSpec> = IMPLS
        .iter()
        .filter(|s| s.extensions.contains(&ext.as_str()))
        .collect();
    hits.sort_by_key(|s| std::cmp::Reverse(s.priority));
    hits.into_iter().next()
}

/// 所有受支持的扩展名（供 collect_files 白名单和文档统一使用）。
pub fn is_supported_extension(ext: &str) -> bool {
    let e = ext.to_ascii_lowercase();
    IMPLS
        .iter()
        .any(|s| s.extensions.iter().any(|x| x.eq_ignore_ascii_case(&e)))
        || matches!(e.as_str(), "vcard" | "xlsm")
}

/// ingest / scan 的统一路由结果：把扩展名、`--format` 和容器魔数收敛到一次判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Labeled,
    Delimited,
    Sql,
    Regex,
    Vcf,
    Sheet,
    Dmp,
    Ibd,
}

pub fn route(path: &Path, forced: Format) -> Route {
    match forced {
        Format::Auto => {
            if crate::parse::sheet::is_sheet(path) {
                return Route::Sheet;
            }
            match resolve_by_ext(path).map(|s| s.family) {
                Some(Family::Sheet) => Route::Sheet,
                Some(Family::Ibd) => Route::Ibd,
                Some(Family::Dmp) => Route::Dmp,
                Some(Family::Vcf) => Route::Vcf,
                Some(Family::Sql) => Route::Sql,
                Some(Family::Labeled) => Route::Labeled,
                Some(Family::Regex) => Route::Regex,
                Some(Family::Delimited) => Route::Delimited,
                None => Route::Delimited,
            }
        }
        Format::Labeled => Route::Labeled,
        Format::Delimited => Route::Delimited,
        Format::Sql => Route::Sql,
        Format::Regex => Route::Regex,
        Format::Vcf => Route::Vcf,
        Format::Ibd => Route::Ibd,
        Format::Dmp => Route::Dmp,
    }
}

pub fn is_sheet_ext(path: &Path) -> bool {
    resolve_by_ext(path)
        .map(|s| s.family == Family::Sheet)
        .unwrap_or(false)
}

pub fn is_ibd_ext(path: &Path) -> bool {
    resolve_by_ext(path)
        .map(|s| s.family == Family::Ibd)
        .unwrap_or(false)
}

pub fn is_dmp_ext(path: &Path) -> bool {
    resolve_by_ext(path)
        .map(|s| s.family == Family::Dmp)
        .unwrap_or(false)
}

/// 递归收集 `.dmp` 文件（只收 dmp，避免扫描 sg 目录时碰到几十 GB 的其他文件）。
pub fn collect_dmp_files(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for ent in std::fs::read_dir(dir)? {
            let ent = ent?;
            let p = ent.path();
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            if p.is_dir() {
                walk(&p, out)?;
            } else if p.is_file() && is_dmp_ext(&p) {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            walk(p, &mut out)?;
        } else if p.is_file() && is_dmp_ext(p) {
            out.push(p.clone());
        }
    }
    out.sort();
    Ok(out)
}

/// 把输入里的 `.dmp` 统一抽取成 TSV 目录：
///   - `only_dmp = true`：只返回抽取出的 TSV 目录（没有 dmp 直接报错）；
///   - `only_dmp = false`：混合模式，保留原始输入里的非 dmp 文件与目录（目录后续遍历会跳过
///     `.dmp`），并追加抽取出的 TSV 目录。这样 `--input a.dmp b.dmp some_dir --db` 这种
///     混合写法也能同时处理 dmp 和目录里的 txt/csv/sql/xls/ibd 等格式。
/// 抽取缓存放在 `<db>.dmp-out/<表名>-<路径指纹>/`，同一 dmp 可断点续跑，换文件不会串缓存。
pub fn expand_inputs(
    inputs: &[PathBuf],
    cache_root: &Path,
    only_dmp: bool,
) -> Result<Vec<PathBuf>> {
    let dmps_raw = collect_dmp_files(inputs)?;
    if dmps_raw.is_empty() && only_dmp {
        bail!(
            "输入中没有找到 .dmp 文件（检查 --input 路径；只处理 dmp 时请把目录或 .dmp 文件传进来）"
        );
    }
    let mut dirs = Vec::new();
    if !dmps_raw.is_empty() {
        let dd = dedup::dedup_files(dmps_raw, None)?;
        dedup::print_report(&dd);
        let dmps = dd.kept;
        std::fs::create_dir_all(cache_root)?;
        for dmp in dmps.iter() {
            let stem = dmp
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("dump")
                .replace(' ', "_");
            let out = cache_root.join(format!("{stem}-{:016x}", crate::seg::path_fp(dmp)));
            eprintln!(
                "DMP 抽取{}：{} → {}",
                if only_dmp { "（只处理 dmp）" } else { "（混合输入）" },
                dmp.display(),
                out.display()
            );
            crate::dmp::run(&crate::dmp::DmpOpts {
                input: dmp.clone(),
                out: out.clone(),
                tables: Vec::new(),
                max_rows: 0,
                scan: false,
                min_ents: 2,
                show: 0,
                resume: true,
            })
            .map_err(|e| anyhow!("处理 DMP 失败 {}: {e:#}", dmp.display()))?;
            dirs.push(out);
        }
    }
    if only_dmp {
        return Ok(dirs);
    }
    // 混合模式：显式传入的 .dmp 文件由抽取目录替代；目录原样保留（收集时会跳过 .dmp）
    let mut out: Vec<PathBuf> = inputs
        .iter()
        .filter(|p| !(p.is_file() && is_dmp_ext(p)))
        .cloned()
        .collect();
    out.extend(dirs);
    Ok(out)
}

/// `--only-dmp`：只处理输入里的 dmp 文件（自动抽取为 TSV 目录后再走正常导入）。
pub fn prepare_only_dmp(inputs: &[PathBuf], cache_root: &Path) -> Result<Vec<PathBuf>> {
    expand_inputs(inputs, cache_root, true)
}

/// 由库路径生成 dmp 抽取缓存目录（与库同级，方便复用/清理）。
pub fn dmp_cache_dir(db: &Path) -> PathBuf {
    let mut s = db.as_os_str().to_os_string();
    s.push(".dmp-out");
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_family_has_multiple_impls() {
        for fam in [
            Family::Labeled,
            Family::Delimited,
            Family::Sql,
            Family::Regex,
            Family::Vcf,
            Family::Sheet,
            Family::Dmp,
            Family::Ibd,
        ] {
            assert!(
                impls_for(fam).len() >= 2,
                "格式 {:?} 应支持至少两种实现",
                fam
            );
        }
    }

    #[test]
    fn resolve_ibd_impl() {
        let s = resolve_impl(Path::new("/tmp/ac01.ibd"), Format::Auto).unwrap();
        assert_eq!(s.family, Family::Ibd);
        assert!(s.id.starts_with("ibd."));
    }

    #[test]
    fn route_common_extensions() {
        assert_eq!(route(Path::new("/tmp/a.csv"), Format::Auto), Route::Delimited);
        assert_eq!(route(Path::new("/tmp/a.sql"), Format::Auto), Route::Sql);
        assert_eq!(route(Path::new("/tmp/a.xls"), Format::Auto), Route::Sheet);
        assert_eq!(route(Path::new("/tmp/a.vcf"), Format::Auto), Route::Vcf);
        assert_eq!(route(Path::new("/tmp/a.ibd"), Format::Auto), Route::Ibd);
        assert_eq!(route(Path::new("/tmp/a.dmp"), Format::Auto), Route::Dmp);
        assert_eq!(route(Path::new("/tmp/a.bin"), Format::Sql), Route::Sql);
    }
}
