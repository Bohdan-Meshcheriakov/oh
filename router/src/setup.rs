use crate::{here, llm, ui};
use anyhow::Result;
use oh_engine::config::config_dir;
use oh_engine::geo;
use oh_engine::handlers::news::{self, Prefs};
use std::path::PathBuf;

fn marker() -> PathBuf {
    config_dir().join("setup.done")
}

pub fn done() -> bool {
    marker().exists()
}

fn heading(s: &str) {
    eprintln!();
    eprintln!("{s}");
}

pub async fn run(all: bool) -> Result<()> {
    if !all {
        ui::note("First run: a few quick choices. Esc skips one; change them any time with `oh setup`.");
    }
    if all || geo::home().is_none() {
        heading("Location (for weather and local news)");
        here::pick(String::new()).await?;
    }
    let mut prefs = news::prefs().unwrap_or_default();
    let fresh = news::prefs().is_none();
    if all || prefs.lang.is_none() {
        heading("News language");
        let cc = tokio::task::spawn_blocking(news::home_country).await?;
        let langs = tokio::task::spawn_blocking(move || news::languages_for(&cc)).await?;
        if let Some(code) = language(langs, prefs.lang.as_deref())? {
            prefs.lang = Some(code);
            news::save_prefs(&prefs)?;
        }
    }
    if all || fresh {
        heading("News topics (shown with local and world news)");
        prefs.topics = topics(std::mem::take(&mut prefs.topics))?;
        news::save_prefs(&prefs)?;
    }
    if all || llm::saved().is_none() {
        heading("When oh has no answer");
        llm::pick().await?;
    }
    std::fs::create_dir_all(config_dir())?;
    std::fs::write(marker(), "")?;
    eprintln!();
    Ok(())
}

fn language(mut options: Vec<&'static news::Lang>, now: Option<&str>) -> Result<Option<String>> {
    loop {
        for (i, l) in options.iter().enumerate() {
            let mark = if Some(l.code) == now { ui::dim("  (now)") } else { String::new() };
            eprintln!("  {}  {}{mark}", i + 1, l.label());
        }
        match ui::choose("Press a number, or type another language: ", options.len(), false, true)? {
            ui::Picked::Num(n) => return save_lang(options[n - 1]),
            ui::Picked::Default => return save_lang(options[0]),
            ui::Picked::Cancel => return Ok(None),
            ui::Picked::Text(t) => {
                let found = news::find_langs(&t);
                if found.is_empty() {
                    if news::unsupported(&t) {
                        ui::fail(&format!("Google News has no edition in {t}, pick another."));
                    } else {
                        ui::fail(&format!("No news language matches \"{t}\"."));
                    }
                    continue;
                }
                options = found;
            }
        }
    }
}

fn save_lang(l: &news::Lang) -> Result<Option<String>> {
    ui::ok(&format!("News in {}.", l.name));
    Ok(Some(l.code.to_string()))
}

fn topics(mut list: Vec<String>) -> Result<Vec<String>> {
    if !list.is_empty() {
        ui::note(&format!("Now: {}. Type - to clear.", list.join(", ")));
    }
    ui::note("Type a topic and press Enter, as many as you like; an empty line finishes.");
    loop {
        let Some(line) = here::ask_line("Topic: ")? else { break };
        if line.is_empty() {
            break;
        }
        if line == "-" {
            list.clear();
            ui::ok("Cleared.");
            continue;
        }
        let sugg = news::suggest(&line);
        let pick = match sugg.iter().find(|s| s.eq_ignore_ascii_case(&line)) {
            Some(exact) => Some(exact.clone()),
            None if sugg.is_empty() => Some(line.clone()),
            None => {
                let mut opts = sugg;
                opts.push(line.clone());
                for (i, o) in opts.iter().enumerate() {
                    let label = if i + 1 == opts.len() { format!("\"{o}\" {}", ui::dim("as typed")) } else { o.clone() };
                    eprintln!("  {}  {label}", i + 1);
                }
                match ui::choose("Press a number: ", opts.len(), false, false)? {
                    ui::Picked::Num(n) => Some(opts[n - 1].clone()),
                    ui::Picked::Default => Some(opts[0].clone()),
                    _ => None,
                }
            }
        };
        if let Some(t) = pick {
            if !list.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                list.push(t);
            }
            ui::ok(&format!("Following: {}", list.join(", ")));
        }
    }
    Ok(list)
}

pub fn describe() -> String {
    match news::prefs() {
        Some(Prefs { lang, topics }) => {
            let l = lang.as_deref().and_then(news::lang_by_code).map(|l| l.name).unwrap_or("language of your country");
            let t = if topics.is_empty() { "no topics".to_string() } else { format!("topics: {}", topics.join(", ")) };
            format!("{l}, {t} (change: oh setup)")
        }
        None => "language of your country, no topics (set: oh setup)".into(),
    }
}
