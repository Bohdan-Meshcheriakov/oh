mod store;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use oh_share::Payload;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use store::Store;

const BODY_LIMIT: usize = 8 * 1024 * 1024;
const WINDOW: Duration = Duration::from_secs(3600);

pub struct App {
    store: Store,
    per_hour: u32,
    seen: Mutex<HashMap<String, (Instant, u32)>>,
}

impl App {
    fn allow(&self, who: &str) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        seen.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        let e = seen.entry(who.to_string()).or_insert((now, 0));
        e.1 += 1;
        e.1 <= self.per_hour
    }
}

fn header<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty())
}

fn client_ip(h: &HeaderMap) -> String {
    header(h, "cf-connecting-ip")
        .or_else(|| header(h, "x-forwarded-for").and_then(|v| v.split(',').next()).map(str::trim))
        .unwrap_or("unknown")
        .to_string()
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

async fn share(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    if !app.allow(&client_ip(&headers)) {
        return error(StatusCode::TOO_MANY_REQUESTS, "too many shares from your address, try again in an hour");
    }
    let payload: Payload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("not an oh share payload: {e}")),
    };
    if let Err(e) = payload.check() {
        return error(StatusCode::BAD_REQUEST, format!("{e:#}"));
    }
    let payload = payload.redacted();
    let n = payload.items.len();
    let country = header(&headers, "cf-ipcountry").map(str::to_string);
    let record = json!({
        "received": store::now_rfc3339(),
        "client": payload.client,
        "country": country,
        "items": payload.items,
        "services": payload.services,
    });
    match app.store.put(&record).await {
        Ok(name) => {
            eprintln!("oh-server: stored {n} item(s) as {name} (country {})", country.as_deref().unwrap_or("-"));
            (StatusCode::OK, Json(json!({ "ok": true, "items": n }))).into_response()
        }
        Err(e) => {
            eprintln!("oh-server: store failed: {e:#}");
            error(StatusCode::SERVICE_UNAVAILABLE, "could not store the examples, try again later")
        }
    }
}

async fn healthz() -> &'static str {
    "ok"
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/v1/share", post(share))
        .route("/healthz", get(healthz))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(app)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let addr = std::env::var("OH_SERVER_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let per_hour = std::env::var("OH_SHARE_PER_HOUR").ok().and_then(|v| v.parse().ok()).unwrap_or(30);
    let store = Store::from_env()?;
    eprintln!("oh-server: listening on {addr}, storing to {}", store.describe());
    let app = Arc::new(App { store, per_hour, seen: Mutex::new(HashMap::new()) });
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;

    async fn call(app: Arc<App>, body: &str, ip: &str) -> (StatusCode, serde_json::Value) {
        use tower::ServiceExt;
        let req = Request::post("/v1/share")
            .header("content-type", "application/json")
            .header("cf-connecting-ip", ip)
            .header("cf-ipcountry", "UA")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = router(app).oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), BODY_LIMIT).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    fn app(dir: &std::path::Path, per_hour: u32) -> Arc<App> {
        Arc::new(App { store: Store::Dir(dir.to_path_buf()), per_hour, seen: Mutex::new(HashMap::new()) })
    }

    fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                if e.path().is_dir() { stack.push(e.path()) } else { out.push(e.path()) }
            }
        }
        out
    }

    #[tokio::test]
    async fn stores_redacted_items_without_ip() {
        let dir = std::env::temp_dir().join(format!("oh-server-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let body = r#"{"client":"oh/0.1.0","items":[{"text":"mail bob@x.io 2+2","outcome":"answer","service":"math","probs":{"math":0.9,"none":0.1},"services":"abc"}],"services":{"abc":{"criteria":{"math":"x"}}}}"#;
        let (s, v) = call(app(&dir, 5), body, "1.2.3.4").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["items"], 1);
        let f = files(&dir);
        assert_eq!(f.len(), 1);
        assert!(f[0].to_string_lossy().contains("shares/"));
        let saved = std::fs::read_to_string(&f[0]).unwrap();
        assert!(saved.contains("[email] 2+2") && saved.contains("\"country\":\"UA\"") && saved.contains("\"abc\""));
        assert!(!saved.contains("1.2.3.4"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn rejects_bad_payloads_and_floods() {
        let dir = std::env::temp_dir().join(format!("oh-server-test-bad-{}", std::process::id()));
        let a = app(&dir, 2);
        assert_eq!(call(a.clone(), "nope", "9.9.9.9").await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(a.clone(), r#"{"client":"x","items":[]}"#, "9.9.9.9").await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(a.clone(), r#"{"client":"x","items":[]}"#, "9.9.9.9").await.0, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(call(a, r#"{"client":"x","items":[]}"#, "8.8.8.8").await.0, StatusCode::BAD_REQUEST);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
