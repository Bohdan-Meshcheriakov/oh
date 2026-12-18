use crate::config::config_dir;
use crate::geo::Home;
use crate::handlers::news::Prefs;
use crate::util::write_atomic;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Once;

const SECTION: &str = "[saved]";
const NOTE: &str = "# Worked out by oh from the settings above when you save. Change those, not this part.";
const OLD: [&str; 4] = ["location.json", "news.json", "llm.json", "setup.done"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Choice {
    Cli { name: String, cmd: Vec<String> },
    Local,
}

impl Choice {
    pub fn name(&self) -> &str {
        match self {
            Choice::Cli { name, .. } => name,
            Choice::Local => "local model",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<Home>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub news: Option<Prefs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Choice>,
}

#[derive(Serialize, Deserialize)]
struct Doc {
    #[serde(default)]
    saved: Saved,
}

pub fn path() -> PathBuf {
    config_dir().join("config.toml")
}

fn split(text: &str) -> (&str, Option<&str>) {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let l = line.trim();
        if l == SECTION || l.starts_with("[saved.") || l.starts_with("[[saved.") {
            return (&text[..at], Some(&text[at..]));
        }
        at += line.len();
    }
    (text, None)
}

pub fn user_part(text: &str) -> &str {
    let head = split(text).0.trim_end();
    head.strip_suffix(NOTE).unwrap_or(head).trim_end()
}

pub fn parse(text: &str) -> Saved {
    split(text)
        .1
        .and_then(|t| toml::from_str::<Doc>(t).ok())
        .map(|d| d.saved)
        .unwrap_or_default()
}

pub fn compose(user: &str, s: &Saved) -> String {
    let section = toml::to_string(&Doc { saved: s.clone() }).unwrap_or_else(|_| format!("{SECTION}\n"));
    let user = user_part(user);
    if user.is_empty() {
        format!("{NOTE}\n{section}")
    } else {
        format!("{user}\n\n{NOTE}\n{section}")
    }
}

fn read() -> String {
    std::fs::read_to_string(path()).unwrap_or_default()
}

pub fn load() -> Saved {
    migrate();
    parse(&read())
}

pub fn update(f: impl FnOnce(&mut Saved)) -> Result<()> {
    migrate();
    let text = read();
    let mut s = parse(&text);
    f(&mut s);
    write_atomic(&path(), compose(&text, &s))
}

pub fn write_user(user: &str, s: &Saved) -> Result<()> {
    write_atomic(&path(), compose(user, s))
}

fn migrate() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if let Err(e) = migrate_old() {
            eprintln!("oh: moving old settings into {}: {e:#}", path().display());
        }
    });
}

fn migrate_old() -> Result<()> {
    let dir = config_dir();
    if !OLD.iter().any(|f| dir.join(f).exists()) {
        return Ok(());
    }
    let text = read();
    if split(&text).1.is_none() {
        let json = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
        let s = Saved {
            done: dir.join("setup.done").exists(),
            home: json("location.json").and_then(|j| serde_json::from_str(&j).ok()),
            news: json("news.json").and_then(|j| serde_json::from_str(&j).ok()),
            fallback: json("llm.json").and_then(|j| serde_json::from_str(&j).ok()),
        };
        write_atomic(&path(), compose(&text, &s))?;
    }
    for f in OLD {
        match std::fs::remove_file(dir.join(f)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::Place;
    use crate::handlers::topics::Topic;

    fn sample() -> Saved {
        Saved {
            done: true,
            home: Some(Home::Set(Place {
                id: 1806776,
                name: "Huizhou".into(),
                admin: "Guangdong".into(),
                country: "China".into(),
                cc: "CN".into(),
                lat: 23.11147,
                lon: 114.41523,
                pop: 2900113,
                tz: "Asia/Shanghai".into(),
            })),
            news: Some(Prefs {
                lang: Some("en".into()),
                topics: vec![
                    Topic { name: "Chess".into(), id: Some("wd:Q718".into()), query: None, place: false },
                    Topic { name: "Kyiv".into(), id: None, query: Some("Kyiv".into()), place: true },
                ],
            }),
            fallback: Some(Choice::Cli { name: "claude".into(), cmd: vec!["claude".into(), "-p".into(), "".into()] }),
        }
    }

    #[test]
    fn round_trip_keeps_user_part() {
        let user = "# top\nlocation = \"Huizhou\"\nbackground = true\n";
        let text = compose(user, &sample());
        assert_eq!(parse(&text), sample());
        assert_eq!(user_part(&text), user.trim_end());
        assert_eq!(compose(&text, &sample()), text);
        assert!(toml::from_str::<toml::Table>(&text).is_ok());
    }

    #[test]
    fn local_and_declined() {
        let s = Saved { done: false, home: Some(Home::Declined), news: Some(Prefs::default()), fallback: Some(Choice::Local) };
        let t = compose("", &s);
        assert_eq!(parse(&t), s, "{t}");
        assert_eq!(parse("location = \"x\"\n"), Saved::default());
    }

    #[test]
    fn broken_user_part_keeps_saved() {
        let text = compose("location = \"unclosed\nfoo = [", &sample());
        assert_eq!(parse(&text), sample());
    }
}
