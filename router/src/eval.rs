use crate::jev::{Jev, NONE, Route};
use anyhow::{Result, bail};
use oh_engine::config::Config;
use futures::StreamExt;
use std::collections::BTreeMap;
use std::time::Instant;

const DEFAULT_CASES: &str = include_str!("../eval/cases.tsv");
const THRESHOLDS: [f64; 7] = [0.0, 0.5, 0.6, 0.7, 0.8, 0.9, 0.95];

struct Case {
    prompt: String,
    expected: String,
}

struct Run {
    case: usize,
    route: Option<Route>,
    ms: u128,
}

fn parse_cases(src: &str, config: &Config) -> Result<Vec<Case>> {
    let mut out = Vec::new();
    for (i, line) in src.lines().enumerate() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((prompt, expected)) = line.rsplit_once('\t') else {
            bail!("cases line {}: expected <prompt>\\t<service>", i + 1);
        };
        if expected != NONE && config.get(expected).is_none() {
            bail!("cases line {}: unknown service {expected}", i + 1);
        }
        out.push(Case { prompt: prompt.to_string(), expected: expected.to_string() });
    }
    Ok(out)
}

fn decide(r: &Option<Route>, t: f64) -> &str {
    match r {
        Some(r) if r.choice != NONE && r.prob >= t => &r.choice,
        _ => NONE,
    }
}

fn pct(a: usize, b: usize) -> String {
    if b == 0 { "-".into() } else { format!("{:.0}%", 100.0 * a as f64 / b as f64) }
}

pub async fn run(config: &Config, jev: &Jev, cases_path: Option<&str>, runs: usize, concurrency: usize) -> Result<()> {
    let src = match cases_path {
        Some(p) => std::fs::read_to_string(p)?,
        None => DEFAULT_CASES.to_string(),
    };
    let cases = parse_cases(&src, config)?;
    let jobs: Vec<usize> = (0..runs).flat_map(|_| 0..cases.len()).collect();
    eprintln!("oh eval: {} cases x {runs} runs = {} jev calls", cases.len(), jobs.len());
    let results: Vec<Run> = futures::stream::iter(jobs)
        .map(|i| {
            let prompt = cases[i].prompt.clone();
            async move {
                let start = Instant::now();
                let route = jev.route(config, &prompt).await;
                if let Err(e) = &route {
                    eprintln!("  jev error: {e:#}");
                }
                Run { case: i, route: route.ok(), ms: start.elapsed().as_millis() }
            }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let raw_ok = results.iter().filter(|r| r.route.as_ref().map(|x| x.choice.as_str()) == Some(&cases[r.case].expected)).count();
    let errors = results.iter().filter(|r| r.route.is_none()).count();
    println!("\nraw choice accuracy: {} ({raw_ok}/{}), errors: {errors}", pct(raw_ok, results.len()), results.len());

    let mut per: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut confusion: BTreeMap<(String, String), usize> = BTreeMap::new();
    let (mut p_ok, mut n_ok, mut p_bad, mut n_bad) = (0.0, 0, 0.0, 0);
    for r in &results {
        let exp = cases[r.case].expected.as_str();
        let e = per.entry(exp).or_default();
        e.1 += 1;
        let Some(route) = &r.route else { continue };
        if route.choice == exp {
            e.0 += 1;
            p_ok += route.prob;
            n_ok += 1;
        } else {
            p_bad += route.prob;
            n_bad += 1;
            *confusion.entry((exp.to_string(), route.choice.clone())).or_default() += 1;
        }
    }
    println!("\nper expected service:");
    for (k, (ok, n)) in &per {
        println!("  {k:<14} {:>5}  ({ok}/{n})", pct(*ok, *n));
    }
    if !confusion.is_empty() {
        let mut c: Vec<_> = confusion.into_iter().collect();
        c.sort_by(|a, b| b.1.cmp(&a.1));
        println!("\nconfusions (expected -> got):");
        for ((e, g), n) in c {
            println!("  {e} -> {g}: {n}");
        }
    }
    println!(
        "\navg prob: right {:.2}, wrong {:.2}",
        if n_ok > 0 { p_ok / n_ok as f64 } else { 0.0 },
        if n_bad > 0 { p_bad / n_bad as f64 } else { 0.0 }
    );

    let mut by_case: Vec<Vec<&str>> = vec![Vec::new(); cases.len()];
    for r in &results {
        by_case[r.case].push(r.route.as_ref().map(|x| x.choice.as_str()).unwrap_or("ERR"));
    }
    let consistent = by_case.iter().filter(|v| v.windows(2).all(|w| w[0] == w[1])).count();
    println!("consistency (same choice every run): {} ({consistent}/{})", pct(consistent, cases.len()), cases.len());

    let mut ms: Vec<u128> = results.iter().map(|r| r.ms).collect();
    ms.sort();
    if !ms.is_empty() {
        println!("latency: p50 {}ms, p95 {}ms", ms[ms.len() / 2], ms[(ms.len() * 95 / 100).min(ms.len() - 1)]);
    }

    println!("\nthreshold sweep (decision = choice if prob >= t else none):");
    println!("  {:>5} {:>6} {:>16} {:>8}", "t", "acc", "wrong intercepts", "missed");
    let mut best: Option<(f64, usize)> = None;
    for t in THRESHOLDS {
        let (mut ok, mut wrong, mut missed) = (0, 0, 0);
        for r in &results {
            let exp = cases[r.case].expected.as_str();
            let d = decide(&r.route, t);
            if d == exp {
                ok += 1;
            } else if d != NONE {
                wrong += 1;
            } else {
                missed += 1;
            }
        }
        println!("  {t:>5.2} {:>6} {wrong:>16} {missed:>8}", pct(ok, results.len()));
        if wrong == 0 && best.is_none_or(|(_, b)| ok > b) {
            best = Some((t, ok));
        }
    }
    match best {
        Some((t, _)) => println!("suggested OH_MIN_PROB={t} (best accuracy with zero wrong intercepts)"),
        None => println!("no threshold reaches zero wrong intercepts"),
    }

    let failing: Vec<_> = by_case
        .iter()
        .enumerate()
        .filter(|(i, v)| v.iter().any(|c| *c != cases[*i].expected))
        .collect();
    if !failing.is_empty() {
        println!("\nfailing cases:");
        for (i, v) in failing {
            println!("  [{}] {:?} -> {}", cases[i].expected, cases[i].prompt, v.join(","));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_cases_valid() {
        let cfg = Config::load().unwrap();
        let cases = parse_cases(DEFAULT_CASES, &cfg).unwrap();
        assert!(cases.len() >= 50);
        for s in &cfg.services {
            assert!(cases.iter().any(|c| c.expected == s.name), "no case for {}", s.name);
        }
    }
}
