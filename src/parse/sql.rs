//! SQL dump 解析：流式切分语句，支持 CREATE TABLE 列序推断 + 多行 INSERT。
//!
//! 只处理 INSERT/REPLACE，其它语句（SET/LOCK/COMMENT）直接跳过。

use std::collections::HashMap;

use super::{field_to_entities, map_header, Field};
use crate::model::RawRow;
use crate::parse::decode_bytes;

/// 增量语句切分器：按块喂入原始字节，吐出一条条完整 SQL
pub struct SqlSplitter {
    buf: Vec<u8>,
    in_str: bool,
    esc: bool,
}

impl SqlSplitter {
    pub fn new() -> Self {
        SqlSplitter { buf: Vec::with_capacity(1 << 20), in_str: false, esc: false }
    }

    /// 还没切出完整语句的残余字节数（用来算断点进度）
    pub fn pending_len(&self) -> usize {
        self.buf.len()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut start = 0usize;
        for (i, b) in chunk.iter().enumerate() {
            if self.in_str {
                if self.esc {
                    self.esc = false;
                } else if *b == b'\\' {
                    self.esc = true;
                } else if *b == b'\'' {
                    self.in_str = false;
                }
                continue;
            }
            match *b {
                b'\'' => self.in_str = true,
                b';' => {
                    self.buf.extend_from_slice(&chunk[start..=i]);
                    out.push(decode_bytes(&self.buf));
                    self.buf.clear();
                    start = i + 1;
                }
                _ => {}
            }
        }
        if start < chunk.len() {
            self.buf.extend_from_slice(&chunk[start..]);
        }
        out
    }

    pub fn finish(&mut self) -> Option<String> {
        if self.buf.iter().any(|b| !b.is_ascii_whitespace()) {
            let s = decode_bytes(&self.buf);
            self.buf.clear();
            Some(s)
        } else {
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

pub struct SqlParser {
    table_cols: HashMap<String, Vec<Field>>,
}

impl SqlParser {
    pub fn new() -> Self {
        SqlParser { table_cols: HashMap::new() }
    }

    pub fn parse(&mut self, stmt: &str) -> Vec<RawRow> {
        // 真实的 dump 常以注释开头（Navicat 导出就是 /* ... */ 一整段），
        // 而语句是按 ';' 切的：注释没有分号，会和后面的 CREATE TABLE 粘成一条。
        // 不先剥掉，head 既不是 create 也不是 insert，整条语句（含建表列序）就都丢了。
        let s = strip_leading_comments(stmt).trim();
        if s.is_empty() {
            return Vec::new();
        }
        let head = s.get(..16.min(s.len())).unwrap_or(s).to_ascii_lowercase();
        if head.starts_with("create table") || head.starts_with("create  table") {
            self.register_create(s);
            return Vec::new();
        }
        if !(head.starts_with("insert") || head.starts_with("replace")) {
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
        let lower = stmt.to_ascii_lowercase();
        let into = match lower.find("into") {
            Some(p) => p + 4,
            None => return Vec::new(),
        };
        let (table, rest) = take_ident(stmt[into..].trim_start());
        let table = table.trim_matches(|c| c == '`' || c == '"').to_ascii_lowercase();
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
        let vpos = match body.to_ascii_lowercase().find("values") {
            Some(p) => p + 6,
            None => return Vec::new(),
        };
        let tuples = extract_tuples(&body[vpos..]);
        if tuples.is_empty() {
            return Vec::new();
        }

        // 没有列名清单、也没有 CREATE TABLE 时，不能按位置硬猜（张冠李戴比丢数据更糟），
        // 但也不能整份丢掉：用和文本文件同一套「整列多数投票」从值本身定列类型。
        let sample: Vec<Vec<String>> = tuples.iter().take(200).cloned().collect();
        let mut mapping = cols
            .or_else(|| self.table_cols.get(&table).cloned())
            .unwrap_or_default();
        // 真实 dump 的表头常是 AAC001/AAC002 这类内部列名，建表语句能给出的列映射
        // 可能全是 Unknown；此时不能直接放弃，要像分隔文本一样按值多数投票补齐未知列。
        // 列数对不上（INSERT 少写了列）时才整体改用投票结果，避免把值投到错误列上。
        let voted = crate::parse::delimited::vote_columns(&sample);
        if mapping.len() == voted.len() && !mapping.is_empty() {
            for (i, f) in mapping.iter_mut().enumerate() {
                if matches!(*f, Field::Unknown | Field::Ignore)
                    && !matches!(voted[i], Field::Unknown | Field::Ignore)
                {
                    *f = voted[i];
                }
            }
            self.table_cols.insert(table.clone(), mapping.clone());
        } else if !voted.is_empty()
            && voted.iter().any(|f| !matches!(f, Field::Unknown | Field::Ignore))
        {
            self.table_cols.insert(table.clone(), voted.clone());
            mapping = voted;
        }

        let mut out = Vec::with_capacity(tuples.len());
        for t in tuples {
            let mut ents = Vec::with_capacity(t.len());
            for (i, v) in t.iter().enumerate() {
                let f = mapping.get(i).copied().unwrap_or(Field::Unknown);
                if f == Field::Unknown {
                    continue;
                }
                field_to_entities(f, v, &mut ents);
            }
            if ents.len() >= 2 {
                out.push(RawRow { ents, src: 0, line: 0 });
            }
        }
        out
    }
}

fn take_ident(s: &str) -> (String, &str) {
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
        end = i;
    } else {
        while i < b.len()
            && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80)
        {
            i += 1;
        }
        end = i;
    }
    (s[..end].to_string(), &s[end..])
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

/// 从 VALUES 之后提取所有 (..) 元组
fn extract_tuples(s: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut cur: Option<Vec<String>> = None;
    let mut val = String::new();
    let mut in_str = false;
    let mut esc = false;
    let mut depth = 0usize; // 元组内嵌括号深度（to_date(...)、函数调用、表达式）
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            if esc {
                val.push(match c {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    other => other,
                });
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    val.push('\'');
                    chars.next();
                } else {
                    in_str = false;
                }
            } else {
                val.push(c);
            }
            continue;
        }
        match c {
            '\'' => in_str = true,
            '(' => {
                if cur.is_some() {
                    // Oracle/MySQL 的值里可能有 to_date(...)、point(...) 等函数调用
                    depth += 1;
                    val.push('(');
                } else {
                    cur = Some(Vec::new());
                    val.clear();
                    depth = 0;
                }
            }
            ')' => {
                if cur.is_some() && depth > 0 {
                    depth -= 1;
                    val.push(')');
                } else if let Some(mut r) = cur.take() {
                    r.push(val.trim().to_string());
                    val.clear();
                    depth = 0;
                    rows.push(r);
                }
            }
            ',' => {
                if let Some(r) = cur.as_mut() {
                    if depth == 0 {
                        r.push(val.trim().to_string());
                        val.clear();
                    } else {
                        val.push(',');
                    }
                }
            }
            _ => {
                if cur.is_some() {
                    val.push(c);
                }
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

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
}
