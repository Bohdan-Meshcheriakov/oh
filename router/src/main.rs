mod anim;
mod daemon;
mod eval;
mod here;
mod history;
mod jev;
mod llm;
mod log;
mod secrets;
mod setup;
mod share;
mod ui;

use anyhow::{Result, bail};
use oh_engine::config::Config;
use clap::{Args, CommandFactory, Parser, Subcommand};
use jev::{Jev, NONE};
use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::time::Duration;

const NO_MATCH: u8 = 3;
const HOOK_MAX_CHARS: usize = 200;

#[derive(Parser)]
#[command(
    name = "oh",
    version,
    about = "Route a prompt to a tiny local service, or say it's not for us",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    #[command(flatten)]
    ask: AskArgs,
}

#[derive(Args)]
struct AskArgs {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    text: Vec<String>,
    #[arg(short = 'p', long = "print", help = "Prompt text (same as positional text)")]
    prompt: Option<String>,
    #[arg(short, long, help = "Skip Jev and call this service directly")]
    service: Option<String>,
    #[arg(long, env = "OH_MIN_PROB", default_value_t = 0.8)]
    min_prob: f64,
    #[arg(short, long)]
    verbose: bool,
    #[arg(short, long, help = "Print only the result (for scripts)")]
    result_only: bool,
    #[arg(long, help = "Debug: after the result, print which components fired and decided")]
    trace: bool,
}

#[derive(Subcommand)]
enum Cmd {
    #[command(about = "Route text via Jev and answer with a local service")]
    Ask(AskArgs),
    #[command(about = "Claude Code UserPromptSubmit hook: answer locally or pass through")]
    Hook {
        #[arg(long, env = "OH_MIN_PROB", default_value_t = 0.8)]
        min_prob: f64,
    },
    #[command(about = "Run the local service daemon (auto-started by ask/hook)")]
    Serve,
    #[command(about = "List services")]
    Services,
    #[command(about = "Store the Jev API key in the OS keychain")]
    Login {
        #[arg(long, help = "Read the key from stdin instead of a hidden prompt")]
        stdin: bool,
        #[arg(long, help = "Store without a test call to Jev")]
        no_verify: bool,
    },
    #[command(about = "Remove the Jev API key from the OS keychain")]
    Logout,
    #[command(about = "Mark the last answer as wrong, optionally with the right one: oh no 5000*1.3")]
    No { correct: Vec<String> },
    #[command(about = "Send your `oh no` examples to the oh maintainers to train better models (asks first)")]
    Share {
        #[arg(long, help = "Also send prompts oh did not route to a service, like those typed in Claude Code")]
        all: bool,
        #[arg(long, help = "Only show what would be sent")]
        dry_run: bool,
    },
    #[command(about = "Set, change or forget your location for weather: oh here [city]")]
    Here {
        city: Vec<String>,
        #[arg(long, help = "Forget the saved location; oh asks again on the next weather question")]
        forget: bool,
    },
    #[command(about = "Choose location, news language and topics, and the fallback AI")]
    Setup,
    #[command(about = "Pick the AI that answers what oh can't: claude, codex, gemini, ollama, opencode or oh's local model")]
    Llm {
        #[arg(long, help = "Forget the choice; oh asks again on the next question it can't answer")]
        forget: bool,
    },
    #[command(about = "Local Wikipedia data for facts: status, or build it from a leads file")]
    Facts {
        #[arg(long, help = "Build the index from a leads.jsonl(.zst) file")]
        build: Option<std::path::PathBuf>,
    },
    #[command(about = "Check setup: key, services, models, background process")]
    Doctor,
    #[command(about = "Show recent calls from the local log")]
    Logs {
        #[arg(short, default_value_t = 20)]
        n: usize,
    },
    #[command(about = "Measure Jev routing accuracy on labeled cases")]
    Eval {
        #[arg(long)]
        cases: Option<String>,
        #[arg(long, default_value_t = 3)]
        runs: usize,
        #[arg(long, default_value_t = 4)]
        concurrency: usize,
    },
}

fn main() -> ExitCode {
    secrets::init();
    match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt.block_on(run()),
        Err(e) => {
            ui::fail(&format!("Could not start: {e}"));
            ExitCode::FAILURE
        }
    }
}

async fn run() -> ExitCode {
    let cli = Cli::parse();
    let res = match cli.cmd {
        None => ask(cli.ask).await,
        Some(cmd) => dispatch(cmd).await,
    };
    match res {
        Ok(c) => c,
        Err(e) if e.downcast_ref::<ui::Friendly>().is_some() => {
            ui::fail(&e.to_string());
            ExitCode::FAILURE
        }
        Err(e) => {
            ui::fail(&format!("{e:#}"));
            ui::note("  details: oh logs · setup check: oh doctor");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(cmd: Cmd) -> Result<ExitCode> {
    match cmd {
        Cmd::Ask(a) => ask(a).await,
        Cmd::Hook { min_prob } => hook(min_prob).await.or(Ok(ExitCode::SUCCESS)),
        Cmd::Serve => serve().await,
        Cmd::Services => services(),
        Cmd::Doctor => doctor().await,
        Cmd::Facts { build } => facts(build),
        Cmd::Here { city, forget } => here::run(city, forget).await.map(|_| ExitCode::SUCCESS),
        Cmd::Setup => setup::run(true).await.map(|_| ExitCode::SUCCESS),
        Cmd::Llm { forget } => llm::run(forget).await.map(|_| ExitCode::SUCCESS),
        Cmd::No { correct } => no(&correct.join(" ")),
        Cmd::Share { all, dry_run } => share::run(all, dry_run).await,
        Cmd::Login { stdin, no_verify } => login(stdin, no_verify).await,
        Cmd::Logout => logout(),
        Cmd::Logs { n } => log::show(n).map(|_| ExitCode::SUCCESS),
        Cmd::Eval { cases, runs, concurrency } => eval_cmd(cases, runs, concurrency).await,
    }
}

enum Outcome {
    Answer(oh_engine::SolveResponse),
    Planned(String),
    NoMatch,
}

async fn route_and_solve(
    config: &Config,
    text: &str,
    service: Option<String>,
    min_prob: f64,
    opts: &Opts,
    trace: &mut log::Trace,
) -> Result<Outcome> {
    let facts = config
        .services
        .iter()
        .find(|s| {
            !s.planned
                && s.handler.as_deref() == Some("facts")
                && service.as_ref().is_none_or(|n| n == &s.name)
        })
        .map(|s| s.name.clone());
    let warm = facts.is_some() && daemon::health(&reqwest::Client::new()).await.is_some();
    let pick = facts.clone().filter(|_| warm).map(|f| {
        let text = text.to_string();
        let timeout = opts.jev_timeout;
        let begun = std::time::Instant::now();
        tokio::spawn(async move { disambiguate(&f, &text, timeout, begun, true).await })
    });
    let (name, prob) = match service {
        Some(s) => {
            trace.routed = Some("direct".into());
            (s, 1.0)
        }
        None => {
            let jev = Jev::from_env(opts.jev_timeout)?;
            trace.routed = Some("jev".into());
            trace.jev_model = Some(jev.model().to_string());
            trace.services = Some(history::services_seen(config));
            let start = std::time::Instant::now();
            let r = jev.route_retry(config, text, opts.jev_attempts, &|_| {}).await;
            trace.jev_ms = Some(start.elapsed().as_millis() as u64);
            let r = r?;
            trace.probs = Some(r.probs).filter(|p| !p.is_empty());
            (r.choice, r.prob)
        }
    };
    trace.choice = Some(name.clone());
    trace.prob = Some(prob);
    let is_facts = facts.as_deref() == Some(name.as_str()) && prob >= min_prob;
    let picked = match pick {
        Some(h) if is_facts => tokio::time::timeout(opts.jev_timeout, h).await.ok().and_then(|r| r.ok()),
        Some(h) => {
            h.abort();
            None
        }
        None if is_facts => Some(disambiguate(&name, text, opts.jev_timeout, std::time::Instant::now(), false).await),
        None => None,
    };
    let mut hints = oh_engine::Hints::default();
    match picked {
        Some(Ok(p)) => {
            trace.steps.extend(p.steps);
            hints.exact = p.abbreviation;
            if let Some(ranked) = p.ranked {
                let close = close_calls(&ranked);
                hints.prefer = if opts.interactive && close.len() >= 2 {
                    let title = ask_which(&close)?;
                    trace.steps.push(format!("you picked {title:?}"));
                    Some(title)
                } else {
                    ranked.into_iter().next().map(|(t, _, _)| t)
                };
            }
        }
        Some(Err(e)) => trace
            .steps
            .push(format!("jev disambiguation skipped: {e:#}")),
        None => {}
    }
    if name == NONE || prob < min_prob {
        return Ok(Outcome::NoMatch);
    }
    let Some(svc) = config.get(&name) else {
        bail!("jev picked unknown service {name}");
    };
    if svc.planned {
        return Ok(Outcome::Planned(name));
    }
    if opts.interactive
        && svc.handler.as_deref() == Some("weather")
        && oh_engine::geo::home().is_none()
        && oh_engine::handlers::weather::needs_home(text)
    {
        ui::note("First weather question: where should oh look?");
        here::pick(String::new()).await?;
    }
    let client = reqwest::Client::new();
    let r = daemon::solve(
        &client,
        &name,
        text,
        &hints,
        opts.solve_timeout,
        opts.trace,
        &mut trace.steps,
    )
    .await?;
    trace.service_ms = Some(r.ms as u64);
    trace.via = Some(r.via.clone());
    trace.output = Some(r.output.clone());
    trace.result = Some(r.result.clone());
    Ok(Outcome::Answer(r))
}

pub struct Pick {
    ranked: Option<Vec<(String, String, f64)>>,
    abbreviation: bool,
    steps: Vec<String>,
}

const ABBREVIATION_AT_LEAST: f64 = 0.6;

fn short_token(topic: &str, text: &str) -> Option<String> {
    let t = topic.trim();
    let n = t.chars().count();
    if !(2..=8).contains(&n)
        || !t.chars().all(|c| c.is_alphanumeric())
        || !t.chars().any(|c| c.is_alphabetic())
    {
        return None;
    }
    let typed = text
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| w.eq_ignore_ascii_case(t))
        .unwrap_or(t);
    Some(typed.to_string())
}

async fn is_abbreviation(jev: &Jev, text: &str, token: &str) -> Result<f64> {
    let options = vec![
        (
            "abbreviation".to_string(),
            "an abbreviation, acronym or initialism, like NATO, IPTC or FBI".to_string(),
        ),
        (
            "word".to_string(),
            "a normal word or name, possibly misspelled".to_string(),
        ),
    ];
    let state = format!("Someone asked: \"{text}\"");
    let p = jev
        .rank(
            &state,
            &format!("Is \"{token}\" an abbreviation or a word"),
            &options,
        )
        .await?;
    Ok(p.first().copied().unwrap_or(0.0))
}

async fn disambiguate(
    service: &str,
    text: &str,
    timeout: Duration,
    begun: std::time::Instant,
    parallel: bool,
) -> Result<Pick> {
    let client = reqwest::Client::new();
    let c = daemon::candidates(&client, service, text, Duration::from_secs(5)).await?;
    let found = begun.elapsed();
    let topic = oh_engine::handlers::facts::parse(&c.output)
        .map(|(t, _)| t)
        .unwrap_or_default();
    let token = short_token(&topic, text);
    if c.options.len() < 2 && token.is_none() {
        return Ok(Pick {
            ranked: None,
            abbreviation: false,
            steps: Vec::new(),
        });
    }
    let jev = Jev::from_env(timeout)?;
    let human = |d: Duration| oh_engine::trace::human(d);
    let when = if parallel {
        "in parallel with routing"
    } else {
        "after routing"
    };
    let t = std::time::Instant::now();
    let state = format!("Someone asked: \"{text}\"");
    let rank = async {
        if c.options.len() < 2 {
            return Ok(None);
        }
        jev.rank(
            &state,
            "Which Wikipedia article is the question about",
            &c.options,
        )
        .await
        .map(Some)
    };
    let abbr = async {
        match &token {
            Some(tok) => is_abbreviation(&jev, text, tok).await.map(Some),
            None => Ok(None),
        }
    };
    let (probs, abbr) = tokio::join!(rank, abbr);
    let mut steps = Vec::new();
    let abbreviation = match (abbr, &token) {
        (Ok(Some(p)), Some(tok)) => {
            steps.push(format!(
                "jev: {tok:?} is an abbreviation {:.0}% ({when}, {})",
                p * 100.0,
                human(t.elapsed())
            ));
            p >= ABBREVIATION_AT_LEAST
        }
        (Err(e), _) => {
            steps.push(format!("jev abbreviation check skipped: {e:#}"));
            false
        }
        _ => false,
    };
    let ranked = match probs? {
        Some(probs) => {
            let mut ranked: Vec<(String, String, f64)> = c
                .options
                .into_iter()
                .zip(probs)
                .map(|((t, d), p)| (t, d, p))
                .collect();
            ranked.sort_by(|a, b| b.2.total_cmp(&a.2));
            let top: Vec<String> = ranked
                .iter()
                .take(3)
                .map(|(k, _, p)| format!("{k} {:.0}%", p * 100.0))
                .collect();
            steps.push(format!(
                "jev disambiguation ({when}: {} titles for {} found in {}, ranked in {}): {}",
                ranked.len(),
                c.output,
                human(found),
                human(t.elapsed()),
                top.join(", ")
            ));
            Some(ranked).filter(|r| !r.is_empty())
        }
        None => None,
    };
    Ok(Pick {
        ranked,
        abbreviation,
        steps,
    })
}

const UNSURE_BELOW: f64 = 0.75;
const RIVAL_AT_LEAST: f64 = 0.2;
const SHOWN_AT_LEAST: f64 = 0.15;

fn close_calls(ranked: &[(String, String, f64)]) -> Vec<(String, String)> {
    match ranked {
        [a, b, ..] if a.2 < UNSURE_BELOW && b.2 >= RIVAL_AT_LEAST => ranked
            .iter()
            .take(3)
            .filter(|r| r.2 >= SHOWN_AT_LEAST)
            .map(|(t, d, _)| (t.clone(), d.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

fn ask_which(options: &[(String, String)]) -> Result<String> {
    for (i, (title, desc)) in options.iter().enumerate() {
        let hint = if title.ends_with(')') { String::new() } else { ui::dim(&format!("  {}", short(desc, 60))) };
        eprintln!("  {}  {title}{hint}", i + 1);
    }
    Ok(match ui::choose("", options.len(), false, false)? {
        ui::Picked::Num(n) => options[n - 1].0.clone(),
        ui::Picked::Cancel => std::process::exit(130),
        _ => options[0].0.clone(),
    })
}

fn outcome_label(o: &Result<Outcome>) -> &'static str {
    match o {
        Ok(Outcome::Answer(_)) => "answer",
        Ok(Outcome::Planned(_)) => "planned",
        Ok(Outcome::NoMatch) => "nomatch",
        Err(_) => "error",
    }
}

struct Opts {
    trace: bool,
    interactive: bool,
    jev_timeout: Duration,
    jev_attempts: usize,
    solve_timeout: Duration,
}

async fn traced(
    cmd: &str,
    config: &Config,
    text: &str,
    service: Option<String>,
    min_prob: f64,
    opts: &Opts,
) -> (Result<Outcome>, log::Trace) {
    let mut t = log::Trace::new(cmd, text);
    let started = std::time::Instant::now();
    let o = route_and_solve(config, text, service, min_prob, opts, &mut t).await;
    t.total_ms = Some(started.elapsed().as_millis() as u64);
    t.outcome = outcome_label(&o).to_string();
    if let Err(e) = &o {
        t.error = Some(format!("{e:#}"));
    }
    log::write(&t);
    history::record(&t);
    (o, t)
}

fn jev_timeout() -> Duration {
    let s = std::env::var("JEV_TIMEOUT_S").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(20.0);
    Duration::from_secs_f64(s.max(0.5))
}

async fn ask(a: AskArgs) -> Result<ExitCode> {
    let AskArgs { mut text, prompt, service, min_prob, mut verbose, mut result_only, mut trace } = a;
    text.retain(|w| match w.as_str() {
        "--trace" => {
            trace = true;
            false
        }
        "--verbose" => {
            verbose = true;
            false
        }
        "--result-only" => {
            result_only = true;
            false
        }
        _ => true,
    });
    let mut text = match prompt {
        Some(p) => [p].into_iter().chain(text).collect::<Vec<_>>().join(" "),
        None => text.join(" "),
    };
    if text.trim().is_empty() && !std::io::stdin().is_terminal() {
        std::io::stdin().read_to_string(&mut text)?;
    }
    let text = text.trim();
    if text.is_empty() {
        Cli::command().print_help()?;
        return Ok(ExitCode::from(2));
    }
    let config = Config::load()?;
    let opts = Opts {
        trace,
        interactive: std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        jev_timeout: jev_timeout(),
        jev_attempts: 3,
        solve_timeout: Duration::from_secs(600),
    };
    if opts.interactive && service.is_none() && !setup::done() {
        setup::run(false).await?;
    }
    let started = std::time::Instant::now();
    let a = anim::Anim::start();
    let (o, mut t) = traced("ask", &config, text, service, min_prob, &opts).await;
    a.finish().await;
    if let Ok(Outcome::Planned(name)) = &o {
        ui::note(&format!("That's a job for {name}, which isn't built yet."));
    }
    let other = match &o {
        Ok(Outcome::NoMatch | Outcome::Planned(_)) => llm::answer(text, opts.interactive, trace, &mut t.steps).await,
        _ => None,
    };
    t.total_ms = Some(started.elapsed().as_millis() as u64);
    if verbose {
        let route = match (&t.choice, t.prob, t.jev_ms) {
            (Some(c), Some(p), Some(ms)) => format!("routed to {c} (sure {:.0}%, {ms}ms)", p * 100.0),
            (Some(c), _, None) => format!("sent to {c} directly"),
            _ => "not routed".into(),
        };
        let svc = match (&t.via, t.service_ms) {
            (Some(v), Some(ms)) => format!(" · answered by {} in {ms}ms", if v == "rule" { "rules" } else { "model" }),
            _ => String::new(),
        };
        ui::note(&format!("{route}{svc}"));
    }
    if trace {
        print_trace(&t);
    }
    match o? {
        Outcome::Answer(r) => {
            println!("{}", if result_only { &r.result } else { &r.display });
            ui::copy(&r.result);
            Ok(ExitCode::SUCCESS)
        }
        Outcome::Planned(_) | Outcome::NoMatch => match other {
            Some(Ok(a)) => {
                println!("{}", a.text);
                if !result_only {
                    if a.grounded {
                        ui::note(&format!("  answered by {}", a.by));
                    } else {
                        ui::note("  answered privately by oh's local model, double-check important facts");
                    }
                }
                ui::copy(&a.text);
                Ok(ExitCode::SUCCESS)
            }
            Some(Err(e)) => {
                ui::fail(&format!("Not something oh can answer, and the fallback failed: {e:#}"));
                ui::note("  change the fallback: oh llm");
                Ok(ExitCode::from(NO_MATCH))
            }
            None => {
                ui::fail("Not something oh can answer. Ask your assistant, or pick one for oh to ask: oh llm");
                Ok(ExitCode::from(NO_MATCH))
            }
        },
    }
}

fn print_trace(t: &log::Trace) {
    let mut lines = Vec::new();
    match (&t.routed, &t.choice) {
        (Some(r), Some(c)) if r == "jev" => {
            let ms = t.jev_ms.map(|m| format!(", {}", oh_engine::trace::human(Duration::from_millis(m)))).unwrap_or_default();
            lines.push(format!("jev {} → {c} ({:.0}%{ms})", t.jev_model.as_deref().unwrap_or("?"), t.prob.unwrap_or(0.0) * 100.0));
            if let Some(p) = &t.probs {
                let mut v: Vec<_> = p.iter().collect();
                v.sort_by(|a, b| b.1.total_cmp(a.1));
                let top: Vec<String> = v.iter().take(4).map(|(k, p)| format!("{k} {:.0}%", *p * 100.0)).collect();
                lines.push(format!("jev scores: {}", top.join(", ")));
            }
        }
        (_, Some(c)) => lines.push(format!("sent to {c} directly")),
        _ => {}
    }
    lines.extend(t.steps.iter().cloned());
    if let Some(ms) = t.service_ms {
        lines.push(format!("service total {}", oh_engine::trace::human(Duration::from_millis(ms))));
    }
    if let Some(total) = t.total_ms {
        lines.push(format!("oh total {}", oh_engine::trace::human(Duration::from_millis(total))));
    }
    if let Some(e) = &t.error {
        lines.push(format!("error: {e}"));
    }
    eprintln!("{}", ui::dim("── trace"));
    for l in lines {
        let mut it = l.lines();
        if let Some(first) = it.next() {
            eprintln!("{}", ui::dim(&format!("  {first}")));
        }
        for rest in it {
            eprintln!("{}", ui::dim(&format!("  │ {rest}")));
        }
    }
}

async fn hook(min_prob: f64) -> Result<ExitCode> {
    if std::env::var_os("OH_NO_HOOK").is_some() {
        return Ok(ExitCode::SUCCESS);
    }
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let v: serde_json::Value = serde_json::from_str(&raw)?;
    let prompt = v.get("prompt").and_then(|p| p.as_str()).unwrap_or("").trim();
    if prompt.is_empty() || prompt.starts_with("!!") || prompt.starts_with('/') || prompt.chars().count() > HOOK_MAX_CHARS {
        return Ok(ExitCode::SUCCESS);
    }
    let config = Config::load()?;
    let opts = Opts {
        trace: false,
        interactive: false,
        jev_timeout: Duration::from_secs(3),
        jev_attempts: 1,
        solve_timeout: Duration::from_secs(4),
    };
    let out = traced("hook", &config, prompt, None, min_prob, &opts).await.0?;
    if let Outcome::Answer(r) = out {
        ui::copy_always(&r.result);
        let reason = r.display.clone();
        println!("{}", serde_json::json!({
            "decision": "block",
            "reason": reason,
            "hookSpecificOutput": { "hookEventName": "UserPromptSubmit", "suppressOriginalPrompt": true }
        }));
    }
    Ok(ExitCode::SUCCESS)
}

async fn serve() -> Result<ExitCode> {
    oh_engine::serve(&daemon::addr(), Config::load()?).await?;
    Ok(ExitCode::SUCCESS)
}

fn services() -> Result<ExitCode> {
    let config = Config::load()?;
    let rows: Vec<Vec<String>> = config
        .services
        .iter()
        .map(|s| {
            let status = if s.planned { "coming soon" } else { "ready" };
            vec![s.name.clone(), status.to_string(), s.summary.clone().unwrap_or_else(|| s.description.clone())]
        })
        .collect();
    ui::table(&["SERVICE", "STATUS", "WHAT IT ANSWERS"], &rows);
    Ok(ExitCode::SUCCESS)
}

fn facts_status() -> String {
    use oh_engine::handlers::facts;
    match facts::status() {
        Some((n, size)) => format!("{n} Wikipedia articles ({}) in {}", mb(size), facts::dir().display()),
        None => "downloads on first facts question".into(),
    }
}

fn facts(build: Option<std::path::PathBuf>) -> Result<ExitCode> {
    if let Some(p) = build {
        let start = std::time::Instant::now();
        ui::note(&format!("Building the facts index from {}", p.display()));
        let n = oh_engine::handlers::facts::build_from(&p)?;
        ui::ok(&format!("{n} articles indexed in {:.1}s", start.elapsed().as_secs_f64()));
    }
    ui::ok(&format!("Facts: {}", facts_status()));
    Ok(ExitCode::SUCCESS)
}

fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_048_576.0)
}

async fn doctor() -> Result<ExitCode> {
    let mut rows: Vec<(bool, String, String)> = Vec::new();
    match secrets::jev_key() {
        Some(_) => rows.push((true, "Jev key".into(), match secrets::source() {
            "keychain" => format!("saved in {}", secrets::place()),
            "env file" => "from your .env file".into(),
            _ => "from the JEV_API_KEY environment variable".into(),
        })),
        None => rows.push((false, "Jev key".into(), "missing, run `oh login`".into())),
    }
    let config = Config::load();
    match &config {
        Ok(c) => {
            let ready = c.services.iter().filter(|s| !s.planned).count();
            let from = Config::path().map(|p| p.display().to_string()).unwrap_or_else(|| "built-in".into());
            rows.push((true, "Services".into(), format!("{ready} ready, {} coming soon ({from})", c.services.len() - ready)));
            for s in c.services.iter().filter(|s| !s.planned) {
                let Some(m) = &s.model else { continue };
                let v = match oh_engine::model::cached_bytes(m) {
                    Some(b) => format!("{m}, downloaded ({})", mb(b)),
                    None => format!("{m}, downloads on first use"),
                };
                rows.push((true, format!("Model: {}", s.name), v));
            }
        }
        Err(e) => rows.push((false, "Services".into(), format!("config error: {e:#}"))),
    }
    let client = reqwest::Client::new();
    let daemon = match daemon::health(&client).await {
        Some(h) => match h.get("status").and_then(|s| s.as_str()) {
            Some(st) => format!("running on {}, {st}", daemon::addr()),
            None => format!("running on {}", daemon::addr()),
        },
        None => "not running (starts automatically when needed)".into(),
    };
    rows.push((true, "Background".into(), daemon));
    rows.push((true, "Location".into(), here::describe(&oh_engine::geo::home())));
    rows.push((true, "Fallback".into(), llm::describe()));
    rows.push((true, "News".into(), setup::describe()));
    if config.as_ref().is_ok_and(|c| c.services.iter().any(|s| !s.planned && s.handler.as_deref() == Some("facts"))) {
        rows.push((true, "Facts data".into(), facts_status()));
    }
    if let Some(p) = oh_engine::config::env_file() {
        rows.push((true, "Settings".into(), p.display().to_string()));
    }
    rows.push((true, "Logs".into(), format!("{} · {}", log::path().display(), daemon::log_path().display())));
    let w = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0);
    for (good, k, v) in &rows {
        let line = format!("{k:<w$}  {v}");
        if *good { ui::ok(&line) } else { ui::fail(&line) }
    }
    Ok(if rows.iter().all(|r| r.0) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

async fn eval_cmd(cases: Option<String>, runs: usize, concurrency: usize) -> Result<ExitCode> {
    let config = Config::load()?;
    let jev = Jev::from_env(Duration::from_secs(15))?;
    eval::run(&config, &jev, cases.as_deref(), runs.max(1), concurrency.max(1)).await?;
    Ok(ExitCode::SUCCESS)
}

async fn login(from_stdin: bool, no_verify: bool) -> Result<ExitCode> {
    let key = if from_stdin {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        rpassword::prompt_password("Paste your Jev API key: ")?
    };
    let key = key.trim();
    if key.is_empty() {
        bail!("No key entered, nothing saved.");
    }
    if !no_verify {
        let config = Config::load()?;
        Jev::new(key, Duration::from_secs(10))?
            .route(&config, "what is 2 + 2")
            .await
            .map_err(|e| anyhow::anyhow!("That key didn't work, nothing saved. {e:#}"))?;
    }
    secrets::set(key)?;
    ui::ok(&format!("Key saved in {}. You're all set.", secrets::place()));
    Ok(ExitCode::SUCCESS)
}

fn logout() -> Result<ExitCode> {
    if secrets::delete()? {
        ui::ok(&format!("Key removed from {}.", secrets::place()));
    } else {
        ui::note("No saved key found, nothing to remove.");
    }
    Ok(ExitCode::SUCCESS)
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

fn no(arg: &str) -> Result<ExitCode> {
    use oh_engine::handlers::math;
    let t = history::last_call()?;
    let arg = arg.trim();
    let is_number = !arg.is_empty() && arg.replace(',', ".").parse::<f64>().is_ok();
    let (out, res, note) = if arg.is_empty() {
        (None, None, None)
    } else if is_number {
        (None, Some(arg.replace(',', ".")), None)
    } else if let Some(e) = math::fast_path(arg).or_else(|| math::eval(arg).ok().map(|_| arg.replace(' ', ""))) {
        let r = math::eval(&e).ok();
        (Some(e), r, None)
    } else {
        (None, None, Some(arg.to_string()))
    };
    history::feedback(&t, out.clone(), res.clone(), note.clone())?;
    let said = match (t.outcome.as_str(), &t.output, &t.result) {
        ("answer", Some(o), Some(r)) => format!("{} = {r}", math::pretty(o)),
        ("nomatch", ..) => "not answered".into(),
        ("planned", ..) => format!("sent to {} (coming soon)", t.choice.as_deref().unwrap_or("?")),
        _ => "failed".into(),
    };
    ui::ok(&format!("Marked as wrong: \"{}\" → {said}", short(&t.text, 50)));
    match (&out, &res, &note) {
        (Some(o), Some(r), _) => ui::note(&format!("  correct: {} = {r}", math::pretty(o))),
        (None, Some(r), _) => ui::note(&format!("  correct answer: {r}")),
        (_, _, Some(n)) => ui::note(&format!("  note: {n}")),
        _ => ui::note("  Thanks, it'll be fixed in the next training."),
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(v: &[(&str, f64)]) -> Vec<(String, String, f64)> {
        v.iter().map(|(t, p)| (t.to_string(), String::new(), *p)).collect()
    }

    #[test]
    fn asks_only_on_close_calls() {
        let titles = |v: Vec<(String, String)>| v.into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(titles(close_calls(&r(&[("Georgia (country)", 0.73), ("Georgia (U.S. state)", 0.27)]))), vec!["Georgia (country)", "Georgia (U.S. state)"]);
        assert_eq!(titles(close_calls(&r(&[("Avatar", 0.56), ("Avatar (computing)", 0.40), ("Avatar (2009 film)", 0.03)]))), vec!["Avatar", "Avatar (computing)"]);
        assert_eq!(titles(close_calls(&r(&[("A", 0.45), ("B", 0.35), ("C", 0.18), ("D", 0.02)]))), vec!["A", "B", "C"]);
        assert!(close_calls(&r(&[("Java (programming language)", 0.90), ("Java (software platform)", 0.06)])).is_empty());
        assert!(close_calls(&r(&[("Mercury (element)", 0.60), ("Mercury (planet)", 0.10)])).is_empty());
        assert!(close_calls(&r(&[("Dracula", 1.0)])).is_empty());
    }
}
