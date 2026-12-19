//! `scan`：不写库，只回答「文件读到什么、为什么没入库」。
//!
//! 排查 0 条记录的现场工具。对每个文件给出：
//!   - 能不能遍历到、多大、后缀是否在白名单
//!   - 编码判定（UTF-8 / GB18030）
//!   - 前几行原文（不可打印字符转义，截断）
//!   - 按哪种形态解析（标签式 / 分隔符 / SQL）、切出几列
//!   - 抽样 N 行里：多少行产出了 ≥2 个实体，多少行被丢弃，各类型多少

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::model::{Kind, RawRow};
use crate::parse::{self, delimited::DelimParser, labeled};

pub struct ScanOpts {
    pub inputs: Vec<PathBuf>,
    pub limit: u64,
    pub show: usize,
}

fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// 把一行的不可打印字符转义，方便看清结构（\t 显示成 →，控制符显示成 \xNN）
fn visible(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        match ch {
            '\r' | '\n' => out.push_str("⏎"),
            '\t' => out.push('→'),
            '|' => out.push('❙'),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
            '\u{FFFD}' => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

/// 编码判定：整行能按 UTF-8 解就是 UTF-8，否则按 GB18030
fn enc_of(b: &[u8]) -> &'static str {
    if std::str::from_utf8(b).is_ok() {
        "UTF-8"
    } else {
        "GB18030"
    }
}

/// 数一下候选分隔符出现了几次
fn delim_stats(line: &str) -> Vec<(&'static str, usize)> {
    let mut v = vec![
        (",", line.matches(',').count()),
        ("\\t", line.matches('\t').count()),
        ("|", line.matches('|').count()),
        (";", line.matches(';').count()),
        ("空格", line.matches(' ').count()),
    ];
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v
}

fn show_row(r: &RawRow) {
    let mut parts: Vec<String> = Vec::new();
    for e in r.ents.iter().take(8) {
        parts.push(format!("{}={}", e.kind.as_str(), e.key));
    }
    println!("      解析 -> {}", parts.join("  "));
}

/// 表格文件专用：逐行打印「这一行被解析成了哪些实体」。
/// 一行应该只对应一个人 —— 用它可以一眼看出某列被错判成了姓名/电话。
fn scan_sheet(path: &Path, limit: u64, show: usize) -> Result<(u64, u64, [u64; 6])> {
    let md = std::fs::metadata(path)?;
    println!("\n== {} ==", path.display());
    println!("   表格 {} · 每行实体如下（一行的实体必须互相对应）", human(md.len()));
    let mut kinds = [0u64; 6];
    let mut rows = 0u64;
    let mut ok = 0u64;
    let mut shown = 0usize;
    let cap = limit.max(show as u64).min(10000);
    crate::parse::sheet::parse_workbook(path, (0, 0), |_si, ridx, row| {
        rows += 1;
        if row.ents.len() >= 2 {
            ok += 1;
        }
        for e in &row.ents {
            let i = e.kind as usize;
            if i < 6 {
                kinds[i] += 1;
            }
        }
        if shown < cap as usize {
            shown += 1;
            let parts: Vec<String> = row
                .ents
                .iter()
                .map(|e| format!("{}={}", kind_name(e.kind), e.key))
                .collect();
            println!("   L{ridx:<5} {}", parts.join("  "));
        }
    })?;
    println!("   合计 {} 行，其中 {} 行可入库", rows, ok);
    Ok((rows, ok, kinds))
}

fn kind_name(k: crate::model::Kind) -> &'static str {
    k.as_str()
}

fn scan_ibd(path: &Path, limit: u64, show: usize) -> Result<(u64, u64, [u64; 6])> {
    let md = std::fs::metadata(path)?;
    println!("\n== {} ==", path.display());
    println!("   MySQL InnoDB 表空间 {} · 通过同名 .frm 解析列", human(md.len()));
    let frm = match crate::parse::ibd::find_frm(path) {
        Ok(p) => p,
        Err(e) => {
            println!("   ❌ {e:#}");
            return Ok((0, 0, [0; 6]));
        }
    };
    match crate::parse::ibd::parse_frm(&frm) {
        Ok(sch) => {
            let cols: Vec<&str> = sch.cols.iter().map(|c| c.name.as_str()).collect();
            println!(
                "   表结构 {}：{} 列 · 主键 {} · 预检 {} 列允许 NULL",
                frm.display(),
                cols.len(),
                sch.pk.map(|i| sch.cols[i].name.as_str()).unwrap_or("(无，隐藏 DB_ROW_ID)"),
                sch.nullable.len()
            );
            if show > 0 {
                println!("   列：{}", cols.join(", "));
            }
        }
        Err(e) => {
            println!("   ❌ .frm 解析失败：{e:#}");
            return Ok((0, 0, [0; 6]));
        }
    }
    let cap = limit.max(show as u64).min(10000);
    let mut kinds = [0u64; 6];
    let mut rows = 0u64;
    let mut ok = 0u64;
    let mut shown = 0usize;
    let mut delim = DelimParser::new(Some(b'\t'));
    let st = crate::parse::ibd::for_each_row(path, cap, |ridx, vals| {
        let line = crate::parse::ibd::row_to_tsv(vals);
        let mut got: Vec<RawRow> = Vec::new();
        if let Some(r) = delim.feed(&line) {
            got.push(r);
        }
        got.extend(delim.drain());
        for row in got {
            rows += 1;
            if row.ents.len() >= 2 {
                ok += 1;
            }
            for e in &row.ents {
                let i = e.kind as usize;
                if i < 6 {
                    kinds[i] += 1;
                }
            }
            if shown < show {
                shown += 1;
                let parts: Vec<String> = row
                    .ents
                    .iter()
                    .map(|e| format!("{}={}", kind_name(e.kind), e.key))
                    .collect();
                println!("   L{ridx:<5} {}", parts.join("  "));
            }
        }
        Ok(true)
    });
    match st {
        Ok(st) => {
            for row in delim.finish() {
                rows += 1;
                if row.ents.len() >= 2 {
                    ok += 1;
                }
            }
            println!("   扫描 {} 个叶页 · {} 行，其中 {} 行可入库", st.leaf_pages, st.rows, ok);
            if st.rows > 0 && ok == 0 {
                println!("   提示：大表抽样前 {} 行可能没有 PII，可增大 --limit 再试", cap);
            }
            Ok((rows, ok, kinds))
        }
        Err(e) => {
            println!("   ❌ .ibd 解析失败：{e:#}");
            Ok((rows, ok, kinds))
        }
    }
}

fn scan_one(path: &Path, limit: u64, show: usize) -> Result<(u64, u64, [u64; 6])> {
    match crate::import::route(path, parse::Format::Auto) {
        crate::import::Route::Sheet => return scan_sheet(path, limit, show),
        crate::import::Route::Ibd => return scan_ibd(path, limit, show),
        crate::import::Route::Dmp => {
            println!("\n== {} ==", path.display());
            println!("   这是 Oracle .dmp 导出文件：请用 dmp --input <file> --out <dir> 抽取，");
            println!("   或 build/ingest --only-dmp --input <file> 自动抽取为 TSV 后导入。");
            return Ok((0, 0, [0; 6]));
        }
        _ => {}
    }
    let md = std::fs::metadata(path)?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("(无)")
        .to_ascii_lowercase();
    println!("\n== {} ==", path.display());
    println!("   大小 {} · 后缀 {}", human(md.len()), ext);

    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            println!("   ❌ 打不开：{e}");
            return Ok((0, 0, [0; 6]));
        }
    };
    let mut rd = BufReader::with_capacity(1 << 20, f);
    let mut raw: Vec<u8> = Vec::new();
    let mut head: Vec<String> = Vec::new();
    let mut enc_seen = "UTF-8";
    while head.len() < 8 {
        raw.clear();
        let n = rd.read_until(b'\n', &mut raw)?;
        if n == 0 {
            break;
        }
        enc_seen = enc_of(&raw);
        let s = parse::decode_bytes(&raw);
        if !s.trim().is_empty() {
            head.push(s);
        }
    }
    if head.is_empty() {
        println!("   ⚠️ 文件是空的，或前 8 行全为空行");
        return Ok((0, 0, [0; 6]));
    }
    println!("   编码 {enc_seen}");

    println!("   前 {} 行原文（→=Tab，❙=竖线，⏎=换行）：", head.len().min(show));
    for (i, l) in head.iter().take(show).enumerate() {
        println!("     L{i} [{} 字] {}", l.trim_end().chars().count(), visible(l.trim_end(), 150));
    }

    let d = delim_stats(&head[0]);
    let dstr: Vec<String> = d.iter().filter(|(_, c)| *c > 0).take(3).map(|(k, c)| format!("{k}×{c}")).collect();
    println!("   首行分隔符统计：{}", if dstr.is_empty() { "一个都没有（疑似定长/空格对齐/整行文本）".into() } else { dstr.join("  ") });

    // 与 ingest 相同的判定顺序
    let is_sql = ext == "sql";
    let lab_hits = head.iter().filter(|l| labeled::looks_labeled(l)).count();
    let del_hits = head.iter().filter(|l| parse::looks_delimited(l)).count();
    let use_labeled = !is_sql && lab_hits > 0 && lab_hits >= del_hits;
    println!(
        "   判定：{}（标签式 {lab_hits}/{} 行，分隔符 {del_hits}/{} 行）",
        if is_sql { "SQL INSERT" } else if use_labeled { "标签式 姓名:xx 电话:xx" } else { "分隔符切分" },
        head.len(),
        head.len()
    );

    // 重新从头扫，统计
    let f = std::fs::File::open(path)?;
    let mut rd = BufReader::with_capacity(8 << 20, f);
    let mut lines = 0u64;
    let mut ok = 0u64;
    let mut per_kind = [0u64; 6];
    let mut delim = DelimParser::new(None);
    let mut sqlp = crate::parse::sql::SqlParser::new();
    let mut stmt = crate::parse::sql::SqlSplitter::new();
    let mut shown = 0usize;
    let mut bad_samples = 0usize;
    let mut raw: Vec<u8> = Vec::new();

    loop {
        raw.clear();
        let n = rd.read_until(b'\n', &mut raw)?;
        if n == 0 || lines >= limit {
            break;
        }
        lines += 1;
        let s = parse::decode_bytes(&raw);
        let rows: Vec<RawRow> = if is_sql {
            let mut out = Vec::new();
            for st in stmt.push(&raw) {
                out.extend(sqlp.parse(&st));
            }
            out
        } else if use_labeled {
            labeled::parse_line(&s).into_iter().collect()
        } else {
            {
                let mut got: Vec<RawRow> = Vec::new();
                if let Some(r) = delim.feed(&s) {
                    got.push(r);
                }
                got.extend(delim.drain());
                got
            }
        };
        if rows.is_empty() {
            if bad_samples < 2 && !s.trim().is_empty() {
                println!("     丢弃样本 L{}: {}", lines - 1, visible(s.trim_end(), 120));
                bad_samples += 1;
            }
            continue;
        }
        for r in rows {
            if r.ents.len() < 2 {
                continue;
            }
            ok += 1;
            for e in &r.ents {
                per_kind[e.kind as usize] += 1;
            }
            if shown < 3 {
                show_row(&r);
                shown += 1;
            }
        }
    }

    // 收尾：分隔符解析器前 8 行是预热（攒一批再定案），不足 8 行的小文件
    // 全在缓冲里，不 finish 就会误报「0 行生效」
    if !is_sql && !use_labeled {
        for r in delim.finish() {
            if r.ents.len() < 2 {
                continue;
            }
            ok += 1;
            for e in &r.ents {
                per_kind[e.kind as usize] += 1;
            }
            if shown < 3 {
                show_row(&r);
                shown += 1;
            }
        }
    }

    println!("   抽样 {lines} 行 → 生效 {ok} 行");
    if ok == 0 {
        println!("   ❌ 一行都没生效：切出来的字段没有映射到已知类型");
    } else {
        let parts: Vec<String> = Kind::ALL
            .iter()
            .map(|k| format!("{}={}", k.as_str(), per_kind[*k as usize]))
            .collect();
        println!("   实体：{}", parts.join("  "));
    }
    Ok((lines, ok, per_kind))
}

pub fn run(o: ScanOpts) -> Result<()> {
    println!("== 扫描 {} 个输入 ==", o.inputs.len());
    for p in &o.inputs {
        println!("   {}", p.display());
    }

    let files = crate::ingest::collect_files(&o.inputs)?;
    if files.is_empty() {
        println!("\n❌ 一个可解析的文件都没找到。");
        println!("   可能原因：目录读不了（macOS 磁盘访问权限）、后缀不在白名单、或传入路径不存在。");
        return Ok(());
    }
    println!("\n找到 {} 个待解析文件：", files.len());
    for f in files.iter().take(50) {
        let sz = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        println!("   {:>10}  {}", human(sz), f.display());
    }
    if files.len() > 50 {
        println!("   …… 其余 {} 个略", files.len() - 50);
    }

    let mut t_lines = 0u64;
    let mut t_ok = 0u64;
    let mut t_kind = [0u64; 6];
    for f in files.iter().take(3) {
        let (l, ok, pk) = scan_one(f, o.limit, o.show)?;
        t_lines += l;
        t_ok += ok;
        for i in 0..6 {
            t_kind[i] += pk[i];
        }
    }

    println!("\n== 合计（前 {} 个文件）==", files.len().min(3));
    println!("   抽样 {} 行，生效 {} 行", t_lines, t_ok);
    let parts: Vec<String> = Kind::ALL
        .iter()
        .map(|k| format!("{}={}", k.as_str(), t_kind[*k as usize]))
        .collect();
    println!("   实体：{}", parts.join("  "));
    if t_ok == 0 {
        println!("\n👉 结论：读到了内容，但没有解析成记录。把上面「前 N 行原文」发我，我按真实格式加解析规则；");
        println!("   或者自己用 --format regex --pattern 直接指定。");
    } else {
        println!("\n👉 解析正常。如果 ingest 仍然 0 条，检查是否加了 --reset 又指错了库。");
    }
    Ok(())
}
// ───────────────────────── why：这条数据为什么没进库 ─────────────────────────

pub struct WhyOpts {
    pub inputs: Vec<PathBuf>,
    pub text: String,
    pub max: usize,
    pub db: Option<PathBuf>,
}

fn ent_line(r: &RawRow) -> String {
    let mut v: Vec<String> = Vec::new();
    for e in r.ents.iter().take(10) {
        v.push(format!("{}={}", e.kind.as_str(), e.key));
    }
    format!("{} 个实体：{}", r.ents.len(), v.join("  "))
}

/// 定位包含目标文本的原始行，并把它在各解析器下的结果都摊开
pub fn why(o: WhyOpts) -> Result<()> {
    println!("== 找「{}」==", o.text);
    let files = crate::ingest::collect_files(&o.inputs)?;
    if files.is_empty() {
        println!("❌ 没有可解析的文件");
        return Ok(());
    }
    let needle = o.text.as_str();
    let mut hits = 0usize;

    for f in &files {
        // 文件级判定：和前 8 行一致，决定 auto 会走哪条路
        let mut use_labeled = false;
        {
            let fh = std::fs::File::open(f)?;
            let mut r = BufReader::with_capacity(1 << 20, fh);
            let mut buf = Vec::new();
            let mut head: Vec<String> = Vec::new();
            while head.len() < 8 {
                buf.clear();
                if r.read_until(b'\n', &mut buf)? == 0 {
                    break;
                }
                let s = parse::decode_bytes(&buf);
                if !s.trim().is_empty() {
                    head.push(s);
                }
            }
            let lab = head.iter().filter(|l| labeled::looks_labeled(l)).count();
            let del = head.iter().filter(|l| parse::looks_delimited(l)).count();
            use_labeled = lab > 0 && lab >= del;
        }

        let fh = std::fs::File::open(f)?;
        let mut r = BufReader::with_capacity(8 << 20, fh);
        let mut buf = Vec::new();
        let mut no = 0u64;
        let mut delim = DelimParser::new(None);
        loop {
            buf.clear();
            if r.read_until(b'\n', &mut buf)? == 0 {
                break;
            }
            no += 1;
            let s = parse::decode_bytes(&buf);
            let s_trim = s.trim_end();
            let hit = s_trim.contains(needle);
            // 分隔符解析器是有状态的（跨行续接），必须每行都喂
            let mut dd: Vec<RawRow> = Vec::new();
            if let Some(r) = delim.feed(&s) {
                dd.push(r);
            }
            dd.extend(delim.drain());
            let d = dd.pop();
            if !hit {
                continue;
            }
            hits += 1;
            if hits > o.max {
                continue;
            }
            println!("\n-- {}:{no} --", f.display());
            println!("   原文：{}", visible(s_trim, 220));
            match labeled::parse_line(s_trim) {
                Some(row) => println!("   标签式 → {}", ent_line(&row)),
                None => println!("   标签式 → 不成立（识别到的标签 < 2 个）"),
            }
            match &d {
                Some(row) => println!("   分隔符 → {}", ent_line(row)),
                None => println!("   分隔符 → 不成立（切出来的字段凑不出实体）"),
            }
            println!("   auto 走的是：{}", if use_labeled { "标签式" } else { "分隔符" });

            let effective = if use_labeled { labeled::parse_line(s_trim) } else { d.clone() };
            match effective {
                Some(row) if row.ents.len() >= 2 => {
                    println!("   ✅ 会入库：{}", ent_line(&row));
                }
                Some(row) => {
                    println!("   ❌ 被丢弃：只切出 {} 个实体，不足 2 个（{}）", row.ents.len(),
                        row.ents.iter().map(|e| e.kind.as_str().to_string()).collect::<Vec<_>>().join(","));
                }
                None => println!("   ❌ 被丢弃：这条路径下一个实体都没切出来"),
            }
        }
    }

    if hits == 0 {
        println!("\n❌ 所有文件里都没有包含「{}」的行。", o.text);
        println!("   可能这个字串只在别的编码下存在，或文件没被遍历到。");
    } else {
        println!("\n共命中 {hits} 行（上面只显示前 {} 行）", o.max.min(hits));
    }

    if let Some(db) = o.db {
        println!("\n== 库里有没有「{}」==", o.text);
        let st = match crate::store::Store::open(&db) {
            Ok(s) => s,
            Err(e) => {
                println!("⚠️ 打不开库（服务可能正持有锁）：{e}");
                return Ok(());
            }
        };
        let rows = crate::graph::search(&st, &o.text, None, 5)?;
        if rows.is_empty() {
            println!("   查不到。说明这条记录确实没写进去（解析阶段就丢了），不是查询的问题。");
        } else {
            for r in &rows {
                println!("   [{}] {} 记录={} 邻居={}", r.kind, r.label, r.hits, r.deg);
            }
        }
    }
    Ok(())
}
