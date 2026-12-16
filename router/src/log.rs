use anyhow::Result;
use oh_engine::config::cache_dir;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Trace {
    #[serde(default)]
    pub id: String,
    pub ts: String,
    pub cmd: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prob: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probs: Option<BTreeMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jev_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip)]
    pub steps: Vec<String>,
    #[serde(skip)]
    pub total_ms: Option<u64>,
}

impl Trace {
    pub fn new(cmd: &str, text: &str) -> Self {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0).to_string();
        Self { id, ts: now_utc(), cmd: cmd.to_string(), text: text.to_string(), ..Default::default() }
    }
}

pub fn path() -> PathBuf {
    cache_dir().join("oh.log")
}

pub fn write(t: &Trace) {
    let _ = try_write(t);
}

fn try_write(t: &Trace) -> Result<()> {
    let p = path();
    std::fs::create_dir_all(cache_dir())?;
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX_BYTES) {
        std::fs::rename(&p, p.with_extension("log.1"))?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p)?;
    writeln!(f, "{}", serde_json::to_string(t)?)?;
    Ok(())
}

pub fn show(n: usize) -> Result<()> {
    let src = std::fs::read_to_string(path()).unwrap_or_default();
    let lines: Vec<&str> = src.lines().collect();
    for line in &lines[lines.len().saturating_sub(n)..] {
        let Ok(t) = serde_json::from_str::<Trace>(line) else { continue };
        let route = match (&t.choice, t.prob) {
            (Some(c), Some(p)) => format!("{c} p={p:.2}"),
            _ => "-".into(),
        };
        let timing = format!(
            "jev {} svc {}",
            t.jev_ms.map(|m| format!("{m}ms")).unwrap_or("-".into()),
            t.service_ms.map(|m| format!("{m}ms")).unwrap_or("-".into())
        );
        let tail = match (&t.result, &t.error) {
            (Some(r), _) => format!("→ {} = {r}", t.output.as_deref().unwrap_or("")),
            (_, Some(e)) => format!("✗ {e}"),
            _ => String::new(),
        };
        println!("{} {:<4} {:<8} {:<18} {:<20} {:?} {tail}", t.ts, t.cmd, t.outcome, route, timing, t.text);
    }
    eprintln!("# {}", path().display());
    Ok(())
}

pub fn now_utc() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_shape() {
        let t = now_utc();
        assert_eq!(t.len(), 20);
        assert!(t.starts_with("20"));
        assert!(t.ends_with('Z'));
    }
}
