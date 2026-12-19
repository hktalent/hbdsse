//! 老式 Oracle 导出文件（exp / `EXPORT:V09`、`EXPORT:V10`）直读。
//!
//! 为什么要自己写：`imp` 要 Oracle 实例，expdp 又不认 9i 的 dump。而这种老 dump
//! 其实很好读 —— 它不是 Data Pump 那套私有流，而是：
//!
//! ```text
//! \nCREATE TABLE "AA01" ("YAB003" CHAR(4), ...)          ← 明文 DDL（GBK）
//! \nINSERT INTO "AA01" ("YAB003", ...) VALUES (:1, ...)  ← 绑定模板，给出列顺序
//! <列描述块：列数 + 每列 类型/长度>
//! <行数据块：每列 u16 长度 + 原始字节，块尾 FF FF，紧接下一段的 '\n'>
//! ```
//!
//! 于是不需要任何 Oracle 环境：把 DDL 当字典、模板当列序、`0xFFFF` 当块尾就能
//! 逐行扫出来。脏数据/错位靠「按表头声明的类型校验长度 + 块尾必须紧跟 '\n'」自同步。
//!
//! 产出：每张表一个 TSV（表头是系统认识的中文列名：姓名/身份证/电话/地址/单位），
//! 交给 `pii-graph build --input <out>` 照常入库。这样它天然复用归一化、去重、
//! 分段、断点续跑那整套，不必为 dump 单独造一条写库路径。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::model::{Entity, Kind, FLAG_AGENT};
use crate::normalize;
use crate::parse::{field_to_entities, Field};

/// 单列最大值上限：超过就认为这一行错位了（真实语料里最长的地址也就几 KB）
const MAX_CELL: u32 = 1 << 20;
/// 自同步时每个候选起点最多试几行
const SYNC_ROWS: usize = 32;
/// 每张表先抽这么多行判断「值不值得导」
const PROBE_ROWS: usize = 200;
/// 读缓冲
const CHUNK: usize = 8 << 20;

#[derive(Debug, Clone)]
pub struct DmpOpts {
    pub input: PathBuf,
    pub out: PathBuf,
    /// 只处理这些表（空 = 全部）
    pub tables: Vec<String>,
    /// 每表最多导多少行（0 = 不限）
    pub max_rows: u64,
    /// 只盘点不落地
    pub scan: bool,
    /// 表头的列名映射：默认按值形态猜（这份库的列名是 AAC003 这种代码）
    pub min_ents: usize,
    /// 每表打印前 N 行解码结果（诊断用）
    pub show: usize,
    /// 断点续跑：从 <out>/_dmp-state.json 记的表位置接着干
    pub resume: bool,
}

#[derive(Debug, Clone)]
pub struct DdlCol {
    pub name: String,
    pub ty: String,
    /// VARCHAR2/CHAR 的长度；DATE 恒 7；NUMBER 精度
    pub len: u32,
    pub scale: u32,
}

impl DdlCol {
    fn max_bytes(&self) -> u32 {
        let t = self.ty.as_str();
        match t {
            "DATE" => 7,
            "NUMBER" | "FLOAT" | "BINARY_DOUBLE" | "BINARY_FLOAT" => 22,
            "VARCHAR2" | "VARCHAR" | "NVARCHAR2" | "CHAR" | "NCHAR" => {
                // Oracle 里 VARCHAR2(n) 可能是 BYTE 也可能是 CHAR 语义；
                // GBK 下一个汉字两字节，按 2n 放宽一点，避免把正常值判成错位。
                ((self.len.max(1)) * 2 + 8).min(8192)
            }
            _ => 8192,
        }
    }

    fn is_text(&self) -> bool {
        matches!(
            self.ty.as_str(),
            "VARCHAR2" | "VARCHAR" | "NVARCHAR2" | "CHAR" | "NCHAR" | "LONG" | "CLOB"
        )
    }
}

/// 一个导出块：一张表的 DDL + 行数据
struct TableBlock {
    name: String,
    cols: Vec<DdlCol>,
    ncols: usize,
}

// ---------------------------------------------------------------- 读取器

struct Reader {
    f: File,
    data: Vec<u8>,
    /// data[0] 在文件里的偏移（只用于报错/进度）
    base: u64,
    pos: usize,
    eof: bool,
}

impl Reader {
    fn open(p: &Path) -> Result<Self> {
        Ok(Reader {
            f: File::open(p).with_context(|| format!("打不开 dump：{}", p.display()))?,
            data: Vec::with_capacity(CHUNK),
            base: 0,
            pos: 0,
            eof: false,
        })
    }

    fn offset(&self) -> u64 {
        self.base + self.pos as u64
    }

    /// 窗口里至少要有 n 字节；读不到（到文件尾）返回 false
    fn ensure(&mut self, n: usize) -> Result<bool> {
        while self.data.len() - self.pos < n {
            if self.eof {
                return Ok(false);
            }
            // 直接读到 data 尾部，避免每格都 new 一个 8MB 缓冲（那是纯自残）
            let want = CHUNK.max(n);
            let old = self.data.len();
            self.data.resize(old + want, 0);
            let got = self.f.read(&mut self.data[old..])?;
            self.data.truncate(old + got);
            if got == 0 {
                self.eof = true;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 直接跳到文件某个绝对偏移（断点续跑用）
    fn seek(&mut self, off: u64) -> Result<()> {
        use std::io::Seek;
        self.f.seek(std::io::SeekFrom::Start(off))?;
        self.data.clear();
        self.base = off;
        self.pos = 0;
        self.eof = false;
        Ok(())
    }

    /// 丢掉已经消费的前缀，控制内存
    fn compact(&mut self) {
        if self.pos >= 4 << 20 {
            self.data.drain(..self.pos);
            self.base += self.pos as u64;
            self.pos = 0;
        }
    }

    /// 从当前 pos 找 pat；找到返回相对 pos 的偏移，并把 pos 移到它前面
    fn find(&mut self, pat: &[u8]) -> Result<Option<usize>> {
        loop {
            if let Some(i) = memmem(&self.data[self.pos..], pat) {
                let at = self.pos + i;
                self.pos = at;
                return Ok(Some(i));
            }
            // 保留 pat.len()-1 字节的尾巴，避免关键字被切在块边界
            let keep = pat.len().saturating_sub(1);
            let have = self.data.len() - self.pos;
            if have > keep {
                self.data.drain(self.pos..self.data.len() - keep);
            }
            if self.eof {
                return Ok(None);
            }
            let head = self.data.len();
            self.data.resize(head + CHUNK, 0);
            let got = self.f.read(&mut self.data[head..])?;
            self.data.truncate(head + got);
            if got == 0 {
                self.eof = true;
                return Ok(None);
            }
        }
    }

    /// 在窗口内 off 处读一个 u16（不足返回 None）
    fn u16_at(&self, off: usize) -> Option<u16> {
        let d = &self.data;
        if off + 2 > d.len() {
            return None;
        }
        Some(u16::from_le_bytes([d[off], d[off + 1]]))
    }

    /// 解析一行：返回 (下一行偏移, 各列的 [起, 长])
    ///
    /// 行格式：ncols × (u16 长度 + 原始字节)，长度 0 = NULL。
    /// 块尾是 u16 == 0xFFFF。
    fn row_at(&mut self, off: usize, ncols: usize) -> Result<Option<RowShape>> {
        let mut q = off;
        let mut cells: Vec<(usize, usize)> = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            if !self.ensure(q + 2 - self.pos)? {
                return Ok(None);
            }
            let l = self.u16_at(q).unwrap();
            match l {
                // 块尾
                0xFFFF => return Ok(Some(RowShape::End { next: q + 2 })),
                // 行分隔符（正常情况在读完 ncols 列后出现；尾部 NULL 被省略时会更早出现）
                0x0000 => return Ok(Some(RowShape::Row { next: q + 2, cells })),
                // NULL 值（实测 `fe ff` 就是这一列的 NULL，不是 0 长）
                0xFFFE => {
                    cells.push((q + 2, 0));
                    q += 2;
                    continue;
                }
                _ => {}
            }
            let l = l as usize;
            if l as u32 > MAX_CELL {
                return Ok(Some(RowShape::Broken));
            }
            q += 2;
            if !self.ensure(q + l - self.pos)? {
                return Ok(None);
            }
            cells.push((q, l));
            q += l;
        }
        // 行尾还有一个 0x0000 的分隔符（实测：`… 04 00 "0000" | 00 00 | 下一行`）。
        // 不认这 2 字节，每条记录都会整体错位 2 字节，然后越走越歪。
        if self.ensure(q + 2 - self.pos)? && self.u16_at(q) == Some(0) {
            q += 2;
        }
        Ok(Some(RowShape::Row { next: q, cells }))
    }

    fn bytes(&self, at: usize, len: usize) -> &[u8] {
        &self.data[at..at + len]
    }
}

enum RowShape {
    Row { next: usize, cells: Vec<(usize, usize)> },
    End { next: usize },
    Broken,
}

fn memmem(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    let first = needle[0];
    let mut i = 0usize;
    while i + needle.len() <= hay.len() {
        match hay[i..].iter().position(|&b| b == first) {
            Some(k) => {
                let at = i + k;
                if at + needle.len() > hay.len() {
                    return None;
                }
                if &hay[at..at + needle.len()] == needle {
                    return Some(at);
                }
                i = at + 1;
            }
            None => return None,
        }
    }
    None
}

// ---------------------------------------------------------------- 主流程

fn state_path(out: &Path) -> PathBuf {
    out.join("_dmp-state.json")
}

/// 续跑状态：已经导完的表 + 当前文件偏移。
/// 只记「表级」进度：中断点所在的那张表会有一个 `.part` 的半成品，重跑时删掉重来，
/// 这样最多重做一张表（几秒到几分钟），而不是整份 dump。
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct State {
    offset: u64,
    done: Vec<String>,
}

fn load_state(out: &Path) -> Option<State> {
    let s = std::fs::read(state_path(out)).ok()?;
    serde_json::from_slice(&s).ok()
}

fn save_state(out: &Path, st: &State) {
    if let Ok(s) = serde_json::to_vec(st) {
        let _ = std::fs::write(state_path(out), s);
    }
}

pub fn run(opts: &DmpOpts) -> Result<()> {
    let mut r = Reader::open(&opts.input)?;
    if !opts.scan {
        std::fs::create_dir_all(&opts.out)?;
    }
    let mut state = if opts.resume && !opts.scan {
        match load_state(&opts.out) {
            Some(s) => {
                // 上一轮中断时留下的半成品表要清掉，重跑这张表
                if let Ok(rd) = std::fs::read_dir(&opts.out) {
                    for e in rd.flatten() {
                        let p = e.path();
                        if p.extension().map(|x| x == "part").unwrap_or(false) {
                            let _ = std::fs::remove_file(&p);
                        }
                    }
                }
                r.seek(s.offset)?;
                println!("从上次断点继续：偏移 {} · 已完成 {} 张表", s.offset, s.done.len());
                s
            }
            None => State::default(),
        }
    } else {
        State::default()
    };
    let mut summary: BTreeMap<String, TableStat> = BTreeMap::new();
    let t0 = std::time::Instant::now();
    let mut blocks = 0usize;

    loop {
        // 找下一张表
        if r.find(b"\nCREATE TABLE \"")?.is_none() {
            break;
        }
        let block = match parse_block_head(&mut r) {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(e) => {
                eprintln!("  ⚠️ 表头解析失败，跳过：{e}");
                r.pos += 1;
                continue;
            }
        };
        blocks += 1;
        let wanted = opts.tables.is_empty()
            || opts.tables.iter().any(|t| t.eq_ignore_ascii_case(&block.name));
        if !wanted || state.done.iter().any(|t| t == &block.name) {
            skip_table(&mut r, &block)?;
            continue;
        }
        let t_start = r.pos;
        let st = handle_table(&mut r, &block, opts)?;
        if std::env::var_os("PII_DMP_DEBUG").is_some() {
            eprintln!("    [pos] {} {}..{} (到表尾 {} 字节)", block.name, t_start, r.pos, r.pos - t_start);
        }
        if st.rows > 0 || st.pii_rows > 0 {
            eprintln!(
                "  {} 行 {:>8} · 含实体 {:>8} · 姓名 {:>7} 身份证 {:>7} 电话 {:>7} 地址 {:>7} 单位 {:>6}",
                pad(&block.name, 12),
                st.rows,
                st.pii_rows,
                st.n[0],
                st.n[2],
                st.n[1],
                st.n[3],
                st.n[5]
            );
        }
        summary.insert(block.name.clone(), st);
        if !opts.scan {
            state.offset = r.offset();
            state.done.push(block.name.clone());
            save_state(&opts.out, &state);
        }
        r.compact();
    }

    let secs = t0.elapsed().as_secs_f64();
    let tot_rows: u64 = summary.values().map(|s| s.rows).sum();
    let tot_pii: u64 = summary.values().map(|s| s.pii_rows).sum();
    println!(
        "\n扫描完成：{} 张表 · {} 行 · 含实体 {} 行 · {:.0}s（{:.1} MB/s）",
        blocks,
        tot_rows,
        tot_pii,
        secs,
        if secs > 0.0 { byte_len(&r) as f64 / 1e6 / secs } else { 0.0 }
    );
    if !opts.scan {
        write_summary(&opts.out, &summary)?;
        println!(
            "导出目录：{}（下一步：pii-graph build --db <库> --input {}）",
            opts.out.display(),
            opts.out.display()
        );
    }
    Ok(())
}

fn byte_len(r: &Reader) -> u64 {
    r.offset()
}

fn pad(s: &str, n: usize) -> String {
    let c = s.chars().count();
    if c >= n {
        s.to_string()
    } else {
        format!("{}{}", s, " ".repeat(n - c))
    }
}

#[derive(Default, Clone)]
struct TableStat {
    rows: u64,
    pii_rows: u64,
    n: [u64; 6],
    out: Option<PathBuf>,
}

/// 解析 `CREATE TABLE "X" (...)` 到 DDL 结束，再找 INSERT 模板拿列数
fn parse_block_head(r: &mut Reader) -> Result<Option<TableBlock>> {
    // 此时 pos 指向 "\nCREATE TABLE \""
    r.pos += b"\nCREATE TABLE \"".len();
    if !r.ensure(256)? {
        return Ok(None);
    }
    let mut name = String::new();
    let mut q = r.pos;
    loop {
        if !r.ensure(q + 1 - r.pos)? {
            return Ok(None);
        }
        let b = r.data[q];
        if b == b'"' {
            break;
        }
        name.push(b as char);
        q += 1;
        if name.len() > 128 {
            anyhow::bail!("表名太长");
        }
    }
    // 从 `(` 开始按括号配对取列定义
    let mut p = q;
    loop {
        if !r.ensure(p + 1 - r.pos)? {
            return Ok(None);
        }
        if r.data[p] == b'(' {
            break;
        }
        if r.data[p] == b'\n' {
            anyhow::bail!("DDL 里找不到列定义");
        }
        p += 1;
    }
    let start = p;
    let mut depth = 0i32;
    loop {
        if !r.ensure(p + 1 - r.pos)? {
            return Ok(None);
        }
        match r.data[p] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        p += 1;
        if p - start > (1 << 20) {
            anyhow::bail!("列定义超过 1MB，估计错位了");
        }
    }
    let ddl = String::from_utf8_lossy(&r.data[start + 1..p]).into_owned();
    let cols = parse_cols(&ddl);
    r.pos = p + 1;

    // 找这条表的 INSERT 模板。r.pos 此刻正指着模板行首的 '\n'，真正的列数从下一字节起算。
    let needle = format!("\nINSERT INTO \"{name}\"");
    if r.find(needle.as_bytes())?.is_none() {
        if std::env::var_os("PII_DMP_DEBUG").is_some() {
            eprintln!("  [dbg] {name}: 没找到 INSERT 模板");
        }
        // 有些表只有 DDL 没有数据（视图/空表）
        return Ok(Some(TableBlock { name, cols, ncols: 0 }));
    }
    let template_at = r.pos;
    let mut q = r.pos + 1;
    let mut n: usize = 0;
    loop {
        if !r.ensure(q + 1 - r.pos)? {
            break;
        }
        let b = r.data[q];
        if b == b'\n' {
            break;
        }
        if b == b':' {
            let mut k = q + 1;
            let mut num = 0usize;
            while r.ensure(k + 1 - r.pos)? && r.data[k].is_ascii_digit() {
                num = num * 10 + (r.data[k] - b'0') as usize;
                k += 1;
            }
            n = n.max(num);
        }
        q += 1;
    }
    // 模板可能因为列多而换行，所以行数据的定位交给 find_rows_start 从模板起点往后找，
    // 这里只把 pos 停在模板起点。
    r.pos = template_at;
    if std::env::var_os("PII_DMP_DEBUG").is_some() {
        eprintln!(
            "  [dbg] {name}: cols={} ncols={} ddl_len={}",
            cols.len(),
            n.max(cols.len()),
            ddl.len()
        );
    }
    Ok(Some(TableBlock {
        name,
        ncols: n.max(cols.len()),
        cols,
    }))
}

/// 列定义文本 → DdlCol 列表
fn parse_cols(ddl: &str) -> Vec<DdlCol> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let mut parts: Vec<String> = Vec::new();
    for ch in ddl.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    for p in parts {
        let p = p.trim();
        if !p.starts_with('"') {
            continue;
        }
        let mut it = p[1..].splitn(2, '"');
        let name = it.next().unwrap_or("").to_string();
        let rest = it.next().unwrap_or("").trim();
        let (ty, args) = match rest.find('(') {
            Some(i) => {
                let r = rest[i + 1..].split(')').next().unwrap_or("");
                (rest[..i].trim().to_ascii_uppercase(), r.to_string())
            }
            None => {
                let t = rest.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
                (t, String::new())
            }
        };
        let mut nums = args.split(',').map(|x| x.trim().parse::<u32>().unwrap_or(0));
        let len = nums.next().unwrap_or(0);
        let scale = nums.next().unwrap_or(0);
        out.push(DdlCol { name, ty, len, scale });
    }
    out
}

/// 不处理的表：只跳到行数据块尾
fn skip_table(r: &mut Reader, b: &TableBlock) -> Result<()> {
    if b.ncols == 0 {
        return Ok(());
    }
    if let Some(start) = find_rows_start(r, b)? {
        r.pos = start;
        while let Some(sh) = r.row_at(r.pos, b.ncols)? {
            match sh {
                RowShape::Row { next, .. } => r.pos = next,
                RowShape::End { next } => {
                    r.pos = next;
                    break;
                }
                RowShape::Broken => break,
            }
        }
    }
    Ok(())
}

/// 行数据从哪开始。
///
/// 模板后面紧跟「列描述块」，长度随列数和列类型变化（`01 00 LEN 00 54 03` 这种），
/// 不值得完整逆向。但它有两个硬特征可以白嫖：
///   1. 描述块紧跟在模板最后一个 `\n` 之后；
///   2. 描述块的**头两个字节就是列数**（u16，实测 `06 00` 对应 6 列）。
/// 所以先按 (1)(2) 把描述块起点钉死，再在它后面 1KB 内用「行能干净走完」自同步挑偏移。
fn find_rows_start(r: &mut Reader, b: &TableBlock) -> Result<Option<usize>> {
    let tpl = r.pos;
    let ncols = b.ncols as u16;
    let mut desc: Option<usize> = None;
    let mut p = tpl;
    let limit = tpl + 8192;
    while p < limit {
        // 找下一个 0x0A
        let mut nl = p + 1;
        loop {
            if !r.ensure(nl + 1 - r.pos)? {
                break;
            }
            if r.data[nl] == b'\n' {
                break;
            }
            nl += 1;
            if nl > limit {
                break;
            }
        }
        if !r.ensure(nl + 3 - r.pos)? {
            break;
        }
        if r.data[nl] == b'\n' {
            let at = nl + 1;
            if r.u16_at(at) == Some(ncols) {
                desc = Some(at);
                break;
            }
            p = nl;
            continue;
        }
        break;
    }
    let desc = match desc {
        Some(d) => d,
        None => {
            // 兜底：没有列数特征，就从模板末尾往后盲扫
            tpl
        }
    };

    let limits: Vec<u32> = (0..b.ncols)
        .map(|i| b.cols.get(i).map(|c| c.max_bytes()).unwrap_or(8192))
        .collect();
    let mut best: Option<(usize, usize, bool)> = None; // (rows, start, 见到块尾)
    // 候选窗口要跟着列数走：列描述块是「每列一条」的定长/近定长记录，
    // 166 列时描述块就有 1.3 KB 上下，固定 1 KB 窗口永远落不到真正的行起点上
    // （exp 11g/12c 里出现 166 列表就是这么整张表被跳过的）。
    let window = (512 + b.ncols as usize * 10).min(16384);
    for cand in 0..window {
        let start = desc + cand;
        let mut q = start;
        let mut rows = 0usize;
        let mut term = false;
        loop {
            match r.row_at(q, b.ncols)? {
                Some(RowShape::Row { next, cells }) => {
                    if !cells_ok(&cells, &limits, r) {
                        break;
                    }
                    q = next;
                    rows += 1;
                    if rows >= SYNC_ROWS {
                        break;
                    }
                }
                Some(RowShape::End { next }) => {
                    // 块尾后面必须紧跟 '\n'（下一条记录的起点）
                    if r.ensure(next + 1 - r.pos)? && r.data[next] == b'\n' {
                        term = true;
                    }
                    break;
                }
                Some(RowShape::Broken) => break,
                None => break,
            }
        }
        let better = match best {
            None => rows > 0,
            Some((br, _, bt)) => {
                if term != bt {
                    term && !bt
                } else {
                    rows > br
                }
            }
        };
        if better && rows > 0 {
            best = Some((rows, start, term));
            // 连走 32 行都干净，这个偏移就是对的，不必再试后面的
            if rows >= SYNC_ROWS {
                break;
            }
        }
    }
    Ok(best.map(|(_, s, _)| s))
}

fn cells_ok(cells: &[(usize, usize)], limits: &[u32], r: &Reader) -> bool {
    for (i, &(_, l)) in cells.iter().enumerate() {
        let lim = limits.get(i).copied().unwrap_or(8192);
        if l as u32 > lim {
            return false;
        }
        // DATE 只能是 0（NULL）或 7
        if lim == 7 && l != 0 && l != 7 {
            return false;
        }
    }
    let _ = r;
    true
}

fn handle_table(r: &mut Reader, b: &TableBlock, opts: &DmpOpts) -> Result<TableStat> {
    let mut st = TableStat::default();
    if b.ncols == 0 || b.cols.is_empty() {
        return Ok(st);
    }
    let start = match find_rows_start(r, b)? {
        Some(s) => s,
        None => {
            if std::env::var_os("PII_DMP_DEBUG").is_some() {
                eprintln!("  [dbg] {}: 自同步失败（ncols={}）", b.name, b.ncols);
            }
            // 空表：模板后面直接就是块尾
            return Ok(st);
        }
    };
    r.pos = start;

    // 先看一眼样本，推断每列是什么字段（DMP 的列名是代码，只能靠值）
    let fields = infer_fields(r, b, start)?;
    if std::env::var_os("PII_DMP_DEBUG").is_some() {
        let names: Vec<String> = fields.iter().map(|f| format!("{:?}{}", f.field, if f.scan {""} else {"-"})).collect();
        eprintln!("    [列] {}", names.join(","));
    }
    let probe = probe_table(r, b, start, &fields, opts.min_ents, opts.show > 0)?;
    if !probe.keep {
        st.rows = probe.rows;
        return Ok(st);
    }

    let mut out: Option<BufWriter<File>> = None;
    let mut path = None;
    if !opts.scan {
        let p = opts.out.join(format!("{}.tsv.part", sanitize_name(&b.name)));
        let f = File::create(&p)?;
        let mut w = BufWriter::with_capacity(1 << 20, f);
        writeln!(
            w,
            "姓名1\t姓名2\t身份证1\t身份证2\t电话1\t电话2\t电话3\t电话4\t地址1\t地址2\t单位1\t单位2"
        )?;
        out = Some(w);
        path = Some(p);
    }

    let mut ents: Vec<Entity> = Vec::new();
    let mut line = String::with_capacity(256);
    let mut rows = 0u64;
    let mut show_left = opts.show;
    while let Some(sh) = r.row_at(r.pos, b.ncols)? {
        let (next, cells) = match sh {
            RowShape::Row { next, cells } => (next, cells),
            RowShape::End { next } => {
                r.pos = next;
                break;
            }
            RowShape::Broken => break,
        };
        r.pos = next;
        rows += 1;
        st.rows += 1;

        ents.clear();
        if show_left > 0 {
            show_left -= 1;
            let mut dbg = String::new();
            for (i, &(at, len)) in cells.iter().enumerate() {
                let cname = b.cols.get(i).map(|c| c.name.as_str()).unwrap_or("?");
                let v = if len == 0 {
                    "NULL".to_string()
                } else {
                    decode_cell(&b.cols[i], r.bytes(at, len)).unwrap_or_else(|| "<?>".into())
                };
                dbg.push_str(&format!("  {cname}={v}"));
            }
            eprintln!("    {}", dbg.trim_start());
        }
        row_ents(r, b, &cells, &fields, &mut ents);
        if ents.len() < opts.min_ents || !has_key(&ents) {
            continue;
        }
        st.pii_rows += 1;
        for e in &ents {
            st.n[e.kind as usize] += 1;
        }
        if let Some(w) = out.as_mut() {
            fill_line(&ents, &mut line);
            w.write_all(line.as_bytes())?;
        }
        if opts.max_rows > 0 && rows >= opts.max_rows {
            break;
        }
    }
    if let Some(mut w) = out {
        w.flush()?;
    }
    // 这张表完整导完了才改成正式名字：中断时留着 .part，下次一眼能认出是半成品
    if let Some(p) = &path {
        let done = p.with_extension("");
        std::fs::rename(p, &done)?;
        st.out = Some(done);
    }
    Ok(st)
}

struct Probe {
    keep: bool,
    rows: u64,
}

/// 推断每列装的是什么：DMP 里的列名是 `AAC003` 这种代码，光看名字没法映射，
/// 但值本身会说话 —— 一列里 60% 以上都是 18/15 位身份证号，那它就是身份证列。
/// 这一步把「按值猜字段」从逐行提到逐列，既准又省（每表只多看 300 行）。
/// 一列的角色：是什么字段 + 值不值得扫
#[derive(Clone, Copy)]
struct ColRole {
    field: Field,
    /// 抽样里出过东西（或者字段已确定）→ 解析时要看；纯编码/日期/金额列一律跳过
    scan: bool,
}

fn infer_fields(r: &mut Reader, b: &TableBlock, start: usize) -> Result<Vec<ColRole>> {
    const SAMPLE: usize = 300;
    let mut hit = vec![[0u32; 9]; b.ncols]; // 每列各字段的命中数，最后一位是非空样本数
    let mut sample: Vec<Vec<String>> = vec![Vec::new(); b.ncols];
    let mut q = start;
    for _ in 0..SAMPLE {
        let cells = match r.row_at(q, b.ncols)? {
            Some(RowShape::Row { next, cells }) => {
                q = next;
                cells
            }
            _ => break,
        };
        for (i, &(at, len)) in cells.iter().enumerate() {
            if len == 0 || i >= hit.len() {
                continue;
            }
            let col = match b.cols.get(i) {
                Some(c) => c,
                None => continue,
            };
            let text = match decode_cell(col, r.bytes(at, len)) {
                Some(t) => t,
                None => continue,
            };
            let t = text.trim();
            if t.is_empty() {
                continue;
            }
            hit[i][8] += 1;
            sample[i].push(t.to_string());
            if let Some(f) = classify(t) {
                hit[i][field_ix(f)] += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(b.ncols);
    for i in 0..b.ncols {
        let total = hit[i][8];
        let mut best = (0u32, Field::Ignore);
        for (f, slot) in [
            (Field::IdCard, 2usize),
            (Field::Phone, 1),
            (Field::Name, 0),
            (Field::AddrHome, 3),
            (Field::Org, 5),
            (Field::Postal, 4),
        ] {
            if hit[i][slot] > best.0 {
                best = (hit[i][slot], f);
            }
        }
        let mut f = if total >= 2 && best.0 as f64 >= total as f64 * 0.6 {
            best.1
        } else {
            Field::Unknown
        };
        // 姓名列必须足够「散」：抽样里几乎不该出现重复。
        // 这一条挡掉的是「民族=汉族」「学历=本科」这类 2 字列被误判成人名。
        if f == Field::Name {
            let mut v: Vec<&str> = sample[i].iter().map(|x| x.as_str()).collect();
            v.sort_unstable();
            v.dedup();
            let total = sample[i].len();
            let spread = v.len() * 2 >= total.max(1);
            // 样本足够多时才要求「至少 30 种不同取值」，小样本只看分散度，
            // 否则一张只有 2 行数据的表永远判不出姓名列
            let ok = spread && (total < 60 || v.len() >= 30);
            if !ok {
                f = Field::Unknown;
            }
        }
        // 非文本列（DATE/NUMBER/…）只有在被认成身份证/电话/姓名时才值得看，其余一律不看
        let is_text = b.cols.get(i).map(|c| c.is_text()).unwrap_or(true);
        let interesting = hit[i][0] + hit[i][1] + hit[i][2] + hit[i][3] + hit[i][4] + hit[i][5] > 0;
        let scan = f != Field::Unknown || (is_text && interesting);
        out.push(ColRole { field: f, scan });
    }
    Ok(out)
}

fn field_ix(f: Field) -> usize {
    match f {
        Field::Name => 0,
        Field::Phone => 1,
        Field::IdCard => 2,
        Field::AddrHome | Field::AddrWork => 3,
        Field::Postal => 4,
        Field::Agent | Field::Org => 5,
        Field::Family => 6,
        Field::Ignore | Field::Unknown => 7,
    }
}

/// 单个值的形态判定，列推断用（顺序即优先级：先强形态，再姓名）
fn classify(s: &str) -> Option<Field> {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > 200 {
        return None;
    }
    if normalize::norm_id(t).is_some() {
        return Some(Field::IdCard);
    }
    if normalize::norm_phone(t).is_some() {
        return Some(Field::Phone);
    }
    // 机构要排在地址前面：`四川省教育厅` 以「省」开头、像地址，但它是个单位。
    // 真正的地址结尾是「号/栋/单元/室」，而 norm_org 只认机构后缀，不会抢走地址。
    if normalize::norm_org(t).is_some() {
        return Some(Field::Org);
    }
    if t.chars().count() >= 8 && normalize::addr_kw_count(t) >= 2 {
        return Some(Field::AddrHome);
    }
    if looks_person_name(t) {
        return Some(Field::Name);
    }
    if normalize::norm_postal(t).is_some() {
        return Some(Field::Postal);
    }
    None
}

/// 像不像人名：2~4 个汉字（含少数民族名的 `·`），并且不是民族/学历/婚姻/行政区划这类词。
/// 光靠 `norm_name` 不够 —— 它的职责是「别把公司当地名收」，不负责区分「汉族」和「张伟」。
fn looks_person_name(t: &str) -> bool {
    let n = t.chars().count();
    if !(2..=4).contains(&n) {
        return false;
    }
    if !t.chars().all(|c| crate::normalize::is_cjk(c) || c == '·') {
        return false;
    }
    // 行政区划/民族：以这些字结尾的两三字词几乎都是档案例值，不是人
    const BAD_SUFFIX: [&str; 8] = ["族", "市", "省", "县", "区", "镇", "乡", "村"];
    if BAD_SUFFIX.iter().any(|s| t.ends_with(s)) {
        return false;
    }
    const BAD: [&str; 26] = [
        "已婚", "未婚", "离异", "丧偶", "再婚", "党员", "团员", "群众", "干部", "工人", "农民",
        "小学", "初中", "高中", "中专", "大专", "本科", "硕士", "博士", "研究生", "无", "其他",
        "不详", "未知", "男", "女",
    ];
    if BAD.contains(&t) {
        return false;
    }
    normalize::norm_name(t).is_some()
}

/// 按推断出的列字段抽实体
fn row_ents(
    r: &Reader,
    b: &TableBlock,
    cells: &[(usize, usize)],
    fields: &[ColRole],
    out: &mut Vec<Entity>,
) {
    for (i, &(at, len)) in cells.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let role = match fields.get(i) {
            Some(r) => *r,
            None => continue,
        };
        if !role.scan {
            continue;
        }
        let col = match b.cols.get(i) {
            Some(c) => c,
            None => continue,
        };
        let text = match decode_cell(col, r.bytes(at, len)) {
            Some(t) => t,
            None => continue,
        };
        let t = text.trim();
        if t.is_empty() {
            continue;
        }
        let before = out.len();
        let f = role.field;
        if f == Field::Unknown {
            // 认不出列的，退回逐值扫描（能从自由文本里捞出夹在中间的证件号/电话）
            field_to_entities(Field::Unknown, t, out);
            if out.len() == before {
                if let Some(org) = normalize::norm_org(t) {
                    out.push(Entity::new(Kind::Agent, org, t.to_string(), FLAG_AGENT));
                }
            }
        } else {
            field_to_entities(f, t, out);
        }
    }
    dedup(out);
}

fn probe_table(
    r: &mut Reader,
    b: &TableBlock,
    start: usize,
    fields: &[ColRole],
    min_ents: usize,
    force: bool,
) -> Result<Probe> {
    let mut q = start;
    let mut rows = 0u64;
    let mut with = 0u64;
    let mut ents: Vec<Entity> = Vec::new();
    for _ in 0..PROBE_ROWS {
        match r.row_at(q, b.ncols)? {
            Some(RowShape::Row { next, cells }) => {
                rows += 1;
                ents.clear();
                row_ents(r, b, &cells, fields, &mut ents);
                if ents.len() >= min_ents && has_key(&ents) {
                    with += 1;
                }
                q = next;
            }
            _ => break,
        }
    }
    Ok(Probe {
        keep: force || (with * 10 >= rows.max(1) && with > 0),
        rows,
    })
}

fn dedup(ents: &mut Vec<Entity>) {
    ents.sort_by(|a, b| (a.kind as u8, &a.key).cmp(&(b.kind as u8, &b.key)));
    ents.dedup_by(|a, b| a.kind == b.kind && a.key == b.key);
}

/// 记录得像条关系：至少一个身份证或电话，或者「姓名 + 地址/单位」
fn has_key(ents: &[Entity]) -> bool {
    if std::env::var_os("PII_DMP_COUNT").is_some() {
        return true; // 诊断开关：不按"有关系"过滤，看各类实体到底抽出多少
    }
    let has = |k: Kind| ents.iter().any(|e| e.kind == k);
    if has(Kind::IdCard) || has(Kind::Phone) {
        return true;
    }
    has(Kind::Name) && (has(Kind::Address) || has(Kind::Agent))
}

fn fill_line(ents: &[Entity], line: &mut String) {
    // 固定 12 列：姓名1 姓名2 | 身份证1 身份证2 | 电话1..4 | 地址1 地址2 | 单位1 单位2
    // 列序写死是为了和表头一一对应；每类多出来的值直接舍弃（一行里 5 个电话已经够查了）
    const SEQ: [(Kind, usize); 12] = [
        (Kind::Name, 0),
        (Kind::Name, 1),
        (Kind::IdCard, 0),
        (Kind::IdCard, 1),
        (Kind::Phone, 0),
        (Kind::Phone, 1),
        (Kind::Phone, 2),
        (Kind::Phone, 3),
        (Kind::Address, 0),
        (Kind::Address, 1),
        (Kind::Agent, 0),
        (Kind::Agent, 1),
    ];
    line.clear();
    for (i, (kind, idx)) in SEQ.iter().enumerate() {
        if i > 0 {
            line.push('\t');
        }
        let v = ents
            .iter()
            .filter(|e| e.kind == *kind)
            .nth(*idx)
            .map(|e| clean_field(&e.raw))
            .unwrap_or_default();
        line.push_str(&v);
    }
    line.push('\n');
}

fn clean_field(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ").trim().to_string()
}

fn sanitize_name(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect()
}

fn write_summary(dir: &Path, m: &BTreeMap<String, TableStat>) -> Result<()> {
    let p = dir.join("_summary.tsv");
    let mut w = BufWriter::new(File::create(&p)?);
    writeln!(w, "表\t行数\t含实体行\t姓名\t电话\t身份证\t地址\t邮编\t单位\t文件")?;
    for (k, s) in m {
        if s.pii_rows == 0 {
            continue;
        }
        writeln!(
            w,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            k,
            s.rows,
            s.pii_rows,
            s.n[0],
            s.n[1],
            s.n[2],
            s.n[3],
            s.n[4],
            s.n[5],
            s.out
                .as_ref()
                .map(|x| x.file_name().unwrap_or_default().to_string_lossy().into_owned())
                .unwrap_or_default()
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 值解码

fn decode_cell(col: &DdlCol, raw: &[u8]) -> Option<String> {
    match col.ty.as_str() {
        "DATE" => decode_date(raw),
        "NUMBER" | "FLOAT" => decode_number(raw),
        "BINARY_DOUBLE" | "BINARY_FLOAT" => None,
        _ => {
            if !col.is_text() && col.ty != "RAW" {
                // 未知类型：只在真的是可读文本时才收，避免把二进制当字符串
                if raw.iter().filter(|b| **b == 0).count() > raw.len() / 8 {
                    return None;
                }
            }
            Some(decode_text(raw))
        }
    }
}

/// dump 里的字符集是导出源库的字符集，这份是 GBK；先按 GBK 解，解不出来再当 UTF-8
fn decode_text(raw: &[u8]) -> String {
    // 快路：纯 ASCII（编码/日期/数字/英文名）直接构造，省掉 GBK 解码的分配
    if raw.iter().all(|b| b.is_ascii()) {
        let mut s = String::with_capacity(raw.len());
        for b in raw {
            s.push(*b as char);
        }
        return s.trim_end_matches('\0').trim_end().to_string();
    }
    let (s, _, bad) = encoding_rs::GBK.decode(raw);
    if !bad {
        return s.trim_end_matches('\0').trim_end().to_string();
    }
    match std::str::from_utf8(raw) {
        Ok(v) => v.trim_end_matches('\0').trim_end().to_string(),
        Err(_) => s.trim_end_matches('\0').trim_end().to_string(),
    }
}

/// DATE：7 字节。老 exp 里的日期是高 2 字节偏移、低 5 字节原值：
/// `世纪+100, 年+100, 月, 日, 时+1, 分+1, 秒+1`。
/// 实测 `78 6e 01 01 01 01 01` = 2010-01-01 00:00:00。
fn decode_date(raw: &[u8]) -> Option<String> {
    if raw.len() != 7 {
        return None;
    }
    let century = raw[0] as i32 - 100;
    let year2 = raw[1] as i32 - 100;
    if !(0..=99).contains(&century) || !(0..=99).contains(&year2) {
        return None;
    }
    let year = century * 100 + year2;
    let month = raw[2] as i32;
    let day = raw[3] as i32;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (h, mi, se) = (raw[4] as i32 - 1, raw[5] as i32 - 1, raw[6] as i32 - 1);
    let mut s = format!("{:04}-{:02}-{:02}", year, month, day);
    if h > 0 || mi > 0 || se > 0 {
        s.push_str(&format!(" {:02}:{:02}:{:02}", h.max(0), mi.max(0), se.max(0)));
    }
    Some(s)
}

/// NUMBER：首字节 = 指数（最高位是符号），后续每字节是 base-100 的一位（+1 偏移）
fn decode_number(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw.len() == 1 && raw[0] == 0x80 {
        return Some("0".to_string());
    }
    let neg = raw[0] & 0x80 == 0;
    let exp = (raw[0] & 0x7f) as i32 - 65;
    let mut dec = String::new();
    for b in &raw[1..] {
        let d = *b as i32 - 1;
        if !(0..100).contains(&d) {
            return None;
        }
        dec.push_str(&format!("{:02}", d));
    }
    if dec.is_empty() {
        return None;
    }
    // 去掉前导 0
    let trimmed = dec.trim_start_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    let k = raw.len() as i32 - 1;
    let shift = 2 * (exp - (k - 1));
    let mut s = String::new();
    if shift >= 0 {
        s.push_str(digits);
        for _ in 0..shift {
            s.push('0');
        }
    } else {
        let cut = digits.len() as i32 + shift;
        if cut > 0 {
            s.push_str(&digits[..cut as usize]);
            s.push('.');
            s.push_str(&digits[cut as usize..]);
        } else {
            s.push_str("0.");
            for _ in 0..(-cut) {
                s.push('0');
            }
            s.push_str(digits);
        }
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if neg && s != "0" {
        s.insert(0, '-');
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_and_date_decode() {
        // Oracle NUMBER：值 = 尾数(逐位 base-100) × 100^(指数 - (位-1))
        // 0xc0 04 3d → exp=-1，尾数 3.60 → 3.60 × 100^-1 = 0.036（即 3.6%）
        assert_eq!(decode_number(&[0xc0, 0x04, 0x3d]).unwrap(), "0.036");
        // 0.5 → C0 33；1 → C1 02；123.45 → C2 02 18 2E
        assert_eq!(decode_number(&[0xc0, 0x33]).unwrap(), "0.5");
        assert_eq!(decode_number(&[0xc1, 0x02]).unwrap(), "1");
        assert_eq!(decode_number(&[0xc2, 0x02, 0x18, 0x2e]).unwrap(), "123.45");
        assert_eq!(decode_number(&[0x80]).unwrap(), "0");
        // 2010-01-01 00:00:00
        let d = [0x78u8, 0x6e, 0x01, 0x01, 0x01, 0x01, 0x01];
        assert_eq!(decode_date(&d).unwrap(), "2010-01-01");
        // 1985-07-23 14:05:09
        let d2 = [0x77u8, 0xb9, 0x07, 0x17, 0x0f, 0x06, 0x0a];
        assert_eq!(decode_date(&d2).unwrap(), "1985-07-23 14:05:09");
        // 非法月日：丢弃
        assert!(decode_date(&[0x78, 0x6e, 0x00, 0x01, 0x01, 0x01, 0x01]).is_none());
    }

    #[test]
    fn cols_parse_handles_nested_parens() {
        let cols = parse_cols(
            r#""AAA030" VARCHAR2(6) NOT NULL ENABLE, "AAE030" DATE NOT NULL ENABLE, "AAA031" NUMBER(10, 6) NOT NULL ENABLE"#,
        );
        assert_eq!(cols.len(), 3);
        assert_eq!(cols[0].name, "AAA030");
        assert_eq!(cols[0].len, 6);
        assert_eq!(cols[1].ty, "DATE");
        assert_eq!(cols[2].len, 10);
        assert_eq!(cols[2].scale, 6);
    }

    /// 造一份最小的「老 exp dump」：DDL + INSERT 模板 + 列描述 + 两行数据 + 块尾。
    /// 全程合成值，不碰任何真实数据。
    fn fake_dump() -> Vec<u8> {
        let cols = [
            ("C1", "VARCHAR2(8)"),
            ("C2", "VARCHAR2(20)"),
            ("C3", "VARCHAR2(15)"),
            ("C4", "VARCHAR2(80)"),
            ("C5", "VARCHAR2(60)"),
        ];
        let mut d = Vec::new();
        d.extend_from_slice(b"\nCREATE TABLE \"T1\" (");
        for (i, (n, t)) in cols.iter().enumerate() {
            if i > 0 {
                d.extend_from_slice(b", ");
            }
            d.extend_from_slice(format!("\"{n}\" {t} NOT NULL ENABLE").as_bytes());
        }
        d.extend_from_slice(b") PCTFREE 10 TABLESPACE \"DATA\"\n");
        d.extend_from_slice(b"\nINSERT INTO \"T1\" (\"C1\", \"C2\", \"C3\", \"C4\", \"C5\") VALUES (:1, :2, :3, :4, :5)");
        // 列描述块：头两字节是列数，后面随便（解析器不解释它）
        d.extend_from_slice(b"\n");
        d.extend_from_slice(&(cols.len() as u16).to_le_bytes());
        for (_, t) in cols.iter() {
            let n: u32 = t
                .split('(')
                .nth(1)
                .map(|x| x.split(')').next().unwrap().parse().unwrap())
                .unwrap_or(0);
            d.extend_from_slice(&[0x01, 0x00]);
            d.extend_from_slice(&(n as u16).to_le_bytes());
            d.extend_from_slice(&[0x54, 0x03]);
        }
        d.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);

        let rows = [
            ["张三", "510104199001011230", "13900000009", "示例市示例区示例路12号3栋2单元501室", "示例市示例建材有限公司"],
            ["李四", "510104198211300351", "13900000008", "示例市示例区示例路8号1栋3单元202室", "示例市示例运输车队"],
        ];
        for r in rows {
            for v in r {
                let (gbk, _, _) = encoding_rs::GBK.encode(v);
                d.extend_from_slice(&(gbk.len() as u16).to_le_bytes());
                d.extend_from_slice(&gbk);
            }
            d.extend_from_slice(&[0x00, 0x00]); // 行分隔
        }
        d.extend_from_slice(&[0xff, 0xff, b'\n']);
        d.extend_from_slice(b"\nCREATE UNIQUE INDEX \"PK_T1\" ON \"T1\" (\"C1\" ) TABLESPACE \"DATA\"\n");
        d
    }

    #[test]
    fn dump_walk_produces_tsv() {
        let dir = std::env::temp_dir().join(format!("pii-dmp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.dmp");
        std::fs::write(&f, fake_dump()).unwrap();
        let out = dir.join("out");
        run(&DmpOpts {
            input: f,
            out: out.clone(),
            tables: vec![],
            max_rows: 0,
            scan: false,
            min_ents: 2,
            show: 0,
            resume: false,
        })
        .unwrap();
        let tsv = std::fs::read_to_string(out.join("T1.tsv")).unwrap();
        let lines: Vec<&str> = tsv.lines().collect();
        assert_eq!(lines.len(), 3, "表头 + 两行数据：{tsv}");
        assert!(lines[0].starts_with("姓名1\t姓名2\t身份证1"));
        assert!(lines[1].contains("张三") && lines[1].contains("510104199001011230"));
        assert!(lines[1].contains("13900000009"), "电话要在：{}", lines[1]);
        assert!(lines[2].contains("李四"));
        // 单位列要落到最后一列
        assert!(lines[1].contains("示例市示例建材有限公司"), "{}", lines[1]);
        // 状态文件写出来了
        assert!(out.join("_dmp-state.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gbk_text_decodes() {
        // “是” 的 GBK 编码
        assert_eq!(decode_text(&[0xca, 0xc7]), "是");
    }
}