use crate::jev::Jev;
use crate::ui;
use anyhow::Result;
use oh_engine::geo::{self, Home, Index, Place};
use oh_engine::handlers::weather;
use std::io::{BufRead, Write};
use std::time::Duration;

const SHOW: usize = 8;

pub fn ask_line(q: &str) -> Result<Option<String>> {
    eprint!("{q}");
    std::io::stderr().flush()?;
    let mut s = String::new();
    if std::io::stdin().lock().read_line(&mut s)? == 0 {
        eprintln!();
        return Ok(None);
    }
    Ok(Some(s.trim().to_string()))
}

async fn index() -> Result<&'static Index> {
    if !geo::ready() {
        ui::note("Getting the GeoNames city list (one time, ~3 MB)…");
    }
    tokio::task::spawn_blocking(geo::index).await?
}

pub fn describe(h: &Option<Home>) -> String {
    match h {
        Some(Home::Set(p)) => p.label(),
        Some(Home::Declined) => "none".into(),
        None => "not set, asked on your first weather question".into(),
    }
}

pub async fn resolve(query: &str) -> Result<Option<Home>> {
    let idx = index().await?;
    let found: Vec<Place> = idx.search(query).into_iter().take(SHOW).cloned().collect();
    if found.is_empty() {
        anyhow::bail!("no city called \"{query}\" in the list (cities over 15,000 people); try a bigger city nearby");
    }
    let tz = geo::system_tz();
    let ranked = rank(query, tz.as_deref(), found).await;
    let sure = ranked.len() == 1
        || (ranked[0].1.unwrap_or(0.0) >= crate::UNSURE_BELOW && ranked[1].1.unwrap_or(1.0) < crate::RIVAL_AT_LEAST);
    if sure {
        return save(ranked[0].0.clone()).await.map(Some);
    }
    eprintln!("\"{query}\":");
    show(&ranked);
    match ui::choose("Press a number, or type another city: ", ranked.len(), true, true)? {
        ui::Picked::Default => save(ranked[0].0.clone()).await.map(Some),
        ui::Picked::Num(0) => decline(),
        ui::Picked::Num(n) => save(ranked[n - 1].0.clone()).await.map(Some),
        ui::Picked::Text(t) => pick(t).await,
        ui::Picked::Cancel => Ok(None),
    }
}

pub async fn keep(p: Place) -> Result<()> {
    save(p).await.map(|_| ())
}

pub async fn pick(initial: String) -> Result<Option<Home>> {
    let idx = index().await?;
    let tz = geo::system_tz();
    let guess = tz.as_deref().and_then(|t| idx.biggest_in_tz(t)).map(|p| p.name.clone());
    let mut query = initial.trim().to_string();
    loop {
        if query.is_empty() {
            let q = match &guess {
                Some(g) => format!("Where are you? City [{g}], or - to skip: "),
                None => "Where are you? City, or - to skip: ".into(),
            };
            let Some(line) = ask_line(&q)? else { return Ok(None) };
            query = if line.is_empty() { guess.clone().unwrap_or_default() } else { line };
            if query.is_empty() {
                continue;
            }
        }
        if query == "-" {
            return decline();
        }
        let found: Vec<Place> = idx.search(&query).into_iter().take(SHOW).cloned().collect();
        if found.is_empty() {
            ui::fail(&format!("No city called \"{query}\" in the list (cities over 15,000 people). Try a bigger city nearby."));
            query.clear();
            continue;
        }
        let ranked = rank(&query, tz.as_deref(), found).await;
        show(&ranked);
        match ui::choose("Press a number, or type another city: ", ranked.len(), true, true)? {
            ui::Picked::Default => return save(ranked[0].0.clone()).await.map(Some),
            ui::Picked::Num(0) => return decline(),
            ui::Picked::Num(n) => return save(ranked[n - 1].0.clone()).await.map(Some),
            ui::Picked::Text(t) if t == "-" => return decline(),
            ui::Picked::Text(t) => query = t,
            ui::Picked::Cancel => return Ok(None),
        }
    }
}

fn keys(found: &[Place]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in found {
        let base = p.label();
        let mut k = base.clone();
        let mut n = 2;
        while out.contains(&k) {
            k = format!("{base} #{n}");
            n += 1;
        }
        out.push(k);
    }
    out
}

async fn rank(query: &str, tz: Option<&str>, found: Vec<Place>) -> Vec<(Place, Option<f64>)> {
    if found.len() < 2 {
        return found.into_iter().map(|p| (p, None)).collect();
    }
    let options: Vec<(String, String)> = keys(&found)
        .into_iter()
        .zip(&found)
        .map(|(k, p)| (k, format!("{}: population {}, time zone {}", p.label(), p.pop, p.tz)))
        .collect();
    let mut state = format!("Someone typed where they live: \"{query}\".");
    if let Some(t) = tz {
        state.push_str(&format!(" Their computer clock is set to the {t} time zone."));
    }
    let probs = match Jev::from_env(Duration::from_secs(10)) {
        Ok(j) => j.rank(&state, "Which of these places do they most likely mean", &options).await,
        Err(e) => Err(e),
    };
    match probs {
        Ok(p) => {
            let mut v: Vec<(Place, Option<f64>)> = found.into_iter().zip(p.into_iter().map(Some)).collect();
            v.sort_by(|a, b| b.1.unwrap_or(0.0).total_cmp(&a.1.unwrap_or(0.0)));
            v
        }
        Err(e) => {
            ui::note(&format!("Sorted by population (Jev unavailable: {e:#})"));
            found.into_iter().map(|p| (p, None)).collect()
        }
    }
}

fn show(ranked: &[(Place, Option<f64>)]) {
    eprintln!("Which one?");
    let w = ranked.iter().map(|(p, _)| p.label().chars().count()).max().unwrap_or(0);
    for (i, (p, prob)) in ranked.iter().enumerate() {
        let sure = prob.map(|x| ui::dim(&format!("{:>4.0}%", x * 100.0))).unwrap_or_default();
        eprintln!("  {}  {:<w$}  {sure}", i + 1, p.label());
    }
    eprintln!("  {}", ui::dim("0  Don't save my location"));
}

async fn save(p: Place) -> Result<Home> {
    let h = Home::Set(p.clone());
    geo::save_home(&h)?;
    ui::ok(&format!("Location: {}. Change it with `oh config`.", p.label()));
    let imperial = p.imperial();
    match tokio::task::spawn_blocking(move || weather::refresh(&p, imperial)).await? {
        Ok(_) => ui::note("Forecast downloaded, answers are instant now."),
        Err(e) => ui::note(&format!("Couldn't get the forecast yet ({e:#}), will retry on the next question.")),
    }
    Ok(h)
}

fn decline() -> Result<Option<Home>> {
    geo::save_home(&Home::Declined)?;
    ui::ok("No location saved. Weather still works for named places (weather in Lviv); set one any time with `oh config`.");
    Ok(Some(Home::Declined))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> Place {
        Place {
            id: 1,
            name: name.into(),
            admin: "A".into(),
            country: "C".into(),
            cc: "CC".into(),
            lat: 0.0,
            lon: 0.0,
            pop: 1,
            tz: "UTC".into(),
        }
    }

    #[test]
    fn keys_are_unique() {
        let k = keys(&[place("X"), place("X"), place("Y")]);
        assert_eq!(k, vec!["X, A, C", "X, A, C #2", "Y, A, C"]);
    }
}
