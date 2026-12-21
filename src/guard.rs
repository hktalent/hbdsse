//! 访问防护：真实 IP 解析 + 反密码爆破 + 攻击特征即时拉黑。
//!
//! 部署形态决定了「看得见的 IP」不是访问者：公网请求走 Cloudflare 隧道，
//! cloudflared 容器回源到本机端口，服务端拿到的对端永远是本机/容器网关地址。
//! 所以真实 IP 只能从代理链头部取：
//!
//!   1. 对端是受信代理（默认回环 + 私网 + docker 网关）时，按
//!      `CF-Connecting-IP` → `True-Client-IP` → `X-Forwarded-For` → `X-Real-IP` 取值；
//!   2. 对端不是受信代理时，只认 TCP 对端地址，绝不采信客户端自己写的头，
//!      否则任何人都能伪造 XFF 把别人拉黑、或让自己绕过封禁。
//!
//! 封禁策略（与运营需求对齐）：
//!   - 同一 IP 在窗口期内连续输错密码 3 次 → 封 7 天，管理员可解封；
//!   - 命中扫描器 / 注入 / 探测特征、或在窗口期内刷出大量 4xx → 立即拉黑
//!     （默认 30 天，`--attack-days 0` 表示永久，直到管理员解封）；
//!   - 回环地址永不封禁：自己把自己锁在门外是最低级的事故。
//!
//! 封禁表落盘在库旁边（`<db>.guard.json`），权限 0600，重启不丢。

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// 连续输错多少次密码就封
pub const DEFAULT_MAX_FAIL: u32 = 3;
/// 密码爆破封禁时长（天）
pub const DEFAULT_FAIL_DAYS: u64 = 7;
/// 攻击特征封禁时长（天），0 = 永久
pub const DEFAULT_ATTACK_DAYS: u64 = 30;
/// 计失败的窗口：超过这个时间没再错，计数清零
const FAIL_WINDOW: Duration = Duration::from_secs(15 * 60);
/// 4xx 洪水判定：窗口 + 阈值
const FLOOD_WINDOW: Duration = Duration::from_secs(60);
const FLOOD_LIMIT: usize = 30;
/// 单次请求最多扫这么多 body，避免把大上传读进内存
const BODY_SCAN_LIMIT: usize = 64 * 1024;
/// 一条封禁记录的 kind
pub const KIND_BRUTE: &str = "brute";
pub const KIND_ATTACK: &str = "attack";
pub const KIND_MANUAL: &str = "manual";

/* ---------------- 落盘结构 ---------------- */

#[derive(Clone, Serialize, Deserialize)]
pub struct BlockView {
    pub ip: String,
    /// brute（密码爆破）/ attack（攻击特征）/ manual（管理员手封）
    pub kind: String,
    pub reason: String,
    /// 命中次数（密码错误次数 / 触发的请求数）
    pub hits: u32,
    /// 封禁截止时间（Unix 秒）；0 表示永久
    pub until: u64,
    /// 封禁时刻（Unix 秒）
    pub created: u64,
    /// 最近一次触发时间
    pub last: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct FileBody {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    blocks: Vec<BlockView>,
    /// 管理员白名单：这些 IP 永不封禁
    #[serde(default)]
    allow: Vec<String>,
}

struct Inner {
    blocks: HashMap<IpAddr, BlockView>,
    allow: Vec<IpAddr>,
    fails: HashMap<IpAddr, VecDeque<Instant>>,
    /// 每个 IP 最近的 4xx 时间点（洪水判定）
    bad: HashMap<IpAddr, VecDeque<Instant>>,
    mtime: Option<SystemTime>,
}

pub struct Guard {
    path: PathBuf,
    max_fail: u32,
    fail_days: u64,
    attack_days: u64,
    trusted: Vec<IpNet>,
    inner: Mutex<Inner>,
}

/* ---------------- 受信代理网段 ---------------- */

#[derive(Clone, Copy, Debug)]
pub struct IpNet {
    base: [u8; 16],
    /// v4 用前 4 字节，v6 用 16 字节
    bits: u8,
    v4: bool,
}

impl IpNet {
    pub fn parse(s: &str) -> Option<IpNet> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        let (addr, bits) = match s.split_once('/') {
            Some((a, b)) => (a, b.parse::<u8>().ok()?),
            None => (s, if s.contains(':') { 128 } else { 32 }),
        };
        let ip: IpAddr = addr.parse().ok()?;
        IpNet::new(ip, bits)
    }

    pub fn new(ip: IpAddr, bits: u8) -> Option<IpNet> {
        match ip {
            IpAddr::V4(v4) => {
                let bits = bits.min(32);
                let mut base = [0u8; 16];
                base[..4].copy_from_slice(&v4.octets());
                mask4(&mut base, bits);
                Some(IpNet { base, bits, v4: true })
            }
            IpAddr::V6(v6) => {
                let bits = bits.min(128);
                let mut base = [0u8; 16];
                base.copy_from_slice(&v6.octets());
                mask6(&mut base, bits);
                Some(IpNet { base, bits, v4: false })
            }
        }
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.v4, ip) {
            (true, IpAddr::V4(v4)) => {
                let mut a = [0u8; 16];
                a[..4].copy_from_slice(&v4.octets());
                mask4(&mut a, self.bits);
                a == self.base
            }
            (false, IpAddr::V6(v6)) => {
                let mut a = [0u8; 16];
                a.copy_from_slice(&v6.octets());
                mask6(&mut a, self.bits);
                a == self.base
            }
            // IPv4-mapped IPv6（::ffff:1.2.3.4）按 v4 处理
            (true, IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
                Some(v4) => {
                    let mut a = [0u8; 16];
                    a[..4].copy_from_slice(&v4.octets());
                    mask4(&mut a, self.bits);
                    a == self.base
                }
                None => false,
            },
            _ => false,
        }
    }
}

fn mask4(b: &mut [u8; 16], bits: u8) {
    for i in 0..4 {
        let keep = (bits as i32 - (i as i32) * 8).clamp(0, 8) as u8;
        let m: u8 = if keep == 0 { 0 } else { 0xffu8 << (8 - keep) };
        b[i] &= m;
    }
}

fn mask6(b: &mut [u8; 16], bits: u8) {
    for i in 0..16 {
        let keep = (bits as i32 - (i as i32) * 8).clamp(0, 8) as u8;
        let m: u8 = if keep == 0 { 0 } else { 0xffu8 << (8 - keep) };
        b[i] &= m;
    }
}

/// 默认受信代理：回环 + 私网 + docker / 虚拟机网关。
///
/// 之所以把私网整体算进来：cloudflared 跑在容器里，回源的对端是
/// docker 网桥（172.x / 192.168.65.x）；如果只写 127.0.0.1，
/// 线上取到的就永远是网关地址，所有访问者会共用同一条封禁记录。
pub fn default_trusted() -> Vec<IpNet> {
    [
        "127.0.0.1/32",
        "::1/128",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "fc00::/7",
    ]
    .iter()
    .filter_map(|s| IpNet::parse(s))
    .collect()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// 默认黑名单文件：库旁边 `<db>.guard.json`
pub fn path_for(db: &Path) -> PathBuf {
    let mut p = db.as_os_str().to_owned();
    p.push(".guard.json");
    PathBuf::from(p)
}

impl Guard {
    /// 建表：库旁边 `<db>.guard.json`
    pub fn load(db: &Path, max_fail: u32, fail_days: u64, attack_days: u64, trusted: Vec<IpNet>) -> Guard {
        Guard::load_at(path_for(db), max_fail, fail_days, attack_days, trusted)
    }

    /// 指定路径加载（测试与多实例共存用）
    pub fn load_at(path: PathBuf, max_fail: u32, fail_days: u64, attack_days: u64, trusted: Vec<IpNet>) -> Guard {
        let mut inner = Inner {
            blocks: HashMap::new(),
            allow: Vec::new(),
            fails: HashMap::new(),
            bad: HashMap::new(),
            mtime: None,
        };
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(body) = serde_json::from_str::<FileBody>(&text) {
                for b in body.blocks {
                    if let Ok(ip) = b.ip.parse::<IpAddr>() {
                        inner.blocks.insert(ip, b);
                    }
                }
                inner.allow = body.allow.iter().filter_map(|s| s.parse().ok()).collect();
            }
            inner.mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        }
        let g = Guard {
            path,
            max_fail: max_fail.max(1),
            fail_days,
            attack_days,
            trusted,
            inner: Mutex::new(inner),
        };
        // 过期记录顺手清掉，别让文件越积越长
        g.prune();
        g
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn max_fail(&self) -> u32 {
        self.max_fail
    }

    pub fn fail_days(&self) -> u64 {
        self.fail_days
    }

    pub fn attack_days(&self) -> u64 {
        self.attack_days
    }

    /* -------- 真实 IP -------- */

    /// 从请求头 + TCP 对端算出访问者 IP。
    ///
    /// `trusted` 为空时只看对端地址；对端不在受信网段时同样只看对端地址，
    /// 这样伪造 `CF-Connecting-IP` 对非代理来源无效。
    pub fn client_ip(&self, headers: &HeaderMap, peer: IpAddr) -> IpAddr {
        let peer = normalize(peer);
        if !self.trusted.iter().any(|n| n.contains(peer)) {
            return peer;
        }
        for name in ["cf-connecting-ip", "true-client-ip", "x-real-ip"] {
            if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
                if let Some(ip) = first_ip(v) {
                    return normalize(ip);
                }
            }
        }
        if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            // XFF 是「客户端, 代理1, 代理2…」，最左边是访客；但访客可以自己塞值，
            // 所以整条链只信最左边那个「不属于受信代理」的地址：
            // 从左往右找，第一个不是受信代理的就是真实来源。
            for part in v.split(',') {
                if let Some(ip) = first_ip(part.trim()) {
                    let ip = normalize(ip);
                    if !self.trusted.iter().any(|n| n.contains(ip)) {
                        return ip;
                    }
                }
            }
            if let Some(ip) = first_ip(v) {
                return normalize(ip);
            }
        }
        peer
    }

    /* -------- 封禁查询 -------- */

    fn reload_if_changed(&self, inner: &mut Inner) {
        let mt = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if mt.is_none() || mt == inner.mtime {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&self.path) else { return };
        let Ok(body) = serde_json::from_str::<FileBody>(&text) else { return };
        let mut blocks = HashMap::new();
        for b in body.blocks {
            if let Ok(ip) = b.ip.parse::<IpAddr>() {
                blocks.insert(ip, b);
            }
        }
        inner.blocks = blocks;
        inner.allow = body.allow.iter().filter_map(|s| s.parse().ok()).collect();
        inner.mtime = mt;
    }

    fn prune_locked(inner: &mut Inner) {
        let now = now_secs();
        inner.blocks.retain(|_, b| b.until == 0 || b.until > now);
        let cutoff = Instant::now();
        inner.fails.retain(|_, q| {
            while let Some(t) = q.front() {
                if cutoff.duration_since(*t) > FAIL_WINDOW {
                    q.pop_front();
                } else {
                    break;
                }
            }
            !q.is_empty()
        });
        inner.bad.retain(|_, q| {
            while let Some(t) = q.front() {
                if cutoff.duration_since(*t) > FLOOD_WINDOW {
                    q.pop_front();
                } else {
                    break;
                }
            }
            !q.is_empty()
        });
    }

    fn prune(&self) {
        let mut inner = self.inner.lock().unwrap();
        Guard::prune_locked(&mut inner);
        drop(inner);
        let _ = self.save();
    }

    fn save(&self) -> std::io::Result<()> {
        let inner = self.inner.lock().unwrap();
        let mut blocks: Vec<BlockView> = inner.blocks.values().cloned().collect();
        blocks.sort_by(|a, b| b.created.cmp(&a.created));
        let body = FileBody {
            version: 1,
            blocks,
            allow: inner.allow.iter().map(|i| i.to_string()).collect(),
        };
        drop(inner);
        if let Some(dir) = self.path.parent() {
            if !dir.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(dir);
            }
        }
        let text = serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{}".into()) + "\n";
        let tmp = self.path.with_extension("guard.json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        let mt = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        self.inner.lock().unwrap().mtime = mt;
        Ok(())
    }

    /// 这个 IP 当前是否被封；顺带清掉过期记录
    pub fn blocked(&self, ip: IpAddr) -> Option<BlockView> {
        let ip = normalize(ip);
        if ip.is_loopback() {
            return None;
        }
        let mut inner = self.inner.lock().unwrap();
        self.reload_if_changed(&mut inner);
        if inner.allow.contains(&ip) {
            return None;
        }
        let now = now_secs();
        match inner.blocks.get(&ip) {
            Some(b) if b.until == 0 || b.until > now => Some(b.clone()),
            Some(_) => {
                inner.blocks.remove(&ip);
                drop(inner);
                let _ = self.save();
                None
            }
            None => None,
        }
    }

    /// 拉黑（同 IP 已有记录则升级：取更长的截止时间，累加命中数）
    pub fn block(&self, ip: IpAddr, kind: &str, reason: &str, days: u64) -> Option<BlockView> {
        let ip = normalize(ip);
        if ip.is_loopback() {
            eprintln!("[guard] 跳过封禁回环地址 {ip}（{kind}: {reason}）");
            return None;
        }
        let now = now_secs();
        let until = if days == 0 { 0 } else { now + days * 86_400 };
        let mut inner = self.inner.lock().unwrap();
        self.reload_if_changed(&mut inner);
        if inner.allow.contains(&ip) {
            return None;
        }
        let view = match inner.blocks.get_mut(&ip) {
            Some(b) => {
                b.hits = b.hits.saturating_add(1);
                b.last = now;
                if until == 0 || b.until == 0 {
                    b.until = 0;
                } else if until > b.until {
                    b.until = until;
                }
                // 攻击类记录优先于爆破类描述，便于管理员判断
                if kind == KIND_ATTACK || kind == KIND_MANUAL {
                    b.kind = kind.to_string();
                    b.reason = reason.to_string();
                }
                b.clone()
            }
            None => {
                let b = BlockView {
                    ip: ip.to_string(),
                    kind: kind.to_string(),
                    reason: reason.to_string(),
                    hits: 1,
                    until,
                    created: now,
                    last: now,
                };
                inner.blocks.insert(ip, b.clone());
                b
            }
        };
        drop(inner);
        let _ = self.save();
        eprintln!("[guard] 已封禁 {ip}（{kind}: {reason}，{}）", fmt_until(view.until));
        Some(view)
    }

    /// 记录一次登录失败；累计到阈值就封 `fail_days` 天。
    /// 返回 (第几次失败, 是否已封禁)。
    pub fn login_fail(&self, ip: IpAddr, user: &str) -> (u32, Option<BlockView>) {
        let ip = normalize(ip);
        if ip.is_loopback() {
            return (0, None);
        }
        let (n, block) = {
            let mut inner = self.inner.lock().unwrap();
            let q = inner.fails.entry(ip).or_default();
            let now = Instant::now();
            while let Some(t) = q.front() {
                if now.duration_since(*t) > FAIL_WINDOW {
                    q.pop_front();
                } else {
                    break;
                }
            }
            q.push_back(now);
            (q.len() as u32, ())
        };
        if n < self.max_fail {
            return (n, None);
        }
        let reason = format!(
            "连续 {} 次密码错误（最近帐号：{}）",
            n,
            if user.is_empty() { "?" } else { user }
        );
        let b = self.block(ip, KIND_BRUTE, &reason, self.fail_days);
        // 封禁后清空计数，下次解封重新开始算
        self.inner.lock().unwrap().fails.remove(&ip);
        (n, b)
    }

    /// 登录成功：清掉该 IP 的失败计数
    pub fn login_ok(&self, ip: IpAddr) {
        let ip = normalize(ip);
        self.inner.lock().unwrap().fails.remove(&ip);
    }

    /// 记录一次 4xx；窗口内超过阈值就当扫描，立即拉黑
    pub fn note_bad_status(&self, ip: IpAddr, status: StatusCode) -> Option<BlockView> {
        let ip = normalize(ip);
        if ip.is_loopback() {
            return None;
        }
        // 登录接口自己按密码错误计数，这里只看「乱撞路径」类 4xx
        let hit = {
            let mut inner = self.inner.lock().unwrap();
            let q = inner.bad.entry(ip).or_default();
            let now = Instant::now();
            while let Some(t) = q.front() {
                if now.duration_since(*t) > FLOOD_WINDOW {
                    q.pop_front();
                } else {
                    break;
                }
            }
            q.push_back(now);
            q.len()
        };
        if hit < FLOOD_LIMIT {
            return None;
        }
        let reason = format!("60 秒内 {} 次 4xx（{}），疑似目录爆破 / 路径扫描", hit, status.as_u16());
        self.inner.lock().unwrap().bad.remove(&ip);
        self.block(ip, KIND_ATTACK, &reason, self.attack_days)
    }

    /// 手动封禁（管理员）
    pub fn block_manual(&self, ip: IpAddr, days: u64, reason: &str) -> Result<BlockView, String> {
        if ip.is_loopback() {
            return Err("回环地址不封禁".into());
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.allow.contains(&ip) {
            return Err("该 IP 在管理员白名单里".into());
        }
        drop(inner);
        let reason = if reason.trim().is_empty() { "管理员手动封禁" } else { reason.trim() };
        self.block(ip, KIND_MANUAL, reason, days).ok_or_else(|| "封禁失败".to_string())
    }

    /// 解封；顺带清掉该 IP 的失败与 4xx 计数
    pub fn unblock(&self, ip: IpAddr) -> bool {
        let ip = normalize(ip);
        let mut inner = self.inner.lock().unwrap();
        self.reload_if_changed(&mut inner);
        let removed = inner.blocks.remove(&ip).is_some();
        inner.fails.remove(&ip);
        inner.bad.remove(&ip);
        drop(inner);
        if removed {
            let _ = self.save();
            eprintln!("[guard] 已解封 {ip}");
        }
        removed
    }

    /// 全部封禁记录（按封禁时间倒序）
    pub fn list(&self) -> Vec<BlockView> {
        let mut inner = self.inner.lock().unwrap();
        self.reload_if_changed(&mut inner);
        Guard::prune_locked(&mut inner);
        let mut v: Vec<BlockView> = inner.blocks.values().cloned().collect();
        drop(inner);
        v.sort_by(|a, b| b.created.cmp(&a.created));
        v
    }
}

fn fmt_until(until: u64) -> String {
    if until == 0 {
        return "永久".into();
    }
    let now = now_secs();
    if until <= now {
        return "已过期".into();
    }
    let secs = until - now;
    let days = secs / 86_400;
    if days > 0 {
        format!("还剩 {} 天", days)
    } else {
        format!("还剩 {} 小时", secs / 3600)
    }
}

fn normalize(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// 从一段文本里取第一个 IP（支持 `1.2.3.4:5678`、`[::1]:80`）
fn first_ip(s: &str) -> Option<IpAddr> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((inner, _)) = rest.split_once(']') {
            if let Ok(ip) = inner.parse::<IpAddr>() {
                return Some(ip);
            }
        }
    }
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Some(sa.ip());
    }
    // 最后兜底：按冒号切掉端口
    if let Some((host, _port)) = s.rsplit_once(':') {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Some(ip);
        }
    }
    None
}

/* ---------------- 攻击特征 ---------------- */

struct Pattern {
    /// 便于日志与前端展示的说明
    what: &'static str,
    needles: &'static [&'static str],
}

/// 只做「小写子串」比对，够快也够准；宁可漏一点，也不要误杀正常查询词。
const ATTACK_PATTERNS: &[Pattern] = &[
    Pattern {
        what: "SQL 注入",
        needles: &[
            "union select",
            "union/**/select",
            "information_schema",
            "sleep(",
            "benchmark(",
            "extractvalue(",
            "updatexml(",
            "' or '1'='1",
            "\" or \"1\"=\"1",
            "or 1=1",
            "or 1 = 1",
            "and 1=1",
            "or 'a'='a",
            "' or 1",
            "'; drop table",
            "waitfor delay",
            "pg_sleep(",
        ],
    },
    Pattern {
        what: "XSS 注入",
        needles: &[
            "<script",
            "javascript:",
            "onerror=",
            "onload=",
            "document.cookie",
            "svg/onload",
            "<iframe",
        ],
    },
    Pattern {
        what: "路径穿越",
        needles: &[
            "../",
            "..%2f",
            "%2e%2e/",
            "/etc/passwd",
            "\\windows\\win.ini",
            "boot.ini",
            "..%5c",
        ],
    },
    Pattern {
        what: "命令注入",
        needles: &[
            "$(",
            "`id`",
            ";wget ",
            ";curl ",
            "|wget ",
            "|curl ",
            ";rm -rf",
            "&&wget",
            "&&curl",
            "/bin/sh -c",
        ],
    },
    Pattern {
        what: "危险协议 / SSRF 探测",
        needles: &["gopher://", "dict://", "file:///", "ldap://", "jar:http"],
    },
    Pattern {
        what: "已知漏洞路径扫描",
        needles: &[
            "/.env",
            "/.git/",
            "/.svn/",
            "/.aws/",
            "/wp-login.php",
            "/wp-admin",
            "/xmlrpc.php",
            "/phpmyadmin",
            "/pma/",
            "/adminer",
            "/manager/html",
            "/actuator",
            "/server-status",
            "/jmx-console",
            "/cgi-bin/",
            "/vendor/phpunit",
            "/solr/",
            "/nacos/",
            "/druid/",
            "/config.json.bak",
            "/shell.php",
            "/webshell",
            "/thinkphp",
            "/struts",
            "/.ds_store",
        ],
    },
];

/// 扫描器 / 爆破工具的 UA
const SCANNER_UA: &[&str] = &[
    "sqlmap",
    "nikto",
    "nmap",
    "masscan",
    "zgrab",
    "acunetix",
    "nessus",
    "openvas",
    "nuclei",
    "dirbuster",
    "gobuster",
    "wpscan",
    "hydra",
    "medusa",
    "netsparker",
    "whatweb",
    "w3af",
    "jaeles",
    "xray",
    "goby",
    "fscan",
];

/// 宽松百分号解码：`%27` → `'`、`+` → 空格。
///
/// 攻击 payload 在 URL 里几乎总是编码过的（`1%27%20or%20%271%27%3D%271`），
/// 只比对原文等于什么都查不到。解两遍是为了照顾双重编码的绕过尝试。
fn decode_loose(s: &str) -> String {
    fn once(s: &str) -> Vec<u8> {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'%' if i + 2 < b.len() => {
                    let hi = (b[i + 1] as char).to_digit(16);
                    let lo = (b[i + 2] as char).to_digit(16);
                    match (hi, lo) {
                        (Some(h), Some(l)) => {
                            out.push((h * 16 + l) as u8);
                            i += 3;
                        }
                        _ => {
                            out.push(b[i]);
                            i += 1;
                        }
                    }
                }
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        out
    }
    let first = String::from_utf8_lossy(&once(s)).to_string();
    String::from_utf8_lossy(&once(&first)).to_string()
}

/// 命中攻击特征时返回说明
pub fn match_attack(path_query: &str, body: &str, ua: &str) -> Option<String> {
    let decoded = decode_loose(path_query);
    let lower = if decoded.is_empty() { path_query.to_lowercase() } else { decoded.to_lowercase() };
    for p in ATTACK_PATTERNS {
        for n in p.needles {
            if lower.contains(n) {
                return Some(format!("{}（{}）", p.what, n));
            }
        }
    }
    if !body.is_empty() {
        let lb = decode_loose(body).to_lowercase();
        for p in ATTACK_PATTERNS {
            // body 里 "$(" 、"../" 之类太容易误伤，只查明确攻击串
            for n in p.needles {
                if n.len() >= 6 && lb.contains(n) {
                    return Some(format!("{}（请求体含 {}）", p.what, n));
                }
            }
        }
    }
    let lua = ua.to_lowercase();
    for s in SCANNER_UA {
        if lua.contains(s) {
            return Some(format!("扫描器特征 UA（{s}）"));
        }
    }
    None
}

/* ---------------- 中间件 ---------------- */

/// 全局防护中间件：
/// 1) 已封禁的 IP 直接 403（API 回 JSON，页面回一段说明 HTML）；
/// 2) 命中攻击特征 → 立即拉黑；
/// 3) 放行后看响应码，4xx 洪水也会被拉黑。
pub async fn middleware(State(st): State<std::sync::Arc<crate::api::AppState>>, req: Request<Body>, next: Next) -> Response {
    let guard = st.guard.clone();
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let ip = guard.client_ip(req.headers(), peer);

    if let Some(b) = guard.blocked(ip) {
        return blocked_response(&b, &req);
    }

    let path_query = match req.uri().query() {
        Some(q) => format!("{}?{}", req.uri().path(), q),
        None => req.uri().path().to_string(),
    };
    let ua = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    // 只对可能带 payload 的方法读 body，且限量；读完原样塞回去给业务处理。
    // 导出图片保存接口允许上传几 MB 的 PNG/SVG，二进制内容也不做 SQL 注入特征扫描。
    let (parts, body) = req.into_parts();
    let is_save_file = parts.method == Method::POST && parts.uri.path() == "/api/save-file";
    let body_limit = if is_save_file { 64 * 1024 * 1024 } else { BODY_SCAN_LIMIT };
    let mut body_bytes = Vec::new();
    if matches!(parts.method, Method::POST | Method::PUT | Method::PATCH | Method::DELETE) {
        match axum::body::to_bytes(body, body_limit).await {
            Ok(b) => body_bytes = b.to_vec(),
            Err(_) => {
                // 超限：当作可疑大包，但不因此误杀正常上传；交给业务层去拒绝
                return (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({"error": "请求体过大"}))).into_response();
            }
        }
    }
    let body_text = if is_save_file {
        String::new()
    } else {
        String::from_utf8_lossy(&body_bytes).into_owned()
    };
    if let Some(what) = match_attack(&path_query, &body_text, &ua) {
        if let Some(b) = guard.block(ip, KIND_ATTACK, &what, guard.attack_days()) {
            eprintln!("[guard] {ip} 触发攻击特征：{what} → 已拉黑");
            let req = Request::from_parts(parts, Body::from(body_bytes));
            return blocked_response(&b, &req);
        }
    }

    let req = Request::from_parts(parts, Body::from(body_bytes));
    let resp = next.run(req).await;
    let status = resp.status();
    if status.is_client_error() && status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN {
        if guard.note_bad_status(ip, status).is_some() {
            eprintln!("[guard] {ip} 4xx 洪水（{}）→ 已拉黑", status.as_u16());
        }
    }
    resp
}

fn blocked_response(b: &BlockView, req: &Request<Body>) -> Response {
    let api = req.uri().path().starts_with("/api/");
    let until = fmt_until(b.until);
    if api {
        (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": format!("该 IP 已被封禁（{}）：{}，{}", kind_label(&b.kind), b.reason, until),
                "blocked": true,
                "kind": b.kind,
                "until": b.until,
            })),
        )
            .into_response()
    } else {
        let html = format!(
            "<!doctype html><meta charset=utf-8><title>访问被拒绝</title>\
             <body style=\"margin:0;background:#0b0f14;color:#e5edf5;font:14px/1.7 -apple-system,sans-serif;\
             display:flex;align-items:center;justify-content:center;height:100vh\">\
             <div style=\"max-width:520px;padding:24px 28px;border:1px solid #1f2937;border-radius:14px;background:#111722\">\
             <h2 style=\"margin:0 0 10px;color:#ff8fa3\">访问已被拒绝</h2>\
             <p style=\"margin:0 0 6px\">当前 IP <b>{}</b> 已被封禁。</p>\
             <p style=\"margin:0 0 6px;color:#8b9bb0\">原因：{}（{}）</p>\
             <p style=\"margin:0;color:#8b9bb0\">解封时间：{}。如需申诉请联系管理员。</p>\
             </div></body>",
            b.ip,
            b.reason,
            kind_label(&b.kind),
            until
        );
        (StatusCode::FORBIDDEN, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
    }
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        KIND_BRUTE => "密码爆破",
        KIND_ATTACK => "攻击行为",
        KIND_MANUAL => "管理员封禁",
        _ => "封禁",
    }
}

/* ---------------- 管理员接口 ---------------- */

pub async fn list(
    State(st): State<std::sync::Arc<crate::api::AppState>>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if let Err(r) = crate::api::require_admin_pub(&st, &headers) {
        return r;
    }
    let you = st.guard.client_ip(&headers, peer.ip()).to_string();
    Json(json!({
        "you": you,
        "blocks": st.guard.list(),
        "max_fail": st.guard.max_fail(),
        "fail_days": st.guard.fail_days(),
        "attack_days": st.guard.attack_days(),
        "path": st.guard.path().to_string_lossy(),
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct UnblockReq {
    pub ip: String,
}

pub async fn unblock(
    State(st): State<std::sync::Arc<crate::api::AppState>>,
    headers: HeaderMap,
    Json(req): Json<UnblockReq>,
) -> Response {
    if let Err(r) = crate::api::require_admin_pub(&st, &headers) {
        return r;
    }
    let ip: IpAddr = match req.ip.trim().parse() {
        Ok(v) => v,
        Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error": "IP 格式不对"}))).into_response(),
    };
    let removed = st.guard.unblock(ip);
    Json(json!({"ok": true, "removed": removed, "ip": ip.to_string()})).into_response()
}

#[derive(Deserialize)]
pub struct BlockReq {
    pub ip: String,
    /// 天数；0 = 永久
    #[serde(default)]
    pub days: u64,
    #[serde(default)]
    pub reason: String,
}

pub async fn block(
    State(st): State<std::sync::Arc<crate::api::AppState>>,
    headers: HeaderMap,
    Json(req): Json<BlockReq>,
) -> Response {
    if let Err(r) = crate::api::require_admin_pub(&st, &headers) {
        return r;
    }
    let ip: IpAddr = match req.ip.trim().parse() {
        Ok(v) => v,
        Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error": "IP 格式不对"}))).into_response(),
    };
    let days = if req.days == 0 { 0 } else { req.days };
    match st.guard.block_manual(ip, days, &req.reason) {
        Ok(b) => Json(json!({"ok": true, "block": b})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

/* ---------------- 单测 ---------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn net(s: &str) -> IpNet {
        IpNet::parse(s).expect("网段应可解析")
    }

    #[test]
    fn cidr_match() {
        assert!(net("192.168.0.0/16").contains("192.168.5.9".parse().unwrap()));
        assert!(!net("192.168.0.0/16").contains("192.169.5.9".parse().unwrap()));
        assert!(net("10.0.0.0/8").contains("10.255.1.2".parse().unwrap()));
        assert!(net("172.16.0.0/12").contains("172.31.0.1".parse().unwrap()));
        assert!(!net("172.16.0.0/12").contains("172.32.0.1".parse().unwrap()));
        assert!(net("::1/128").contains("::1".parse().unwrap()));
        // v4-mapped 走 v4 规则
        assert!(net("192.168.0.0/16").contains("::ffff:192.168.1.1".parse().unwrap()));
    }

    #[test]
    fn ip_from_headers_only_behind_proxy() {
        let g = Guard::load(Path::new("/tmp/pg-guard-test-none"), 3, 7, 30, default_trusted());
        let mut h = HeaderMap::new();
        h.insert("cf-connecting-ip", "203.0.113.9".parse().unwrap());
        // 受信代理（回环）→ 采信头部
        assert_eq!(g.client_ip(&h, "127.0.0.1".parse().unwrap()), "203.0.113.9".parse::<IpAddr>().unwrap());
        // 非受信对端（公网直连）→ 忽略头部，用对端
        assert_eq!(g.client_ip(&h, "198.51.100.7".parse().unwrap()), "198.51.100.7".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn xff_picks_first_public() {
        let g = Guard::load(Path::new("/tmp/pg-guard-test-none"), 3, 7, 30, default_trusted());
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "203.0.113.5, 172.16.0.1, 192.168.0.2".parse().unwrap());
        assert_eq!(g.client_ip(&h, "127.0.0.1".parse().unwrap()), "203.0.113.5".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn attack_patterns() {
        assert!(match_attack("/api/search?q=1%27%20or%20%271%27%3D%271", "", "").is_some());
        assert!(match_attack("/.env", "", "").is_some());
        assert!(match_attack("/api/login", "", "sqlmap/1.7").is_some());
        assert!(match_attack("/api/search?q=%E8%B5%B5%E5%85%AD", "", "Mozilla/5.0").is_none());
        assert!(match_attack("/api/search?q=%E5%BC%A0%E4%B8%89", "{\"q\":\"李四\"}", "Mozilla/5.0").is_none());
    }

    #[test]
    fn three_failures_block_seven_days() {
        let p = Path::new("/tmp/pg-guard-test-blocks");
        let _ = std::fs::remove_file(p.with_extension("json"));
        let mut path = p.to_path_buf();
        path.set_extension("json");
        let g = Guard::load(p, 3, 7, 30, default_trusted());
        let ip: IpAddr = "203.0.113.77".parse().unwrap();
        assert!(!g.login_fail(ip, "xxyxx").1.is_some());
        assert!(!g.login_fail(ip, "xxyxx").1.is_some());
        let (n, b) = g.login_fail(ip, "xxyxx");
        assert_eq!(n, 3);
        let b = b.expect("第 3 次应触发封禁");
        assert_eq!(b.kind, KIND_BRUTE);
        assert!(b.until > now_secs() + 6 * 86_400);
        assert!(g.blocked(ip).is_some());
        // 回环永不封
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        for _ in 0..5 {
            g.login_fail(lo, "xxyxx");
        }
        assert!(g.blocked(lo).is_none());
        // 解封
        assert!(g.unblock(ip));
        assert!(g.blocked(ip).is_none());
    }
}
