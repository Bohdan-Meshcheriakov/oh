use crate::history::{self, Entry};
use crate::log::Trace;
use crate::ui::{self, Friendly};
use anyhow::{Result, anyhow};
use oh_share::{Item, MAX_ITEMS, Payload, redact};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

const DEFAULT_URL: &str = "https://oh.data-clerk.com/v1/share";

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
        if !all && f.is_none() && !routed_to_service(&t) {
            continue;
        }
        ids.push(t.id.clone());
        items.push(Item {
            text: redact(&t.text),
            service: t.choice.clone(),
            sure: t.prob,
            probs: t.probs.clone(),
            routed: t.routed.clone(),
            services: t.services.clone(),
            jev_model: t.jev_model.clone(),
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

fn routed_to_service(t: &Trace) -> bool {
    t.choice.as_deref().is_some_and(|c| c != "none")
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
    let route = match (&it.service, it.sure) {
        (Some(s), Some(p)) => format!("[{s} {:.0}%] ", p * 100.0),
        (Some(s), None) => format!("[{s}] "),
        _ => String::new(),
    };
    format!("{:>3}. {mark} {route}\"{}\" → {said}{fix}", i + 1, it.text)
}

pub async fn run(all: bool, dry_run: bool) -> Result<ExitCode> {
    let (ids, items) = collect(history::all()?, all);
    if items.is_empty() {
        ui::ok("Nothing new to share since the last time.");
        if !all && !collect(history::all()?, true).1.is_empty() {
            ui::note("oh share --all also offers prompts oh didn't route to a service.");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let dest = url();
    println!("oh share sends examples from your local history to the oh maintainers, to train better models.\n");
    println!("What is sent: only the {} example(s) listed below: your prompt, which service Jev picked", items.len());
    println!("and how sure it was ([service %]), what oh answered and your correction, plus the list of oh");
    if all {
        println!("services Jev chose from. With --all this includes prompts oh did NOT answer, for example what");
        println!("you typed in Claude Code: read the list before saying yes.");
    } else {
        println!("services Jev chose from. Only prompts oh routed to a service, or that you marked with oh no;");
        println!("oh share --all also offers the rest, like prompts typed in Claude Code that oh passed on.");
    }
    println!("Emails, links, phone numbers and key-like strings are replaced before sending. No name,");
    println!("account, machine info or other history.");
    println!("Where: {dest}");
    println!("Use: training and testing oh's models and a future local router; examples may end up in");
    println!("published training datasets.");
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
    let hashes: HashSet<String> = items.iter().filter_map(|i| i.services.clone()).collect();
    let count = items.len();
    let body = Payload { client: concat!("oh/", env!("CARGO_PKG_VERSION")).into(), items, services: history::services(&hashes) };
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
    ui::ok(&format!("Sent {count} example(s). Thank you, this is how oh gets better."));
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, outcome: &str, choice: &str) -> Entry {
        let mut t = Trace::new("hook", "write me a poem");
        t.id = id.into();
        t.outcome = outcome.into();
        t.choice = Some(choice.into());
        t.prob = Some(0.97);
        t.routed = Some("jev".into());
        t.probs = Some(std::collections::BTreeMap::from([(choice.to_string(), 0.97), ("other".to_string(), 0.03)]));
        Entry::Call(t)
    }

    fn entries() -> Vec<Entry> {
        let mut direct = Trace::new("ask", "2+2");
        direct.id = "5".into();
        direct.outcome = "answer".into();
        direct.choice = Some("math".into());
        direct.routed = Some("direct".into());
        vec![
            call("1", "nomatch", "none"),
            call("2", "answer", "math"),
            call("3", "answer", "weather"),
            call("4", "answer", "math"),
            Entry::Call(direct),
            call("6", "nomatch", "none"),
            Entry::Feedback(history::Feedback {
                ts: "x".into(),
                reference: "6".into(),
                verdict: "wrong".into(),
                correct_output: None,
                correct_result: None,
                note: None,
            }),
            Entry::Shared(history::Shared { ts: "x".into(), refs: vec!["4".into()] }),
        ]
    }

    #[test]
    fn default_shares_only_service_calls_and_marked() {
        let (ids, items) = collect(entries(), false);
        assert_eq!(ids, vec!["2", "3", "5", "6"]);
        assert!(items[3].wrong);
        assert!(line(0, &items[0]).contains("[math 97%]"));
    }

    #[test]
    fn all_shares_everything_unshared() {
        let (ids, items) = collect(entries(), true);
        assert_eq!(ids, vec!["1", "2", "3", "5", "6"]);
        assert_eq!(items[0].probs.as_ref().unwrap().len(), 2);
    }
}
