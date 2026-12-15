use crate::config::cache_dir;
use crate::geo::{self, Place};
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SHOW: usize = 5;
const SHOW_EACH: usize = 3;
const MAX_TITLE: usize = 140;
const TRIGGERS: [&str; 10] =
    ["news", "headlines", "headline", "happening", "happened", "latest", "updates", "update", "breaking", "going on"];
const WORLD: [&str; 6] = ["world", "international", "global", "worldwide", "globally", "abroad"];
const LOCAL: [&str; 9] = ["local", "here", "my city", "my area", "around me", "near me", "nearby", "my town", "in town"];
const FILLER_END: [&str; 12] =
    [" today", " now", " right now", " lately", " recently", " this week", " yesterday", " pls", " please", " bro", " so far", " currently"];

static ALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:what's|whats|what is|what are|any|the|today's|todays|latest|breaking|top|main|recent|big|important|some|give me|show me|tell me|get me|read me|me|in|on)\s+)*(?:news|headlines|headline|news headlines|updates)(?:\s+(?:today|now|right now|for today|this morning|tonight|pls|please))*$").unwrap()
});
static SUBJECT: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?:news|headlines|updates?)\s+(?:about|on|for|from|in|regarding|of|around|re)\s+(.+)$",
        r"^(?:latest|what's new|whats new|what is new|anything new|any updates?|updates?|latest news)\s+(?:on|with|about|in|from|for)\s+(.+)$",
        r"^what(?:'s| is|s)?\s+(?:happening|going on|new|up)\s+(?:in|with|at|around)\s+(.+)$",
        r"^what\s+happened\s+(?:in|with|to|at)\s+(.+)$",
        r"^(?:latest|breaking|today's|todays|top)?\s*(.+?)\s+(?:news|headlines|updates)$",
    ]
    .iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

fn clean(text: &str) -> String {
    let mut t = text.to_lowercase().replace(['’', '`'], "'");
    for p in ["bro ", "yo ", "hey ", "hi ", "ok ", "so ", "quick ", "pls ", "please ", "oh ", "any ", "can you ", "could you "] {
        if let Some(r) = t.trim_start().strip_prefix(p) {
            t = r.to_string();
        }
    }
    t.trim().trim_end_matches(['?', '!', '.', ' ']).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_end(mut s: String) -> String {
    loop {
        let before = s.clone();
        for f in FILLER_END {
            if let Some(r) = s.strip_suffix(f) {
                s = r.trim().to_string();
            }
        }
        if s == before {
            return s;
        }
    }
}

fn has_word(t: &str, words: &[&str]) -> bool {
    let padded = format!(" {t} ");
    words.iter().any(|w| padded.contains(&format!(" {w} ")))
}

pub fn fast_path(text: &str) -> Option<String> {
    let t = strip_end(clean(text));
    if t.is_empty() || !TRIGGERS.iter().any(|w| t.contains(w)) {
        return None;
    }
    if ALL.is_match(&t) {
        return Some("news(all)".into());
    }
    if has_word(&t, &WORLD) {
        return Some("news(world)".into());
    }
    if has_word(&t, &LOCAL) {
        return Some("news(local)".into());
    }
    for re in SUBJECT.iter() {
        if let Some(c) = re.captures(&t) {
            let s = strip_end(c[1].trim().trim_start_matches("the ").trim().to_string());
            if s.is_empty() || s.split_whitespace().count() > 6 || matches!(s.as_str(), "the" | "any" | "some" | "latest") {
                return None;
            }
            if has_word(&s, &LOCAL) {
                return Some("news(local)".into());
            }
            return Some(format!("news(about; {s})"));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    All,
    World,
    Local,
    About(String),
}

pub fn parse(output: &str) -> Result<Scope> {
    let o = output.trim();
    Ok(match o {
        "news(all)" => Scope::All,
        "news(world)" => Scope::World,
        "news(local)" => Scope::Local,
        _ => {
            let s = o
                .strip_prefix("news(about; ")
                .and_then(|r| r.strip_suffix(')'))
                .ok_or_else(|| anyhow!("expected news(all|world|local|about; topic), got {o:?}"))?;
            if s.trim().is_empty() {
                bail!("empty news topic");
            }
            Scope::About(s.trim().to_string())
        }
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub title: String,
    pub source: String,
    pub at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Cached {
    at: u64,
    items: Vec<Item>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn ttl() -> u64 {
    std::env::var("OH_NEWS_TTL_MIN").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(120).max(5) * 60
}

fn user_agent() -> String {
    format!("oh/{} (https://github.com/Bohdan-Meshcheriakov/oh)", env!("CARGO_PKG_VERSION"))
}

fn get(url: &str, secs: u64) -> Result<String> {
    let resp = ureq::get(url)
        .header("User-Agent", user_agent())
        .config()
        .timeout_global(Some(Duration::from_secs(secs)))
        .build()
        .call()
        .with_context(|| format!("fetch {}", url.split('?').next().unwrap_or(url)))?;
    Ok(resp.into_body().read_to_string()?)
}

fn unescape(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix("<![CDATA[").and_then(|r| r.strip_suffix("]]>")).unwrap_or(s);
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<item>(.*?)</item>").unwrap());
static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<title>(.*?)</title>").unwrap());
static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<pubDate>(.*?)</pubDate>").unwrap());
static SOURCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<source[^>]*>(.*?)</source>").unwrap());
static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn rfc2822(s: &str) -> Option<u64> {
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let p: Vec<&str> = s.split_whitespace().collect();
    let p = if p.first()?.ends_with(',') { &p[1..] } else { &p[..] };
    let d: u32 = p.first()?.parse().ok()?;
    let mon = *p.get(1)?;
    let m = MON.iter().position(|x| *x == mon)? as u32 + 1;
    let y: i64 = p.get(2)?.parse().ok()?;
    let hms: Vec<i64> = p.get(3)?.split(':').filter_map(|x| x.parse().ok()).collect();
    let (hh, mm, ss) = (*hms.first()?, *hms.get(1).unwrap_or(&0), *hms.get(2).unwrap_or(&0));
    let off = match p.get(4) {
        Some(z) if z.len() == 5 && (z.starts_with('+') || z.starts_with('-')) => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let h: i64 = z[1..3].parse().ok()?;
            let mi: i64 = z[3..5].parse().ok()?;
            sign * (h * 3600 + mi * 60)
        }
        _ => 0,
    };
    let t = days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss - off;
    u64::try_from(t).ok()
}

pub fn parse_rss(xml: &str) -> Vec<Item> {
    ITEM.captures_iter(xml)
        .filter_map(|c| {
            let body = &c[1];
            let mut title = unescape(&TITLE.captures(body)?[1]);
            let source = SOURCE.captures(body).map(|s| unescape(&s[1])).unwrap_or_default();
            if !source.is_empty()
                && let Some((head, tail)) = title.rsplit_once(" - ")
                && tail.trim().eq_ignore_ascii_case(source.trim())
            {
                title = head.trim().to_string();
            }
            let at = DATE.captures(body).and_then(|d| rfc2822(unescape(&d[1]).as_str()));
            (!title.is_empty()).then_some(Item { title, source, at })
        })
        .collect()
}

fn lang_of(cc: &str) -> &'static str {
    match cc {
        "UA" => "uk",
        "PL" => "pl",
        "DE" | "AT" => "de",
        "CH" => "de",
        "FR" | "BE" => "fr",
        "ES" | "MX" | "AR" | "CO" | "CL" | "PE" => "es",
        "IT" => "it",
        "PT" => "pt-PT",
        "BR" => "pt-BR",
        "NL" => "nl",
        "CZ" => "cs",
        "SK" => "sk",
        "RO" => "ro",
        "HU" => "hu",
        "SE" => "sv",
        "NO" => "no",
        "DK" => "da",
        "FI" => "fi",
        "TR" => "tr",
        "GR" => "el",
        "RU" | "BY" | "KZ" => "ru",
        "JP" => "ja",
        "KR" => "ko",
        "CN" => "zh-Hans",
        "TW" | "HK" => "zh-Hant",
        "IL" => "he",
        "LT" => "lt",
        "LV" => "lv",
        "EE" => "et",
        "BG" => "bg",
        "RS" => "sr",
        "HR" => "hr",
        "SI" => "sl",
        "ID" => "id",
        "VN" => "vi",
        "TH" => "th",
        _ => "en",
    }
}

fn edition(cc: &str) -> String {
    let cc = if cc.is_empty() { "US" } else { cc };
    let forced = std::env::var("OH_NEWS_LANG").ok().filter(|l| !l.is_empty() && l != "local");
    let lang = forced.unwrap_or_else(|| lang_of(cc).to_string());
    let hl = if lang == "en" { format!("en-{cc}") } else { lang.clone() };
    let base = lang.split('-').next().unwrap_or("en");
    let base = if lang.starts_with("zh") { lang.as_str() } else { base };
    format!("hl={hl}&gl={cc}&ceid={cc}:{base}")
}

fn gnews_base() -> String {
    std::env::var("OH_GNEWS_URL").unwrap_or_else(|_| "https://news.google.com/rss".into())
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn google(path_and_query: &str) -> Result<Vec<Item>> {
    let items = parse_rss(&get(&format!("{}{path_and_query}", gnews_base()), 4)?);
    if items.is_empty() {
        bail!("no headlines");
    }
    Ok(items)
}

fn wikipedia_itn() -> Result<Vec<Item>> {
    let now = now_secs() as i64;
    let (y, m, d) = civil(now.div_euclid(86_400));
    let url = format!("https://en.wikipedia.org/api/rest_v1/feed/featured/{y}/{m:02}/{d:02}");
    let v: serde_json::Value = serde_json::from_str(&get(&url, 4)?)?;
    let items: Vec<Item> = v["news"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let t = TAGS.replace_all(n["story"].as_str()?, "").split_whitespace().collect::<Vec<_>>().join(" ");
            (!t.is_empty()).then(|| Item { title: unescape(&t), source: "Wikipedia".into(), at: None })
        })
        .collect();
    if items.is_empty() {
        bail!("no stories");
    }
    Ok(items)
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn gdelt(topic: &str) -> Result<Vec<Item>> {
    let url = format!(
        "https://api.gdeltproject.org/api/v2/doc/doc?query={}&mode=artlist&format=json&maxrecords=15&sort=datedesc&timespan=2d",
        enc(&format!("\"{topic}\""))
    );
    let v: serde_json::Value = serde_json::from_str(&get(&url, 5)?).context("GDELT answer unreadable")?;
    let items: Vec<Item> = v["articles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let seen = a["seendate"].as_str().unwrap_or("");
            let at = (seen.len() >= 15)
                .then(|| {
                    let (y, m, d) = (seen[0..4].parse().ok()?, seen[4..6].parse().ok()?, seen[6..8].parse().ok()?);
                    let (hh, mm): (i64, i64) = (seen[9..11].parse().ok()?, seen[11..13].parse().ok()?);
                    u64::try_from(days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60).ok()
                })
                .flatten();
            Some(Item { title: a["title"].as_str()?.to_string(), source: a["domain"].as_str().unwrap_or("").into(), at })
        })
        .collect();
    if items.is_empty() {
        bail!("no articles");
    }
    Ok(items)
}

fn home() -> Option<Place> {
    geo::home_place().or_else(|| {
        let tz = geo::system_tz()?;
        geo::index().ok()?.biggest_in_tz(&tz).cloned()
    })
}

fn non_latin(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic() && !c.is_ascii() && !('\u{00C0}'..='\u{024F}').contains(&c))
}

fn place_of(topic: &str) -> Option<Place> {
    let idx = geo::index().ok()?;
    let found = idx.exact(topic);
    let top = geo::prefer(&found, home().as_ref())?;
    (top.pop >= 100_000).then(|| top.clone())
}

fn country_of(topic: &str) -> Option<String> {
    let idx = geo::index().ok()?;
    idx.country_code(topic)
}

struct Feed {
    key: String,
    label: String,
    fetch: Box<dyn Fn() -> Result<Vec<Item>> + Send + Sync>,
    ttl: u64,
}

fn world() -> Feed {
    let ed = "hl=en-US&gl=US&ceid=US:en";
    Feed {
        key: "world".into(),
        label: "World".into(),
        fetch: Box::new(move || google(&format!("/headlines/section/topic/WORLD?{ed}")).or_else(|_| wikipedia_itn())),
        ttl: ttl(),
    }
}

fn local() -> Result<Feed> {
    let p = home().ok_or_else(|| anyhow!("Set your location with `oh here` for local news"))?;
    Ok(city(&p))
}

const FRESH: u64 = 3 * 86_400;

fn recent(items: &[Item], now: u64) -> usize {
    items.iter().filter(|i| i.at.is_some_and(|a| now.saturating_sub(a) < FRESH)).count()
}

fn city(p: &Place) -> Feed {
    let ed = edition(&p.cc);
    let name = p.name.clone();
    let ed2 = ed.clone();
    let label = format!("{}, {}", p.name, p.country);
    Feed {
        key: format!("city-{}-{ed}", p.id),
        label,
        fetch: Box::new(move || {
            let mut items = google(&format!("/headlines/section/geo/{}?{ed2}", enc(&name))).unwrap_or_default();
            if recent(&items, now_secs()) < 3 {
                items.extend(google(&format!("/search?q={}+when:2d&{ed2}", enc(&name))).unwrap_or_default());
            }
            if recent(&items, now_secs()) < 3 {
                items.extend(google(&format!("?{ed2}")).unwrap_or_default());
            }
            if items.is_empty() {
                bail!("no headlines");
            }
            Ok(items)
        }),
        ttl: ttl(),
    }
}

fn country(cc: &str, label: &str) -> Feed {
    let ed = edition(cc);
    let ed2 = ed.clone();
    Feed {
        key: format!("country-{cc}-{ed}"),
        label: label.to_string(),
        fetch: Box::new(move || google(&format!("?{ed2}"))),
        ttl: ttl(),
    }
}

fn about(topic: &str) -> Feed {
    let cc = if non_latin(topic) { home().map(|p| p.cc).unwrap_or_else(|| "US".into()) } else { "US".into() };
    let ed = edition(&cc);
    let t = topic.to_string();
    let ed2 = ed.clone();
    let slug: String = topic.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(60).collect();
    Feed {
        key: format!("about-{slug}-{ed}"),
        label: topic.to_string(),
        fetch: Box::new(move || google(&format!("/search?q={}+when:2d&{ed2}", enc(&t))).or_else(|_| gdelt(&t))),
        ttl: (ttl() / 4).max(600),
    }
}

fn cache_path(key: &str) -> PathBuf {
    let k: String = key.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
    cache_dir().join("news").join(format!("{k}.json"))
}

static REFRESHING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn store(key: &str, items: &[Item]) {
    let p = cache_path(key);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(s) = serde_json::to_string(&Cached { at: now_secs(), items: items.to_vec() }) {
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

fn refresh(f: &Feed) -> Result<Vec<Item>> {
    let items = (f.fetch)()?;
    store(&f.key, &items);
    Ok(items)
}

fn items(f: Feed) -> Result<(Vec<Item>, u64)> {
    let cached = std::fs::read_to_string(cache_path(&f.key)).ok().and_then(|s| serde_json::from_str::<Cached>(&s).ok());
    let now = now_secs();
    match cached {
        Some(c) if now.saturating_sub(c.at) < f.ttl => Ok((c.items, c.at)),
        Some(c) => {
            let key = f.key.clone();
            let fresh = REFRESHING.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone());
            if fresh {
                std::thread::spawn(move || {
                    if let Err(e) = refresh(&f) {
                        eprintln!("oh: news refresh {key}: {e:#}");
                    }
                    REFRESHING.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                });
            }
            Ok((c.items, c.at))
        }
        None => Ok((refresh(&f).with_context(|| format!("No news for {} right now", f.label))?, now)),
    }
}

fn ago(at: Option<u64>, now: u64) -> Option<String> {
    let s = now.saturating_sub(at?);
    Some(if s < 3600 {
        format!("{}m ago", (s / 60).max(1))
    } else if s < 86_400 {
        format!("{}h ago", s / 3600)
    } else {
        format!("{}d ago", s / 86_400)
    })
}

fn shorten(s: &str) -> String {
    if s.chars().count() <= MAX_TITLE {
        return s.to_string();
    }
    let cut: String = s.chars().take(MAX_TITLE).collect();
    let end = cut.rfind(' ').unwrap_or(cut.len());
    format!("{}…", &cut[..end])
}

pub fn render(label: &str, items: &[Item], n: usize, now: u64) -> String {
    let mut seen = HashSet::new();
    let mut out = vec![format!("{label}:")];
    let keep_old = recent(items, now) < 2;
    for it in items.iter().filter(|i| keep_old || i.at.is_none_or(|a| now.saturating_sub(a) < FRESH)) {
        if out.len() > n {
            break;
        }
        let key: String = it.title.to_lowercase().chars().filter(|c| c.is_alphanumeric()).take(40).collect();
        if !seen.insert(key) {
            continue;
        }
        let meta: Vec<String> = [Some(it.source.clone()).filter(|x| !x.is_empty()), ago(it.at, now)].into_iter().flatten().collect();
        if meta.is_empty() {
            out.push(format!("• {}", shorten(&it.title)));
        } else {
            out.push(format!("• {} — {}", shorten(&it.title), meta.join(", ")));
        }
    }
    out.join("\n")
}

fn section(f: Feed, n: usize) -> Result<String> {
    let label = f.label.clone();
    let (items, _) = items(f)?;
    Ok(render(&label, &items, n, now_secs()))
}

pub fn finish(output: &str) -> Result<String> {
    match parse(output)? {
        Scope::World => section(world(), SHOW),
        Scope::Local => section(local()?, SHOW),
        Scope::All => {
            let mut parts = Vec::new();
            if let Ok(f) = local() {
                parts.push(section(f, SHOW_EACH));
            }
            parts.push(section(world(), if parts.is_empty() { SHOW } else { SHOW_EACH }));
            let ok: Vec<String> = parts.iter().filter_map(|p| p.as_ref().ok().cloned()).collect();
            if ok.is_empty() {
                return Err(parts.into_iter().find_map(|p| p.err()).unwrap_or_else(|| anyhow!("No news right now")));
            }
            Ok(ok.join("\n\n"))
        }
        Scope::About(t) => {
            if let Some(cc) = country_of(&t) {
                return section(country(&cc, &title_case(&t)), SHOW);
            }
            if let Some(p) = place_of(&t) {
                return section(city(&p), SHOW);
            }
            section(about(&t), SHOW)
        }
    }
}

fn title_case(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn prefetch() {
    let _ = items(world());
    if let Ok(f) = local() {
        let _ = items(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(s: &str) -> String {
        fast_path(s).unwrap_or_else(|| "-".into())
    }

    #[test]
    fn reads_news_questions() {
        assert_eq!(fp("news"), "news(all)");
        assert_eq!(fp("what's the news today?"), "news(all)");
        assert_eq!(fp("any headlines"), "news(all)");
        assert_eq!(fp("world news"), "news(world)");
        assert_eq!(fp("whats happening in the world"), "news(world)");
        assert_eq!(fp("local news"), "news(local)");
        assert_eq!(fp("news around me"), "news(local)");
        assert_eq!(fp("latest on openai"), "news(about; openai)");
        assert_eq!(fp("news about the ukraine war"), "news(about; ukraine war)");
        assert_eq!(fp("kyiv news"), "news(about; kyiv)");
        assert_eq!(fp("what's happening in poland today"), "news(about; poland)");
        assert_eq!(fp("bitcoin news pls"), "news(about; bitcoin)");
    }

    #[test]
    fn leaves_other_prompts() {
        assert_eq!(fp("capital of france"), "-");
        assert_eq!(fp("what is 5 + 5"), "-");
        assert_eq!(fp("refactor the news module in this repo to use async and add tests for it"), "-");
    }

    #[test]
    fn parses_canonical() {
        assert_eq!(parse("news(all)").unwrap(), Scope::All);
        assert_eq!(parse("news(about; openai)").unwrap(), Scope::About("openai".into()));
        assert!(parse("news(about; )").is_err());
        assert!(parse("weather(x)").is_err());
    }

    #[test]
    fn parses_google_rss() {
        let xml = r#"<rss><channel><item><title>Big thing happens - Reuters</title><link>x</link><pubDate>Tue, 15 Dec 2026 03:00:55 GMT</pubDate><source url="https://reuters.com">Reuters</source></item><item><title>Q&amp;A on &quot;stuff&quot; - AP</title><pubDate>Tue, 15 Dec 2026 02:00:00 GMT</pubDate><source url="x">AP</source></item></channel></rss>"#;
        let items = parse_rss(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Big thing happens");
        assert_eq!(items[0].source, "Reuters");
        assert_eq!(items[1].title, "Q&A on \"stuff\"");
        let at = items[0].at.unwrap();
        assert_eq!(render("World", &items, 5, at + 7200), "World:\n• Big thing happens — Reuters, 2h ago\n• Q&A on \"stuff\" — AP, 3h ago");
        let mut old = items.clone();
        old.push(Item { title: "Ancient".into(), source: "X".into(), at: Some(at - 5 * 86_400) });
        assert!(!render("W", &old, 5, at + 60).contains("Ancient"));
        let xml = r#"<item><title>Photo story - ZAXID.NET</title><source url="x">Zaxid.net</source></item>"#;
        assert_eq!(parse_rss(xml)[0].title, "Photo story");
    }

    #[test]
    fn dates() {
        assert_eq!(rfc2822("Thu, 01 Jan 1970 00:00:10 GMT"), Some(10));
        assert_eq!(rfc2822("Thu, 01 Jan 1970 01:00:00 +0100"), Some(0));
        assert_eq!(civil(days_from_civil(2026, 12, 15)), (2026, 12, 15));
    }

    #[test]
    fn editions() {
        unsafe { std::env::remove_var("OH_NEWS_LANG") };
        assert_eq!(edition("UA"), "hl=uk&gl=UA&ceid=UA:uk");
        assert_eq!(edition("US"), "hl=en-US&gl=US&ceid=US:en");
        assert_eq!(edition("BR"), "hl=pt-BR&gl=BR&ceid=BR:pt");
    }
}
