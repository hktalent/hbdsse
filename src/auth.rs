//! 帐号与权限：密码哈希、会话、按「具体号码」授权。
//!
//! 权限粒度是**查询条件白名单**：管理员为普通帐号指定允许查询的身份证号 / 手机号
//! （逗号分隔），普通帐号只能精确查询这些号码，以及从这些号码展开出去的关联图。
//!
//! 帐号文件放在库目录**旁边**（`<db>.auth.json`），不写进 `<db>/` 里：
//! 导入（build）会清理库目录内的旧代和遗留文件，放在外面才不会被误删，
//! 也不会与导入进程争抢同一批文件。

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::Kind;

/// 初始管理员帐号名
pub const DEFAULT_ADMIN: &str = "xxyxx";
/// 会话有效期（滑动续期）
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
/// 密码哈希迭代次数
const PBKDF2_ITER: u32 = 100_000;
/// Cookie 名
pub const COOKIE_NAME: &str = "pii_sid";

pub const ROLE_ADMIN: &str = "admin";
pub const ROLE_USER: &str = "user";

/* ---------------- 授权号码（白名单） ---------------- */

/// 把管理员填写的号码解析成 "kind:value" 列表。
/// 支持 `13900000001`、`110101199001011234`，也支持 `phone:139...` / `idcard:...`。
pub fn parse_allow(input: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for raw in input.split([',', '，', ' ', '\t', '\n', '\r', ';', '；']) {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let (hint, val) = match raw.split_once(':') {
            Some((k, v)) => (Some(k.trim().to_ascii_lowercase()), v.trim()),
            None => (None, raw),
        };
        let item = match hint.as_deref() {
            Some("idcard") | Some("id") | Some("身份证") => {
                normalize_id(val).map(|v| format!("idcard:{v}"))
            }
            Some("phone") | Some("电话") | Some("手机") | Some("手机号") => {
                normalize_phone(val).map(|v| format!("phone:{v}"))
            }
            Some(other) => bail!("只支持身份证 / 手机号，未知前缀：{other}"),
            None => classify(val),
        }
        .with_context(|| format!("无法识别为身份证或手机号：{val}"))?;
        if !out.contains(&item) {
            out.push(item);
        }
    }
    if out.is_empty() {
        bail!("至少填写一个身份证号或手机号（逗号分隔）");
    }
    Ok(out)
}

/// 自动判断是身份证还是手机号
fn classify(s: &str) -> Option<String> {
    if let Some(id) = normalize_id(s) {
        return Some(format!("idcard:{id}"));
    }
    normalize_phone(s).map(|p| format!("phone:{p}"))
}

fn normalize_id(s: &str) -> Option<String> {
    let id: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if (id.len() == 15 || id.len() == 18) && id.chars().all(|c| c.is_ascii_digit() || c == 'X') {
        Some(id)
    } else {
        None
    }
}

fn normalize_phone(s: &str) -> Option<String> {
    crate::normalize::norm_phone(s).map(|(p, _)| p)
}

/// 查询词和授权列表的交集：返回 (类型, 归一化号码)
pub fn matching_allow(allow: &[String], q: &str) -> Vec<(Kind, String)> {
    let q = q.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(id) = normalize_id(q) {
        let item = format!("idcard:{id}");
        if allow.iter().any(|a| a == &item) {
            out.push((Kind::IdCard, id));
        }
    }
    if let Some(p) = normalize_phone(q) {
        let item = format!("phone:{p}");
        if allow.iter().any(|a| a == &item) {
            out.push((Kind::Phone, p));
        }
    }
    out
}

/// 把 "idcard:123" 拆成可读展示
pub fn describe_allow(allow: &[String]) -> Vec<String> {
    allow.iter().cloned().collect()
}

/* ---------------- 数据模型 ---------------- */

#[derive(Clone, Serialize)]
pub struct UserView {
    pub name: String,
    pub role: String,
    /// 允许查询的号码："idcard:110...", "phone:139..."
    pub allow: Vec<String>,
    pub created: String,
}

#[derive(Clone)]
pub struct Session {
    pub name: String,
    pub role: String,
    pub allow: Vec<String>,
}

impl Session {
    pub fn is_admin(&self) -> bool {
        self.role == ROLE_ADMIN
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct UserRec {
    name: String,
    role: String,
    /// 旧版本存过 kinds（按类型授权），这里忽略；新版本按号码授权
    #[serde(default)]
    allow: Vec<String>,
    salt: String,
    hash: String,
    iter: u32,
    created: String,
}

impl UserRec {
    fn view(&self) -> UserView {
        UserView {
            name: self.name.clone(),
            role: self.role.clone(),
            allow: self.allow.clone(),
            created: self.created.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct FileBody {
    #[allow(dead_code)]
    version: u32,
    users: Vec<UserRec>,
}

struct SessionRec {
    sess: Session,
    expires: Instant,
    /// 本次会话已经看到过的节点：普通帐号只能沿这些节点继续展开，
    /// 防止直接拼节点 ID 把整个库遍历一遍。
    nodes: HashSet<u64>,
}

struct Inner {
    users: Vec<UserRec>,
    sessions: HashMap<String, SessionRec>,
    /// 帐号文件最后修改时间：命令行改过帐号时据此自动重载
    mtime: Option<SystemTime>,
}

pub struct AuthStore {
    path: PathBuf,
    inner: RwLock<Inner>,
}

impl AuthStore {
    /// 帐号文件路径：库路径后面直接拼 `.auth.json`（与 `<db>.pid` 同一约定）
    pub fn path_for(db: &Path) -> PathBuf {
        let mut p = db.as_os_str().to_owned();
        p.push(".auth.json");
        PathBuf::from(p)
    }

    /// 加载；文件不存在时创建默认管理员 xxyxx。
    /// 返回 (存储, 初始密码)；初始密码只在新装时返回一次，用于打印到终端。
    pub fn load_or_init(db: &Path) -> Result<(Self, Option<String>)> {
        let path = Self::path_for(db);
        if !path.exists() {
            let pwd = init_password();
            let users = vec![new_user(DEFAULT_ADMIN, ROLE_ADMIN, &[], &pwd)?];
            let store = AuthStore {
                path,
                inner: RwLock::new(Inner { users, sessions: HashMap::new(), mtime: None }),
            };
            store.save()?;
            return Ok((store, Some(pwd)));
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取帐号文件失败：{}", path.display()))?;
        let body: FileBody = serde_json::from_str(&text)
            .with_context(|| format!("帐号文件格式错误（不会覆盖它，请手工检查）：{}", path.display()))?;
        let mut users = body.users;
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let mut init = None;
        if users.is_empty() {
            let pwd = init_password();
            users.push(new_user(DEFAULT_ADMIN, ROLE_ADMIN, &[], &pwd)?);
            init = Some(pwd);
        }
        let store = AuthStore {
            path,
            inner: RwLock::new(Inner { users, sessions: HashMap::new(), mtime }),
        };
        if init.is_some() {
            store.save()?;
        }
        Ok((store, init))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn save(&self) -> Result<()> {
        let inner = self.inner.read().unwrap();
        let body = FileBody { version: 2, users: inner.users.clone() };
        drop(inner);
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let text = serde_json::to_string_pretty(&body)? + "\n";
        // 先写临时文件再 rename：写一半断电也不会把帐号文件写坏
        let tmp = self.path.with_extension("auth.json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        // 里面是密码哈希，只给当前用户读写
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        // 记下自己写出的 mtime，避免下次误判为「外部修改」而把会话清掉
        let mt = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        self.inner.write().unwrap().mtime = mt;
        Ok(())
    }

    /// 命令行改过帐号文件时，自动同步到运行中的服务（否则改密码 / 加帐号要重启）
    fn sync_from_disk(&self, inner: &mut Inner) {
        let mt = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if mt.is_none() || mt == inner.mtime {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return;
        };
        let Ok(body) = serde_json::from_str::<FileBody>(&text) else {
            return;
        };
        if body.users.is_empty() {
            return;
        }
        inner.users = body.users;
        inner.mtime = mt;
        // 密码 / 授权被外部改过，旧会话不再可信，强制重新登录
        inner.sessions.clear();
    }

    /// 校验密码并创建会话，返回 (token, 会话)
    pub fn login(&self, name: &str, password: &str) -> Result<Option<(String, Session)>> {
        let mut inner = self.inner.write().unwrap();
        self.sync_from_disk(&mut inner);
        let user = match inner.users.iter().find(|u| u.name == name) {
            Some(u) => u.clone(),
            None => return Ok(None),
        };
        if !verify_password(password, &user.salt, &user.hash, user.iter) {
            return Ok(None);
        }
        let token = hex(&rand_bytes(24));
        let sess = Session { name: user.name.clone(), role: user.role.clone(), allow: user.allow.clone() };
        inner.sessions.insert(
            token.clone(),
            SessionRec { sess: sess.clone(), expires: Instant::now() + SESSION_TTL, nodes: HashSet::new() },
        );
        let now = Instant::now();
        inner.sessions.retain(|_, v| v.expires > now);
        Ok(Some((token, sess)))
    }

    /// 查会话（顺带滑动续期）
    pub fn session(&self, token: &str) -> Option<Session> {
        let mut inner = self.inner.write().unwrap();
        let rec = inner.sessions.get_mut(token)?;
        if rec.expires <= Instant::now() {
            inner.sessions.remove(token);
            return None;
        }
        rec.expires = Instant::now() + SESSION_TTL;
        Some(rec.sess.clone())
    }

    pub fn logout(&self, token: &str) {
        self.inner.write().unwrap().sessions.remove(token);
    }

    /// 记录本次会话已经见过的节点（普通帐号后续展开只能在其中继续）
    pub fn grant_nodes(&self, token: &str, ids: &[u64]) {
        let mut inner = self.inner.write().unwrap();
        if let Some(rec) = inner.sessions.get_mut(token) {
            for id in ids {
                rec.nodes.insert(*id);
            }
        }
    }

    /// 普通帐号是否有权访问某节点：管理员不限，普通帐号仅限本会话已展开过的节点
    pub fn can_access(&self, token: &str, id: u64) -> bool {
        let inner = self.inner.read().unwrap();
        match inner.sessions.get(token) {
            Some(rec) => rec.sess.is_admin() || rec.nodes.contains(&id),
            None => false,
        }
    }

    pub fn list(&self) -> Vec<UserView> {
        let mut inner = self.inner.write().unwrap();
        self.sync_from_disk(&mut inner);
        let mut v: Vec<UserView> = inner.users.iter().map(|u| u.view()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn create(&self, name: &str, password: &str, allow: &[String]) -> Result<UserView> {
        validate_name(name)?;
        validate_password(password)?;
        if allow.is_empty() {
            bail!("至少要授权一个可查询的身份证号或手机号");
        }
        let mut inner = self.inner.write().unwrap();
        self.sync_from_disk(&mut inner);
        if inner.users.iter().any(|u| u.name == name) {
            bail!("帐号已存在：{name}");
        }
        let rec = new_user(name, ROLE_USER, allow, password)?;
        let view = rec.view();
        inner.users.push(rec);
        drop(inner);
        self.save()?;
        Ok(view)
    }

    pub fn set_password(&self, name: &str, password: &str) -> Result<()> {
        validate_password(password)?;
        let mut inner = self.inner.write().unwrap();
        self.sync_from_disk(&mut inner);
        let u = inner
            .users
            .iter_mut()
            .find(|u| u.name == name)
            .with_context(|| format!("帐号不存在：{name}"))?;
        let (salt, hash) = hash_password(password, u.iter);
        u.salt = salt;
        u.hash = hash;
        // 改密后踢掉该帐号的所有旧会话
        inner.sessions.retain(|_, v| v.sess.name != name);
        drop(inner);
        self.save()
    }

    pub fn set_allow(&self, name: &str, allow: &[String]) -> Result<()> {
        if allow.is_empty() {
            bail!("至少要授权一个可查询的身份证号或手机号");
        }
        let mut inner = self.inner.write().unwrap();
        self.sync_from_disk(&mut inner);
        let u = inner
            .users
            .iter_mut()
            .find(|u| u.name == name)
            .with_context(|| format!("帐号不存在：{name}"))?;
        if u.role == ROLE_ADMIN {
            bail!("管理员帐号默认可以查询全部数据，无需授权");
        }
        u.allow = allow.to_vec();
        // 会话里缓存了旧授权，直接清掉，重新登录后生效
        inner.sessions.retain(|_, v| v.sess.name != name);
        drop(inner);
        self.save()
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        let mut inner = self.inner.write().unwrap();
        self.sync_from_disk(&mut inner);
        let idx = inner
            .users
            .iter()
            .position(|u| u.name == name)
            .with_context(|| format!("帐号不存在：{name}"))?;
        if inner.users[idx].role == ROLE_ADMIN
            && inner.users.iter().filter(|u| u.role == ROLE_ADMIN).count() <= 1
        {
            bail!("这是唯一的管理员帐号，不能删除");
        }
        inner.users.remove(idx);
        inner.sessions.retain(|_, v| v.sess.name != name);
        drop(inner);
        self.save()
    }
}

fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("帐号名不能为空");
    }
    if name.len() > 32 {
        bail!("帐号名太长（最多 32 个字符）");
    }
    if name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("帐号名不能包含空格或控制字符");
    }
    Ok(())
}

fn validate_password(password: &str) -> Result<()> {
    if password.chars().count() < 6 {
        bail!("密码至少 6 位");
    }
    Ok(())
}

fn new_user(name: &str, role: &str, allow: &[String], password: &str) -> Result<UserRec> {
    let (salt, hash) = hash_password(password, PBKDF2_ITER);
    Ok(UserRec {
        name: name.to_string(),
        role: role.to_string(),
        allow: allow.to_vec(),
        salt,
        hash,
        iter: PBKDF2_ITER,
        created: now_string(),
    })
}

fn now_string() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    fmt_unix(secs)
}

/// 秒级时间戳 -> "YYYY-MM-DD HH:MM:SS"（UTC，不引第三方日期库）
fn fmt_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant 的 days-from-civil 逆运算
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 新装时的初始密码：环境变量 PII_ADMIN_PASSWORD 优先，否则随机生成
fn init_password() -> String {
    if let Ok(v) = std::env::var("PII_ADMIN_PASSWORD") {
        if v.chars().count() >= 6 {
            return v;
        }
    }
    let alphabet: Vec<char> = "abcdefghjkmnpqrstuvwxyzABCDEFGHJKMNPQRSTUVWXYZ23456789".chars().collect();
    let bytes = rand_bytes(16);
    bytes.iter().map(|b| alphabet[(*b as usize) % alphabet.len()]).collect()
}

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

pub fn unhex(s: &str) -> Vec<u8> {
    let s: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut i = 0;
    while i + 1 < s.len() {
        let hi = s[i].to_digit(16);
        let lo = s[i + 1].to_digit(16);
        if let (Some(a), Some(b)) = (hi, lo) {
            out.push((a * 16 + b) as u8);
        }
        i += 2;
    }
    out
}

/// 随机字节：优先 /dev/urandom，取不到时退化为时间/进程号播种的 xorshift
pub fn rand_bytes(n: usize) -> Vec<u8> {
    #[cfg(unix)]
    {
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let mut b = vec![0u8; n];
            if f.read_exact(&mut b).is_ok() {
                return b;
            }
        }
    }
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e3779b97f4a7c15)
        ^ ((std::process::id() as u64) << 32);
    let mut x = seed | 1;
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(n);
    out
}

/* ---------------- 密码哈希：salt + PBKDF2-HMAC-SHA256 ---------------- */

fn hash_password(password: &str, iter: u32) -> (String, String) {
    let salt = rand_bytes(16);
    let dk = pbkdf2_sha256(password.as_bytes(), &salt, iter);
    (hex(&salt), hex(&dk))
}

fn verify_password(password: &str, salt_hex: &str, hash_hex: &str, iter: u32) -> bool {
    let salt = unhex(salt_hex);
    let want = unhex(hash_hex);
    if want.is_empty() {
        return false;
    }
    let got = pbkdf2_sha256(password.as_bytes(), &salt, iter.max(1));
    if got.len() != want.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..got.len() {
        diff |= got[i] ^ want[i];
    }
    diff == 0
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iter: u32) -> [u8; 32] {
    let mut msg = Vec::with_capacity(salt.len() + 4);
    msg.extend_from_slice(salt);
    msg.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &msg);
    let mut out = u;
    for _ in 1..iter.max(1) {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let ih = sha256(&inner);
    let mut outer = Vec::with_capacity(96);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&ih);
    sha256(&outer)
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bitlen = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        let (mut e, mut f, mut g, mut hh) = (h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn hmac_sha256_rfc4231_case2() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn pbkdf2_rfc6070_like() {
        let dk = pbkdf2_sha256(b"password", b"salt", 1);
        assert_eq!(hex(&dk), "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b");
    }

    #[test]
    fn password_roundtrip() {
        let allow = vec!["phone:13900000001".to_string()];
        let rec = new_user("u", ROLE_USER, &allow, "secret123").unwrap();
        assert!(verify_password("secret123", &rec.salt, &rec.hash, rec.iter));
        assert!(!verify_password("secret124", &rec.salt, &rec.hash, rec.iter));
    }

    #[test]
    fn allow_parsing_and_matching() {
        let a = parse_allow("13900000001, 110101199001011234").unwrap();
        assert_eq!(a, vec!["phone:13900000001", "idcard:110101199001011234"]);
        let b = parse_allow("idcard:110101199001011234，phone:13900000001").unwrap();
        assert_eq!(b, vec!["idcard:110101199001011234", "phone:13900000001"]);
        assert!(parse_allow("赵六").is_err());
        // 只有精确命中白名单才放行
        assert_eq!(
            matching_allow(&a, "13900000001"),
            vec![(Kind::Phone, "13900000001".to_string())]
        );
        assert!(matching_allow(&a, "13900000002").is_empty());
        assert!(matching_allow(&a, "1390000").is_empty());
    }
}
