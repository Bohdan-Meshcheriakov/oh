use crate::history::{self, Entry};
use crate::log::Trace;
use crate::ui::{self, Friendly};
use anyhow::{Result, anyhow};
use regex::Regex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::Duration;

const DEFAULT_URL: &str = "https://oh.data-clerk.com/v1/share";
const MAX_ITEMS: usize = 200;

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

#[derive(Serialize)]
struct Item {
    text: String,
    service: Option<String>,
    sure: Option<f64>,
    via: Option<String>,
    outcome: String,
    output: Option<String>,
    result: Option<String>,
    wrong: bool,
    correct_output: Option<String>,
    correct_result: Option<String>,
    note: Option<String>,
    date: String,
}

#[derive(Serialize)]
struct Payload<'a> {
    client: &'a str,
    items: &'a [Item],
}

fn url() -> String {
    std::env::var("OH_SHARE_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| DEFAULT_URL.into())
}

fn collect(entries: Vec<Entry>, all: bool) -> (Vec<String>, Vec<Item>) {
    let mut calls: Vec<Trace> = Vec::new();
    let mut fb = HashMap::new();
    let mut done = HashSet::new();
    for e in entries {
        match e {
            Entry::Call(t) => calls.push(t),
            Entry::Feedback(f) => {
                fb.insert(f.reference.clone(), f);
            }
            Entry::Shared(s) => done.extend(s.refs),
        }
    }
    let mut ids = Vec::new();
    let mut items = Vec::new();
    for t in calls {
        if done.contains(&t.id) {
            continue;
        }
        let f = fb.get(&t.id);
        if f.is_none() && !(all && t.outcome == "answer") {
            continue;
        }
        ids.push(t.id.clone());
        items.push(Item {
            text: redact(&t.text),
            service: t.choice.clone(),
            sure: t.prob,
            via: t.via.clone(),
            outcome: t.outcome.clone(),
            output: t.output.clone(),
            result: t.result.clone(),
            wrong: f.is_some(),
            correct_output: f.and_then(|f| f.correct_output.clone()),
            correct_result: f.and_then(|f| f.correct_result.clone()),
            note: f.and_then(|f| f.note.as_deref().map(redact)),
            date: t.ts.chars().take(10).collect(),
        });
        if items.len() >= MAX_ITEMS {
            break;
        }
    }
    (ids, items)
}

fn line(i: usize, it: &Item) -> String {
    let said = match (&it.output, &it.result) {
        (Some(o), Some(r)) => format!("{} = {r}", oh_engine::handlers::math::pretty(o)),
        _ if it.outcome == "nomatch" => "not answered".into(),
        _ => it.outcome.clone(),
    };
    let fix = match (&it.correct_output, &it.correct_result, &it.note) {
        (Some(o), _, _) => format!("  correct: {o}"),
        (None, Some(r), _) => format!("  correct: {r}"),
        (_, _, Some(n)) => format!("  note: {n}"),
        _ => String::new(),
    };
    let mark = if it.wrong { "✗" } else { "✓" };
    format!("{:>3}. {mark} \"{}\" → {said}{fix}", i + 1, it.text)
}

pub async fn run(all: bool, dry_run: bool) -> Result<ExitCode> {
    let (ids, items) = collect(history::all()?, all);
    if items.is_empty() {
        ui::ok(if all { "Nothing new to share." } else { "Nothing new to share: no answers marked with `oh no` since the last share." });
        return Ok(ExitCode::SUCCESS);
    }
    let dest = url();
    println!("oh share sends examples from your local history to the oh maintainers, to train better models.\n");
    println!("What is sent: only the {} example(s) listed below: your prompt, which service oh picked,", items.len());
    println!("what it answered and your correction. Emails, links, phone numbers and key-like strings are");
    println!("replaced before sending. No name, account, machine info or other history.");
    println!("Where: {dest}");
    println!("Use: training and testing oh's models; examples may end up in published training datasets.");
    println!("Nothing is ever sent without this command, and each example is sent at most once.\n");
    for (i, it) in items.iter().enumerate() {
        println!("{}", line(i, it));
    }
    println!();
    if dry_run {
        ui::note("Dry run: nothing sent.");
        return Ok(ExitCode::SUCCESS);
    }
    if !std::io::stdin().is_terminal() {
        return Err(anyhow!(Friendly("oh share needs a terminal to confirm. Run it directly, or add --dry-run to just look.".into())));
    }
    print!("Send these {} example(s)? Type yes to send: ", items.len());
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if answer.trim().to_lowercase() != "yes" {
        ui::note("Nothing sent.");
        return Ok(ExitCode::SUCCESS);
    }
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
    let body = Payload { client: concat!("oh/", env!("CARGO_PKG_VERSION")), items: &items };
    let res = client.post(&dest).json(&body).send().await.map_err(|e| {
        anyhow!(Friendly(format!(
            "Couldn't reach the share server ({}). Nothing was sent, try again later.",
            if e.is_timeout() { "timed out" } else { "connection failed" }
        )))
    })?;
    if !res.status().is_success() {
        return Err(anyhow!(Friendly(format!("The share server said {}. Nothing was marked as sent, try again later.", res.status()))));
    }
    history::shared(ids)?;
    ui::ok(&format!("Sent {} example(s). Thank you, this is how oh gets better.", items.len()));
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_private_bits_keeps_math() {
        let s = redact("mail bob@x.io see https://a.b/c call +1 415 555 0100 key tok9f8e7d6c5b4a3f2e1d0c9b8a7 5000*1.3 12345678901");
        assert_eq!(s, "mail [email] see [link] call [phone] key [secret] 5000*1.3 12345678901");
    }
}
