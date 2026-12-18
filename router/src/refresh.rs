use crate::llm;
use anyhow::{Result, anyhow};
use oh_engine::config::{Config, cache_dir};
use oh_engine::handlers::{convert, news, weather};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RATES_EVERY: u64 = 6 * 3600;
const LOCK_STALE: u64 = 30 * 60;
const SUMMARY_LIMIT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Status {
    pub at: u64,
    pub ok: bool,
    pub steps: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn status_path() -> PathBuf {
    cache_dir().join("refresh.json")
}

fn lock_path() -> PathBuf {
    cache_dir().join("refresh.lock")
}

pub fn last() -> Option<Status> {
    serde_json::from_str(&std::fs::read_to_string(status_path()).ok()?).ok()
}

struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn lock() -> Option<Lock> {
    let p = lock_path();
    let _ = std::fs::create_dir_all(cache_dir());
    let stale = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .is_some_and(|t| now().saturating_sub(t) > LOCK_STALE);
    if stale {
        let _ = std::fs::remove_file(&p);
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&p).ok()?;
    use std::io::Write;
    let _ = write!(f, "{}", now());
    Some(Lock(p))
}

fn uses(config: &Option<Config>, handler: &str) -> bool {
    config
        .as_ref()
        .is_none_or(|c| c.services.iter().any(|s| !s.planned && s.handler.as_deref() == Some(handler)))
}

pub async fn run(force: bool) -> Result<ExitCode> {
    let Some(_lock) = lock() else {
        println!("oh refresh: another refresh is running");
        return Ok(ExitCode::SUCCESS);
    };
    let config = Config::load().ok();
    let mut steps = Vec::new();
    let mut ok = true;
    if uses(&config, "convert") {
        let due = force || convert::load().is_none_or(|r| now().saturating_sub(r.at) >= RATES_EVERY);
        if due {
            match tokio::task::spawn_blocking(convert::refresh).await? {
                Ok(r) => steps.push(format!("rates: {} currencies from {}", r.rates.len(), r.source)),
                Err(e) => {
                    ok = false;
                    steps.push(format!("rates failed: {e:#}"));
                }
            }
        } else {
            steps.push("rates: fresh".into());
        }
    }
    if uses(&config, "weather") && oh_engine::geo::home_place().is_some() {
        tokio::task::spawn_blocking(weather::prefetch_home).await?;
        steps.push("weather: checked".into());
    }
    if uses(&config, "news") {
        let due = force || tokio::task::spawn_blocking(news::digest_due).await?;
        if due && llm::agent().is_none() {
            let (_, m) = tokio::task::spawn_blocking(news::material).await?;
            steps.push(format!("news: {} sections refreshed, headlines only (no AI agent as fallback)", m.len()));
        } else if due {
            match summarize().await {
                Ok(s) => steps.push(s),
                Err(e) => {
                    ok = false;
                    steps.push(format!("news failed: {e:#}"));
                }
            }
        } else {
            steps.push("news: summaries fresh".into());
        }
    }
    let st = Status { at: now(), ok, steps };
    let _ = std::fs::write(status_path(), serde_json::to_string(&st)?);
    println!("oh refresh {}: {}", if ok { "ok" } else { "partly failed" }, st.steps.join("; "));
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn prompt(lang: &str, material: &[news::Material]) -> String {
    let lang_name = news::lang_by_code(lang).map(|l| l.name).unwrap_or("English");
    let mut s = format!(
        "You write a short news digest in {lang_name}. Each story below lists headlines about it from one or more outlets. \
         For every story write one or two plain sentences saying what happened, using only facts stated in its headlines. \
         No speculation, no opinions, no markdown, no source names. If headlines conflict, say what each side reports. \
         Map a story to an empty string when it is not news: listings, statistics or tracking pages, ads, quizzes, or an opinion title with no event in it.\n\
         Reply with only a JSON object mapping each story id to its summary, like {{\"S1\": \"...\", \"S2\": \"...\"}}.\n\n"
    );
    let mut n = 0;
    for m in material {
        s.push_str(&format!("Section: {}\n", m.label));
        for it in &m.stories {
            n += 1;
            s.push_str(&format!("S{n}\n- {}: {}\n", it.source, it.title));
            for r in it.related.iter().take(4) {
                s.push_str(&format!("- {}: {}\n", r.source, r.title));
            }
        }
        s.push('\n');
    }
    s
}

async fn summarize() -> Result<String> {
    let (name, cmd) = llm::agent().ok_or_else(|| anyhow!("no AI agent set as fallback"))?;
    let (lang, material) = tokio::task::spawn_blocking(news::material).await?;
    if material.is_empty() {
        return Err(anyhow!("no headlines to summarize"));
    }
    let p = prompt(&lang, &material);
    let out = llm::complete_within(&cmd, &p, SUMMARY_LIMIT).await?;
    let (a, b) = (out.find('{'), out.rfind('}'));
    let (Some(a), Some(b)) = (a, b) else {
        return Err(anyhow!("{name} gave no JSON"));
    };
    let map: HashMap<String, String> = serde_json::from_str(&out[a..=b]).map_err(|e| anyhow!("{name} gave bad JSON: {e}"))?;
    let mut n = 0;
    let mut done = 0;
    let sections: Vec<news::DigestSection> = material
        .iter()
        .map(|m| news::DigestSection {
            key: m.key.clone(),
            label: m.label.clone(),
            stories: m
                .stories
                .iter()
                .filter_map(|it| {
                    n += 1;
                    let summary = map.get(&format!("S{n}"))?.trim().to_string();
                    if summary.is_empty() {
                        return None;
                    }
                    done += 1;
                    Some(news::Story { summary, links: news::links(it, 2) })
                })
                .collect(),
        })
        .collect();
    if done == 0 {
        return Err(anyhow!("{name} summarized nothing"));
    }
    news::save_digest(&news::Digest { at: now(), by: name.clone(), lang, sections })?;
    Ok(format!("news: {done} of {n} stories summarized by {name}"))
}

pub fn describe() -> String {
    match last() {
        Some(s) => {
            let age = now().saturating_sub(s.at);
            let ago = if age < 3600 { format!("{} min ago", (age / 60).max(1)) } else { format!("{} h ago", age / 3600) };
            format!("{ago}, {}", if s.ok { "ok".to_string() } else { format!("failed: {}", s.steps.join("; ")) })
        }
        None => "never".into(),
    }
}
