//! HTTP API + 静态前端 + 登录鉴权（按指定号码授权）

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::header::{CACHE_CONTROL, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::middleware as axum_mw;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::auth::{self, AuthStore, Session};
use crate::guard::{self, Guard};
use crate::graph::{self, hex, unhex};
use crate::model::Kind;
use crate::store::GraphStore;

/// 热加载状态：让「web 用的是不是磁盘上最新的段清单」变成可见的事实，而不是靠猜
#[derive(Default, Clone)]
pub struct HotInfo {
    /// 是否开了热加载（--no-reload 时 false）
    pub enabled: bool,
    /// 已装载的段数与记录数
    pub parts: usize,
    pub records: u64,
    /// 装载完成的 Unix 秒
    pub loaded_at: u64,
    /// 磁盘上的段清单已经比内存里新（正在装载或装载失败）
    pub pending: bool,
    /// 最近一次装载失败的原因，成功后清空
    pub error: Option<String>,
}

pub struct AppState {
    /// 可热切换：build 换代后，后台线程直接换掉这里面的 Arc，旧文件句柄自然退役
    pub store: Arc<std::sync::RwLock<Arc<dyn GraphStore>>>,
    pub auth: Arc<AuthStore>,
    /// 反爆破 / 黑名单（<db>.guard.json）
    pub guard: Arc<Guard>,
    /// 热加载进度（只读展示）
    pub hot: Arc<std::sync::Mutex<HotInfo>>,
    /// 来电联动（`--no-callin` 时为 None）
    pub callin: Option<Arc<crate::callin::CallIn>>,
    /// 只有这个帐号 + 本机直连才看得到来电号码
    pub callin_user: String,
    /// 号码 → 关联出的「姓名/年龄/地址」，避免每轮轮询都重跑十几次图查询。
    /// 号码只在这里活几分钟，不落盘。
    pub callcards: Arc<std::sync::Mutex<HashMap<String, (std::time::Instant, Person)>>>,
}

pub async fn serve(
    store: Arc<std::sync::RwLock<Arc<dyn GraphStore>>>,
    db_path: PathBuf,
    web_dir: PathBuf,
    port: u16,
    auth: Arc<AuthStore>,
    guard: Arc<Guard>,
    hot: Arc<std::sync::Mutex<HotInfo>>,
    callin: Option<Arc<crate::callin::CallIn>>,
    callin_user: String,
) -> Result<()> {
    let state = Arc::new(AppState {
        store,
        auth,
        guard,
        hot,
        callin,
        callin_user,
        callcards: Arc::new(std::sync::Mutex::new(HashMap::new())),
    });

    let index = web_dir.join("index.html");
    let static_srv = ServeDir::new(&web_dir).not_found_service(ServeFile::new(index));

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/save-file", post(save_file))
        .route("/api/me", get(me))
        .route("/api/calls", get(calls))
        .route("/api/users", get(users_list).post(user_create))
        .route("/api/users/{name}", delete(user_delete))
        .route("/api/users/{name}/password", post(user_password))
        .route("/api/users/{name}/allow", post(user_allow))
        .route("/api/security/blocks", get(guard::list))
        .route("/api/security/block", post(guard::block))
        .route("/api/security/unblock", post(guard::unblock))
        .route("/api/stats", get(stats))
        .route("/api/search", get(search))
        .route("/api/graph", get(graph_handler))
        .route("/api/node/{id}", get(node_detail))
        .route("/api/neighbors/{id}", get(neighbors))
        .fallback_service(static_srv)
        .layer(CorsLayer::permissive())
        .layer(axum_mw::from_fn(static_cache_headers))
        .layer(axum_mw::from_fn_with_state(state.clone(), guard::middleware))
        .with_state(state);

    let addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    // 写 pid 文件，方便 `pii-graph stop --db <库>`
    let mut pf = db_path.as_os_str().to_owned();
    pf.push(".pid");
    let pid_file = PathBuf::from(pf);
    let _ = std::fs::write(&pid_file, std::process::id().to_string());

    println!("PII Graph 已启动: http://127.0.0.1:{port}");
    println!("（优雅退出：Ctrl-C 或 kill -TERM <pid>）");
    // 带上 TCP 对端地址：判断真实 IP、区分代理与直连都要用它
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let _ = std::fs::remove_file(&pid_file);
    println!("已退出，数据库锁已释放");
    Ok(())
}

/// 静态资源缓存策略：
/// - `index.html`（含 `/`）必须每次校验，保证前端发版后立刻生效（no-cache）；
/// - 带 `?v=` 版本号的 css/js/svg 等长期强缓存，避免重复下载（immutable）；
/// - 其余静态文件保持默认，交给浏览器按 Last-Modified 协商。
async fn static_cache_headers(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let path = req.uri().path().to_string();
    let versioned = req
        .uri()
        .query()
        .map(|q| q.split('&').any(|kv| kv.starts_with("v=")))
        .unwrap_or(false);
    let mut res = next.run(req).await;
    if !path.starts_with("/api/") {
        let immutable = versioned
            && (path.ends_with(".css")
                || path.ends_with(".js")
                || path.ends_with(".svg")
                || path.ends_with(".png")
                || path.ends_with(".woff2"));
        let val = if path == "/" || path.ends_with(".html") {
            Some("no-cache")
        } else if immutable {
            Some("public, max-age=31536000, immutable")
        } else {
            None
        };
        if let Some(v) = val {
            res.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static(v));
        }
    }
    res
}

/// 等 Ctrl-C 或 SIGTERM。
///
/// 注意：从非交互式父进程（nohup / 某些守护脚本 / 后台任务包装器）继承下来的
/// SIGTERM、SIGINT 可能是 "忽略" 状态，默认处置会让进程对 pkill 完全免疫。
/// 这里显式注册 handler，覆盖继承来的 SIG_IGN，保证能被正常停掉。
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            eprintln!("监听 SIGINT 失败: {e}");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                eprintln!("监听 SIGTERM 失败: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => eprintln!("收到 Ctrl-C，准备退出…"),
        _ = term => eprintln!("收到 SIGTERM，准备退出…"),
    }
}

async fn health() -> impl IntoResponse {
    Json(json!({"ok": true, "service": "pii-graph"}))
}

/* ---------------- 会话与权限 ---------------- */

/// 查询词清洗：去掉前后的空白（含全角空格、不换行空格）和零宽字符。
/// 从表格里复制粘贴过来的关键词十有八九带着这些，肉眼看不见，却能把人查成"没有命中"。
fn clean_q(v: Option<&String>) -> String {
    v.map(|s| {
        s.replace(['\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}'], "")
            .trim()
            .to_string()
    })
    .unwrap_or_default()
}


fn cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    let prefix = format!("{}=", auth::COOKIE_NAME);
    for part in raw.split(';') {
        let p = part.trim();
        if let Some(v) = p.strip_prefix(prefix.as_str()) {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn session_of(st: &AppState, headers: &HeaderMap) -> Option<(String, Session)> {
    let token = cookie_token(headers)?;
    let sess = st.auth.session(&token)?;
    Some((token, sess))
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"error": "未登录或登录已过期"}))).into_response()
}

fn forbidden(msg: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"error": msg}))).into_response()
}

fn bad_request(msg: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": msg.into()}))).into_response()
}

fn session_cookie(token: &str) -> HeaderValue {
    let v = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=43200",
        auth::COOKIE_NAME,
        token
    );
    HeaderValue::from_str(&v).expect("cookie 头合法")
}

#[derive(Deserialize)]
struct LoginReq {
    #[serde(alias = "username")]
    name: String,
    password: String,
}

async fn login(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<LoginReq>,
) -> Response {
    let name = req.name.trim();
    let ip: IpAddr = st.guard.client_ip(&headers, peer.ip());
    match st.auth.login(name, &req.password) {
        Ok(Some((token, sess))) => {
            st.guard.login_ok(ip);
            let mut resp = Json(json!({
                "name": sess.name,
                "role": sess.role,
                "allow": sess.allow,
            }))
            .into_response();
            resp.headers_mut().insert(SET_COOKIE, session_cookie(&token));
            resp
        }
        Ok(None) => {
            // 失败也等一下，避免用高速枚举猜密码
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            // 同一 IP 连续错够次数就封：默认 3 次封 7 天
            let (n, block) = st.guard.login_fail(ip, name);
            if let Some(b) = block {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": format!(
                            "密码连续错误 {} 次，该 IP 已封禁 {} 天（解封时间 {}），请联系管理员解封",
                            n, st.guard.fail_days(), fmt_block_until(b.until)
                        ),
                        "blocked": true,
                        "until": b.until,
                    })),
                )
                    .into_response();
            }
            let left = st.guard.max_fail().saturating_sub(n);
            let msg = if left <= 1 {
                format!("帐号或密码错误，再错 {} 次将封禁该 IP {} 天", left, st.guard.fail_days())
            } else {
                "帐号或密码错误".to_string()
            };
            (StatusCode::UNAUTHORIZED, Json(json!({"error": msg, "fails": n}))).into_response()
        }
        Err(e) => bad_request(e.to_string()),
    }
}

/// 封禁截止时间（Unix 秒）转本地可读时间，给登录报错文案用
fn fmt_block_until(until: u64) -> String {
    if until == 0 {
        return "永久".into();
    }
    // 不引入 chrono 只为一行提示：自己按 UTC 秒算年月日
    let mut days = until / 86_400;
    let secs = until % 86_400;
    let (h, mi) = (secs / 3600, (secs % 3600) / 60);
    let mut year = 1970i64;
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let yd = if leap { 366 } else { 365 };
        if days < yd {
            break;
        }
        days -= yd;
        year += 1;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let mdays = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 1;
    for d in mdays {
        if days < d {
            break;
        }
        days -= d;
        month += 1;
    }
    format!("{year:04}-{month:02}-{:02} {h:02}:{mi:02} UTC", days + 1)
}

async fn logout(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_token(&headers) {
        st.auth.logout(&token);
    }
    let mut resp = Json(json!({"ok": true})).into_response();
    let clear = format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0", auth::COOKIE_NAME);
    if let Ok(v) = HeaderValue::from_str(&clear) {
        resp.headers_mut().insert(SET_COOKIE, v);
    }
    resp
}

async fn me(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    match session_of(&st, &headers) {
        Some((_, sess)) => Json(json!({
            "name": sess.name,
            "role": sess.role,
            "allow": sess.allow,
        }))
        .into_response(),
        None => unauthorized(),
    }
}

/* ---------------- 来电联动（本机直连 + 指定帐号） ---------------- */

/// 取 Host 头里的主机名（去端口、去方括号、小写）
fn host_of(headers: &HeaderMap) -> Option<String> {
    let h = headers.get(axum::http::header::HOST)?.to_str().ok()?.trim();
    if h.is_empty() {
        return None;
    }
    // 先按「:端口」切，再处理 IPv6（[::1]:8811）
    let mut host = h;
    if let Some(idx) = h.rfind(':') {
        let port = &h[idx + 1..];
        if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            host = &h[..idx];
        }
    }
    let host = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    Some(host)
}

/// 这个请求是不是「本机直连」。
///
/// cloudflared 回源也是从 127.0.0.1 打进来的，所以光看 TCP 对端不够：
/// 只要出现任何一个指向非回环地址的转发头，就判定为「从隧道转发来的」，一律拒绝。
/// 再看 Host：走 xxsg.51pwn.com 这种域名进来的也拒绝（哪怕对端是回环）。
pub fn local_direct(headers: &HeaderMap, peer: IpAddr) -> bool {
    if !peer.is_loopback() {
        return false;
    }
    for name in ["cf-connecting-ip", "true-client-ip", "x-real-ip"] {
        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
            if let Some(ip) = header_ip(v) {
                if !ip.is_loopback() {
                    return false;
                }
            }
        }
    }
    if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        for part in v.split(',') {
            if let Some(ip) = header_ip(part) {
                if !ip.is_loopback() {
                    return false;
                }
            }
        }
    }
    match host_of(headers) {
        None => true,
        Some(h) => matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1"),
    }
}

fn header_ip(v: &str) -> Option<IpAddr> {
    let s = v.trim().trim_matches('"').trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip);
    }
    let (host, _) = s.rsplit_once(':')?;
    host.trim_matches(|c| c == '[' || c == ']').parse().ok()
}

/// 关联结果缓存多久。同一批号码会被前端每 5 秒问一次，图查询没必要跟着跑。
const CALL_CARD_TTL: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Deserialize)]
struct CallsQ {
    limit: Option<usize>,
}

/// 最近来电（默认 10 个不同号码）+ 每个人的姓名 / 年龄 / 地址。
/// 只给「本机直连 + 指定帐号」，其余情况只回 on=false，一个号码都不带。
async fn calls(
    State(st): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<CallsQ>,
) -> Response {
    let Some(ci) = st.callin.clone() else {
        return Json(json!({"on": false, "why": "off"})).into_response();
    };
    let Some((_, sess)) = session_of(&st, &headers) else {
        return unauthorized();
    };
    if sess.name != st.callin_user {
        return Json(json!({"on": false, "why": "user"})).into_response();
    }
    if !local_direct(&headers, peer.ip()) {
        return Json(json!({"on": false, "why": "remote"})).into_response();
    }
    let limit = q.limit.unwrap_or(10).clamp(1, 20);
    // 只返回"查得到人"的卡片（姓名或地址至少有一个），所以要多取些候选再筛：
    // 最近的通话里常常混着快递、外卖、座机，筛完才凑得满 limit 张。
    let take = (limit * 4).clamp(limit, 60);
    let window = ci.window();
    let store = match st.store.read() {
        Ok(g) => g.clone(),
        Err(_) => return Json(json!({"on": false, "why": "store"})).into_response(),
    };
    let cache = st.callcards.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(Vec<serde_json::Value>, usize, usize)> {
        let (recs, non_mobile) = ci.recent_ex(take)?;
        let mut out: Vec<serde_json::Value> = Vec::with_capacity(limit);
        let mut no_person = 0usize;
        for c in recs {
                let p = person_of(&*store, &c.query, &c.phone, &cache);
                let v = json!({
                    "phone": c.phone,
                    "query": c.query,
                    "at": c.at,
                    "at_str": c.at_str,
                    "ago": c.ago,
                    "duration": c.duration,
                    "call_type": c.call_type,
                    "current": c.current,
                    "name": p.0,
                    "age": p.1,
                    "address": p.2,
                    "others": p.3,
                    "matched": p.4,
                });
                // 姓名、地址都没有：这张卡片没有任何信息量，不往前端送（只计数，便于解释"为什么没出现"）
                if v["name"].is_null() && v["address"].is_null() {
                    no_person += 1;
                    continue;
                }
                out.push(v);
                if out.len() >= limit {
                    break;
                }
        }
        Ok((out, non_mobile, no_person))
    })
    .await;
    match res {
        Ok(Ok((v, non_mobile, no_person))) => Json(json!({
            "on": true,
            "window": window,
            "calls": v,
            // 只给数量：让界面能说清"这通为什么没成卡片"，且永远不带号码
            "skipped": {"nonMobile": non_mobile, "noPerson": no_person}
        }))
        .into_response(),
        Ok(Err(e)) => Json(json!({"on": true, "window": window, "calls": [], "error": format!("{e:#}")}))
            .into_response(),
        Err(e) => {
            Json(json!({"on": true, "window": window, "calls": [], "error": e.to_string()})).into_response()
        }
    }
}

/// 带缓存的「号码 → 人物」。返回 (姓名, 年龄, 地址, 同名/同址候选数, 是否命中)。
type Person = (Option<String>, Option<u32>, Option<String>, usize, bool);

fn person_of(
    store: &dyn GraphStore,
    phone: &str,
    raw: &str,
    cache: &std::sync::Mutex<HashMap<String, (std::time::Instant, Person)>>,
) -> Person {
    if let Ok(g) = cache.lock() {
        if let Some((t, p)) = g.get(phone) {
            if t.elapsed() < CALL_CARD_TTL {
                return p.clone();
            }
        }
    }
    let p = person_of_uncached(store, phone, raw);
    if let Ok(mut g) = cache.lock() {
        if g.len() > 1024 {
            g.clear(); // 号码不落盘不堆内存：超过一千个直接全部丢掉重来
        }
        g.insert(phone.to_string(), (std::time::Instant::now(), p.clone()));
    }
    p
}

/// 号码 → 图里的一层邻居 → 取权重最高的姓名 / 地址，年龄从身份证邻居的出生日期算。
///
/// 这里刻意用 `neighbors_grouped`（每个号码只扫一遍共现表、按类型各留 top3），
/// 而不是 depth=1/fanout=40 的子图 BFS：后者要对每个邻居再算一次度数，
/// 在 42 亿条的库上乘 10 个号码会很慢。号码在库里关联多人时给命中最多的那个，并给出候选数。
fn person_of_uncached(store: &dyn GraphStore, phone: &str, raw: &str) -> Person {
    let mut seeds = match graph::search(store, phone, Some(Kind::Phone), 1) {
        Ok(v) => v,
        Err(_) => return (None, None, None, 0, false),
    };
    // 库里可能存成 +8613…；剥过前缀的没命中，就拿原号再试一次
    if seeds.is_empty() && raw != phone {
        seeds = graph::search(store, raw, Some(Kind::Phone), 1).unwrap_or_default();
    }
    let Some(seed) = seeds.into_iter().next() else {
        return (None, None, None, 0, false);
    };
    let Some(id) = unhex(&seed.id) else {
        return (None, None, None, 0, false);
    };
    let Ok((groups, _)) = store.neighbors_grouped(id, 3, 5000) else {
        return (None, None, None, 0, true);
    };
    // 分组内已经按共现权重降序；同号可能挂着多个姓名（一号多人/脏数据），取最可信的那个
    let pick = |k: Kind| -> Vec<String> {
        groups
            .get(&(k as u8))
            .map(|v| v.iter().map(|n| n.value.clone()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    };
    let names = pick(Kind::Name);
    let addrs = pick(Kind::Address);
    let ages: Vec<u32> = pick(Kind::IdCard)
        .iter()
        .filter_map(|v| crate::callin::age_from_idcard(v))
        .collect();
    let others = names.len().saturating_sub(1);
    // 多个身份证时取最小的那个（同一号码挂多张证，多半是把别人也编进来了）
    (names.first().cloned(), ages.iter().min().copied(), addrs.first().cloned(), others, true)
}

/* ---------------- 导出图片保存（前端右键菜单） ---------------- */

const SAVE_TIME_DEFAULT: &str = "1970-01-10 00:13:33";
const SAVE_FILE_MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct SaveFileQuery {
    name: String,
    #[serde(default)]
    date: Option<String>,
}

/// 只允许保存前端导出的 png/svg；不接受目录分隔符，防止路径穿越
fn safe_export_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty() || name.len() > 200 || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return None;
    }
    if name == "." || name == ".." {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".png") || lower.ends_with(".svg") {
        Some(name.to_string())
    } else {
        None
    }
}

fn export_save_dir() -> PathBuf {
    if let Ok(v) = std::env::var("PII_GRAPH_SAVE_DIR") {
        if !v.trim().is_empty() {
            return PathBuf::from(v.trim());
        }
    }
    if let Some(h) = std::env::var_os("HOME") {
        let d = PathBuf::from(h).join("Downloads");
        if d.is_dir() {
            return d;
        }
    }
    PathBuf::from("exports")
}

/// 保存字节到指定目录，文件名冲突时像浏览器一样追加 ` (1)`；
/// 写完立刻把创建/修改时间改成目标时间（默认 1970-01-10 00:13:33）。
fn write_export_file(
    dir: &std::path::Path,
    base: &str,
    bytes: &[u8],
    secs: i64,
) -> Result<(PathBuf, bool)> {
    std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败 {}", dir.display()))?;
    let p = std::path::Path::new(base);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(base);
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    let mut idx = 0usize;
    let (path, mut f) = loop {
        let fname = if idx == 0 {
            base.to_string()
        } else if ext.is_empty() {
            format!("{stem} ({idx})")
        } else {
            format!("{stem} ({idx}).{ext}")
        };
        let cand = dir.join(&fname);
        match OpenOptions::new().write(true).create_new(true).open(&cand) {
            Ok(f) => break (cand, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                idx += 1;
                if idx > 10000 {
                    anyhow::bail!("同名文件过多");
                }
            }
            Err(e) => return Err(e).with_context(|| format!("创建文件失败 {}", cand.display())),
        }
    };
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(&path);
        return Err(e).with_context(|| format!("写入失败 {}", path.display()));
    }
    drop(f);
    let (birth_ok, mtime, _birth) = crate::tools::set_file_time(&path, secs)?;
    if mtime != Some(secs) {
        let _ = std::fs::remove_file(&path);
        anyhow::bail!("文件修改时间写入未生效");
    }
    Ok((path, birth_ok))
}

async fn save_file(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<SaveFileQuery>,
    body: axum::body::Body,
) -> Response {
    if session_of(&st, &headers).is_none() {
        return unauthorized();
    }
    let base = match safe_export_name(&q.name) {
        Some(n) => n,
        None => {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": "文件名非法（只允许 png/svg）"})))
                .into_response()
        }
    };
    let date = q.date.as_deref().unwrap_or(SAVE_TIME_DEFAULT);
    let secs = match crate::tools::parse_date(date) {
        Ok(s) => s,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": format!("时间格式不对：{e}")})))
                .into_response()
        }
    };
    let bytes = match axum::body::to_bytes(body, SAVE_FILE_MAX_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({"error": "文件过大"}))).into_response()
        }
    };
    if bytes.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "文件内容为空"}))).into_response();
    }
    let dir = export_save_dir();
    match write_export_file(&dir, &base, &bytes, secs) {
        Ok((path, birth_ok)) => Json(json!({
            "ok": true,
            "path": path.display().to_string(),
            "name": path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            "dir": dir.display().to_string(),
            "date": crate::tools::format_local(secs),
            "size": bytes.len(),
            "birth_ok": birth_ok,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("保存失败：{e}")})),
        )
            .into_response(),
    }
}

/* ---------------- 帐号管理（仅管理员） ---------------- */

/// 给 guard 模块复用：管理员校验
pub fn require_admin_pub(st: &AppState, headers: &HeaderMap) -> Result<Session, Response> {
    require_admin(st, headers)
}

fn require_admin(st: &AppState, headers: &HeaderMap) -> Result<Session, Response> {
    match session_of(st, headers) {
        None => Err(unauthorized()),
        Some((_, s)) if !s.is_admin() => Err(forbidden("只有管理员可以管理帐号")),
        Some((_, s)) => Ok(s),
    }
}

async fn users_list(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin(&st, &headers) {
        return r;
    }
    Json(json!({"users": st.auth.list()})).into_response()
}

#[derive(Deserialize)]
struct CreateReq {
    name: String,
    password: String,
    /// 允许查询的号码，可带 idcard:/phone: 前缀
    #[serde(default)]
    allow: Vec<String>,
}

async fn user_create(State(st): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<CreateReq>) -> Response {
    if let Err(r) = require_admin(&st, &headers) {
        return r;
    }
    let allow = match auth::parse_allow(&req.allow.join(",")) {
        Ok(a) => a,
        Err(e) => return bad_request(e.to_string()),
    };
    match st.auth.create(req.name.trim(), &req.password, &allow) {
        Ok(u) => Json(json!({"ok": true, "user": u})).into_response(),
        Err(e) => bad_request(e.to_string()),
    }
}

async fn user_delete(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = require_admin(&st, &headers) {
        return r;
    }
    match st.auth.remove(&name) {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => bad_request(e.to_string()),
    }
}

#[derive(Deserialize)]
struct PasswordReq {
    password: String,
}

async fn user_password(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(req): Json<PasswordReq>,
) -> Response {
    if let Err(r) = require_admin(&st, &headers) {
        return r;
    }
    match st.auth.set_password(&name, &req.password) {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => bad_request(e.to_string()),
    }
}

#[derive(Deserialize)]
struct AllowReq {
    allow: Vec<String>,
}

async fn user_allow(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(req): Json<AllowReq>,
) -> Response {
    if let Err(r) = require_admin(&st, &headers) {
        return r;
    }
    let allow = match auth::parse_allow(&req.allow.join(",")) {
        Ok(a) => a,
        Err(e) => return bad_request(e.to_string()),
    };
    match st.auth.set_allow(&name, &allow) {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => bad_request(e.to_string()),
    }
}

/* ---------------- 查询接口（需登录；普通帐号仅限授权号码） ---------------- */

fn err(e: anyhow::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response()
}

async fn stats(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let (_, sess) = match session_of(&st, &headers) {
        Some(v) => v,
        None => return unauthorized(),
    };
    if !sess.is_admin() {
        // 普通帐号看不到全库规模，只回自己的授权号码
        return Json(json!({"restricted": true, "allow": sess.allow})).into_response();
    }
    let hot = st.hot.lock().map(|h| h.clone()).unwrap_or_default();
    let s = st.store.read().unwrap().clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match tokio::task::spawn_blocking(move || s.stats()).await {
        Ok(Ok(mut v)) => {
            if let Some(o) = v.as_object_mut() {
                o.insert(
                    "reload".into(),
                    json!({
                        "on": hot.enabled,
                        "parts": hot.parts,
                        "loaded_ago": now.saturating_sub(hot.loaded_at),
                        "pending": hot.pending,
                        "error": hot.error,
                    }),
                );
            }
            Json(v).into_response()
        }
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

async fn search(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (token, sess) = match session_of(&st, &headers) {
        Some(v) => v,
        None => return unauthorized(),
    };
    let kw = clean_q(q.get("q"));
    if kw.is_empty() {
        return Json(json!({"nodes": []})).into_response();
    }
    let limit: usize = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(20);

    let allow = sess.allow.clone();
    let admin = sess.is_admin();
    let s = st.store.read().unwrap().clone();
    let res = tokio::task::spawn_blocking(move || -> Result<Vec<graph::NodeView>> {
        if admin {
            let kind = q.get("kind").and_then(|k| Kind::from_str_opt(k));
            return graph::search(&*s, &kw, kind, limit);
        }
        Ok(search_allowed(&*s, &allow, &kw, limit)?)
    })
    .await;

    match res {
        Ok(Ok(nodes)) => {
            if !admin {
                grant_nodes(&st, &token, &nodes);
            }
            Json(json!({"nodes": nodes})).into_response()
        }
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

/// 普通帐号：只有查询词精确等于授权号码时才返回该号码对应的节点
fn search_allowed(
    s: &dyn GraphStore,
    allow: &[String],
    kw: &str,
    limit: usize,
) -> Result<Vec<graph::NodeView>> {
    let mut out: Vec<graph::NodeView> = Vec::new();
    for (kind, value) in auth::matching_allow(allow, kw) {
        for n in graph::search(s, &value, Some(kind), limit)? {
            if !out.iter().any(|x| x.id == n.id) {
                out.push(n);
            }
        }
    }
    Ok(out)
}

fn grant_nodes(st: &AppState, token: &str, nodes: &[graph::NodeView]) {
    let ids: Vec<u64> = nodes.iter().filter_map(|n| unhex(&n.id)).collect();
    if !ids.is_empty() {
        st.auth.grant_nodes(token, &ids);
    }
}

/// /api/graph?q=赵六&depth=3&fanout=30  或  /api/graph?seed=<hex>&depth=1
async fn graph_handler(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (token, sess) = match session_of(&st, &headers) {
        Some(v) => v,
        None => return unauthorized(),
    };
    // 首屏只给两层（中心 + 一层邻居）：搜索一律 depth=1，展开靠用户逐次点击。
    let is_search = q.get("seed").is_none();
    let mut depth: u32 = if is_search {
        1
    } else {
        q.get("depth").and_then(|v| v.parse().ok()).unwrap_or(1).clamp(1, 2)
    };
    let fanout: usize = q.get("fanout").and_then(|v| v.parse().ok()).unwrap_or(30).clamp(1, 500);

    // 前端筛选面板条件：性别 / 年龄范围 / 归属地关键词 → 后台合成身份证正则
    let id_filter = graph::IdFilter::parse(
        q.get("sex").map(String::as_str),
        q.get("ageMin").map(String::as_str),
        q.get("ageMax").map(String::as_str),
        q.get("region").map(String::as_str),
    );
    let id_matcher = match graph::IdMatcher::compile(id_filter) {
        Ok(m) => Arc::new(m),
        Err(e) => return err(e),
    };

    let mut seeds: Vec<u64> = Vec::new();
    // 种子的命中方式（exact / prefix / contains / regex），用来在返回的图上标注
    let mut seed_match: std::collections::HashMap<u64, &'static str> =
        std::collections::HashMap::new();
    if let Some(seed) = q.get("seed") {
        match unhex(seed) {
            None => return bad_request("bad id"),
            Some(id) => {
                // 普通帐号只能展开自己已经看到过的节点
                if !sess.is_admin() && !st.auth.can_access(&token, id) {
                    return forbidden("无权访问该节点");
                }
                seeds.push(id);
            }
        }
    }

    let mut id_pattern_search = false;
    if seeds.is_empty() {
        let kw = clean_q(q.get("q"));
        if kw.is_empty() {
            return Json(json!({"nodes": [], "edges": [], "truncated": false})).into_response();
        }
        let allow = sess.allow.clone();
        let admin = sess.is_admin();
        let s = st.store.read().unwrap().clone();
        let matcher = id_matcher.clone();
        // 管理员查询框里是正则 / 6 位地区码时，走身份证条件查询（后台合成筛选正则并扫描字典）
        let id_pattern = admin && (graph::is_regex_query(&kw) || graph::is_region_prefix_query(&kw));
        let res = tokio::task::spawn_blocking(move || -> Result<(Vec<graph::NodeView>, bool)> {
            if admin {
                if id_pattern {
                    let mut hits = graph::search_id(&*s, &kw, Some(&matcher), 50)?;
                    if !hits.is_empty() {
                        return Ok((hits, true));
                    }
                    // 正则查无结果就是没命中；6 位纯数字没命中身份证时退回普通搜索（兼容邮编）
                    if graph::is_regex_query(&kw) {
                        return Ok((Vec::new(), true));
                    }
                    let mut normal = graph::search(&*s, &kw, None, 8)?;
                    if matcher.active() {
                        normal.retain(|h| h.kind != "idcard" || matcher.allows_id(&h.label));
                    }
                    return Ok((normal, false));
                }
                let mut hits = graph::search(&*s, &kw, None, 8)?;
                if matcher.active() {
                    hits.retain(|h| h.kind != "idcard" || matcher.allows_id(&h.label));
                }
                Ok((hits, false))
            } else {
                // 普通帐号只按授权号码精确查，不通配/正则，也不绕过按号码授权
                let hits = search_allowed(&*s, &allow, &kw, 8)?;
                Ok((hits, false))
            }
        })
        .await;
        match res {
            Ok(Ok((hits, is_pat))) => {
                id_pattern_search = is_pat;
                if !admin {
                    grant_nodes(&st, &token, &hits);
                }
                if id_pattern_search {
                    // 身份证正则/前缀命中全部作为种子（最多 50 个），每个都是独立的身份证节点
                    for h in hits {
                        if let Some(id) = unhex(&h.id) {
                            seeds.push(id);
                            seed_match.insert(id, h.match_);
                        }
                    }
                } else {
                    // 有精确命中就只画精确的：查「李刚」不该把「李刚甲」「李刚乙」一起当根节点。
                    // 只有库里根本没有这个值（一个字都没精确命中）时，才退回前缀/子串结果。
                    let has_exact = hits.iter().any(|h| h.match_ == graph::MATCH_EXACT);
                    // 近似结果最多画 3 个当起点：再多就是一片互不相连的中心，反而看不清
                    let mut loose = 0usize;
                    for h in hits {
                        if h.match_ != graph::MATCH_EXACT {
                            if has_exact {
                                continue;
                            }
                            if loose >= 3 {
                                continue;
                            }
                            loose += 1;
                        }
                        if let Some(id) = unhex(&h.id) {
                            seeds.push(id);
                            seed_match.insert(id, h.match_);
                        }
                    }
                }
            }
            Ok(Err(e)) => return err(e),
            Err(e) => return err(anyhow::anyhow!(e)),
        }
    }
    if seeds.is_empty() {
        return Json(json!({"nodes": [], "edges": [], "truncated": false})).into_response();
    }
    // 身份证正则/前缀查询可能命中很多个：先只把匹配到的身份证作为种子返回，点击某个再展开邻居，
    // 避免一次把几十个身份证各自的邻居全拉回来把图画爆。
    if id_pattern_search {
        depth = 0;
    }

    // kinds=name,idcard,phone,address：只让这些类型参与取邻居，
    // 被关掉的邮编/经办人不再占 fanout 名额（前端开关直接映射到这里）
    let allow: Option<[bool; 6]> = q.get("kinds").and_then(|v| {
        let mut a = [false; 6];
        let mut any = false;
        for name in v.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()) {
            if let Some(k) = crate::model::Kind::from_str_opt(name) {
                a[k as usize] = true;
                any = true;
            }
        }
        if any { Some(a) } else { None }
    });

    let s = st.store.read().unwrap().clone();
    let matcher = id_matcher.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let mut g = graph::subgraph_filtered(
            &*s,
            &seeds,
            depth,
            fanout,
            allow.as_ref(),
            Some(&*matcher),
        )?;
        // 子图里的节点默认都是 exact，种子要把前缀/子串的来源带出去，
        // 否则前端会把「近似结果」当成精确命中
        for n in g.nodes.iter_mut() {
            if n.level == 0 {
                if let Some(m) = unhex(&n.id).and_then(|id| seed_match.get(&id).copied()) {
                    n.match_ = m;
                }
            }
        }
        Ok(serde_json::to_value(g)?)
    })
    .await;

    match res {
        Ok(Ok(v)) => {
            if !sess.is_admin() {
                if let Some(nodes) = v.get("nodes").and_then(|n| n.as_array()) {
                    let ids: Vec<u64> = nodes
                        .iter()
                        .filter_map(|n| n.get("id").and_then(|x| x.as_str()).and_then(unhex))
                        .collect();
                    if !ids.is_empty() {
                        st.auth.grant_nodes(&token, &ids);
                    }
                }
            }
            Json(v).into_response()
        }
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

async fn node_detail(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (token, sess) = match session_of(&st, &headers) {
        Some(v) => v,
        None => return unauthorized(),
    };
    let nid = match unhex(&id) {
        Some(v) => v,
        None => return bad_request("bad id"),
    };
    if !sess.is_admin() && !st.auth.can_access(&token, nid) {
        return forbidden("无权访问该节点");
    }
    // 详情里的身份证邻居也由后台按筛选条件过滤，前端不再自己判断年龄/性别
    let id_filter = graph::IdFilter::parse(
        q.get("sex").map(String::as_str),
        q.get("ageMin").map(String::as_str),
        q.get("ageMax").map(String::as_str),
        q.get("region").map(String::as_str),
    );
    let id_matcher = match graph::IdMatcher::compile(id_filter) {
        Ok(m) => Some(Arc::new(m)),
        Err(e) => return err(e),
    };
    let s = st.store.read().unwrap().clone();
    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let rec = match s.get_node(nid)? {
            Some(r) => r,
            None => return Ok(json!({"error": "not found"})),
        };
        let (mut nbrs, _total) = s.neighbors(nid, None, 2000, 0)?;
        if let Some(m) = id_matcher.as_ref() {
            if m.active() {
                nbrs.retain(|n| Kind::from_u8(n.kind) != Kind::IdCard || m.allows_id(&n.value));
            }
        }
        let mut groups: HashMap<&'static str, Vec<serde_json::Value>> = HashMap::new();
        for n in &nbrs {
            groups
                .entry(Kind::from_u8(n.kind).as_str())
                .or_default()
                .push(json!({
                    "id": hex(n.id),
                    "label": n.value,
                    "hits": n.hits,
                    "deg": n.deg,
                    "weight": n.weight,
                    "family": n.flags & crate::model::FLAG_FAMILY != 0,
                }));
        }
        let mut counts: HashMap<&'static str, u32> = Kind::ALL
            .iter()
            .map(|k| (k.as_str(), rec.deg[*k as usize]))
            .collect();
        if id_matcher.as_ref().map_or(false, |m| m.active()) {
            // 身份证组的数量按后台筛选后的实际条数显示
            let idc = nbrs
                .iter()
                .filter(|n| Kind::from_u8(n.kind) == Kind::IdCard)
                .count() as u32;
            counts.insert(Kind::IdCard.as_str(), idc);
        }
        Ok(json!({
            "id": hex(nid),
            "kind": Kind::from_u8(rec.kind).as_str(),
            "label": rec.value,
            "hits": rec.hits,
            "deg": rec.deg_total(),
            "counts": counts,
            "neighbors": groups,
            "_nbr_ids": nbrs.iter().map(|n| hex(n.id)).collect::<Vec<_>>(),
        }))
    })
    .await;

    match res {
        Ok(Ok(mut v)) => {
            if !sess.is_admin() {
                if let Some(ids) = v.get("_nbr_ids").and_then(|x| x.as_array()) {
                    let ids: Vec<u64> = ids.iter().filter_map(|x| x.as_str()).filter_map(unhex).collect();
                    if !ids.is_empty() {
                        st.auth.grant_nodes(&token, &ids);
                    }
                }
                if let Some(o) = v.as_object_mut() {
                    o.remove("_nbr_ids");
                }
            } else if let Some(o) = v.as_object_mut() {
                o.remove("_nbr_ids");
            }
            Json(v).into_response()
        }
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

async fn neighbors(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (token, sess) = match session_of(&st, &headers) {
        Some(v) => v,
        None => return unauthorized(),
    };
    let nid = match unhex(&id) {
        Some(v) => v,
        None => return bad_request("bad id"),
    };
    if !sess.is_admin() && !st.auth.can_access(&token, nid) {
        return forbidden("无权访问该节点");
    }
    let kind = q.get("kind").and_then(|k| Kind::from_str_opt(k)).map(|k| k as u8);
    let limit: usize = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(100).min(2000);
    let offset: usize = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
    let s = st.store.read().unwrap().clone();
    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let (nbrs, total) = s.neighbors(nid, kind, limit, offset)?;
        Ok(json!({
            "total": total,
            "items": nbrs.iter().map(|n| json!({
                "id": hex(n.id),
                "kind": Kind::from_u8(n.kind).as_str(),
                "label": n.value,
                "hits": n.hits,
                "deg": n.deg,
                "weight": n.weight,
                "family": n.flags & crate::model::FLAG_FAMILY != 0,
            })).collect::<Vec<_>>()
        }))
    })
    .await;

    match res {
        Ok(Ok(v)) => {
            if !sess.is_admin() {
                if let Some(items) = v.get("items").and_then(|x| x.as_array()) {
                    let ids: Vec<u64> = items
                        .iter()
                        .filter_map(|n| n.get("id").and_then(|x| x.as_str()).and_then(unhex))
                        .collect();
                    if !ids.is_empty() {
                        st.auth.grant_nodes(&token, &ids);
                    }
                }
            }
            Json(v).into_response()
        }
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

#[cfg(test)]
mod clean_q_tests {
    use super::clean_q;

    fn c(v: &str) -> String {
        clean_q(Some(&v.to_string()))
    }

    #[test]
    fn trims_ascii_and_fullwidth_spaces() {
        assert_eq!(c("  示例甲  "), "示例甲");
        assert_eq!(c("\u{3000}示例甲\u{3000}"), "示例甲");
        assert_eq!(c("\u{a0}示例甲\t\n"), "示例甲");
    }

    #[test]
    fn strips_zero_width_and_keeps_inner_text() {
        assert_eq!(c("\u{feff}示例 甲\u{200b}"), "示例 甲");
        assert_eq!(c("510107199001011234\u{200d}"), "510107199001011234");
    }

    #[test]
    fn missing_or_blank_is_empty() {
        assert_eq!(clean_q(None), "");
        assert_eq!(c("   "), "");
    }
}

#[cfg(test)]
mod save_file_tests {
    use super::*;

    #[test]
    fn export_name_validation() {
        assert_eq!(safe_export_name("pii-graph-20261221-101010.png").as_deref(), Some("pii-graph-20261221-101010.png"));
        assert_eq!(safe_export_name("图.svg").as_deref(), Some("图.svg"));
        assert!(safe_export_name("../a.png").is_none());
        assert!(safe_export_name("a/b.png").is_none());
        assert!(safe_export_name("a.exe").is_none());
        assert!(safe_export_name("").is_none());
    }

    #[test]
    fn writes_with_fixed_time_and_dedups_name() {
        let dir = std::env::temp_dir().join(format!("pii-export-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let secs = crate::tools::parse_date("1970-01-10 00:13:33").unwrap();
        let (p1, _) = write_export_file(&dir, "a.png", b"one", secs).unwrap();
        let (p2, _) = write_export_file(&dir, "a.png", b"two", secs).unwrap();
        assert_eq!(p1.file_name().unwrap(), "a.png");
        assert_eq!(p2.file_name().unwrap(), "a (1).png");
        let m = std::fs::metadata(&p1).unwrap();
        let mtime = {
            use std::os::macos::fs::MetadataExt;
            m.st_mtime()
        };
        assert_eq!(mtime, secs);
        assert_eq!(std::fs::read(&p2).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /* ---------- 来电联动的门槛 ---------- */

    fn hm(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn callin_gate_allows_only_plain_loopback() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let host = ("host", "127.0.0.1:8811");
        assert!(local_direct(&hm(&[host]), lo));
        assert!(local_direct(&hm(&[("host", "localhost:8811")]), lo));
        assert!(local_direct(&hm(&[("host", "[::1]:8811")]), "::1".parse().unwrap()));
        // 没写 Host（HTTP/1.0 / 某些客户端）也放行，反正对端是回环
        assert!(local_direct(&hm(&[]), lo));
        // 转发头全是回环，仍然算本机
        assert!(local_direct(
            &hm(&[host, ("x-forwarded-for", "127.0.0.1")]),
            lo
        ));
    }

    #[test]
    fn callin_gate_rejects_tunnel_and_domain() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let host = ("host", "127.0.0.1:8811");
        // 非回环对端：直接局域网访问也不行
        assert!(!local_direct(&hm(&[host]), "192.168.0.9".parse().unwrap()));
        // cloudflared 回源：对端是回环，但带着外部访客的转发头
        assert!(!local_direct(
            &hm(&[host, ("cf-connecting-ip", "203.0.113.5")]),
            lo
        ));
        assert!(!local_direct(
            &hm(&[host, ("x-forwarded-for", "203.0.113.5, 127.0.0.1")]),
            lo
        ));
        assert!(!local_direct(
            &hm(&[host, ("true-client-ip", "203.0.113.5")]),
            lo
        ));
        // 走域名进来（哪怕解析到 127.0.0.1）：不给
        assert!(!local_direct(&hm(&[("host", "xxsg.example.com")]), lo));
        assert!(!local_direct(&hm(&[("host", "example.com:8811")]), lo));
        // 带端口的局域网 IP 也不行
        assert!(!local_direct(&hm(&[("host", "192.168.0.9:8811")]), lo));
    }

    #[test]
    fn host_header_parsing() {
        assert_eq!(host_of(&hm(&[("host", "127.0.0.1:8811")])).as_deref(), Some("127.0.0.1"));
        assert_eq!(host_of(&hm(&[("host", "[::1]:8811")])).as_deref(), Some("::1"));
        assert_eq!(host_of(&hm(&[("host", "LocalHost")])).as_deref(), Some("localhost"));
        // IPv6 不带端口：别把 ::1 的最后一段当成端口切掉
        assert_eq!(host_of(&hm(&[("host", "[::1]")])).as_deref(), Some("::1"));
        assert_eq!(host_of(&hm(&[])), None);
    }
}
