//! HTTP API + 静态前端

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::graph::{self, hex, unhex};
use crate::model::Kind;
use crate::store::GraphStore;

pub struct AppState {
    /// 可热切换：build 换代后，后台线程直接换掉这里面的 Arc，旧文件句柄自然退役
    pub store: Arc<std::sync::RwLock<Arc<dyn GraphStore>>>,
}

pub async fn serve(
    store: Arc<std::sync::RwLock<Arc<dyn GraphStore>>>,
    db_path: PathBuf,
    web_dir: PathBuf,
    port: u16,
) -> Result<()> {
    let state = Arc::new(AppState { store });

    let index = web_dir.join("index.html");
    let static_srv = ServeDir::new(&web_dir).not_found_service(ServeFile::new(index));

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/stats", get(stats))
        .route("/api/search", get(search))
        .route("/api/graph", get(graph_handler))
        .route("/api/node/{id}", get(node_detail))
        .route("/api/neighbors/{id}", get(neighbors))
        .fallback_service(static_srv)
        .layer(CorsLayer::permissive())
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
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let _ = std::fs::remove_file(&pid_file);
    println!("已退出，数据库锁已释放");
    Ok(())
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

async fn stats(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    let s = st.store.read().unwrap().clone();
    match tokio::task::spawn_blocking(move || s.stats()).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

fn err(e: anyhow::Error) -> axum::response::Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response()
}

async fn search(
    State(st): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let kw = q.get("q").cloned().unwrap_or_default();
    if kw.trim().is_empty() {
        return Json(json!({"nodes": []})).into_response();
    }
    let kind = q.get("kind").and_then(|k| Kind::from_str_opt(k));
    let limit: usize = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(20);
    let s = st.store.read().unwrap().clone();
    match tokio::task::spawn_blocking(move || graph::search(&*s, &kw, kind, limit)).await {
        Ok(Ok(nodes)) => Json(json!({"nodes": nodes})).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

/// /api/graph?q=赵六&depth=3&fanout=30  或  /api/graph?seed=<hex>&depth=1
async fn graph_handler(
    State(st): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    // 首屏只给两层（中心 + 一层邻居）：搜索一律 depth=1，展开靠用户逐次点击。
    // 服务端强制，避免旧版前端传 depth=2/3 一上来就画三层。
    let is_search = q.get("seed").is_none();
    let depth: u32 = if is_search {
        1
    } else {
        q.get("depth").and_then(|v| v.parse().ok()).unwrap_or(1).clamp(1, 2)
    };
    let fanout: usize = q.get("fanout").and_then(|v| v.parse().ok()).unwrap_or(30).clamp(1, 500);

    let s = st.store.read().unwrap().clone();
    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let mut seeds: Vec<u64> = Vec::new();
        if let Some(seed) = q.get("seed") {
            if let Some(id) = unhex(seed) {
                seeds.push(id);
            }
        }
        if seeds.is_empty() {
            let kw = q.get("q").cloned().unwrap_or_default();
            if kw.trim().is_empty() {
                return Ok(json!({"nodes": [], "edges": [], "truncated": false}));
            }
            let hits = graph::search(&*s, &kw, None, 8)?;
            for h in hits {
                if let Some(id) = unhex(&h.id) {
                    seeds.push(id);
                }
            }
        }
        if seeds.is_empty() {
            return Ok(json!({"nodes": [], "edges": [], "truncated": false}));
        }
        let g = graph::subgraph(&*s, &seeds, depth, fanout)?;
        Ok(serde_json::to_value(g)?)
    })
    .await;

    match res {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

async fn node_detail(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let s = st.store.read().unwrap().clone();
    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let nid = match unhex(&id) {
            Some(v) => v,
            None => return Ok(json!({"error": "bad id"})),
        };
        let rec = match s.get_node(nid)? {
            Some(r) => r,
            None => return Ok(json!({"error": "not found"})),
        };
        let (nbrs, _total) = s.neighbors(nid, None, 2000, 0)?;
        let mut groups: HashMap<&'static str, Vec<serde_json::Value>> = HashMap::new();
        for n in nbrs {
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
        let counts: HashMap<&'static str, u32> = Kind::ALL
            .iter()
            .map(|k| (k.as_str(), rec.deg[*k as usize]))
            .collect();
        Ok(json!({
            "id": hex(nid),
            "kind": Kind::from_u8(rec.kind).as_str(),
            "label": rec.value,
            "hits": rec.hits,
            "deg": rec.deg_total(),
            "counts": counts,
            "neighbors": groups,
        }))
    })
    .await;

    match res {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}

async fn neighbors(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let kind = q.get("kind").and_then(|k| Kind::from_str_opt(k)).map(|k| k as u8);
    let limit: usize = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(100).min(2000);
    let offset: usize = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
    let s = st.store.read().unwrap().clone();
    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let nid = unhex(&id).ok_or_else(|| anyhow::anyhow!("bad id"))?;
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
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(anyhow::anyhow!(e)),
    }
}
