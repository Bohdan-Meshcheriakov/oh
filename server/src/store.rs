use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const METADATA_TOKEN: &str = "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";

static SEQ: AtomicU64 = AtomicU64::new(0);

pub enum Store {
    Gcs { bucket: String, client: reqwest::Client, token: Mutex<Option<(String, Instant)>> },
    Dir(PathBuf),
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    expires_in: u64,
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

pub fn now_rfc3339() -> String {
    let s = now().as_secs() as i64;
    let (y, m, d) = civil(s.div_euclid(86_400));
    let t = s.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", t / 3600, t % 3600 / 60, t % 60)
}

pub fn object_name() -> String {
    let n = now();
    let (y, m, d) = civil((n.as_secs() / 86_400) as i64);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("shares/{y:04}/{m:02}/{d:02}/{}-{}-{seq}.json", n.as_nanos(), std::process::id())
}

impl Store {
    pub fn from_env() -> Result<Self> {
        if let Ok(b) = std::env::var("OH_SHARE_BUCKET")
            && !b.trim().is_empty()
        {
            let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
            return Ok(Store::Gcs { bucket: b.trim().to_string(), client, token: Mutex::new(None) });
        }
        if let Ok(d) = std::env::var("OH_SHARE_DIR")
            && !d.trim().is_empty()
        {
            return Ok(Store::Dir(PathBuf::from(d.trim())));
        }
        bail!("set OH_SHARE_BUCKET (GCS bucket) or OH_SHARE_DIR (local folder) to store shares")
    }

    pub fn describe(&self) -> String {
        match self {
            Store::Gcs { bucket, .. } => format!("gs://{bucket}"),
            Store::Dir(d) => d.display().to_string(),
        }
    }

    pub async fn put(&self, record: &serde_json::Value) -> Result<String> {
        let name = object_name();
        let body = serde_json::to_vec(record)?;
        match self {
            Store::Dir(dir) => {
                let p = dir.join(&name);
                tokio::fs::create_dir_all(p.parent().unwrap_or(dir)).await?;
                tokio::fs::write(&p, body).await?;
            }
            Store::Gcs { bucket, client, token } => {
                let t = self_token(client, token).await?;
                let url = format!(
                    "https://storage.googleapis.com/upload/storage/v1/b/{bucket}/o?uploadType=media&name={}",
                    name.replace('/', "%2F")
                );
                let res = client
                    .post(url)
                    .bearer_auth(t)
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await
                    .context("upload to GCS")?;
                if !res.status().is_success() {
                    let status = res.status();
                    bail!("GCS said {status}: {}", res.text().await.unwrap_or_default());
                }
            }
        }
        Ok(name)
    }
}

async fn self_token(client: &reqwest::Client, cache: &Mutex<Option<(String, Instant)>>) -> Result<String> {
    let mut c = cache.lock().await;
    if let Some((t, until)) = c.as_ref()
        && Instant::now() < *until
    {
        return Ok(t.clone());
    }
    let res = client
        .get(METADATA_TOKEN)
        .header("Metadata-Flavor", "Google")
        .send()
        .await
        .context("GCE metadata server unreachable (not on GCP? use OH_SHARE_DIR)")?;
    if !res.status().is_success() {
        return Err(anyhow!("metadata token: {}", res.status()));
    }
    let t: Token = res.json().await?;
    let until = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(60));
    *c = Some((t.access_token.clone(), until));
    Ok(t.access_token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_dated_and_unique() {
        let a = object_name();
        let b = object_name();
        assert!(a.starts_with("shares/2") && a.ends_with(".json"));
        assert_ne!(a, b);
        assert_eq!(civil(0), (1970, 1, 1));
        assert!(now_rfc3339().ends_with('Z'));
    }
}
