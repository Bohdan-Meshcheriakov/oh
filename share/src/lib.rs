use anyhow::{Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

pub const MAX_ITEMS: usize = 1000;
pub const MAX_TEXT: usize = 4000;
pub const MAX_SERVICES: usize = 32;
pub const MAX_SNAPSHOT: usize = 64 * 1024;

static EMAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\w.+-]+@[\w-]+\.[\w.-]+").unwrap());
static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:https?://|www\.)\S+").unwrap());
static PHONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\+\d[\d\s().-]{7,}\d").unwrap());
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_\-]{24,}").unwrap());

pub fn redact(s: &str) -> String {
    let s = EMAIL.replace_all(s, "[email]");
    let s = URL.replace_all(&s, "[link]");
    let s = PHONE.replace_all(&s, "[phone]");
    TOKEN
        .replace_all(&s, |c: &regex::Captures| {
            let t = &c[0];
            if t.chars().any(|c| c.is_ascii_digit()) && t.chars().any(|c| c.is_ascii_alphabetic()) {
                "[secret]".to_string()
            } else {
                t.to_string()
            }
        })
        .into_owned()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Item {
    pub text: String,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub sure: Option<f64>,
    #[serde(default)]
    pub probs: Option<BTreeMap<String, f64>>,
    #[serde(default)]
    pub routed: Option<String>,
    #[serde(default)]
    pub services: Option<String>,
    #[serde(default)]
    pub jev_model: Option<String>,
    #[serde(default)]
    pub via: Option<String>,
    pub outcome: String,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub wrong: bool,
    #[serde(default)]
    pub correct_output: Option<String>,
    #[serde(default)]
    pub correct_result: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub date: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Payload {
    pub client: String,
    pub items: Vec<Item>,
    #[serde(default)]
    pub services: HashMap<String, serde_json::Value>,
}

fn short(name: &str, s: &str) -> Result<()> {
    if s.chars().count() > MAX_TEXT {
        bail!("{name} longer than {MAX_TEXT} characters");
    }
    Ok(())
}

impl Payload {
    pub fn check(&self) -> Result<()> {
        if self.items.is_empty() || self.items.len() > MAX_ITEMS {
            bail!("expected 1 to {MAX_ITEMS} items, got {}", self.items.len());
        }
        short("client", &self.client)?;
        for it in &self.items {
            for (name, v) in [
                ("text", Some(&it.text)),
                ("output", it.output.as_ref()),
                ("result", it.result.as_ref()),
                ("correct_output", it.correct_output.as_ref()),
                ("correct_result", it.correct_result.as_ref()),
                ("note", it.note.as_ref()),
            ] {
                if let Some(v) = v {
                    short(name, v)?;
                }
            }
            if it.text.trim().is_empty() {
                bail!("item without text");
            }
            if it.probs.as_ref().is_some_and(|p| p.len() > MAX_SERVICES) {
                bail!("too many probabilities in one item");
            }
        }
        if self.services.len() > MAX_SERVICES {
            bail!("too many service lists");
        }
        if self.services.values().any(|v| v.to_string().len() > MAX_SNAPSHOT) {
            bail!("service list too large");
        }
        Ok(())
    }

    pub fn redacted(mut self) -> Self {
        for it in &mut self.items {
            it.text = redact(&it.text);
            it.note = it.note.as_deref().map(redact);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_private_bits_keeps_math() {
        let s = redact("mail bob@x.io see https://a.b/c call +1 415 555 0100 key tok9f8e7d6c5b4a3f2e1d0c9b8a7 5000*1.3 12345678901");
        assert_eq!(s, "mail [email] see [link] call [phone] key [secret] 5000*1.3 12345678901");
    }

    fn item(text: &str) -> Item {
        Item { text: text.into(), outcome: "answer".into(), ..Default::default() }
    }

    #[test]
    fn checks_limits() {
        let ok = Payload { client: "oh/0.1.0".into(), items: vec![item("2+2")], services: HashMap::new() };
        assert!(ok.check().is_ok());
        assert!(Payload { items: vec![], ..ok.clone() }.check().is_err());
        assert!(Payload { items: vec![item(" ")], ..ok.clone() }.check().is_err());
        assert!(Payload { items: vec![item(&"x".repeat(MAX_TEXT + 1))], ..ok.clone() }.check().is_err());
        assert!(Payload { items: vec![item("a"); MAX_ITEMS + 1], ..ok.clone() }.check().is_err());
    }

    #[test]
    fn parses_old_and_new_items() {
        let p: Payload = serde_json::from_str(r#"{"client":"oh/0.1.0","items":[{"text":"7*6","outcome":"answer"}]}"#).unwrap();
        assert!(p.services.is_empty() && p.items[0].probs.is_none());
        let r = Payload { items: vec![item("mail bob@x.io")], ..p }.redacted();
        assert_eq!(r.items[0].text, "mail [email]");
    }
}
