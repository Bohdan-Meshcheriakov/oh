use crate::jev::Jev;
use crate::{here, llm, ui};
use anyhow::{Result, bail};
use oh_engine::settings as store;
use oh_engine::geo::{self, Home, Place};
use oh_engine::handlers::news::{self, Prefs};
use oh_engine::handlers::topics::{self, Topic};
use serde::Deserialize;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn done() -> bool {
    store::load().done
}

pub fn path() -> PathBuf {
    store::path()
}

const ERR: &str = "# ! ";

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct File {
    location: Option<String>,
    news_language: Option<String>,
    topics: Option<Vec<String>>,
    fallback: Option<String>,
    background: Option<bool>,
    #[serde(skip)]
    sorted: Option<Vec<Topic>>,
}

struct State {
    home: Option<Home>,
    guess: Option<Place>,
    prefs: Prefs,
    lang: &'static news::Lang,
    suggested: Vec<&'static news::Lang>,
    country: Option<String>,
    agents: Vec<(String, llm::Choice)>,
    fallback: String,
    background: bool,
}

impl State {
    async fn load() -> Result<State> {
        let home = geo::home();
        let guess = match &home {
            Some(Home::Set(_)) => None,
            _ => tokio::task::spawn_blocking(|| {
                let tz = geo::system_tz()?;
                geo::index().ok()?.biggest_in_tz(&tz).cloned()
            })
            .await?,
        };
        let place = match &home {
            Some(Home::Set(p)) => Some(p.clone()),
            _ => guess.clone(),
        };
        let cc = place.as_ref().map(|p| p.cc.clone()).unwrap_or_else(|| "US".into());
        let suggested = tokio::task::spawn_blocking(move || news::languages_for(&cc)).await?;
        let prefs = news::prefs().unwrap_or_default();
        let lang = prefs
            .lang
            .as_deref()
            .and_then(news::lang_by_code)
            .or(suggested.first().copied())
            .or(news::lang_by_code("en"))
            .ok_or_else(|| anyhow::anyhow!("no news languages"))?;
        let agents = tokio::task::spawn_blocking(llm::found).await?;
        let fallback = match llm::saved() {
            Some(c) => key(&c),
            None => agents.first().map(|a| key(&a.1)).unwrap_or_else(|| "local".into()),
        };
        let background = crate::background::installed() || !done();
        Ok(State {
            background,
            home,
            guess,
            prefs,
            lang,
            suggested,
            country: place.map(|p| p.country),
            agents,
            fallback,
        })
    }

    fn location(&self) -> String {
        match (&self.home, &self.guess) {
            (Some(Home::Set(p)), _) => p.label(),
            (Some(Home::Declined), _) | (None, None) => String::new(),
            (None, Some(g)) => g.label(),
        }
    }

    fn render(&self) -> String {
        let q = |s: &str| toml::Value::String(s.to_string()).to_string();
        let langs: Vec<&str> = self.suggested.iter().map(|l| l.name).collect();
        let for_country = match &self.country {
            Some(c) => format!("Suggested for {c}: {}. ", langs.join(", ")),
            None => String::new(),
        };
        let mut agents: Vec<String> = self.agents.iter().map(|a| key(&a.1)).collect();
        agents.dedup();
        let found = if agents.is_empty() {
            "No AI agent found on this computer. ".to_string()
        } else {
            format!("Found on this computer: {}. ", agents.join(", "))
        };
        let topics: String = self
            .prefs
            .topics
            .iter()
            .map(|t| format!("  {},\n", q(&t.name)))
            .collect();
        let topics = if topics.is_empty() { "topics = []".to_string() } else { format!("topics = [\n{topics}]") };
        let example_lang = langs.first().copied().unwrap_or("English");
        let example_agent = agents.first().cloned().unwrap_or_else(|| "local".into());
        format!(
            "# oh settings. Save and close the editor to apply; `oh config` opens this again.\n\
             \n\
             # Your city, for weather and local news. Empty: no location.\n\
             # location = \"paris texas\"\n\
             location = {}\n\
             \n\
             # Language of your news page. {for_country}Any of ~40 Google News languages works.\n\
             # news_language = {}\n\
             news_language = {}\n\
             \n\
             # Places and topics on your news page, in your own words; oh sorts them out when you save.\n\
             # topics = [\"EU\", \"Japan\", \"AI and chess\"]\n\
             {topics}\n\
             \n\
             # Who answers what oh can't. {found}\"local\" is oh's private model: weaker, but nothing leaves your computer.\n\
             # fallback = {}\n\
             fallback = {}\n\
             \n\
             # Keep news summaries, exchange rates and weather fresh in the background, hourly via {}, even when you don't use oh. false: only while oh runs.\n\
             # background = false\n\
             background = {}\n",
            q(&self.location()),
            q(example_lang),
            q(self.lang.name),
            q(&example_agent),
            q(&self.fallback),
            crate::background::scheduler(),
            self.background,
        )
    }
}

fn key(c: &llm::Choice) -> String {
    match c {
        llm::Choice::Cli { name, .. } => name.clone(),
        llm::Choice::Local => "local".into(),
    }
}

fn editor() -> Option<String> {
    for v in ["VISUAL", "EDITOR"] {
        if let Ok(e) = std::env::var(v)
            && !e.trim().is_empty()
        {
            return Some(e);
        }
    }
    ["nano", "vi"].into_iter().find(|e| llm::on_path(e)).map(String::from)
}

fn open(editor: &str, file: &Path) -> Result<()> {
    let status = if cfg!(windows) {
        let mut parts = editor.split_whitespace();
        std::process::Command::new(parts.next().unwrap_or("notepad"))
            .args(parts)
            .arg(file)
            .status()?
    } else {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{editor} \"$1\""))
            .arg("sh")
            .arg(file)
            .status()?
    };
    if !status.success() {
        bail!("{editor} exited with an error, nothing changed");
    }
    Ok(())
}

fn revert(fresh: &str, typed: &str, errors: &[String]) -> String {
    let failed = |l: &str| {
        let k = l.split('=').next().unwrap_or("").trim();
        !l.starts_with('#') && l.contains('=') && errors.iter().any(|e| e.starts_with(&format!("{k}:")))
    };
    fresh
        .lines()
        .map(|l| {
            if failed(l) {
                typed.lines().find(|t| failed(t) && t.split('=').next() == l.split('=').next()).unwrap_or(l)
            } else {
                l
            }
        })
        .map(|l| format!("{l}\n"))
        .collect()
}

fn with_errors(text: &str, errors: &[String]) -> String {
    let body: String = text.lines().filter(|l| !l.starts_with(ERR)).map(|l| format!("{l}\n")).collect();
    let head: String = errors.iter().map(|e| format!("{ERR}{e}\n")).collect();
    format!("{head}{ERR}Fix and save again, or empty the file to cancel.\n{body}")
}

pub async fn edit(first: bool) -> Result<()> {
    let state = State::load().await?;
    let text = state.render();
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        print!("{text}");
        return Ok(());
    }
    let Some(ed) = editor() else {
        bail!("No editor found: set $EDITOR, or edit {} and run `oh config`", path().display());
    };
    if first {
        let q = format!("First run: oh opens its settings in {ed}. Press Enter… ");
        if here::ask_line(&q)?.is_none() {
            return Ok(());
        }
    }
    let file = path();
    store::write_user(&text, &store::load())?;
    let mut state = state;
    loop {
        let saved = store::load();
        open(&ed, &file)?;
        let now = format!("{}\n", store::user_part(&std::fs::read_to_string(&file)?));
        store::write_user(&now, &saved)?;
        if now.lines().all(|l| l.trim().is_empty() || l.trim_start().starts_with('#')) {
            ui::note("Empty file, nothing changed.");
            store::write_user(&state.render(), &store::load())?;
            return Ok(());
        }
        if now == text && !first {
            ui::note("No changes.");
            return Ok(());
        }
        let checked = if now == text { None } else { check(&state, &now).await };
        let parsed = match checked {
            Some(f) => Ok(f),
            None => toml::from_str::<File>(&now),
        };
        let (errors, keep) = match parsed {
            Ok(f) => {
                let e = apply(&mut state, f).await;
                (e.clone(), revert(&state.render(), &now, &e))
            }
            Err(e) => (vec![e.message().to_string()], now.clone()),
        };
        if errors.is_empty() {
            break;
        }
        for e in &errors {
            ui::fail(e);
        }
        store::write_user(&with_errors(&keep, &errors), &store::load())?;
        if here::ask_line("Press Enter to fix it in the editor… ")?.is_none() {
            return Ok(());
        }
    }
    store::update(|s| s.done = true)?;
    store::write_user(&state.render(), &store::load())?;
    ui::ok(&format!("Location: {}", here::describe(&geo::home())));
    ui::ok(&format!("News: {}", describe()));
    ui::ok(&format!("Fallback: {}", llm::describe()));
    ui::ok(&format!("Background refresh: {}", crate::background::describe()));
    Ok(())
}

async fn apply(s: &mut State, f: File) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(b) = f.background
        && b != crate::background::installed()
    {
        let r = if b { crate::background::install() } else { crate::background::remove() };
        match r {
            Ok(()) => s.background = b,
            Err(e) => errors.push(format!("background: {e:#}")),
        }
    }
    if let Some(name) = f.fallback.map(|n| n.trim().to_lowercase())
        && (name != s.fallback || llm::saved().is_none())
    {
        match set_fallback(s, &name).await {
            Ok(()) => s.fallback = name,
            Err(e) => errors.push(format!("fallback: {e:#}")),
        }
    }
    if let Some(text) = f.location.map(|t| t.trim().to_string())
        && let Err(e) = set_location(s, &text).await
    {
        errors.push(format!("location: {e:#}"));
    }
    let mut prefs = s.prefs.clone();
    if let Some(l) = f.news_language {
        match find_lang(&l) {
            Ok(l) => {
                s.lang = l;
                prefs.lang = Some(l.code.to_string());
            }
            Err(e) => errors.push(format!("news_language: {e:#}")),
        }
    } else if prefs.lang.is_none() {
        prefs.lang = Some(s.lang.code.to_string());
    }
    if let Some(t) = f.sorted {
        prefs.topics = t;
    } else if let Some(list) = f.topics {
        prefs.topics = set_topics(&s.prefs.topics, &list, s.lang.code).await;
    }
    if prefs != s.prefs || news::prefs().is_none() {
        match news::save_prefs(&prefs) {
            Ok(()) => s.prefs = prefs,
            Err(e) => errors.push(format!("news: {e:#}")),
        }
    }
    errors
}

#[derive(Deserialize)]
struct Checked {
    location: Option<String>,
    news_language: Option<String>,
    fallback: Option<String>,
    #[serde(default)]
    topics: Vec<serde_json::Value>,
    #[serde(default)]
    questions: Vec<Question>,
}

#[derive(Deserialize)]
struct Question {
    field: String,
    #[serde(default)]
    item: Option<String>,
    question: String,
    #[serde(default)]
    options: Vec<String>,
}

async fn check(s: &State, typed: &str) -> Option<File> {
    let (name, cmd) = llm::agent()?;
    let saved = format!(
        "location = {:?}\nnews_language = {:?}\ntopics = {:?}\nfallback = {:?}",
        s.location(),
        s.lang.name,
        s.prefs.topics.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        s.fallback
    );
    let langs: Vec<&str> = news::languages().iter().map(|l| l.name).collect();
    let mut agents: Vec<String> = s.agents.iter().map(|a| key(&a.1)).collect();
    agents.push("local".into());
    let prompt = format!(
        "A user edited the settings file of oh, a command-line assistant. Fix typos and syntax mistakes and normalize every value.\n\
         \n\
         Saved before:\n{saved}\n\
         \n\
         Edited file:\n{typed}\n\
         \n\
         Fields:\n\
         - location: the user's city as \"City, Region, Country\" in English, or \"\" for none.\n\
         - news_language: exactly one of: {}.\n\
         - fallback: exactly one of: {}.\n\
         - topics: news topics and places, one object per interest, in the user's order: \
         {{\"name\": \"short common English name\", \"place\": true or false, \"query\": \"Google News search query in the news language\"}}. \
         Split lines holding several interests. place is true for countries, regions, cities and international organizations. \
         Keep names that were saved before unchanged. In the query put multi-word phrases in double quotes; it may add OR with the English term.\n\
         \n\
         When a value could mean clearly different things (a city name shared by several places, a topic like \"mercury\"), do not guess: \
         add a question with 2 to 4 options and leave that value out (null for a field, no object for a topic). \
         Fix plain typos without asking. Do not ask about values that were saved before and not changed.\n\
         \n\
         Reply with only this JSON, no other text:\n\
         {{\"location\": ..., \"news_language\": ..., \"fallback\": ..., \"topics\": [...], \
         \"questions\": [{{\"field\": \"location|news_language|fallback|topics\", \"item\": \"the topic as typed, for topics\", \"question\": \"...\", \"options\": [\"...\"]}}]}}",
        langs.join(", "),
        agents.join(", "),
    );
    ui::note(&format!("Asking {name} to check your settings…"));
    let a = crate::anim::Anim::start();
    let out = llm::complete(&cmd, &prompt).await;
    a.finish().await;
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            ui::note(&format!("{name} failed ({e:#}), checking them without it."));
            return None;
        }
    };
    let (Some(a), Some(b)) = (out.find('{'), out.rfind('}')) else {
        ui::note(&format!("{name} gave no usable answer, checking them without it."));
        return None;
    };
    let c: Checked = match serde_json::from_str(&out[a..=b]) {
        Ok(c) => c,
        Err(e) => {
            ui::note(&format!("{name} gave no usable answer ({e}), checking them without it."));
            return None;
        }
    };
    let mut f = File {
        location: c.location,
        news_language: c.news_language,
        topics: None,
        fallback: c.fallback,
        background: toml::from_str::<File>(typed).ok().and_then(|f| f.background).or(Some(s.background)),
        sorted: None,
    };
    let mut list: Vec<Topic> = Vec::new();
    for o in &c.topics {
        let Some(n) = o.get("name").and_then(|n| n.as_str()) else { continue };
        let t = match s.prefs.topics.iter().find(|t| t.name == n.trim()) {
            Some(t) => Some(t.clone()),
            None => to_topic(o),
        };
        if let Some(t) = t {
            topics::merge(&mut list, vec![t]);
        }
    }
    for q in &c.questions {
        let Ok(answer) = ask(q) else { return None };
        let Some(answer) = answer else { continue };
        match q.field.as_str() {
            "location" => f.location = Some(answer),
            "news_language" => f.news_language = Some(answer),
            "fallback" => f.fallback = Some(answer),
            "topics" => {
                let known = topics::lookup(&answer);
                let t = match known.first() {
                    Some(e) => Topic::known(e),
                    None => {
                        let q = answer.replace(['(', ')'], "");
                        Topic::custom(&answer, Some(q), false)
                    }
                };
                topics::merge(&mut list, vec![t]);
            }
            _ => {}
        }
    }
    for (field, before, after) in [
        ("location", grab(typed, "location"), f.location.clone()),
        ("news_language", grab(typed, "news_language"), f.news_language.clone()),
        ("fallback", grab(typed, "fallback"), f.fallback.clone()),
    ] {
        if let (Some(b), Some(a)) = (before, after)
            && !b.trim().eq_ignore_ascii_case(a.trim())
        {
            ui::note(&format!("  {field}: \"{b}\" → \"{a}\""));
        }
    }
    f.sorted = Some(list);
    Some(f)
}

fn grab(typed: &str, field: &str) -> Option<String> {
    typed
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == field))
        .map(|(_, v)| v.trim().trim_matches('"').to_string())
}

fn ask(q: &Question) -> Result<Option<String>> {
    let head = match &q.item {
        Some(i) if q.field == "topics" => format!("{} ({i})", q.question),
        _ => q.question.clone(),
    };
    eprintln!("{head}");
    for (i, o) in q.options.iter().enumerate() {
        eprintln!("  {}  {o}", i + 1);
    }
    Ok(match ui::choose("Press a number, or type your own: ", q.options.len(), false, true)? {
        ui::Picked::Num(n) => Some(q.options[n - 1].clone()),
        ui::Picked::Default => q.options.first().cloned(),
        ui::Picked::Text(t) => Some(t),
        ui::Picked::Cancel => None,
    })
}

fn to_topic(o: &serde_json::Value) -> Option<Topic> {
    let name = o.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let place = o.get("place").and_then(|p| p.as_bool()).unwrap_or(false);
    let query = o.get("query").and_then(|q| q.as_str()).map(String::from);
    let mut known = topics::lookup(name);
    if known.is_empty() {
        for term in query.as_deref().unwrap_or("").split(" OR ") {
            known = topics::lookup(term.trim().trim_matches('"'));
            if !known.is_empty() {
                break;
            }
        }
    }
    Some(match known.iter().find(|e| e.place == place).or(known.first()) {
        Some(e) => Topic::known(e),
        None => Topic::custom(name, query, place),
    })
}

async fn set_fallback(s: &State, name: &str) -> Result<()> {
    if name == "local" {
        return llm::set(&llm::Choice::Local);
    }
    if let Some(c) = llm::saved()
        && key(&c) == name
    {
        return Ok(());
    }
    let Some((label, c)) = s.agents.iter().find(|a| key(&a.1) == name) else {
        let mut found: Vec<String> = s.agents.iter().map(|a| key(&a.1)).collect();
        found.push("local".into());
        bail!("\"{name}\" isn't on this computer; pick one of: {}", found.join(", "));
    };
    ui::note(&format!("Checking that {label} works…"));
    llm::works(c).await.map_err(|e| anyhow::anyhow!("{name} didn't respond ({e:#}); sign in to it, or pick another"))?;
    llm::set(c)
}

async fn set_location(s: &mut State, text: &str) -> Result<()> {
    if text.is_empty() {
        if s.home != Some(Home::Declined) {
            geo::save_home(&Home::Declined)?;
            s.home = Some(Home::Declined);
        }
        return Ok(());
    }
    if let Some(Home::Set(p)) = &s.home
        && p.label() == text
    {
        return Ok(());
    }
    if s.home.is_none()
        && let Some(g) = s.guess.clone()
        && g.label() == text
    {
        here::keep(g.clone()).await?;
        s.home = Some(Home::Set(g));
        return Ok(());
    }
    if let Some(h) = here::resolve(text).await? {
        if let Home::Set(p) = &h {
            s.country = Some(p.country.clone());
            let cc = p.cc.clone();
            s.suggested = tokio::task::spawn_blocking(move || news::languages_for(&cc)).await?;
        }
        s.home = Some(h);
    }
    Ok(())
}

fn find_lang(text: &str) -> Result<&'static news::Lang> {
    let t = text.trim();
    let found = news::find_langs(t);
    if let Some(l) = found.iter().find(|l| {
        l.name.eq_ignore_ascii_case(t) || l.native.to_lowercase() == t.to_lowercase() || l.code.eq_ignore_ascii_case(t)
    }) {
        return Ok(l);
    }
    match found.len() {
        1 => Ok(found[0]),
        0 if news::unsupported(t) => bail!("Google News has no edition in {t}"),
        0 => bail!("no news language matches \"{t}\""),
        _ => bail!(
            "\"{t}\" could be {}",
            found.iter().map(|l| l.name).collect::<Vec<_>>().join(", ")
        ),
    }
}

async fn set_topics(now: &[Topic], list: &[String], lang: &str) -> Vec<Topic> {
    let mut out: Vec<Topic> = Vec::new();
    let mut new: Vec<&str> = Vec::new();
    for item in list.iter().map(|i| i.trim()).filter(|i| !i.is_empty()) {
        match now.iter().find(|t| t.name == item) {
            Some(t) => topics::merge(&mut out, vec![t.clone()]),
            None => new.push(item),
        }
    }
    if !new.is_empty() {
        let found = normalize(&new.join(", "), lang).await;
        topics::merge(&mut out, found);
    }
    out
}

fn names(list: &[Topic]) -> String {
    list.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ")
}

pub async fn normalize(line: &str, lang: &str) -> Vec<Topic> {
    if let Some((name, cmd)) = llm::agent() {
        ui::note(&format!("Asking {name} to sort them…"));
        match from_agent(&cmd, line, lang).await {
            Ok(v) if !v.is_empty() => return v,
            Ok(_) => ui::note(&format!(
                "{name} returned nothing usable, matching them locally."
            )),
            Err(e) => ui::note(&format!("{name} failed ({e:#}), matching them locally.")),
        }
    }
    local(line).await
}

async fn from_agent(cmd: &[String], line: &str, lang: &str) -> Result<Vec<Topic>> {
    let lang_name = news::lang_by_code(lang)
        .map(|l| l.name)
        .unwrap_or("English");
    let prompt = format!(
        "Split this list of news interests into separate topics and places: \"{line}\"\n\
         Reply with only a JSON array, one object per interest, in the order given: \
         [{{\"name\": \"short common English name\", \"place\": true or false, \"query\": \"Google News search query in {lang_name}\"}}]. \
         place is true for countries, regions, cities and international organizations. \
         Use the usual short name as the name (AI → Artificial intelligence, rust lang → Rust). \
         Put multi-word phrases in the query in double quotes; it may add OR with the English term. No other text."
    );
    let out = llm::complete(cmd, &prompt).await?;
    let (a, b) = (
        out.find('[')
            .ok_or_else(|| anyhow::anyhow!("no JSON array"))?,
        out.rfind(']').unwrap_or(0),
    );
    let v: Vec<serde_json::Value> = serde_json::from_str(out.get(a..=b).unwrap_or("[]"))?;
    Ok(v.iter().filter_map(to_topic).collect())
}

async fn local(line: &str) -> Vec<Topic> {
    let mut out = Vec::new();
    for p in topics::split(line) {
        match p.options.len() {
            0 => out.push(Topic::custom(&p.text, None, false)),
            1 => out.push(Topic::known(p.options[0])),
            _ => out.push(Topic::known(pick(line, &p.text, &p.options).await)),
        }
    }
    out
}

async fn pick(
    line: &str,
    piece: &str,
    options: &[&'static topics::Entry],
) -> &'static topics::Entry {
    let opts: Vec<(String, String)> = options
        .iter()
        .map(|e| {
            (
                e.name.clone(),
                if e.place {
                    "a place".into()
                } else {
                    "a news topic".into()
                },
            )
        })
        .collect();
    let Ok(jev) = Jev::from_env(Duration::from_secs(10)) else {
        return options[0];
    };
    let state =
        format!("Someone listed the news they follow: \"{line}\". One item is \"{piece}\".");
    let Ok(probs) = jev
        .rank(&state, "Which of these do they mean by it", &opts)
        .await
    else {
        return options[0];
    };
    let mut ranked: Vec<(String, String, f64)> = opts
        .into_iter()
        .zip(probs)
        .map(|((n, d), p)| (n, d, p))
        .collect();
    ranked.sort_by(|a, b| b.2.total_cmp(&a.2));
    let close = crate::close_calls(&ranked);
    let name = if close.len() >= 2 {
        eprintln!("\"{piece}\":");
        crate::ask_which(&close).unwrap_or_else(|_| ranked[0].0.clone())
    } else {
        ranked[0].0.clone()
    };
    options
        .iter()
        .find(|e| e.name == name)
        .copied()
        .unwrap_or(options[0])
}

pub fn describe() -> String {
    match news::prefs() {
        Some(Prefs { lang, topics }) => {
            let l = lang
                .as_deref()
                .and_then(news::lang_by_code)
                .map(|l| l.name)
                .unwrap_or("language of your country");
            let t = if topics.is_empty() {
                "no topics".to_string()
            } else {
                format!("following: {}", names(&topics))
            };
            format!("{l}, {t}")
        }
        None => "language of your country, no topics".into(),
    }
}
