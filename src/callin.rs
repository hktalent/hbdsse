//! 来电联动：从 macOS 的通话记录库（CallHistory.storedata）里取最近的来电，
//! 交给前端在搜索框下方排成卡片，并对每个号码自动查图、聚合姓名 / 年龄 / 地址。
//!
//! 三条硬约束，缺一条都不暴露号码（判定在 `api::local_direct`）：
//! 1. 必须是本机直连（TCP 对端回环，且没有任何声称外部来源的转发头）；
//! 2. 登录帐号必须等于配置的那个（默认 `xxyxx`）；
//! 3. 只有窗口内（默认 60 秒）的那条才算「正在来电」，会被顶到最前面并自动查询；
//!    更早的历史号码也会列出来（同样只在内网直连 + 指定帐号下），但只标时间不闪。
//!
//! 号码只在内存里活着：不落盘、不进审计、日志只打掩码。
//! 读库走 `/usr/bin/sqlite3 -readonly`（子进程，跟着父进程的 TCC 权限走），
//! 不需要在主程序里链一份 sqlite。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::Serialize;

/// Core Data 的时间起点是 2001-01-01T00:00:00Z，和 Unix 纪元差这么多秒
const CD_EPOCH: f64 = 978_307_200.0;

/// 库在用户目录下的固定位置（iOS 与 macOS 都用这个路径）
pub fn default_db() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library")
        .join("Application Support")
        .join("CallHistoryDB")
        .join("CallHistory.storedata")
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CallRec {
    /// 号码原文（只做空白与括号归一，保留 + 前缀）
    pub phone: String,
    /// 拿去查图的号码：中国手机号剥掉 +86/86 前缀，其他原样
    pub query: String,
    /// 来电时刻（Unix 秒）
    pub at: i64,
    /// 来电时刻，本地时区的 `YYYY-MM-DD HH:MM:SS`（界面直接印，不在前端算时区）
    pub at_str: String,
    /// 距现在多少秒
    pub ago: i64,
    /// 通话时长（秒；0 通常是未接/响一声）
    pub duration: i64,
    /// 原始 ZCALLTYPE，仅展示
    pub call_type: i64,
    /// 是否落在窗口内（= 刚响过/正在响，前端据此置顶 + 自动查询）
    pub current: bool,
}

/// 一次通话记录扫描最多拉多少行来做「按号码去重」的原料。
/// 号码重复快（同一个客户连打几次）时 10 个不同的人可能要往上翻几十行。
const RAW_ROWS: usize = 120;

pub struct CallIn {
    db: PathBuf,
    window: i64,
    /// 同一秒内多个请求只查一次库（前端 3 秒一轮询，不缓存就是每轮 fork 一次 sqlite3）
    ttl: Duration,
    /// (取数时刻, 请求的条数, 结果, 因非手机号被跳过几条)；请求条数更小时直接截断复用
    cache: Mutex<Option<(Instant, usize, std::result::Result<Vec<CallRec>, String>, usize)>>,
    /// 最近一次已经打过日志的来电（phone@at），避免同一个来电刷屏
    logged: Mutex<Option<String>>,
}

impl CallIn {
    pub fn new(db: PathBuf, window_secs: i64) -> Self {
        CallIn {
            db,
            window: window_secs.max(1),
            ttl: Duration::from_secs(2),
            cache: Mutex::new(None),
            logged: Mutex::new(None),
        }
    }

    pub fn db(&self) -> &Path {
        &self.db
    }

    pub fn window(&self) -> i64 {
        self.window
    }

    /// 启动时自检：库在不在、能不能读。返回一句人话给启动日志（不含任何号码）。
    pub fn probe(&self) -> String {
        match std::fs::File::open(&self.db) {
            Ok(_) => "可读".to_string(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "库不存在（这台机器上没有通话记录）".to_string(),
            Err(e) => format!("打不开：{e}（多半是没给「完全磁盘访问权限」）"),
        }
    }

    /// 最近 `limit` 个**不同号码**，按时间倒序（同一个人连打几次只留最近那条）。
    /// 每条带 `current` 标记：落在窗口内的那条就是"刚响的来电"。
    pub fn recent(&self, limit: usize) -> Result<Vec<CallRec>> {
        self.recent_ex(limit).map(|(v, _)| v)
    }

    /// 同 `recent`，额外告诉调用方「有多少条因为不是手机号被跳过了」。
    /// 只回数量，不回号码——出了问题的手机需要知道原因，但日志里不该出现号码。
    pub fn recent_ex(&self, limit: usize) -> Result<(Vec<CallRec>, usize)> {
        let limit = limit.clamp(1, 30);
        if let Ok(g) = self.cache.lock() {
            if let Some((t, n, v, skipped)) = g.as_ref() {
                if t.elapsed() < self.ttl && *n >= limit {
                    return match v {
                        Ok(v) => Ok((v.iter().take(limit).cloned().collect(), *skipped)),
                        Err(e) => Err(anyhow::anyhow!("{e}")),
                    };
                }
            }
        }
        let r = self.query(limit);
        let skipped = match &r {
            Ok((_, k)) => *k,
            Err(_) => 0,
        };
        let stash = match &r {
            Ok((v, _)) => Ok(v.clone()),
            Err(e) => Err(format!("{e:#}")),
        };
        if let Ok(mut g) = self.cache.lock() {
            *g = Some((Instant::now(), limit, stash, skipped));
        }
        if let Ok((v, _)) = &r {
            // 只给"当前来电"刷一次日志，历史号码不进日志
            if let Some(c) = v.iter().find(|c| c.current) {
                let key = format!("{}@{}", c.phone, c.at);
                let mut lg = self.logged.lock().unwrap_or_else(|e| e.into_inner());
                if lg.as_deref() != Some(key.as_str()) {
                    eprintln!(
                        "来电联动：来 {}（{} 秒前 · 通话 {} 秒），已交给前端查询并分析关联",
                        mask_phone(&c.phone),
                        c.ago,
                        c.duration
                    );
                    *lg = Some(key);
                }
            }
        }
        r
    }

    fn query(&self, limit: usize) -> Result<(Vec<CallRec>, usize)> {
        if !self.db.exists() {
            bail!(
                "找不到通话记录库 {}（这台机器上没有通话记录，或系统版本不同）",
                self.db.display()
            );
        }
        // 先自己开一次，把「没权限」和「格式不对」区分开：
        // sqlite3 子进程失败时只会说 unable to open database，信息量不够。
        if let Err(e) = std::fs::File::open(&self.db) {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                bail!(
                    "没有权限读通话记录库。到「系统设置 → 隐私与安全性 → 完全磁盘访问权限」里，\
                     把运行 pii-graph 的程序（pii-graph 本体，或启动它的终端 / iTerm）加进去并勾选，然后重启 serve"
                );
            }
            return Err(e).with_context(|| format!("打不开通话记录库 {}", self.db.display()));
        }

        let cols = self.columns()?;
        // 来电判定优先用 ZORIGINATED（Core Data 布尔，0 = 呼入）；
        // 老一点的库没有这列，就退回 ZCALLTYPE（Apple 的枚举里 1 是呼入）。
        let incoming = if cols.iter().any(|c| c == "ZORIGINATED") {
            " AND ZORIGINATED = 0"
        } else if cols.iter().any(|c| c == "ZCALLTYPE") {
            " AND ZCALLTYPE = 1"
        } else {
            ""
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        // 不限时间窗：最近 limit 个"人"可能分布在几天里，用窗口切会把卡片清空。
        // 只按时间倒序拉一批原始行，再在内存里按号码去重。
        let sql = format!(
            "SELECT ZADDRESS AS addr, ZDATE AS dt, ZDURATION AS dur, ZCALLTYPE AS ct \
             FROM ZCALLRECORD \
             WHERE ZADDRESS IS NOT NULL AND ZADDRESS <> ''{incoming} \
             ORDER BY ZDATE DESC LIMIT {RAW_ROWS};"
        );
        let out = self.sqlite(&sql)?;
        let txt = String::from_utf8_lossy(&out);
        let txt = txt.trim();
        if txt.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(txt).with_context(|| format!("通话记录查询结果不是 JSON：{txt}"))?;
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut out_v: Vec<CallRec> = Vec::with_capacity(limit);
        let mut skipped = 0usize;
        for r in rows {
            let raw = r["addr"].as_str().unwrap_or("").to_string();
            let phone = clean_phone(&raw);
            if phone.is_empty() {
                continue;
            }
            // 非手机号不查（座机/服务号在库里基本没有关联人，查了纯浪费）
            if !is_mobile(&phone) {
                skipped += 1;
                continue;
            }
            let query = query_phone(&phone);
            // 同一个号码只保留最近那一条（通话记录里同号连打很常见）
            if !seen.insert(query.clone()) {
                continue;
            }
            let dt = r["dt"].as_f64().unwrap_or(0.0);
            let at = (dt + CD_EPOCH).round() as i64;
            // 时钟偏一点、或 Core Data 里存的是毫秒，都别把窗口判断搞错
            if at > now + 5 {
                continue;
            }
            let ago = (now - at).max(0);
            out_v.push(CallRec {
                at_str: crate::tools::format_local(at),
                current: ago <= self.window,
                query,
                phone,
                at,
                ago,
                duration: r["dur"].as_f64().unwrap_or(0.0).round() as i64,
                call_type: r["ct"].as_i64().unwrap_or(0),
            });
            if out_v.len() >= limit {
                break;
            }
        }
        Ok((out_v, skipped))
    }

    fn columns(&self) -> Result<Vec<String>> {
        let out = self.sqlite("PRAGMA table_info(ZCALLRECORD);")?;
        let txt = String::from_utf8_lossy(&out);
        let rows: Vec<serde_json::Value> = serde_json::from_str(txt.trim()).unwrap_or_default();
        Ok(rows
            .into_iter()
            .filter_map(|r| r["name"].as_str().map(|s| s.to_string()))
            .collect())
    }

    fn sqlite(&self, sql: &str) -> Result<Vec<u8>> {
        let bin = if Path::new("/usr/bin/sqlite3").exists() {
            "/usr/bin/sqlite3"
        } else {
            "sqlite3"
        };
        let out = Command::new(bin)
            .arg("-readonly")
            .arg("-json")
            .arg(&self.db)
            .arg(sql)
            .output()
            .with_context(|| format!("调用 {bin} 失败"))?;
        if !out.status.success() {
            let msg = String::from_utf8_lossy(&out.stderr);
            bail!("读通话记录失败：{}", msg.trim());
        }
        Ok(out.stdout)
    }
}

/// 旧格式号码里常见全角/半角括号、连字符、空格；统一掉，只留数字和 + 前缀
pub fn clean_phone(raw: &str) -> String {
    let s = raw.trim();
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_digit() {
            out.push(ch);
        } else if ch == '+' && i == 0 {
            out.push('+');
        }
    }
    out
}

/// 只认中国大陆手机号：11 位、1 开头、第二位 3-9。座机（028…）、
/// 400/95 号段、乱码一律当垃圾，不去查图（查了也是空命中，白烧 IO）。
pub fn is_mobile(p: &str) -> bool {
    let d = query_phone(p);
    let b = d.as_bytes();
    b.len() == 11 && b[0] == b'1' && (b'3'..=b'9').contains(&b[1]) && b[1..].iter().all(|c| c.is_ascii_digit())
}

/// 拿去查图的号码：中国手机号剥掉 +86 / 86 前缀（库里存的是 11 位），其余原样
pub fn query_phone(p: &str) -> String {
    let d = p.strip_prefix('+').unwrap_or(p);
    if d.len() == 13 && d.starts_with("86") {
        return d[2..].to_string();
    }
    if d.len() == 15 && d.starts_with("0086") {
        return d[4..].to_string();
    }
    d.to_string()
}

/// 日志里只留前 3 位和后 4 位
pub fn mask_phone(p: &str) -> String {
    let d: Vec<char> = p.chars().filter(|c| c.is_ascii_digit()).collect();
    if d.len() < 7 {
        return "*".repeat(d.len());
    }
    let head: String = d.iter().take(3).collect();
    let tail: String = d.iter().skip(d.len() - 4).collect();
    format!("{head}****{tail}")
}

/// 本地今天的 (年, 月, 日)
fn today_ymd() -> (i32, u32, u32) {
    #[cfg(unix)]
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&t, &mut tm).is_null() {
            return (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32);
        }
    }
    (1970, 1, 1)
}

/// 18 位身份证 → 周岁（按本地今天算，生日没到就减 1）。
/// 15 位老号一律不补位（用户明确要求过），返回 None。
pub fn age_from_idcard(id: &str) -> Option<u32> {
    age_on(id, today_ymd())
}

/// 同 `age_from_idcard`，但从外部传入"今天"，测试才能不随日历漂移。
fn age_on(id: &str, (ty, tm, td): (i32, u32, u32)) -> Option<u32> {
    let d: Vec<u8> = id.bytes().filter(|b| b.is_ascii_digit()).collect();
    if d.len() != 18 {
        return None;
    }
    let num = |a: usize, b: usize| -> Option<i32> {
        std::str::from_utf8(&d[a..b]).ok()?.parse::<i32>().ok()
    };
    let (y, m, day) = (num(6, 10)?, num(10, 12)?, num(12, 14)?);
    if !(1900..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let mut age = ty - y;
    if (tm as i32, td as i32) < (m, day) {
        age -= 1;
    }
    if !(0..=130).contains(&age) {
        return None;
    }
    Some(age as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_normalization_is_shape_only() {
        // 全用合成号码：真实号码不许进代码与测试
        assert_eq!(clean_phone(" 138 0000 0000 "), "13800000000");
        assert_eq!(clean_phone("138-0000-0000"), "13800000000");
        assert_eq!(clean_phone("(010) 0000 0000"), "01000000000");
        assert_eq!(clean_phone("+86 138 0000 0000"), "+8613800000000");
        // + 只在开头有意义，中间的丢掉（转接号里会出现）
        assert_eq!(clean_phone("10086+1"), "100861");
        assert_eq!(query_phone("+8613800000000"), "13800000000");
        assert_eq!(query_phone("8613800000000"), "13800000000");
        assert_eq!(query_phone("008613800000000"), "13800000000");
        assert_eq!(query_phone("13800000000"), "13800000000");
        assert_eq!(query_phone("01000000000"), "01000000000");
    }

    #[test]
    fn mask_keeps_only_head_and_tail() {
        assert_eq!(mask_phone("13800000000"), "138****0000");
        assert_eq!(mask_phone("123"), "***");
    }

    #[test]
    fn age_comes_from_18_digit_birthdate() {
        // 合成号：11010119900307xxxx（1990-03-07）。
        // "今天"由参数给定，别用真实当地时间——否则每到生日或跨年这条测试就自己变红。
        assert_eq!(age_on("110101199003071234", (2026, 3, 6)), Some(35));
        assert_eq!(age_on("110101199003071234", (2026, 3, 7)), Some(36)); // 生日当天算周岁
        assert_eq!(age_on("110101199003071234", (2026, 3, 8)), Some(36));
        assert_eq!(age_on("110101201001011234", (2026, 1, 1)), Some(16));
        assert_eq!(age_on("110101201001011234", (2027, 1, 1)), Some(17));
        // 15 位老号不补位
        assert_eq!(age_from_idcard("110101900307123"), None);
        // 非法月份 / 太早的年份
        assert_eq!(age_from_idcard("110101199013071234"), None);
        assert_eq!(age_from_idcard("110101180003071234"), None);
        assert_eq!(age_from_idcard(""), None);
        // 真实入口仍然只是"用今天算"，确保接得上
        assert!(age_from_idcard("110101199003071234").is_some());
    }

    /// 用一个合成库把「读库 → 去重 → 标记当前来电 → 归一号码」整条路跑通。
    /// 里面全是合成号码，真实通话记录一个字节都不进测试。
    #[test]
    fn recent_dedupes_and_marks_current() {
        if !Path::new("/usr/bin/sqlite3").exists() {
            return; // 没有 sqlite3 CLI 就跳过（macOS 自带，Linux 上可能没有）
        }
        let dir = std::env::temp_dir().join(format!("pii-callin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("CallHistory.storedata");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let recent = (now - 5) as f64 - CD_EPOCH;
        let mid = (now - 1800) as f64 - CD_EPOCH;
        let old = (now - 3600) as f64 - CD_EPOCH;
        let sql = format!(
            "CREATE TABLE ZCALLRECORD (ZADDRESS TEXT, ZDATE REAL, ZDURATION INTEGER, ZCALLTYPE INTEGER, ZORIGINATED INTEGER);\
             INSERT INTO ZCALLRECORD VALUES ('+86 138 0000 0000', {recent:.3}, 42, 1, 0);\
             INSERT INTO ZCALLRECORD VALUES ('13900000000', {recent:.3}, 0, 2, 1);\
             INSERT INTO ZCALLRECORD VALUES ('+8613800000000', {mid:.3}, 9, 1, 0);\
             INSERT INTO ZCALLRECORD VALUES ('13700000000', {old:.3}, 7, 1, 0);"
        );
        let st = Command::new("/usr/bin/sqlite3").arg(&db).arg(&sql).status().unwrap();
        assert!(st.success());

        let ci = CallIn::new(db.clone(), 60);
        let v = ci.recent(10).unwrap();
        // 只留呼入（ZORIGINATED = 0）：139 那条是呼出不进列表
        assert_eq!(v.len(), 2, "{v:?}");
        // 138 有两行（5 秒前 + 30 分钟前），去重后只保留最近那条，且排第一
        assert_eq!(v[0].query, "13800000000");
        assert_eq!(v[0].duration, 42, "去重要留最近那条");
        assert!(v[0].current, "5 秒前应算当前来电");
        assert!(v[0].at_str.len() == 19, "{}", v[0].at_str);
        assert!(v[0].at_str.starts_with(&crate::tools::format_local(now)[..4]));
        // 更早的号码也要列出来，但不是"当前来电"
        assert_eq!(v[1].query, "13700000000");
        assert!(!v[1].current);

        // 窗口收窄到 3 秒：5 秒前那条不再算当前来电，但仍在列表里
        let tight = CallIn::new(db, 3);
        let t = tight.recent(10).unwrap();
        assert!(t.iter().all(|c| !c.current), "{t:?}");

        // limit 生效
        assert_eq!(ci.recent(1).unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_db_is_a_clear_error() {
        let ci = CallIn::new(PathBuf::from("/nonexistent/CallHistory.storedata"), 60);
        let e = format!("{:#}", ci.recent(10).unwrap_err());
        assert!(e.contains("找不到通话记录库"), "{e}");
    }
}
