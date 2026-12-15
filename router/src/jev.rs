use anyhow::{Result, anyhow};
use oh_engine::config::Config;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

pub const NONE: &str = "none";

#[derive(Debug, Clone)]
pub struct Route {
    pub choice: String,
    pub prob: f64,
    pub probs: BTreeMap<String, f64>,
}

const INSTRUCTIONS: &str = "Which single local service can fully answer this user request on its own";

#[derive(Debug)]
pub struct JevError {
    pub retryable: bool,
    pub msg: String,
}

impl std::fmt::Display for JevError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for JevError {}

pub struct Jev {
    timeout: Duration,
    client: reqwest::Client,
    base: String,
    key: String,
    model: String,
}

impl Jev {
    pub fn from_env(timeout: Duration) -> Result<Self> {
        let key = crate::secrets::jev_key().unwrap_or_default();
        if key.is_empty() {
            return Err(anyhow!(crate::ui::Friendly("No Jev key yet. Run `oh login` to add one.".into())));
        }
        Self::new(&key, timeout)
    }

    pub fn new(key: &str, timeout: Duration) -> Result<Self> {
        let key = key.trim().to_string();
        let base = std::env::var("JEV_BASE_URL")
            .unwrap_or_else(|_| "https://api.typesafe.ai/v1".to_string())
            .trim_end_matches('/')
            .to_string();
        let model = std::env::var("JEV_MODEL").unwrap_or_else(|_| "jev-latest".to_string());
        let client = reqwest::Client::builder().timeout(timeout).build()?;
        Ok(Self { timeout, client, base, key, model })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub async fn route(&self, config: &Config, text: &str) -> Result<Route> {
        self.route_retry(config, text, 1, &|_| {}).await
    }

    pub async fn route_retry(&self, config: &Config, text: &str, attempts: usize, on_retry: &dyn Fn(usize)) -> Result<Route> {
        let mut attempt = 1;
        loop {
            match self.route_once(config, text).await {
                Err(e) if attempt < attempts && e.retryable => {
                    on_retry(attempt);
                    tokio::time::sleep(Duration::from_millis(500 * attempt as u64)).await;
                    attempt += 1;
                }
                Err(e) => return Err(anyhow!(e)),
                Ok(r) => return Ok(r),
            }
        }
    }

    async fn route_once(&self, config: &Config, text: &str) -> Result<Route, JevError> {
        let v = self.call(&request(config, text, &self.model)).await?;
        parse(&v).map_err(|e| JevError { retryable: false, msg: format!("{e:#}") })
    }

    pub async fn rank(&self, state: &str, instructions: &str, options: &[(String, String)]) -> Result<Vec<f64>> {
        let criteria: serde_json::Map<String, Value> =
            options.iter().map(|(k, d)| (k.clone(), Value::String(d.clone()))).collect();
        let body = json!({
            "state": state,
            "model": self.model,
            "questions": { "pick": { "type": "choice", "instructions": instructions, "criteria": criteria } }
        });
        let v = self.call(&body).await.map_err(|e| anyhow!(e))?;
        let a = v.get("answers").and_then(|a| a.get("pick")).ok_or_else(|| anyhow!("jev: no answers.pick in {v}"))?;
        let choice = a.get("choice").and_then(Value::as_str);
        let probs = a.get("probabilities");
        Ok(options
            .iter()
            .map(|(k, _)| {
                probs
                    .and_then(|p| p.get(k))
                    .and_then(Value::as_f64)
                    .unwrap_or(if choice == Some(k.as_str()) && probs.is_none() { 1.0 } else { 0.0 })
            })
            .collect())
    }

    async fn call(&self, body: &Value) -> Result<Value, JevError> {
        let resp = self
            .client
            .post(format!("{}/systemone", self.base))
            .bearer_auth(&self.key)
            .json(body)
            .send()
            .await
            .map_err(|e| self.net_error(e))?;
        let status = resp.status();
        let v: Value = resp.json().await.map_err(|e| self.net_error(e))?;
        let fail = |retryable: bool, msg: String| JevError { retryable, msg };
        match status.as_u16() {
            200..=299 => Ok(v),
            401 | 403 => Err(fail(false, format!("Jev rejected the API key ({status}). Run `oh login` with a valid key"))),
            429 => Err(fail(true, "Jev rate limit hit (429), try again in a moment".into())),
            500..=599 => Err(fail(true, format!("Jev server error ({status}): {v}"))),
            _ => Err(fail(false, format!("Jev error ({status}): {v}"))),
        }
    }

    fn net_error(&self, e: reqwest::Error) -> JevError {
        if e.is_timeout() {
            JevError {
                retryable: true,
                msg: format!("Jev did not answer within {:.0}s (raise JEV_TIMEOUT_S, or try again)", self.timeout.as_secs_f64()),
            }
        } else if e.is_connect() {
            JevError { retryable: true, msg: format!("cannot reach Jev at {} (offline?): {e}", self.base) }
        } else {
            JevError { retryable: true, msg: format!("Jev request failed: {e}") }
        }
    }
}

fn criteria(config: &Config) -> serde_json::Map<String, Value> {
    let mut criteria = serde_json::Map::new();
    for s in &config.services {
        criteria.insert(s.name.clone(), Value::String(s.description.clone()));
    }
    criteria.insert(
        NONE.to_string(),
        Value::String("None of these: needs a general assistant, coding help, explanation or anything else".into()),
    );
    criteria
}

pub fn services_snapshot(config: &Config) -> (String, Value) {
    let snap = json!({ "instructions": INSTRUCTIONS, "criteria": criteria(config) });
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in snap.to_string().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    (format!("{h:016x}"), snap)
}

pub fn request(config: &Config, text: &str, model: &str) -> Value {
    json!({
        "state": text,
        "model": model,
        "questions": {
            "service": {
                "type": "choice",
                "instructions": INSTRUCTIONS,
                "criteria": criteria(config),
            }
        }
    })
}

pub fn parse(v: &Value) -> Result<Route> {
    let a = v
        .get("answers")
        .and_then(|a| a.get("service"))
        .ok_or_else(|| anyhow!("jev: no answers.service in {v}"))?;
    let choice = a
        .get("choice")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("jev: no choice in {a}"))?
        .to_string();
    let prob = a
        .get("probabilities")
        .and_then(|p| p.get(&choice))
        .and_then(Value::as_f64)
        .or_else(|| a.get("confidence").and_then(Value::as_f64))
        .unwrap_or(0.0);
    let probs = a
        .get("probabilities")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect())
        .unwrap_or_default();
    Ok(Route { choice, prob, probs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_probabilities() {
        let v = json!({"answers": {"service": {"choice": "math", "probabilities": {"math": 0.93, "none": 0.07}}}});
        let r = parse(&v).unwrap();
        assert_eq!(r.choice, "math");
        assert!((r.prob - 0.93).abs() < 1e-9);
        assert_eq!(r.probs.len(), 2);
        assert!((r.probs["none"] - 0.07).abs() < 1e-9);
    }

    #[test]
    fn snapshot_hash_tracks_service_descriptions() {
        let mut cfg = Config::load().unwrap();
        let (a, snap) = services_snapshot(&cfg);
        assert_eq!(a, services_snapshot(&cfg).0);
        assert!(snap["criteria"].get(NONE).is_some());
        cfg.services[0].description.push('!');
        assert_ne!(a, services_snapshot(&cfg).0);
    }

    #[test]
    fn falls_back_to_confidence() {
        let v = json!({"answers": {"service": {"choice": "none", "confidence": 0.6}}});
        assert!((parse(&v).unwrap().prob - 0.6).abs() < 1e-9);
    }

    #[test]
    fn request_lists_all_services_plus_none() {
        let cfg = Config::load().unwrap();
        let r = request(&cfg, "hi", "jev-latest");
        let c = r["questions"]["service"]["criteria"].as_object().unwrap();
        assert_eq!(c.len(), cfg.services.len() + 1);
        assert!(c.contains_key(NONE));
    }
}
