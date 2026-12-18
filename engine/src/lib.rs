pub mod config;
pub mod geo;
pub mod handlers;
pub mod model;
pub mod trace;

use anyhow::{Result, anyhow};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use config::{Config, Service};
use model::Model;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_ADDR: &str = "127.0.0.1:7410";
const LOAD_RETRY_AFTER: Duration = Duration::from_secs(10);
pub const CHAT_MODEL: &str = "HuggingFaceTB/SmolLM2-360M-Instruct";
pub const CHAT_SYSTEM: &str = "Answer the question in one or two short sentences. Plain text, no lists.";
const CHAT_MAX_TOKENS: usize = 96;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SolveRequest {
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trace: bool,
    #[serde(flatten)]
    pub hints: Hints,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Hints {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exact: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Candidates {
    pub output: String,
    pub options: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SolveResponse {
    pub service: String,
    pub output: String,
    pub result: String,
    #[serde(default)]
    pub display: String,
    pub via: String,
    pub ms: u128,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<String>,
}

#[derive(Debug)]
pub enum SolveError {
    ModelUnavailable(String),
    Failed(String),
}

impl std::fmt::Display for SolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SolveError::ModelUnavailable(m) => write!(f, "model unavailable: {m}"),
            SolveError::Failed(m) => write!(f, "{m}"),
        }
    }
}

pub fn build_id() -> String {
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| format!("{}-{}", env!("CARGO_PKG_VERSION"), d.as_secs()))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn panic_msg(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

pub struct Engine {
    pub config: Config,
    build: String,
    shutdown: tokio::sync::Notify,
    loaded: Mutex<Vec<(String, Arc<Model>)>>,
    loading: Mutex<()>,
    failed: Mutex<HashMap<String, (Instant, String)>>,
    status: Mutex<Option<String>>,
    last_active: AtomicU64,
    inflight: AtomicUsize,
    max_loaded: usize,
}

impl Engine {
    pub fn new(config: Config) -> Self {
        let max_loaded = std::env::var("OH_MAX_LOADED").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
        Self {
            config,
            build: build_id(),
            shutdown: tokio::sync::Notify::new(),
            loaded: Mutex::new(Vec::new()),
            loading: Mutex::new(()),
            failed: Mutex::new(HashMap::new()),
            status: Mutex::new(None),
            last_active: AtomicU64::new(now_secs()),
            inflight: AtomicUsize::new(0),
            max_loaded,
        }
    }

    fn set_status(&self, s: Option<String>) {
        *lock(&self.status) = s;
    }

    fn cached(&self, id: &str) -> Option<Arc<Model>> {
        let mut l = lock(&self.loaded);
        let i = l.iter().position(|(k, _)| k == id)?;
        let e = l.remove(i);
        let m = e.1.clone();
        l.push(e);
        Some(m)
    }

    fn model(&self, id: &str) -> Result<Arc<Model>, SolveError> {
        if let Some(m) = self.cached(id) {
            return Ok(m);
        }
        let _g = lock(&self.loading);
        if let Some(m) = self.cached(id) {
            return Ok(m);
        }
        if let Some((at, err)) = lock(&self.failed).get(id)
            && at.elapsed() < LOAD_RETRY_AFTER
        {
            return Err(SolveError::ModelUnavailable(format!(
                "{err} (retrying in {}s)",
                (LOAD_RETRY_AFTER - at.elapsed()).as_secs() + 1
            )));
        }
        self.set_status(Some(format!("loading model {id}")));
        let progress = |s: String| self.set_status(Some(s));
        let res = std::panic::catch_unwind(AssertUnwindSafe(|| Model::load(id, &progress)));
        self.set_status(None);
        let m = match res {
            Ok(Ok(m)) => Arc::new(m),
            Ok(Err(e)) => return Err(self.load_failed(id, format!("{e:#}"))),
            Err(p) => {
                return Err(self.load_failed(id, format!("crashed while loading: {}", panic_msg(p))));
            }
        };
        lock(&self.failed).remove(id);
        let mut l = lock(&self.loaded);
        l.push((id.to_string(), m.clone()));
        while l.len() > self.max_loaded {
            l.remove(0);
        }
        Ok(m)
    }

    fn load_failed(&self, id: &str, err: String) -> SolveError {
        eprintln!("oh: load {id} failed: {err}");
        lock(&self.failed).insert(id.to_string(), (Instant::now(), err.clone()));
        SolveError::ModelUnavailable(err)
    }

    pub fn candidates(&self, svc: &Service, text: &str) -> Result<Candidates, SolveError> {
        if svc.handler.as_deref() != Some("facts") {
            return Ok(Candidates::default());
        }
        let (output, _) = self.query(svc, text)?;
        let options = handlers::facts::candidates(&output).map_err(|e| SolveError::Failed(format!("{e:#}")))?;
        Ok(Candidates { output, options })
    }

    pub fn solve(
        &self,
        svc: &Service,
        text: &str,
        hints: &Hints,
    ) -> Result<SolveResponse, SolveError> {
        let start = Instant::now();
        let handler = svc.handler.as_deref();
        trace!("service {} (handler {})", svc.name, handler.unwrap_or("none"));
        let (output, via) = self.query(svc, text)?;
        if let Some(p) = &hints.prefer {
            trace!("jev picked article {p:?}");
        }
        if hints.exact {
            trace!("jev: the topic is an abbreviation, exact titles only");
        }
        self.finish_with(svc, text, hints, output, via, start)
    }

    fn query(&self, svc: &Service, text: &str) -> Result<(String, &'static str), SolveError> {
        let handler = svc.handler.as_deref();
        let t = Instant::now();
        let fast = handlers::fast_path(handler, text).filter(|o| handlers::usable(handler, o));
        Ok(match fast {
            Some(o) => {
                trace!("rules matched: {o} ({})", trace::human(t.elapsed()));
                (o, "rule")
            }
            None => {
                trace!("rules: no match");
                let id = svc.model.as_deref().ok_or_else(|| {
                    SolveError::Failed("Couldn't read that. Try rephrasing".into())
                })?;
                let t = Instant::now();
                let m = self.model(id)?;
                trace!("query model ready ({})", trace::human(t.elapsed()));
                let t = Instant::now();
                let prompt = model::chatml(svc.system.as_deref(), &svc.examples, text);
                trace!("query model input:\n{}{}", prompt.prefix, prompt.suffix);
                let out = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    m.generate(&prompt, svc.constraint.as_ref(), svc.max_tokens)
                }))
                .map_err(|p| SolveError::Failed(format!("model crashed: {}", panic_msg(p))))?
                .map_err(|e| SolveError::Failed(format!("model could not answer: {e:#}")))?;
                trace!("query model {id} → {out} ({})", trace::human(t.elapsed()));
                (out, "model")
            }
        })
    }

    fn finish_with(
        &self,
        svc: &Service,
        text: &str,
        hints: &Hints,
        output: String,
        via: &str,
        start: Instant,
    ) -> Result<SolveResponse, SolveError> {
        let handler = svc.handler.as_deref();
        let generate = |user: &str| -> Result<String> {
            let id = svc.answer_model.as_deref().ok_or_else(|| anyhow!("no answer model configured"))?;
            let t = Instant::now();
            let m = self.model(id).map_err(|e| anyhow!("{e}"))?;
            trace!("answer model ready ({})", trace::human(t.elapsed()));
            let t = Instant::now();
            let prompt = model::chatml(svc.answer_system.as_deref(), &[], user);
            trace!("answer model input:\n{}{}", prompt.prefix, prompt.suffix);
            let out = std::panic::catch_unwind(AssertUnwindSafe(|| {
                m.generate(&prompt, None, svc.answer_max_tokens)
            }))
            .map_err(|p| anyhow!("answer model crashed: {}", panic_msg(p)))??;
            trace!(
                "answer model {id} → {:?} ({})",
                out.trim(),
                trace::human(t.elapsed())
            );
            Ok(out)
        };
        let result = handlers::finish(handler, &output, text, &generate, hints)
            .map_err(|e| SolveError::Failed(handlers::failure(handler, &e)))?;
        let display = handlers::display(handler, &output, &result);
        Ok(SolveResponse {
            service: svc.name.clone(),
            output,
            result,
            display,
            via: via.to_string(),
            ms: start.elapsed().as_millis(),
            trace: Vec::new(),
        })
    }

    pub fn chat(&self, text: &str) -> Result<SolveResponse, SolveError> {
        let start = Instant::now();
        let m = self.model(CHAT_MODEL)?;
        trace!("local model ready ({})", trace::human(start.elapsed()));
        let t = Instant::now();
        let prompt = model::chatml(Some(CHAT_SYSTEM), &[], text);
        trace!("local model input:\n{}{}", prompt.prefix, prompt.suffix);
        let out = std::panic::catch_unwind(AssertUnwindSafe(|| {
            m.generate(&prompt, None, CHAT_MAX_TOKENS)
        }))
        .map_err(|p| SolveError::Failed(format!("model crashed: {}", panic_msg(p))))?
        .map_err(|e| SolveError::Failed(format!("model could not answer: {e:#}")))?;
        let out = out.trim().to_string();
        trace!("local model {CHAT_MODEL} → {out:?} ({})", trace::human(t.elapsed()));
        Ok(SolveResponse {
            service: "chat".into(),
            output: out.clone(),
            result: out.clone(),
            display: out,
            via: "model".into(),
            ms: start.elapsed().as_millis(),
            trace: Vec::new(),
        })
    }

    fn fetch_all(&self) {
        let mut ids: Vec<&str> = Vec::new();
        for s in self.config.services.iter().filter(|s| !s.planned) {
            for id in [s.model.as_deref(), s.answer_model.as_deref()].into_iter().flatten() {
                if !ids.contains(&id) && model::cached_bytes(id).is_none() {
                    ids.push(id);
                }
            }
        }
        if ids.len() < 2 {
            return;
        }
        let progress: Mutex<std::collections::BTreeMap<String, String>> = Mutex::new(Default::default());
        let show = |id: &str, msg: String| {
            let mut p = lock(&progress);
            p.insert(id.to_string(), msg);
            let line: Vec<String> = p.iter().map(|(k, v)| format!("{k}: {v}")).collect();
            self.set_status(Some(line.join(", ")));
        };
        std::thread::scope(|sc| {
            for id in &ids {
                let show = &show;
                sc.spawn(move || {
                    if let Err(e) = model::fetch(id, &|m| show(id, m)) {
                        eprintln!("oh: download {id}: {e:#}");
                    }
                });
            }
        });
        self.set_status(None);
    }

    pub fn warm(&self) {
        self.fetch_all();
        for s in self.config.services.iter().filter(|s| !s.planned) {
            if let Some(id) = &s.answer_model {
                match self.model(id) {
                    Ok(_) => eprintln!("oh: loaded {id} for {} answers", s.name),
                    Err(e) => eprintln!("oh: warm {id}: {e}"),
                }
            }
            if let Some(id) = &s.model {
                match self.model(id) {
                    Ok(m) => {
                        let p = model::chatml(s.system.as_deref(), &s.examples, "");
                        if let Err(e) = m.prefix_cache(&p.prefix) {
                            eprintln!("oh: warm prompt for {} failed: {e:#}", s.name);
                        }
                        eprintln!("oh: loaded {id} for {}", s.name)
                    }
                    Err(e) => eprintln!("oh: warm {id}: {e}"),
                }
            }
        }
    }

    fn touch(&self) {
        self.last_active.store(now_secs(), Ordering::Relaxed);
    }

    fn idle_for(&self) -> Option<Duration> {
        if self.inflight.load(Ordering::Relaxed) > 0 || lock(&self.status).is_some() {
            return None;
        }
        Some(Duration::from_secs(now_secs().saturating_sub(self.last_active.load(Ordering::Relaxed))))
    }
}

struct ApiError(StatusCode, String, Vec<String>);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = serde_json::json!({ "error": self.1 });
        if !self.2.is_empty() {
            body["trace"] = serde_json::json!(self.2);
        }
        (self.0, Json(body)).into_response()
    }
}

async fn health(State(e): State<Arc<Engine>>) -> Json<serde_json::Value> {
    let services: Vec<_> = e
        .config
        .services
        .iter()
        .map(|s| serde_json::json!({ "name": s.name, "planned": s.planned }))
        .collect();
    let status = lock(&e.status).clone();
    Json(serde_json::json!({ "ok": true, "build": e.build, "status": status, "services": services }))
}

async fn shutdown(State(e): State<Arc<Engine>>) -> StatusCode {
    e.shutdown.notify_one();
    StatusCode::ACCEPTED
}

struct Inflight(Arc<Engine>);

impl Drop for Inflight {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::Relaxed);
        self.0.touch();
    }
}

async fn solve(
    State(e): State<Arc<Engine>>,
    Path(name): Path<String>,
    Json(req): Json<SolveRequest>,
) -> Result<Json<SolveResponse>, ApiError> {
    e.touch();
    let svc = e.config.get(&name).cloned().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            format!("unknown service {name}"),
            Vec::new(),
        )
    })?;
    if svc.planned {
        return Err(ApiError(StatusCode::CONFLICT, format!("service {name} is planned, not built yet"), Vec::new()));
    }
    run(e, req, move |e, req| e.solve(&svc, &req.text, &req.hints)).await
}

async fn chat(State(e): State<Arc<Engine>>, Json(req): Json<SolveRequest>) -> Result<Json<SolveResponse>, ApiError> {
    e.touch();
    run(e, req, |e, req| e.chat(&req.text)).await
}

async fn candidates(
    State(e): State<Arc<Engine>>,
    Path(name): Path<String>,
    Json(req): Json<SolveRequest>,
) -> Result<Json<Candidates>, ApiError> {
    e.touch();
    let svc = e.config.get(&name).cloned().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            format!("unknown service {name}"),
            Vec::new(),
        )
    })?;
    let r = tokio::task::spawn_blocking(move || e.candidates(&svc, &req.text))
        .await
        .map_err(|err| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("worker failed: {err}"),
                Vec::new(),
            )
        })?;
    r.map(Json).map_err(|err| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            err.to_string(),
            Vec::new(),
        )
    })
}

async fn run(
    e: Arc<Engine>,
    req: SolveRequest,
    f: impl FnOnce(&Engine, &SolveRequest) -> Result<SolveResponse, SolveError> + Send + 'static,
) -> Result<Json<SolveResponse>, ApiError> {
    e.inflight.fetch_add(1, Ordering::Relaxed);
    let guard = Inflight(e.clone());
    let res = tokio::task::spawn_blocking(move || {
        trace::start(req.trace);
        let r = f(&e, &req);
        let steps = trace::take();
        drop(guard);
        r.map(|mut r| {
            r.trace = steps.clone();
            r
        })
        .map_err(|err| (err, steps))
    })
    .await
    .map_err(|err| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("worker failed: {err}"),
            Vec::new(),
        )
    })?;
    match res {
        Ok(r) => Ok(Json(r)),
        Err((SolveError::ModelUnavailable(m), steps)) => Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("model unavailable: {m}"),
            steps,
        )),
        Err((SolveError::Failed(m), steps)) => {
            Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, m, steps))
        }
    }
}

pub fn router(engine: Arc<Engine>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/s/{name}", post(solve))
        .route("/chat", post(chat))
        .route("/candidates/{name}", post(candidates))
        .route("/shutdown", post(shutdown))
        .with_state(engine)
}

fn idle_limit() -> Option<Duration> {
    let min = std::env::var("OH_IDLE_MIN").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(15.0);
    (min > 0.0).then(|| Duration::from_secs_f64(min * 60.0))
}

pub async fn serve(addr: &str, config: Config) -> Result<()> {
    let engine = Arc::new(Engine::new(config));
    let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| {
        anyhow!("cannot listen on {addr}: {e} (another program on this port? set OH_ADDR to another host:port)")
    })?;
    eprintln!("oh: serving on http://{addr}");
    let w = engine.clone();
    tokio::task::spawn_blocking(move || w.warm());
    if engine.config.services.iter().any(|s| !s.planned && s.handler.as_deref() == Some("weather")) {
        tokio::task::spawn_blocking(handlers::weather::prefetch_home);
    }
    if engine.config.services.iter().any(|s| !s.planned && s.handler.as_deref() == Some("facts")) {
        tokio::task::spawn_blocking(handlers::facts::prefetch);
    }
    if engine.config.services.iter().any(|s| !s.planned && s.handler.as_deref() == Some("news")) {
        std::thread::spawn(handlers::news::keep_fresh);
    }
    if engine.config.services.iter().any(|s| !s.planned && s.handler.as_deref() == Some("convert")) {
        std::thread::spawn(handlers::convert::keep_fresh);
    }
    if let Some(limit) = idle_limit() {
        let e = engine.clone();
        tokio::spawn(async move {
            let tick = Duration::from_secs(15).min(limit);
            loop {
                tokio::time::sleep(tick).await;
                if e.idle_for().is_some_and(|d| d >= limit) {
                    eprintln!("oh: idle for {}s, exiting", limit.as_secs());
                    e.shutdown.notify_one();
                    break;
                }
            }
        });
    }
    let stop = engine.clone();
    axum::serve(listener, router(engine))
        .with_graceful_shutdown(async move { stop.shutdown.notified().await })
        .await?;
    eprintln!("oh: stopped");
    Ok(())
}
