use anyhow::{Result, anyhow, bail};
use oh_engine::config::cache_dir;
use oh_engine::{Candidates, Hints, SolveRequest, SolveResponse};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const START_TIMEOUT: Duration = Duration::from_secs(8);
const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

pub fn addr() -> String {
    std::env::var("OH_ADDR").unwrap_or_else(|_| oh_engine::DEFAULT_ADDR.to_string())
}

pub fn log_path() -> PathBuf {
    cache_dir().join("serve.log")
}

pub async fn health(client: &reqwest::Client) -> Option<serde_json::Value> {
    let r = client
        .get(format!("http://{}/health", addr()))
        .timeout(Duration::from_millis(300))
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.json().await.ok()
}

async fn healthy(client: &reqwest::Client) -> bool {
    health(client).await.is_some()
}

pub async fn status(client: &reqwest::Client) -> Option<String> {
    health(client).await?.get("status")?.as_str().map(str::to_string)
}

pub async fn ensure(client: &reqwest::Client) -> Result<()> {
    if let Some(h) = health(client).await {
        if h.get("build").and_then(|b| b.as_str()) == Some(oh_engine::build_id().as_str()) {
            return Ok(());
        }
        let _ = client.post(format!("http://{}/shutdown", addr())).timeout(Duration::from_secs(1)).send().await;
        let start = Instant::now();
        while healthy(client).await && start.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    spawn()?;
    let start = Instant::now();
    while start.elapsed() < START_TIMEOUT {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if healthy(client).await {
            return Ok(());
        }
    }
    bail!("oh daemon did not start within {}s.\n{}", START_TIMEOUT.as_secs(), log_tail(8))
}

fn log_tail(n: usize) -> String {
    let src = std::fs::read_to_string(log_path()).unwrap_or_default();
    let lines: Vec<&str> = src.lines().collect();
    let tail = lines[lines.len().saturating_sub(n)..].join("\n  ");
    format!("last lines of {}:\n  {tail}", log_path().display())
}

fn spawn() -> Result<()> {
    let dir = cache_dir();
    std::fs::create_dir_all(&dir)?;
    let p = log_path();
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
        std::fs::rename(&p, p.with_extension("log.1")).ok();
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(&p)?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("serve").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map_err(|e| anyhow!("cannot start oh daemon: {e}"))?;
    Ok(())
}

pub async fn candidates(client: &reqwest::Client, service: &str, text: &str, timeout: Duration) -> Result<Candidates> {
    ensure(client).await?;
    let resp = client
        .post(format!("http://{}/candidates/{service}", addr()))
        .timeout(timeout)
        .json(&SolveRequest {
            text: text.to_string(),
            trace: false,
            hints: Hints::default(),
        })
        .send()
        .await?;
    if !resp.status().is_success() {
        let v: serde_json::Value = resp.json().await.unwrap_or_default();
        bail!("{}", v.get("error").and_then(|e| e.as_str()).unwrap_or("no candidates"));
    }
    Ok(resp.json().await?)
}

#[allow(clippy::too_many_arguments)]
async fn solve_once(
    client: &reqwest::Client,
    route: &str,
    service: &str,
    text: &str,
    hints: &Hints,
    timeout: Duration,
    trace: bool,
    steps: &mut Vec<String>,
) -> Result<SolveResponse> {
    let resp = client
        .post(format!("http://{}/{route}", addr()))
        .timeout(timeout)
        .json(&SolveRequest {
            text: text.to_string(),
            trace,
            hints: hints.clone(),
        })
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        let v: serde_json::Value = resp.json().await.unwrap_or_default();
        if let Some(t) = v.get("trace").and_then(|t| t.as_array()) {
            steps.extend(t.iter().filter_map(|s| s.as_str()).map(String::from));
        }
        let msg = v.get("error").and_then(|e| e.as_str()).unwrap_or(status.as_str()).to_string();
        if status.as_u16() == 422 {
            return Err(anyhow!(crate::ui::Friendly(msg)));
        }
        bail!("{service}: {msg}");
    }
    let r: SolveResponse = resp.json().await?;
    steps.extend(r.trace.iter().cloned());
    Ok(r)
}

pub async fn solve(
    client: &reqwest::Client,
    service: &str,
    text: &str,
    hints: &Hints,
    timeout: Duration,
    trace: bool,
    steps: &mut Vec<String>,
) -> Result<SolveResponse> {
    call(
        client,
        &format!("s/{service}"),
        service,
        text,
        hints,
        timeout,
        trace,
        steps,
    )
    .await
}

pub async fn chat(
    client: &reqwest::Client,
    text: &str,
    timeout: Duration,
    trace: bool,
    steps: &mut Vec<String>,
) -> Result<SolveResponse> {
    call(
        client,
        "chat",
        "local model",
        text,
        &Hints::default(),
        timeout,
        trace,
        steps,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn call(
    client: &reqwest::Client,
    route: &str,
    service: &str,
    text: &str,
    hints: &Hints,
    timeout: Duration,
    trace: bool,
    steps: &mut Vec<String>,
) -> Result<SolveResponse> {
    ensure(client).await?;
    match solve_once(client, route, service, text, hints, timeout, trace, steps).await {
        Err(e)
            if e.downcast_ref::<reqwest::Error>()
                .is_some_and(|r| r.is_connect() || r.is_request()) =>
        {
            ensure(client).await?;
            solve_once(client, route, service, text, hints, timeout, trace, steps).await
        }
        Err(e)
            if e.downcast_ref::<reqwest::Error>()
                .is_some_and(|r| r.is_timeout()) =>
        {
            Err(anyhow!(
                "{service} did not answer within {}s (model still loading? see `oh logs`, {})",
                timeout.as_secs(),
                log_path().display()
            ))
        }
        r => r,
    }
}
