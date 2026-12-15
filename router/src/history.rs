use crate::log::{Trace, now_utc};
use anyhow::{Result, anyhow};
use oh_engine::config::data_dir;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

const TAIL_BYTES: u64 = 256 * 1024;

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    Call(Trace),
    Feedback(Feedback),
    Shared(Shared),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Shared {
    pub ts: String,
    pub refs: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Feedback {
    pub ts: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub verdict: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correct_output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correct_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub fn path() -> PathBuf {
    data_dir().join("history.jsonl")
}

fn append(e: &Entry) -> Result<()> {
    std::fs::create_dir_all(data_dir())?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path())?;
    writeln!(f, "{}", serde_json::to_string(e)?)?;
    Ok(())
}

pub fn services_path() -> PathBuf {
    data_dir().join("routing_services.jsonl")
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ServicesSnapshot {
    pub hash: String,
    pub ts: String,
    pub snapshot: serde_json::Value,
}

fn load_services() -> Vec<ServicesSnapshot> {
    std::fs::read_to_string(services_path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub fn services_seen(config: &oh_engine::config::Config) -> String {
    let (hash, snapshot) = crate::jev::services_snapshot(config);
    if std::env::var_os("OH_NO_HISTORY").is_none() && !load_services().iter().any(|s| s.hash == hash) {
        let line = ServicesSnapshot { hash: hash.clone(), ts: now_utc(), snapshot };
        let _ = std::fs::create_dir_all(data_dir()).and_then(|_| {
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(services_path())?;
            writeln!(f, "{}", serde_json::to_string(&line).unwrap_or_default())
        });
    }
    hash
}

pub fn services(hashes: &std::collections::HashSet<String>) -> std::collections::HashMap<String, serde_json::Value> {
    load_services().into_iter().filter(|s| hashes.contains(&s.hash)).map(|s| (s.hash, s.snapshot)).collect()
}

pub fn record(t: &Trace) {
    if std::env::var_os("OH_NO_HISTORY").is_some() {
        return;
    }
    let _ = append(&Entry::Call(Trace { jev_ms: None, ..t.clone() }));
}

fn tail() -> Result<String> {
    let mut f = std::fs::File::open(path()).map_err(|_| anyhow!(crate::ui::Friendly("No history yet, ask oh something first.".into())))?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start))?;
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    if start > 0 {
        s = s.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default();
    }
    Ok(s)
}

pub fn last_call() -> Result<Trace> {
    tail()?
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
        .find_map(|e| match e {
            Entry::Call(t) => Some(t),
            _ => None,
        })
        .ok_or_else(|| anyhow!(crate::ui::Friendly("No history yet, ask oh something first.".into())))
}

pub fn all() -> Result<Vec<Entry>> {
    let s = std::fs::read_to_string(path()).map_err(|_| anyhow!(crate::ui::Friendly("No history yet, ask oh something first.".into())))?;
    Ok(s.lines().filter_map(|l| serde_json::from_str::<Entry>(l).ok()).collect())
}

pub fn shared(refs: Vec<String>) -> Result<()> {
    append(&Entry::Shared(Shared { ts: now_utc(), refs }))
}

pub fn feedback(t: &Trace, correct_output: Option<String>, correct_result: Option<String>, note: Option<String>) -> Result<()> {
    append(&Entry::Feedback(Feedback {
        ts: now_utc(),
        reference: t.id.clone(),
        verdict: "wrong".into(),
        correct_output,
        correct_result,
        note,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_roundtrip_with_kind_tag() {
        let mut t = Trace::new("ask", "5 x 5");
        t.service_ms = Some(12);
        t.jev_ms = Some(900);
        let line = serde_json::to_string(&Entry::Call(t)).unwrap();
        assert!(line.contains("\"kind\":\"call\""));
        assert!(matches!(serde_json::from_str::<Entry>(&line).unwrap(), Entry::Call(_)));
        let f = Entry::Feedback(Feedback {
            ts: "x".into(),
            reference: "1".into(),
            verdict: "wrong".into(),
            correct_output: Some("5*5".into()),
            correct_result: None,
            note: None,
        });
        let line = serde_json::to_string(&f).unwrap();
        assert!(line.contains("\"kind\":\"feedback\"") && line.contains("\"ref\":\"1\""));
    }

    #[test]
    fn old_call_lines_still_parse() {
        let old = r#"{"kind":"call","id":"1","ts":"x","cmd":"ask","text":"7*6","choice":"math","prob":1.0,"outcome":"answer"}"#;
        let Entry::Call(t) = serde_json::from_str::<Entry>(old).unwrap() else { panic!() };
        assert!(t.probs.is_none() && t.routed.is_none() && t.services.is_none());
    }
}
