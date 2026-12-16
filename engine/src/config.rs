use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::PathBuf;

const DEFAULT_SERVICES: &str = include_str!("../../services.toml");

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(rename = "service")]
    pub services: Vec<Service>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Service {
    pub name: String,
    pub description: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub planned: bool,
    pub model: Option<String>,
    pub constraint: Option<Constraint>,
    pub handler: Option<String>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: usize,
    pub system: Option<String>,
    #[serde(default)]
    pub examples: Vec<(String, String)>,
    pub answer_model: Option<String>,
    pub answer_system: Option<String>,
    #[serde(default = "default_answer_tokens")]
    pub answer_max_tokens: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Constraint {
    Regex(String),
    Lark(String),
    JsonSchema(serde_json::Value),
}

fn default_max_tokens() -> usize {
    48
}

fn default_answer_tokens() -> usize {
    64
}

impl Config {
    pub fn parse(src: &str) -> Result<Self> {
        let cfg: Config = toml::from_str(src)?;
        for s in &cfg.services {
            if s.name == "none" {
                bail!("service name 'none' is reserved");
            }
            if !s.planned && s.model.is_none() && s.handler.is_none() {
                bail!("service {} needs a model, a handler or planned = true", s.name);
            }
        }
        Ok(cfg)
    }

    pub fn path() -> Option<PathBuf> {
        if let Ok(p) = std::env::var("OH_SERVICES") {
            return Some(PathBuf::from(p));
        }
        let p = config_dir().join("services.toml");
        p.exists().then_some(p)
    }

    pub fn load() -> Result<Self> {
        match Self::path() {
            Some(p) => {
                let src = std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
                Self::parse(&src).with_context(|| format!("parse {}", p.display()))
            }
            None => Self::parse(DEFAULT_SERVICES),
        }
    }

    pub fn get(&self, name: &str) -> Option<&Service> {
        self.services.iter().find(|s| s.name == name)
    }
}

pub fn env_files() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("OH_ENV_FILE") {
        return vec![PathBuf::from(p)];
    }
    let mut v = vec![config_dir().join(".env")];
    let home_cfg = home().join(".config").join("oh").join(".env");
    if !v.contains(&home_cfg) {
        v.push(home_cfg);
    }
    v.push(PathBuf::from(".env"));
    v
}

pub fn env_file() -> Option<PathBuf> {
    env_files().into_iter().find(|p| p.exists())
}

pub fn load_env() -> Result<Option<PathBuf>> {
    let mut first = None;
    for p in env_files().into_iter().filter(|p| p.exists()) {
        for item in dotenvy::from_path_iter(&p).with_context(|| format!("load {}", p.display()))? {
            let (k, v) = item.with_context(|| format!("parse {}", p.display()))?;
            if !v.trim().is_empty() && std::env::var(&k).map(|cur| cur.trim().is_empty()).unwrap_or(true) {
                unsafe { std::env::set_var(&k, v.trim()) };
            }
        }
        first.get_or_insert(p);
    }
    Ok(first)
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("oh")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local").join("share"))
        .join("oh")
}

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache"))
        .join("oh")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses() {
        let cfg = Config::parse(DEFAULT_SERVICES).unwrap();
        let math = cfg.get("math").unwrap();
        assert!(!math.planned);
        assert!(matches!(math.constraint, Some(Constraint::Lark(_))));
        assert!(cfg.services.iter().all(|s| !s.planned));
    }

    #[test]
    fn rejects_none_name() {
        assert!(Config::parse("[[service]]\nname='none'\ndescription='x'\nplanned=true").is_err());
    }
}
