//! SQL dump 解析：流式切分语句，支持 CREATE TABLE 列序推断 + 多行 INSERT。
//!
//! 只处理 INSERT/REPLACE，其它语句（SET/LOCK/COMMENT）直接跳过。

use std::borrow::Cow;
use std::collections::HashMap;

use super::{field_to_entities, map_header, Field};
use crate::model::RawRow;
use crate::parse::decode_bytes;

/// 热路径里不需要把整条（可能几十 MB 的）INSERT 再复制一份小写串
fn find_ci(hay: &str, needle: &[u8]) -> Option<usize> {
    let hb = hay.as_bytes();
    if needle.is_empty() || hb.len() < needle.len() {
        return None;
    }
    let first = needle[0].to_ascii_lowercase();
    let mut i = 0usize;
    let last = hb.len() - needle.len();
    while i <= last {
        if hb[i].to_ascii_lowercase() == first {
            if hb[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn starts_with_ci(b: &[u8], prefix: &[u8]) -> bool {
    b.len() >= prefix.len() && b[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// 轻量判断语句类型，供单文件 SQL 并行解析时把 CREATE 留给协调线程、INSERT 分发给 worker
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlStmtKind {
    Create,
    Insert,
    Other,
}

pub fn classify_stmt(stmt: &str) -> SqlStmtKind {
    let s = strip_leading_comments(stmt).trim();
    if s.is_empty() {
        return SqlStmtKind::Other;
    }
    let b = s.as_bytes();
    if starts_with_ci(b, b"create") {
        let mut i = 6;
        while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if starts_with_ci(&b[i..], b"table") {
            return SqlStmtKind::Create;
        }
        return SqlStmtKind::Other;
    }
    if starts_with_ci(b, b"insert") || starts_with_ci(b, b"replace") {
        SqlStmtKind::Insert
    } else {
        SqlStmtKind::Other
    }
}

/// 增量语句切分器：按块喂入原始字节，吐出一条条完整 SQL
pub struct SqlSplitter {
    buf: Vec<u8>,
    in_str: bool,
    esc: bool,
    /// `VALUES` 之后第一个 `(` 在 buf 里的偏移（0 = 还没定位到，或这不是 INSERT）
    val_start: usize,
    /// 单条语句缓冲上限。真实 dump 里常有「一条 INSERT 装整张表」—— 实测某批
    /// `.sql.zip` 让一个 build 进程的 footprint 顶到 76 GB，被 macOS jetsam 直接 SIGKILL。
    /// 超限就在元组边界（`),(` 处）切一刀，语义完全等价，内存变成有界。
    max_stmt: usize,
    /// 当前字符串字面量已经超限，后续内容直接跳过，只在闭合处补一个引号。
    /// 单个 CLOB/BLOB 值可能有几十 GB，不能整段留在内存里（里面也不可能是姓名/证件/电话）。
    str_trunc: bool,
    /// 当前字符串字面量在 buf 里的起点，用来只按「这一个字面量」的长度触发截断，
    /// 避免语句前文较长时把后面的短字符串也误截掉。
    str_buf_start: usize,
    /// 整条语句超过硬上限（无法按元组切开，例如海量无引号表达式），丢弃到下一个 `;`。
    drop_stmt: bool,
    /// 当前 SQL 方言是否把 `\` 当转义符。Oracle/ANSI dump 里 `'\'` 是合法单字符反斜杠，
    /// 按 MySQL 规则会把闭合引号吃掉，导致之后整段 SQL 的引号奇偶全部错位。
    backslash_esc: bool,
    dialect_probed: bool,
}

fn env_bytes(name: &str, dflt: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n >= 1 << 20)
        .unwrap_or(dflt)
}

fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.len() < needle.len() {
        return false;
    }
    let first = needle[0];
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if hay[i] == first && &hay[i..i + needle.len()] == needle {
            return true;
        }
        i += 1;
    }
    false
}

fn is_stmt_keyword(rest: &[u8]) -> bool {
    const KWS: [&[u8]; 12] = [
        b"INSERT", b"CREATE", b"ALTER", b"DROP", b"UPDATE", b"DELETE", b"REPLACE", b"COMMIT",
        b"SET ", b"BEGIN", b"DECLARE", b"--",
    ];
    KWS.iter().any(|kw| {
        rest.len() >= kw.len() && rest[..kw.len()].eq_ignore_ascii_case(kw)
    })
}

/// 块开头是否形如 `\nINSERT ...` / `\nCREATE ...`（容忍 \r 和空行）。
fn stmt_start_after_newline(chunk: &[u8]) -> Option<usize> {
    let mut j = 0usize;
    let mut saw_nl = false;
    while j < chunk.len() && matches!(chunk[j], b' ' | b'\t' | b'\r' | b'\n') {
        if chunk[j] == b'\n' {
            saw_nl = true;
        }
        j += 1;
    }
    if saw_nl && j < chunk.len() && is_stmt_keyword(&chunk[j..]) {
        Some(j)
    } else {
        None
    }
}

/// 引号状态错乱时，判断当前位置的 `;` 后面是否已经换了行并进入下一条语句。
fn is_boundary_after_semi(chunk: &[u8], i: usize) -> bool {
    let mut j = i + 1;
    let limit = (i + 1 + 64).min(chunk.len());
    let mut saw_nl = false;
    while j < limit && matches!(chunk[j], b' ' | b'\t' | b'\r' | b'\n') {
        if chunk[j] == b'\n' {
            saw_nl = true;
        }
        j += 1;
    }
    saw_nl && j < chunk.len() && is_stmt_keyword(&chunk[j..])
}

impl SqlSplitter {
    pub fn new() -> Self {
        SqlSplitter {
            buf: Vec::with_capacity(1 << 20),
            in_str: false,
            esc: false,
            val_start: 0,
            max_stmt: env_bytes("PII_GRAPH_MAX_STMT", 16 << 20),
            str_trunc: false,
            str_buf_start: 0,
            drop_stmt: false,
            backslash_esc: true,
            dialect_probed: false,
        }
    }

    fn probe_dialect(&mut self, chunk: &[u8]) {
        if self.dialect_probed || chunk.len() < 256 {
            return;
        }
        // MySQL dump 常见特征
        if contains_bytes(chunk, b"`")
            || contains_bytes(chunk, b"/*!")
            || contains_bytes(chunk, b"ENGINE=")
            || contains_bytes(chunk, b"LOCK TABLES")
        {
            self.backslash_esc = true;
            self.dialect_probed = true;
            return;
        }
        // Oracle / ANSI dump 常见特征
        if contains_bytes(chunk, b"VARCHAR2")
            || contains_bytes(chunk, b"NUMBER (")
            || contains_bytes(chunk, b"to_date(")
            || contains_bytes(chunk, b"NVARCHAR2")
        {
            self.backslash_esc = false;
            self.dialect_probed = true;
        }
    }

    fn hard_limit(&self) -> usize {
        self.max_stmt.saturating_mul(4)
    }

    fn discard_stmt(&mut self) {
        self.buf.clear();
        if self.buf.capacity() > (4 << 20) {
            self.buf = Vec::with_capacity(64 << 10);
        }
        self.val_start = 0;
        self.str_trunc = false;
        self.str_buf_start = 0;
        self.drop_stmt = true;
    }

    /// 在 buf 开头一小段里定位 `VALUES (`，返回 `(` 的绝对偏移。
    /// 只看语句头（前 64 KB），每条语句只做一次。
    fn locate_values_open(&self) -> usize {
        let n = self.buf.len().min(64 << 10);
        let hay = &self.buf[..n];
        let pat = b"values";
        if hay.len() < pat.len() {
            return 0;
        }
        let mut i = 0;
        while i + pat.len() <= hay.len() {
            if hay[i..i + pat.len()].eq_ignore_ascii_case(pat) {
                let mut j = i + pat.len();
                while j < hay.len() && (hay[j] as char).is_whitespace() {
                    j += 1;
                }
                if j < hay.len() && hay[j] == b'(' {
                    return j;
                }
                return 0;
            }
            i += 1;
        }
        0
    }

    /// buf 结尾是不是「一个元组刚结束、后面还跟着逗号」（即 `),`），
    /// 只有这种位置才是可以安全切断的地方。
    fn at_tuple_sep(&self) -> bool {
        let mut i = self.buf.len();
        while i > 0 && (self.buf[i - 1] as char).is_whitespace() {
            i -= 1;
        }
        if i == 0 || self.buf[i - 1] != b',' {
            return false;
        }
        i -= 1;
        while i > 0 && (self.buf[i - 1] as char).is_whitespace() {
            i -= 1;
        }
        i > 0 && self.buf[i - 1] == b')'
    }

    /// 还没切出完整语句的残余字节数（用来算断点进度）
    pub fn pending_len(&self) -> usize {
        self.buf.len()
    }

    /// 取出当前语句并释放超大容量缓冲：
    /// 某条超大 INSERT 把 buf 撑大后，clear() 不会还内存；8 个文件并行时
    /// 这些残留大块会把 RSS 顶到数 GB，遇到系统内存紧张就会 malloc abort。
    fn take_buf(&mut self) -> String {
        let keep = 1 << 20;
        if self.buf.capacity() > (4 << 20) {
            let buf = std::mem::replace(&mut self.buf, Vec::with_capacity(keep));
            match String::from_utf8(buf) {
                Ok(s) => s,
                Err(e) => decode_bytes(e.as_bytes()),
            }
        } else {
            let s = decode_bytes(&self.buf);
            self.buf.clear();
            s
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.probe_dialect(chunk);
        let mut out = Vec::new();
        // 上一块结尾停在错乱引号里的 `;`，新块正好以 `\nINSERT` 开头，也直接恢复语句边界。
        if self.in_str
            && !self.str_trunc
            && self.buf.last() == Some(&b';')
            && stmt_start_after_newline(chunk).is_some()
        {
            self.in_str = false;
            self.esc = false;
            self.val_start = 0;
            self.str_buf_start = 0;
            out.push(self.take_buf());
        }
        let mut start = 0usize;
        let mut i = 0usize;
        let hard = self.hard_limit();
        while i < chunk.len() {
            let b = chunk[i];

            if self.drop_stmt {
                // 已经丢弃超限语句，不再相信可能错乱的引号状态，直接在下一个 `;` 恢复。
                if b == b';' {
                    self.drop_stmt = false;
                    self.in_str = false;
                    self.esc = false;
                    self.str_trunc = false;
                    self.str_buf_start = 0;
                    self.val_start = 0;
                    start = i + 1;
                }
                i += 1;
                continue;
            }

            if self.in_str {
                // 超大字符串字面量：只保留前 1MB（或更小的 max_stmt），其余直接跳过，
                // 到闭合引号时补一个 `'`，拼出来仍是合法 SQL（大值本身不会是 PII）。
                let str_limit = self.max_stmt.min(1 << 20);
                if !self.str_trunc
                    && self.buf.len() + (i - start) - self.str_buf_start >= str_limit
                {
                    self.buf.extend_from_slice(&chunk[start..i]);
                    self.str_trunc = true;
                    start = i;
                }
                if self.esc {
                    self.esc = false;
                } else if b == b'\\' && self.backslash_esc {
                    self.esc = true;
                } else if b == b'\'' {
                    if self.str_trunc {
                        self.buf.push(b'\'');
                        self.str_trunc = false;
                    } else {
                        self.buf.extend_from_slice(&chunk[start..=i]);
                    }
                    self.in_str = false;
                    self.str_buf_start = 0;
                    start = i + 1;
                } else if b == b';'
                    && !self.str_trunc
                    && is_boundary_after_semi(chunk, i)
                {
                    // 源数据里有非法引号（如 `Coombs'`），引号奇偶会一直错下去。
                    // dump 是一条 INSERT 一行，`;\nINSERT/CREATE...` 必然是真语句边界，强制恢复。
                    self.buf.extend_from_slice(&chunk[start..=i]);
                    out.push(self.take_buf());
                    self.in_str = false;
                    self.esc = false;
                    self.val_start = 0;
                    self.str_buf_start = 0;
                    start = i + 1;
                }
                i += 1;
                continue;
            }

            // 超大 INSERT 在元组边界切段：一条语句装整表时，整条语句缓冲能把进程顶到几十 GB
            if b == b'(' && self.val_start > 0 && self.buf.len() + (i - start) > self.max_stmt {
                // 先把 `(` 之前的字节落进 buf，才能判断逻辑尾部是不是正好在 `),` 上
                self.buf.extend_from_slice(&chunk[start..i]);
                start = i + 1;
                if self.at_tuple_sep() {
                    while matches!(self.buf.last(), Some(c) if (*c as char).is_whitespace()) {
                        self.buf.pop();
                    }
                    if self.buf.last() == Some(&b',') {
                        self.buf.pop();
                    }
                    self.buf.push(b';');
                    let prefix: Vec<u8> = self.buf[..self.val_start].to_vec();
                    out.push(self.take_buf());
                    self.buf.extend_from_slice(&prefix);
                    self.buf.push(b'(');
                    self.val_start = prefix.len();
                } else {
                    self.buf.push(b'(');
                }
                if self.buf.len() > hard {
                    self.discard_stmt();
                    start = i + 1;
                }
                i += 1;
                continue;
            }

            match b {
                b'\'' => {
                    self.in_str = true;
                    self.str_buf_start = self.buf.len() + (i - start);
                }
                b';' => {
                    self.buf.extend_from_slice(&chunk[start..=i]);
                    out.push(self.take_buf());
                    self.val_start = 0;
                    start = i + 1;
                }
                _ => {}
            }
            // 最后一道闸：没有 VALUES 元组可切、也没有超长字符串，却还在无限长大的语句，整条丢弃。
            if !self.in_str && self.buf.len() + i.saturating_sub(start) > hard {
                self.discard_stmt();
                start = i;
            }
            i += 1;
        }
        if !self.drop_stmt && !self.str_trunc && start < chunk.len() {
            self.buf.extend_from_slice(&chunk[start..]);
        }
        if self.val_start == 0 && !self.drop_stmt {
            self.val_start = self.locate_values_open();
        }
        out
    }

    pub fn finish(&mut self) -> Option<String> {
        if self.buf.iter().any(|b| !b.is_ascii_whitespace()) {
            self.val_start = 0;
            Some(self.take_buf())
        } else {
            self.buf.clear();
            None
        }
    }
}

/// 剥掉语句开头的空白与注释：`-- ...` 行注释、`/* ... */` 块注释（可连续多个）。
fn strip_leading_comments(s: &str) -> &str {
    let mut cur = s;
    loop {
        let t = cur.trim_start();
        if let Some(r) = t.strip_prefix("--") {
            cur = match r.find('\n') {
                Some(p) => &r[p + 1..],
                None => "",
            };
            continue;
        }
        if t.starts_with("/*") {
            cur = match t.find("*/") {
                Some(p) => &t[p + 2..],
                None => "",
            };
            continue;
        }
        return t;
    }
}

#[derive(Clone, Default)]
pub struct SqlParser {
    table_cols: HashMap<String, Vec<Field>>,
    /// 同一张表的连续 INSERT 复用已小写化的表名，避免每条语句都分配表名字符串
    last_table_raw: String,
    last_table_lower: String,
}

impl SqlParser {
    pub fn new() -> Self {
        SqlParser {
            table_cols: HashMap::new(),
            last_table_raw: String::new(),
            last_table_lower: String::new(),
        }
    }

    /// 并行解析：每个 worker 从一个共享的表结构快照出发
    pub fn from_schema(table_cols: HashMap<String, Vec<Field>>) -> Self {
        SqlParser {
            table_cols,
            last_table_raw: String::new(),
            last_table_lower: String::new(),
        }
    }

    /// 当前已学到的 CREATE TABLE 列映射快照
    pub fn schema_snapshot(&self) -> HashMap<String, Vec<Field>> {
        self.table_cols.clone()
    }

    pub fn parse(&mut self, stmt: &str) -> Vec<RawRow> {
        // 真实的 dump 常以注释开头（Navicat 导出就是 /* ... */ 一整段），
        // 而语句是按 ';' 切的：注释没有分号，会和后面的 CREATE TABLE 粘成一条。
        // 不先剥掉，head 既不是 create 也不是 insert，整条语句（含建表列序）就都丢了。
        let s = strip_leading_comments(stmt).trim();
        if s.is_empty() {
            return Vec::new();
        }
        let b = s.as_bytes();
        if starts_with_ci(b, b"create") {
            let head = s.get(..16.min(s.len())).unwrap_or(s);
            // 保持原来的识别规则：create table / create  table
            if starts_with_ci(head.as_bytes(), b"create table")
                || starts_with_ci(head.as_bytes(), b"create  table")
            {
                self.register_create(s);
            }
            return Vec::new();
        }
        if !(starts_with_ci(b, b"insert") || starts_with_ci(b, b"replace")) {
            return Vec::new();
        }
        self.parse_insert(s)
    }

    fn register_create(&mut self, stmt: &str) {
        let lower = stmt.to_ascii_lowercase();
        let pos = match lower.find("table") {
            Some(p) => p + 5,
            None => return,
        };
        let rest = &stmt[pos..];
        let rest = rest.trim_start();
        let rest = rest.strip_prefix("IF NOT EXISTS").unwrap_or(rest).trim_start();
        let (table, after) = take_ident(rest);
        let table = table.trim_matches(|c| c == '`' || c == '"');
        if table.is_empty() {
            return;
        }
        let after = after.trim_start();
        if !after.starts_with('(') {
            return;
        }
        let body = &after[1..];
        let mut cols = Vec::new();
        for def in split_top_level(body) {
            let d = def.trim();
            if d.is_empty() {
                continue;
            }
            let up = d.to_ascii_lowercase();
            if up.starts_with("primary")
                || up.starts_with("unique")
                || up.starts_with("key")
                || up.starts_with("index")
                || up.starts_with("constraint")
                || up.starts_with("foreign")
                || up.starts_with("check")
                || up.starts_with("fulltext")
            {
                continue;
            }
            let (name, _) = take_ident(d.trim_start_matches(|c: char| c == '`' || c == '"'));
            let name = name.trim_matches(|c| c == '`' || c == '"');
            let f = map_header(name);
            // 完全认不出的列，保留占位，保证列序对齐
            cols.push(if f == Field::Unknown { Field::Unknown } else { f });
        }
        if !cols.is_empty() {
            self.table_cols.insert(table.to_ascii_lowercase(), cols);
        }
    }

    fn parse_insert(&mut self, stmt: &str) -> Vec<RawRow> {
        let into = match find_ci(stmt, b"into") {
            Some(p) => p + 4,
            None => return Vec::new(),
        };
        let (raw_table, rest) = take_ident_ref(stmt[into..].trim_start());
        let raw_table = raw_table.trim_matches(|c| c == '`' || c == '"');
        if raw_table != self.last_table_raw {
            self.last_table_raw.clear();
            self.last_table_raw.push_str(raw_table);
            self.last_table_lower.clear();
            self.last_table_lower.push_str(raw_table);
            self.last_table_lower.make_ascii_lowercase();
        }
        let table: &str = &self.last_table_lower;
        let rest = rest.trim_start();

        // 可选的列名清单
        let mut cols: Option<Vec<Field>> = None;
        let mut body = rest;
        if body.starts_with('(') {
            if let Some(end) = find_matching_paren(body) {
                let colstr = &body[1..end];
                let cs: Vec<Field> = split_top_level(colstr)
                    .into_iter()
                    .map(|c| {
                        let c = c.trim().trim_matches(|ch| ch == '`' || ch == '"');
                        map_header(c)
                    })
                    .collect();
                if !cs.is_empty() {
                    cols = Some(cs);
                }
                body = body[end + 1..].trim_start();
            }
        }
        let vpos = match find_ci(body, b"values") {
            Some(p) => p + 6,
            None => return Vec::new(),
        };
        let tuples = extract_tuples(&body[vpos..]);
        if tuples.is_empty() {
            return Vec::new();
        }

        let width = if tuples.len() == 1 {
            tuples[0].len()
        } else {
            tuples.iter().map(|t| t.len()).max().unwrap_or(0)
        };
        let explicit_cols = cols.is_some();
        // 快路径：表结构已经完全认识（无 Unknown/Ignore），直接借用映射提取实体，
        // 既不 clone 列映射，也不做逐语句投票。
        if !explicit_cols {
            if let Some(existing) = self.table_cols.get(table) {
                if existing.len() == width {
                    if existing
                        .iter()
                        .all(|f| !matches!(*f, Field::Unknown | Field::Ignore))
                    {
                        return rows_from_tuples(tuples, existing);
                    }
                    if tuples.len() == 1 {
                        // 单行 INSERT 且表里还有未知列：只检查未知列，没有新发现时
                        // 连 mapping 都不 clone，直接按现有映射取实体（大 dump 常见场景）。
                        let row = &tuples[0];
                        let mut upgrades: Vec<(usize, Field)> = Vec::new();
                        for (i, f) in existing.iter().enumerate() {
                            if matches!(*f, Field::Unknown | Field::Ignore) {
                                if let Some(v) = row.get(i) {
                                    let got = crate::parse::delimited::sniff_single_value(v.as_ref());
                                    if !matches!(got, Field::Unknown | Field::Ignore) {
                                        upgrades.push((i, got));
                                    }
                                }
                            }
                        }
                        if upgrades.is_empty() {
                            return rows_from_tuples(tuples, existing);
                        }
                        let mut mapping = existing.clone();
                        for (i, got) in upgrades {
                            mapping[i] = got;
                        }
                        self.table_cols.insert(table.to_string(), mapping.clone());
                        return rows_from_tuples(tuples, &mapping);
                    }
                }
            }
        }
        let mut mapping = cols
            .or_else(|| self.table_cols.get(table).cloned())
            .unwrap_or_default();
        // 只有列映射不完整/存在未知列时才需要投票；已知列的表不必每条 INSERT 都把前
        // 200 行复制一遍再全列重投，这是 100GB SQL 单行 INSERT 场景的主要 CPU 浪费之一。
        let need_vote = mapping.len() != width
            || mapping
                .iter()
                .any(|f| matches!(*f, Field::Unknown | Field::Ignore));
        if need_vote {
            if tuples.len() == 1 && mapping.len() == width && !mapping.is_empty() {
                // 单行 INSERT（Oracle/Navicat 常见）：只补未知列，避免 clone 样本 + 全列投票
                let mut changed = false;
                for (i, f) in mapping.iter_mut().enumerate() {
                    if matches!(*f, Field::Unknown | Field::Ignore) {
                        if let Some(v) = tuples[0].get(i) {
                            let got = crate::parse::delimited::sniff_single_value(v.as_ref());
                            if !matches!(got, Field::Unknown | Field::Ignore) {
                                *f = got;
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    self.table_cols.insert(table.to_string(), mapping.clone());
                }
            } else {
                let sample: Vec<Vec<String>> = tuples
                    .iter()
                    .take(200)
                    .map(|t| t.iter().map(|v| v.as_ref().to_string()).collect())
                    .collect();
                // 真实 dump 的表头常是 AAC001/AAC002 这类内部列名，建表语句能给出的列映射
                // 可能全是 Unknown；此时不能直接放弃，要像分隔文本一样按值多数投票补齐未知列。
                // 列数对不上（INSERT 少写了列）时才整体改用投票结果，避免把值投到错误列上。
                let voted = crate::parse::delimited::vote_columns(&sample);
                if mapping.len() == voted.len() && !mapping.is_empty() {
                    let mut changed = false;
                    for (i, f) in mapping.iter_mut().enumerate() {
                        if matches!(*f, Field::Unknown | Field::Ignore)
                            && !matches!(voted[i], Field::Unknown | Field::Ignore)
                        {
                            *f = voted[i];
                            changed = true;
                        }
                    }
                    if changed {
                        self.table_cols.insert(table.to_string(), mapping.clone());
                    }
                } else if !voted.is_empty()
                    && voted.iter().any(|f| !matches!(f, Field::Unknown | Field::Ignore))
                {
                    self.table_cols.insert(table.to_string(), voted.clone());
                    mapping = voted;
                }
            }
        }
        if explicit_cols {
            // 显式列清单的 INSERT 本身也提供了一份表结构，供后续不带列名的 INSERT 使用
            self.table_cols.insert(table.to_string(), mapping.clone());
        }

        rows_from_tuples(tuples, &mapping)
    }
}

fn rows_from_tuples(tuples: Vec<Vec<Cow<'_, str>>>, mapping: &[Field]) -> Vec<RawRow> {
    let mut out = Vec::with_capacity(tuples.len());
    for t in tuples {
        let mut ents = Vec::with_capacity(t.len());
        for (i, v) in t.iter().enumerate() {
            let f = mapping.get(i).copied().unwrap_or(Field::Unknown);
            if f == Field::Unknown {
                continue;
            }
            field_to_entities(f, v.as_ref(), &mut ents);
        }
        if ents.len() >= 2 {
            out.push(RawRow { ents, src: 0, line: 0 });
        }
    }
    out
}

fn take_ident_ref(s: &str) -> (&str, &str) {
    let end;
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'`' || b[i] == b'"') {
        let q = b[i];
        i += 1;
        while i < b.len() && b[i] != q {
            i += 1;
        }
        i += 1;
        end = i.min(s.len());
    } else {
        while i < b.len()
            && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80)
        {
            i += 1;
        }
        end = i;
    }
    (&s[..end], &s[end..])
}

fn take_ident(s: &str) -> (String, &str) {
    let (id, rest) = take_ident_ref(s);
    (id.to_string(), rest)
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '\'' {
                in_str = false;
            }
            continue;
        }
        match c {
            '\'' => in_str = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// 按顶层逗号切分（考虑括号与字符串）
fn split_top_level(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut cur = String::new();
    for c in s.chars() {
        if in_str {
            cur.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '\'' {
                in_str = false;
            }
            continue;
        }
        match c {
            '\'' => {
                in_str = true;
                cur.push(c);
            }
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn utf8_char_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

/// 从 VALUES 之后提取所有 (..) 元组。
/// 按字节扫描（UTF-8 多字节只整体拷贝），避免 100GB 级 SQL 在 chars() 逐字符解码上的开销。
///
/// 普通未转义的值直接借用原语句切片（Cow::Borrowed），不再给每个字段分配 String；
/// 只有带转义、函数表达式等改写过的值才落到 Cow::Owned。
/// 大 dump 上每条记录能少掉十几个小分配，显著压低内存占用与 malloc 碎片。
fn extract_tuples<'a>(s: &'a str) -> Vec<Vec<Cow<'a, str>>> {
    let b = s.as_bytes();
    let mut rows: Vec<Vec<Cow<'a, str>>> = Vec::new();
    let mut cur: Option<Vec<Cow<'a, str>>> = None;
    let mut val: Vec<u8> = Vec::with_capacity(64);
    let mut val_start = 0usize;
    let mut val_end = 0usize;
    let mut simple = true;
    let mut in_str = false;
    let mut esc = false;
    let mut depth = 0usize; // 元组内嵌括号深度（to_date(...)、函数调用、表达式）
    let mut i = 0usize;

    macro_rules! raw_push {
        ($idx:expr, $byte:expr) => {{
            let idx: usize = $idx;
            if val.is_empty() {
                val_start = idx;
                val_end = idx;
            }
            if simple {
                if val_end != idx {
                    simple = false;
                } else {
                    val_end = idx + 1;
                }
            }
            val.push($byte);
        }};
    }

    macro_rules! finish_cell {
        () => {{
            let out: Cow<'a, str> = if val.is_empty() {
                Cow::Borrowed("")
            } else if simple {
                // 扫描过程未跳字节/未改写，结果就是原语句里的一段切片；trim 与旧逻辑一致
                let st = s.get(val_start..val_end).unwrap_or("").trim();
                Cow::Borrowed(st)
            } else {
                Cow::Owned(std::str::from_utf8(&val).unwrap_or("").trim().to_string())
            };
            val.clear();
            simple = true;
            val_start = 0;
            val_end = 0;
            out
        }};
    }

    while i < b.len() {
        let c = b[i];
        if in_str {
            if esc {
                esc = false;
                match c {
                    b'n' => val.push(b'\n'),
                    b't' => val.push(b'\t'),
                    b'r' => val.push(b'\r'),
                    b'0' => val.push(0),
                    _ => {
                        let cl = utf8_char_len(c);
                        let end = (i + cl).min(b.len());
                        val.extend_from_slice(&b[i..end]);
                        i = end.saturating_sub(1);
                    }
                }
            } else if c == b'\\' {
                esc = true;
                simple = false; // 反斜杠会被转义/丢弃，不再是原切片
            } else if c == b'\'' {
                if i + 1 < b.len() && b[i + 1] == b'\'' {
                    val.push(b'\'');
                    simple = false; // 双写引号转成单引号
                    i += 1;
                } else {
                    in_str = false;
                }
            } else {
                raw_push!(i, c);
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => {
                if cur.is_some() {
                    if depth > 0 {
                        // 函数表达式里的引号会被去掉，输出不再是原切片
                        simple = false;
                    } else {
                        // 外层引号前的空白本来就会被 trim 掉；清掉它，引号内的值才能借用原切片
                        val.clear();
                        simple = true;
                        val_start = 0;
                        val_end = 0;
                    }
                }
                in_str = true;
            }
            b'(' => {
                if cur.is_some() {
                    // Oracle/MySQL 的值里可能有 to_date(...)、point(...) 等函数调用
                    depth += 1;
                    raw_push!(i, b'(');
                } else {
                    cur = Some(Vec::new());
                    val.clear();
                    simple = true;
                    val_start = 0;
                    val_end = 0;
                    depth = 0;
                }
            }
            b')' => {
                if cur.is_some() && depth > 0 {
                    depth -= 1;
                    raw_push!(i, b')');
                } else if let Some(mut r) = cur.take() {
                    r.push(finish_cell!());
                    depth = 0;
                    rows.push(r);
                }
            }
            b',' => {
                if let Some(r) = cur.as_mut() {
                    if depth == 0 {
                        r.push(finish_cell!());
                    } else {
                        raw_push!(i, b',');
                    }
                }
            }
            _ => {
                if cur.is_some() {
                    raw_push!(i, c);
                }
            }
        }
        i += 1;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    /// 「一条 INSERT 装整张表」必须被切成多条，且行数一条不丢。
    /// 不切的话整条语句缓冲就是几十 GB —— 实测被 macOS jetsam SIGKILL 的直接原因。
    #[test]
    fn huge_insert_is_split_at_tuple_boundary() {
        let n = 20000usize;
        let mut sql = String::from("INSERT INTO `person` (`id`,`姓名`,`电话`) VALUES ");
        for i in 0..n {
            if i > 0 {
                sql.push(',');
            }
            sql.push_str(&format!("({i},'张三{i}','1380013{:04}')", i % 10000));
        }
        sql.push(';');

        // 故意把上限压到 256 KB，逼它切很多刀
        let mut sp = SqlSplitter {
            buf: Vec::new(),
            in_str: false,
            esc: false,
            val_start: 0,
            max_stmt: 256 << 10,
            str_trunc: false,
            str_buf_start: 0,
            drop_stmt: false,
            backslash_esc: true,
            dialect_probed: true,
        };
        let mut stmts: Vec<String> = Vec::new();
        for c in sql.as_bytes().chunks(4096) {
            stmts.extend(sp.push(c));
        }
        if let Some(x) = sp.finish() {
            stmts.push(x);
        }
        assert!(stmts.len() > 1, "应当被切成多条，实际 {}", stmts.len());
        assert!(
            stmts.iter().all(|s| s.trim_start().to_ascii_uppercase().starts_with("INSERT")),
            "切开后的每一条都必须是完整 INSERT"
        );
        let mut p = SqlParser::new();
        let rows: usize = stmts.iter().map(|s| p.parse(s).len()).sum();
        assert_eq!(rows, n, "切分后行数必须与原语句一致");
    }

    #[test]
    fn create_table_then_insert() {
        let mut p = SqlParser::new();
        let stmts = [
            "CREATE TABLE `person` (`id` int, `姓名` varchar(32), `身份证号` varchar(20), `联系电话` varchar(32), `家庭地址` varchar(100), PRIMARY KEY (`id`))",
            "INSERT INTO `person` VALUES (1, '赵六', '510104199001011230', '13800138000', '四川省成都市青羊区示例路1号')",
            "INSERT INTO `person` (`id`,`姓名`,`身份证号`,`联系电话`,`家庭地址`) VALUES (2, '王五', '51010719900101123X', '028-88886666', '四川省成都市锦江区玉沙路2号'), (3, '赵六', '510107199202022349', '13900000009', '四川省成都市武侯区科华北路3号');",
        ];
        let mut rows = 0;
        for s in stmts {
            rows += p.parse(s).len();
        }
        assert_eq!(rows, 3, "SQL 行数不对");
        let r = p.parse(stmts[1]).pop().unwrap();
        let kinds: Vec<Kind> = r.ents.iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&Kind::Name));
        assert!(kinds.contains(&Kind::IdCard));
        assert!(kinds.contains(&Kind::Phone));
        assert!(kinds.contains(&Kind::Address));
    }

    #[test]
    fn oracle_to_date_and_cryptic_columns() {
        // PL/SQL Developer 导出：列名是 AAC001/AAC002 这类内部名，值里带 to_date(...) 函数
        let mut p = SqlParser::new();
        let stmt = "insert into AC01 (AAC001, AAC002, AAC003) values ('010007024', '510102196511074390', '唐敏');";
        let rows = p.parse(stmt);
        assert_eq!(rows.len(), 1, "to_date/内部列名不应导致整行丢失");
        let kinds: Vec<Kind> = rows[0].ents.iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&Kind::IdCard));
        assert!(kinds.contains(&Kind::Name));
        let stmt2 = "insert into AC01 (AAC001, AAC006, AAC002, AAC003) values ('010007025', to_date('16-08-1968', 'dd-mm-yyyy'), '510102196808167950', '张文');";
        let rows2 = p.parse(stmt2);
        assert_eq!(rows2.len(), 1, "嵌套 to_date(...) 不应切断元组");
    }

    #[test]
    fn splitter_handles_quotes_and_semicolons() {
        let mut sp = SqlSplitter::new();
        let out = sp.push("INSERT INTO t VALUES (1,'a;b''c');INSERT INTO t VALUES (2,'x');".as_bytes());
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn splitter_releases_oversized_statement_buffer() {
        let mut sp = SqlSplitter::new();
        let mut s = String::from("INSERT INTO t VALUES ('");
        s.push_str(&"x".repeat(5 << 20));
        s.push_str("');");
        let out = sp.push(s.as_bytes());
        assert_eq!(out.len(), 1);
        // 超过 4MB 的语句处理完后，缓冲区不能继续背着 5MB 的大分配
        assert!(
            sp.buf.capacity() <= (1 << 21),
            "超大语句缓冲未释放：capacity={}",
            sp.buf.capacity()
        );
    }

    #[test]
    fn oversized_string_literal_is_truncated_not_buffered() {
        let mut sp = SqlSplitter {
            buf: Vec::new(),
            in_str: false,
            esc: false,
            val_start: 0,
            max_stmt: 4096,
            str_trunc: false,
            str_buf_start: 0,
            drop_stmt: false,
            backslash_esc: true,
            dialect_probed: true,
        };
        let mut stmts = sp.push(
            b"CREATE TABLE `t` (`\xe5\xa7\x93\xe5\x90\x8d` varchar(32), `\xe5\xa4\x87\xe6\xb3\xa8` varchar(32), `\xe8\x81\x94\xe7\xb3\xbb\xe7\x94\xb5\xe8\xaf\x9d` varchar(32));\nINSERT INTO `t` VALUES ('\xe5\xbc\xa0\xe4\xb8\x89', '",
        );
        let giant = vec![b'x'; 2 << 20];
        for part in giant.chunks(64 << 10) {
            stmts.extend(sp.push(part));
            assert!(
                sp.pending_len() <= 16384,
                "超长字符串仍被整段缓冲：{} 字节",
                sp.pending_len()
            );
        }
        stmts.extend(sp.push(
            b"', '13800138000');\nINSERT INTO `t` VALUES ('\xe6\x9d\x8e\xe5\x9b\x9b', 'ok', '13900139000');",
        ));
        if let Some(s) = sp.finish() {
            stmts.push(s);
        }
        assert_eq!(stmts.len(), 3, "CREATE + 两条 INSERT 都应闭合，超长值不能吞掉后续语句");
        let mut p = SqlParser::new();
        let mut rows = 0usize;
        let mut phones = Vec::new();
        for s in &stmts {
            for r in p.parse(s) {
                rows += 1;
                for e in r.ents {
                    if e.kind == Kind::Phone {
                        phones.push(e.key);
                    }
                }
            }
        }
        assert_eq!(rows, 2, "超长值之后的其他列和后续记录必须保留");
        assert_eq!(phones.len(), 2);
        assert!(phones.iter().any(|k| k == "13800138000"));
    }

    #[test]
    fn oversized_unparseable_statement_is_discarded() {
        let mut sp = SqlSplitter {
            buf: Vec::new(),
            in_str: false,
            esc: false,
            val_start: 0,
            max_stmt: 1024,
            str_trunc: false,
            str_buf_start: 0,
            drop_stmt: false,
            backslash_esc: true,
            dialect_probed: true,
        };
        let mut out = sp.push(b"INSERT INTO t SELECT ");
        let junk = vec![b'a'; 100_000];
        out.extend(sp.push(&junk));
        assert!(
            sp.pending_len() <= 4096,
            "无法切分的超长语句仍在缓冲：{} 字节",
            sp.pending_len()
        );
        out.extend(sp.push(b";\nINSERT INTO t VALUES ('\xe5\xbc\xa0\xe4\xb8\x89','13800138000');"));
        assert_eq!(out.len(), 1, "超长脏语句应被丢弃，后面的正常语句照常解析");
        let mut p = SqlParser::new();
        assert_eq!(p.parse(&out[0]).len(), 1);
    }

    #[test]
    fn recovers_from_unescaped_quote_at_line_boundary() {
        let mut sp = SqlSplitter {
            buf: Vec::new(),
            in_str: false,
            esc: false,
            val_start: 0,
            max_stmt: 256 << 10,
            str_trunc: false,
            str_buf_start: 0,
            drop_stmt: false,
            backslash_esc: true,
            dialect_probed: true,
        };
        let sql = "INSERT INTO t VALUES ('1','Coombs')(IgM)', '12', NULL);\nINSERT INTO t VALUES ('2','正常', '12', NULL);\n";
        let mut out = sp.push(sql.as_bytes());
        if let Some(s) = sp.finish() {
            out.push(s);
        }
        assert_eq!(out.len(), 2, "非法引号只能影响本行，下一条 INSERT 必须恢复");
        assert!(out[1].contains("正常"));
        assert!(out[1].trim_end().ends_with(';'));
    }

    #[test]
    fn oracle_backslash_string_does_not_flip_quote_state() {
        let mut sp = SqlSplitter {
            buf: Vec::new(),
            in_str: false,
            esc: false,
            val_start: 0,
            max_stmt: 256 << 10,
            str_trunc: false,
            str_buf_start: 0,
            drop_stmt: false,
            backslash_esc: false,
            dialect_probed: true,
        };
        let sql = "INSERT INTO t VALUES ('1','\\',NULL);\nINSERT INTO t VALUES ('2','正常');\n";
        let mut out = sp.push(sql.as_bytes());
        if let Some(s) = sp.finish() {
            out.push(s);
        }
        assert_eq!(out.len(), 2, "Oracle 单反斜杠字符串不能吃掉闭合引号");
        assert!(out[1].contains("正常"));
    }
}
