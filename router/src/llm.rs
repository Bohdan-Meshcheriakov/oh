use crate::{anim, daemon, ui};
use anyhow::{Result, anyhow, bail};
use oh_engine::config::config_dir;
use oh_engine::trace::human;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const INSTRUCTION: &str = "Answer in one or two short sentences. Plain text, no markdown.";
const TIMEOUT: Duration = Duration::from_secs(90);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(600);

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

pub struct Answer {
    pub text: String,
    pub by: String,
    pub grounded: bool,
}

struct Known {
    name: &'static str,
    label: &'static str,
    args: &'static [&'static str],
}

const KNOWN: &[Known] = &[
    Known {
        name: "claude",
        label: "Claude Code",
        args: &["-p", "--model", "haiku", "--effort", "low", "--tools", "", "--no-session-persistence", "--setting-sources", "", "{prompt}"],
    },
    Known {
        name: "codex",
        label: "Codex",
        args: &["exec", "--skip-git-repo-check", "-c", "model_reasoning_effort=low", "{prompt}"],
    },
    Known {
        name: "gemini",
        label: "Gemini CLI",
        args: &["-m", "gemini-flash-lite-latest", "-p", "{prompt}"],
    },
    Known {
        name: "opencode",
        label: "opencode",
        args: &["run", "{prompt}"],
    },
];

pub fn path() -> PathBuf {
    config_dir().join("llm.json")
}

pub fn saved() -> Option<Choice> {
    serde_json::from_str(&std::fs::read_to_string(path()).ok()?).ok()
}

fn save(c: &Choice) -> Result<()> {
    std::fs::create_dir_all(config_dir())?;
    let p = path();
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(c)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

pub fn describe() -> String {
    match saved() {
        Some(Choice::Cli { name, .. }) => name,
        Some(Choice::Local) => format!("private local model {}", oh_engine::CHAT_MODEL),
        None => "not set, asked the first time oh has no answer".into(),
    }
}

pub fn on_path(bin: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    let exts: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&paths)
        .any(|d| exts.iter().any(|e| d.join(format!("{bin}{e}")).is_file()))
}

fn size_bytes(s: &str) -> Option<f64> {
    let (n, unit) = s.trim().split_once(' ')?;
    let n: f64 = n.parse().ok()?;
    let m = match unit {
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => 1.0,
    };
    Some(n * m)
}

fn smallest_ollama(list: &str) -> Option<String> {
    list.lines()
        .skip(1)
        .filter_map(|l| {
            let cols: Vec<&str> = l.split("  ").map(str::trim).filter(|c| !c.is_empty()).collect();
            Some((cols.first()?.to_string(), size_bytes(cols.get(2)?)?))
        })
        .filter(|(name, _)| !name.contains("embed"))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(name, _)| name)
}

fn detect() -> Vec<(String, Choice)> {
    let mut out: Vec<(String, Choice)> = KNOWN
        .iter()
        .filter(|k| on_path(k.name))
        .map(|k| {
            let cmd = std::iter::once(k.name).chain(k.args.iter().copied()).map(String::from).collect();
            (k.label.to_string(), Choice::Cli { name: k.name.into(), cmd })
        })
        .collect();
    if on_path("ollama")
        && let Ok(o) = std::process::Command::new("ollama").arg("list").output()
        && let Some(m) = smallest_ollama(&String::from_utf8_lossy(&o.stdout))
    {
        let cmd = vec!["ollama".into(), "run".into(), m.clone(), "{prompt}".into()];
        out.push(("Ollama".to_string(), Choice::Cli { name: "ollama".into(), cmd }));
    }
    out
}

pub fn prompt(question: &str) -> String {
    format!("{INSTRUCTION}\n\nQuestion: {question}")
}

async fn run_cli(cmd: &[String], question: &str) -> Result<String> {
    complete(cmd, &prompt(question)).await
}

pub fn agent() -> Option<(String, Vec<String>)> {
    match saved()? {
        Choice::Cli { name, cmd } => Some((name, cmd)),
        Choice::Local => None,
    }
}

pub async fn complete(cmd: &[String], p: &str) -> Result<String> {
    complete_within(cmd, p, TIMEOUT).await
}

pub async fn complete_within(cmd: &[String], p: &str, limit: Duration) -> Result<String> {
    let (bin, rest) = cmd
        .split_first()
        .ok_or_else(|| anyhow!("empty command in {}", path().display()))?;
    let args: Vec<String> = rest.iter().map(|a| a.replace("{prompt}", p)).collect();
    let child = tokio::process::Command::new(bin)
        .args(&args)
        .current_dir(std::env::temp_dir())
        .env("OH_NO_HOOK", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let o = tokio::time::timeout(limit, child)
        .await
        .map_err(|_| anyhow!("{bin} did not answer within {}s", limit.as_secs()))?
        .map_err(|e| anyhow!("cannot run {bin}: {e}"))?;
    let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if !o.status.success() || text.is_empty() {
        let err = String::from_utf8_lossy(&o.stderr);
        let tail: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
        bail!("{bin} failed: {}", tail[tail.len().saturating_sub(2)..].join(" "));
    }
    Ok(text)
}

async fn ask(c: &Choice, question: &str, trace: bool, steps: &mut Vec<String>) -> Result<Answer> {
    match c {
        Choice::Cli { name, cmd } => {
            if trace {
                let shown: Vec<String> = cmd
                    .iter()
                    .map(|a| {
                        if a.is_empty() {
                            "\"\"".into()
                        } else {
                            a.clone()
                        }
                    })
                    .collect();
                steps.push(format!("fallback command: {}", shown.join(" ")));
                steps.push(format!("fallback input:\n{}", prompt(question)));
            }
            Ok(Answer { text: run_cli(cmd, question).await?, by: name.clone(), grounded: true })
        }
        Choice::Local => {
            let client = reqwest::Client::new();
            let r = daemon::chat(&client, question, LOCAL_TIMEOUT, trace, steps).await?;
            Ok(Answer { text: r.result, by: "local model".into(), grounded: false })
        }
    }
}

pub async fn answer(question: &str, interactive: bool, trace: bool, steps: &mut Vec<String>) -> Option<Result<Answer>> {
    let choice = match saved() {
        Some(c) => c,
        None if interactive => {
            ui::note("oh has no answer of its own for this one.");
            match pick().await {
                Ok(Some(c)) => c,
                Ok(None) => return None,
                Err(e) => return Some(Err(e)),
            }
        }
        None => return None,
    };
    let a = anim::Anim::start();
    let start = Instant::now();
    let r = ask(&choice, question, trace, steps).await;
    a.finish().await;
    steps.push(format!("fallback {} ({})", choice.name(), human(start.elapsed())));
    Some(r)
}

pub fn found() -> Vec<(String, Choice)> {
    detect()
}

pub fn set(c: &Choice) -> Result<()> {
    save(c)
}

pub async fn works(c: &Choice) -> Result<()> {
    match c {
        Choice::Cli { cmd, .. } => run_cli(cmd, "Reply with the word ok.").await.map(|_| ()),
        Choice::Local => Ok(()),
    }
}

fn local() -> Result<Option<Choice>> {
    save(&Choice::Local)?;
    ui::ok("oh's private local model is the fallback now. Change it with `oh config`.");
    Ok(Some(Choice::Local))
}

pub async fn pick() -> Result<Option<Choice>> {
    let found = detect();
    if found.is_empty() {
        ui::note("No AI agent found (claude, codex, gemini, ollama, opencode), so oh falls back to its private local model.");
        return local();
    }
    eprintln!("Which of your AI agents should oh fall back to when it has no answer?");
    for (i, (label, _)) in found.iter().enumerate() {
        eprintln!("  {}  {label}", i + 1);
    }
    let private = found.len() + 1;
    eprintln!("  {private}  Private: oh's local model {}", ui::dim("(less capable, but nothing leaves your computer)"));
    loop {
        let n = match ui::choose("Press a number: ", private, false, false)? {
            ui::Picked::Num(n) => n,
            ui::Picked::Default | ui::Picked::Text(_) => 1,
            ui::Picked::Cancel => return Ok(None),
        };
        if n == private {
            return local();
        }
        let (label, c) = &found[n - 1];
        let Choice::Cli { name, cmd } = c else {
            continue;
        };
        ui::note(&format!("Checking that {name} works…"));
        match run_cli(cmd, "Reply with the word ok.").await {
            Ok(_) => {
                save(c)?;
                ui::ok(&format!("{label} is oh's fallback now. Change it with `oh config`."));
                return Ok(Some(c.clone()));
            }
            Err(e) => ui::fail(&format!("{name} didn't respond ({e:#}). Sign in to it, or pick another.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_smallest_ollama_model() {
        let list = "NAME                ID              SIZE      MODIFIED\nllama3.2:3b         a80c4f17acd5    2.0 GB    3 weeks ago\nqwen2.5:0.5b        a8b0c5157701    397 MB    2 days ago\nnomic-embed-text    0a109f422b47    274 MB    1 month ago\n";
        assert_eq!(smallest_ollama(list).as_deref(), Some("qwen2.5:0.5b"));
        assert_eq!(smallest_ollama("NAME ID SIZE MODIFIED\n"), None);
    }

    #[test]
    fn choice_roundtrips_as_json() {
        let c = Choice::Cli { name: "claude".into(), cmd: vec!["claude".into(), "{prompt}".into()] };
        assert_eq!(serde_json::from_str::<Choice>(&serde_json::to_string(&c).unwrap()).unwrap(), c);
        assert_eq!(serde_json::from_str::<Choice>("{\"state\":\"local\"}").unwrap(), Choice::Local);
    }
}
