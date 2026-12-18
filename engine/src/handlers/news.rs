use super::topics::Topic;
use crate::config::cache_dir;
use crate::geo::{self, Place};
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SHOW: usize = 5;
const SHOW_EACH: usize = 3;
const MAX_TITLE: usize = 140;
const MAX_AGE: u64 = 86_400;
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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub title: String,
    pub source: String,
    pub at: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub link: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Related>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Related {
    pub title: String,
    pub source: String,
    pub link: String,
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
static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<link>(.*?)</link>").unwrap());
static DESC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<description>(.*?)</description>").unwrap());
static ANCHOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<a href="([^"]+)"[^>]*>(.*?)</a>(?:\s|&nbsp;|\u{a0})*(?:<font[^>]*>(.*?)</font>)?"#).unwrap()
});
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
            let link = LINK.captures(body).map(|l| unescape(&l[1])).unwrap_or_default();
            let desc = DESC.captures(body).map(|d| unescape(&d[1])).unwrap_or_default();
            let related = ANCHOR
                .captures_iter(&desc)
                .filter_map(|a| {
                    let t = unescape(&TAGS.replace_all(&a[2], ""));
                    let s = a.get(3).map(|s| unescape(&TAGS.replace_all(s.as_str(), ""))).unwrap_or_default();
                    (!t.is_empty() && a[1].starts_with("http")).then(|| Related { title: t, source: s, link: unescape(&a[1]) })
                })
                .filter(|r| r.link != link)
                .collect();
            (!title.is_empty()).then_some(Item { title, source, at, link, related })
        })
        .collect()
}

pub struct Lang {
    pub code: &'static str,
    pub name: &'static str,
    pub native: &'static str,
    editions: &'static [(&'static str, &'static str, &'static str)],
}

impl Lang {
    pub fn label(&self) -> String {
        if self.native == self.name { self.name.to_string() } else { format!("{} ({})", self.name, self.native) }
    }
}

const fn lang(
    code: &'static str,
    name: &'static str,
    native: &'static str,
    editions: &'static [(&'static str, &'static str, &'static str)],
) -> Lang {
    Lang { code, name, native, editions }
}

pub static LANGS: [Lang; 44] = [
    lang("en", "English", "English", &[("US", "en-US", "US:en"), ("GB", "en-GB", "GB:en"), ("IN", "en-IN", "IN:en"), ("AU", "en-AU", "AU:en"), ("CA", "en-CA", "CA:en")]),
    lang("es", "Spanish", "Español", &[("ES", "es", "ES:es"), ("MX", "es-419", "MX:es-419"), ("AR", "es-419", "AR:es-419"), ("US", "es-419", "US:es-419")]),
    lang("fr", "French", "Français", &[("FR", "fr", "FR:fr"), ("BE", "fr", "BE:fr"), ("CA", "fr-CA", "CA:fr"), ("CH", "fr", "CH:fr")]),
    lang("de", "German", "Deutsch", &[("DE", "de", "DE:de"), ("AT", "de", "AT:de"), ("CH", "de", "CH:de")]),
    lang("it", "Italian", "Italiano", &[("IT", "it", "IT:it")]),
    lang("pt", "Portuguese", "Português", &[("BR", "pt-BR", "BR:pt-419"), ("PT", "pt-PT", "PT:pt-150")]),
    lang("nl", "Dutch", "Nederlands", &[("NL", "nl", "NL:nl"), ("BE", "nl", "BE:nl")]),
    lang("sv", "Swedish", "Svenska", &[("SE", "sv", "SE:sv")]),
    lang("no", "Norwegian", "Norsk", &[("NO", "no", "NO:no")]),
    lang("fi", "Finnish", "Suomi", &[("FI", "fi-FI", "FI:fi")]),
    lang("pl", "Polish", "Polski", &[("PL", "pl", "PL:pl")]),
    lang("cs", "Czech", "Čeština", &[("CZ", "cs", "CZ:cs")]),
    lang("sk", "Slovak", "Slovenčina", &[("SK", "sk", "SK:sk")]),
    lang("hu", "Hungarian", "Magyar", &[("HU", "hu", "HU:hu")]),
    lang("ro", "Romanian", "Română", &[("RO", "ro", "RO:ro")]),
    lang("bg", "Bulgarian", "Български", &[("BG", "bg", "BG:bg")]),
    lang("sr", "Serbian", "Српски", &[("RS", "sr", "RS:sr")]),
    lang("sl", "Slovenian", "Slovenščina", &[("SI", "sl", "SI:sl")]),
    lang("lt", "Lithuanian", "Lietuvių", &[("LT", "lt", "LT:lt")]),
    lang("lv", "Latvian", "Latviešu", &[("LV", "lv", "LV:lv")]),
    lang("et", "Estonian", "Eesti", &[("EE", "et-EE", "EE:et")]),
    lang("el", "Greek", "Ελληνικά", &[("GR", "el", "GR:el")]),
    lang("tr", "Turkish", "Türkçe", &[("TR", "tr", "TR:tr")]),
    lang("uk", "Ukrainian", "Українська", &[("UA", "uk", "UA:uk")]),
    lang("ru", "Russian", "Русский", &[("RU", "ru", "RU:ru"), ("UA", "ru", "UA:ru")]),
    lang("he", "Hebrew", "עברית", &[("IL", "he", "IL:he")]),
    lang("ar", "Arabic", "العربية", &[("EG", "ar", "EG:ar"), ("SA", "ar", "SA:ar"), ("AE", "ar", "AE:ar"), ("LB", "ar", "LB:ar")]),
    lang("hi", "Hindi", "हिन्दी", &[("IN", "hi", "IN:hi")]),
    lang("bn", "Bengali", "বাংলা", &[("BD", "bn", "BD:bn"), ("IN", "bn", "IN:bn")]),
    lang("ta", "Tamil", "தமிழ்", &[("IN", "ta", "IN:ta")]),
    lang("te", "Telugu", "తెలుగు", &[("IN", "te", "IN:te")]),
    lang("ml", "Malayalam", "മലയാളം", &[("IN", "ml", "IN:ml")]),
    lang("mr", "Marathi", "मराठी", &[("IN", "mr", "IN:mr")]),
    lang("gu", "Gujarati", "ગુજરાતી", &[("IN", "gu-IN", "IN:gu")]),
    lang("ja", "Japanese", "日本語", &[("JP", "ja", "JP:ja")]),
    lang("ko", "Korean", "한국어", &[("KR", "ko", "KR:ko")]),
    lang("zh-Hans", "Chinese (Simplified)", "简体中文", &[("CN", "zh-CN", "CN:zh-Hans")]),
    lang("zh-Hant", "Chinese (Traditional)", "繁體中文", &[("TW", "zh-TW", "TW:zh-Hant"), ("HK", "zh-HK", "HK:zh-Hant")]),
    lang("id", "Indonesian", "Bahasa Indonesia", &[("ID", "id", "ID:id")]),
    lang("ms", "Malay", "Bahasa Melayu", &[("MY", "ms-MY", "MY:ms")]),
    lang("vi", "Vietnamese", "Tiếng Việt", &[("VN", "vi", "VN:vi")]),
    lang("th", "Thai", "ไทย", &[("TH", "th", "TH:th")]),
    lang("fil", "Filipino", "Filipino", &[]),
    lang("da", "Danish", "Dansk", &[]),
];

const LATAM: [&str; 18] = ["MX", "AR", "CO", "CL", "PE", "VE", "EC", "GT", "CU", "BO", "DO", "HN", "PY", "SV", "NI", "CR", "PA", "UY"];

pub fn lang_by_code(code: &str) -> Option<&'static Lang> {
    LANGS.iter().find(|l| l.code.eq_ignore_ascii_case(code) && !l.editions.is_empty())
}

fn normalize_code(raw: &str, cc: &str) -> String {
    let lower = raw.to_lowercase();
    let base = lower.split('-').next().unwrap_or("");
    match base {
        "zh" if lower.contains("tw")
            || lower.contains("hk")
            || matches!(cc, "TW" | "HK" | "MO") =>
        {
            "zh-Hant".into()
        }
        "zh" => "zh-Hans".into(),
        "nb" | "nn" => "no".into(),
        "iw" => "he".into(),
        "in" => "id".into(),
        b => b.to_string(),
    }
}

pub fn languages_for(cc: &str) -> Vec<&'static Lang> {
    let mut out: Vec<&'static Lang> = Vec::new();
    for raw in geo::country_languages(cc) {
        if let Some(l) = lang_by_code(&normalize_code(&raw, cc))
            && !out.iter().any(|x| x.code == l.code)
            && out.len() < 8
        {
            out.push(l);
        }
    }
    if let Some(en) = lang_by_code("en")
        && !out.iter().any(|x| x.code == "en")
    {
        out.push(en);
    }
    out
}

pub fn find_langs(query: &str) -> Vec<&'static Lang> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let hit = |l: &&Lang| {
        let (n, v) = (l.name.to_lowercase(), l.native.to_lowercase());
        n.starts_with(&q) || v.starts_with(&q) || l.code.eq_ignore_ascii_case(&q) || (q.len() >= 3 && (n.contains(&q) || v.contains(&q)))
    };
    LANGS.iter().filter(|l| !l.editions.is_empty()).filter(hit).take(8).collect()
}

pub fn languages() -> Vec<&'static Lang> {
    LANGS.iter().filter(|l| !l.editions.is_empty()).collect()
}

pub fn unsupported(query: &str) -> bool {
    let q = query.trim().to_lowercase();
    LANGS.iter().any(|l| {
        l.editions.is_empty()
            && (l.name.to_lowercase().starts_with(&q) || l.native.to_lowercase().starts_with(&q))
    })
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Prefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, deserialize_with = "super::topics::deserialize")]
    pub topics: Vec<Topic>,
}

pub fn prefs_path() -> PathBuf {
    crate::config::config_dir().join("news.json")
}

pub fn prefs() -> Option<Prefs> {
    serde_json::from_str(&std::fs::read_to_string(prefs_path()).ok()?).ok()
}

pub fn save_prefs(p: &Prefs) -> Result<()> {
    let path = prefs_path();
    std::fs::create_dir_all(path.parent().unwrap_or(&crate::config::config_dir()))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(p)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn default_lang(cc: &str) -> &'static str {
    languages_for(cc).first().map(|l| l.code).unwrap_or("en")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edition {
    pub lang: &'static str,
    pub cc: &'static str,
    query: String,
}

pub fn edition_for(code: &str, cc: &str) -> Edition {
    let l = lang_by_code(code).or_else(|| lang_by_code("en")).unwrap_or(&LANGS[0]);
    let (ecc, hl, ceid) = l
        .editions
        .iter()
        .find(|e| e.0 == cc)
        .or_else(|| (l.code == "es" && LATAM.contains(&cc)).then(|| &l.editions[1]))
        .unwrap_or(&l.editions[0]);
    Edition { lang: l.code, cc: ecc, query: format!("hl={hl}&gl={ecc}&ceid={ceid}") }
}

fn user_edition() -> Edition {
    let cc = home().map(|p| p.cc).unwrap_or_else(|| "US".into());
    let forced = std::env::var("OH_NEWS_LANG").ok().filter(|l| !l.is_empty() && l != "local");
    let code = forced.or_else(|| prefs().and_then(|p| p.lang)).unwrap_or_else(|| default_lang(&cc).to_string());
    edition_for(&code, &cc)
}

fn gnews_base() -> String {
    std::env::var("OH_GNEWS_URL").unwrap_or_else(|_| "https://news.google.com/rss".into())
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn google(path_and_query: &str) -> Result<Vec<Item>> {
    let url = format!("{}{path_and_query}", gnews_base());
    let items = parse_rss(&get(&url, 8).or_else(|_| get(&url, 8))?);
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
            (!t.is_empty()).then(|| Item { title: unescape(&t), source: "Wikipedia".into(), ..Default::default() })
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
            Some(Item {
                title: a["title"].as_str()?.to_string(),
                source: a["domain"].as_str().unwrap_or("").into(),
                at,
                link: a["url"].as_str().unwrap_or("").into(),
                ..Default::default()
            })
        })
        .collect();
    if items.is_empty() {
        bail!("no articles");
    }
    Ok(items)
}

pub fn home_country() -> String {
    home().map(|p| p.cc).unwrap_or_else(|| "US".into())
}

fn home() -> Option<Place> {
    geo::home_place().or_else(|| {
        let tz = geo::system_tz()?;
        geo::index().ok()?.biggest_in_tz(&tz).cloned()
    })
}

struct Feed {
    key: String,
    label: String,
    fetch: Box<dyn Fn() -> Result<Vec<Item>> + Send + Sync>,
    ttl: u64,
}

fn slug(s: &str) -> String {
    s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(60).collect()
}

fn world(ed: &Edition) -> Feed {
    let q = ed.query.clone();
    let english = ed.lang == "en";
    Feed {
        key: format!("world-{}", ed.query),
        label: "World".into(),
        fetch: Box::new(move || {
            google(&format!("/headlines/section/topic/WORLD?{q}")).or_else(|e| if english { wikipedia_itn() } else { Err(e) })
        }),
        ttl: ttl(),
    }
}

fn local(ed: &Edition) -> Result<Feed> {
    let p = home().ok_or_else(|| anyhow!("Set your location with `oh config` for local news"))?;
    Ok(city(&p, ed))
}

fn recent(items: &[Item], now: u64) -> usize {
    items.iter().filter(|i| i.at.is_some_and(|a| now.saturating_sub(a) < MAX_AGE)).count()
}

fn city(p: &Place, ed: &Edition) -> Feed {
    let q = ed.query.clone();
    let name = p.name.clone();
    let home_edition = ed.cc == p.cc;
    Feed {
        key: format!("city-{}-{}", p.id, ed.query),
        label: format!("{}, {}", p.name, p.country),
        fetch: Box::new(move || {
            let mut items = Vec::new();
            if home_edition {
                items.extend(google(&format!("/headlines/section/geo/{}?{q}", enc(&name))).unwrap_or_default());
            }
            if recent(&items, now_secs()) < 3 {
                items.extend(google(&format!("/search?q={}+when:1d&{q}", enc(&name))).unwrap_or_default());
            }
            if home_edition && recent(&items, now_secs()) < 3 {
                items.extend(google(&format!("?{q}")).unwrap_or_default());
            }
            if items.is_empty() {
                bail!("no headlines");
            }
            Ok(items)
        }),
        ttl: ttl(),
    }
}

pub fn search_query(t: &Topic, lang: &str) -> String {
    let quote = |s: &str| {
        if s.contains(' ') {
            format!("\"{s}\"")
        } else {
            s.to_string()
        }
    };
    match (t.entry(), &t.query) {
        (Some(e), _) => {
            let mut terms = Vec::new();
            let local = e.label(lang);
            if lang != "en" && !local.eq_ignore_ascii_case(&e.name) {
                terms.push(quote(&local));
            }
            terms.push(quote(&e.name));
            terms.extend(e.aliases.iter().take(2).map(|a| quote(a)));
            terms.join(" OR ")
        }
        (None, Some(q)) => q.clone(),
        (None, None) => t.name.clone(),
    }
}

fn topic(t: &Topic, ed: &Edition) -> Feed {
    let q = ed.query.clone();
    let entry = t.entry();
    let section = entry.and_then(|e| e.section.clone());
    let text = search_query(t, ed.lang);
    let label = entry
        .map(|e| e.label(ed.lang))
        .unwrap_or_else(|| title_case(&t.name));
    let english = ed.lang == "en";
    Feed {
        key: format!("topic-{}-{}", slug(&text), ed.query),
        label,
        fetch: Box::new(move || match &section {
            Some(id) => google(&format!("/headlines/section/topic/{id}?{q}")),
            None => google(&format!("/search?q={}+when:1d&{q}", enc(&text))).or_else(|e| if english { gdelt(&text) } else { Err(e) }),
        }),
        ttl: ttl(),
    }
}

fn page_feeds(ed: &Edition) -> Vec<(Feed, usize)> {
    let topics = prefs().map(|p| p.topics).unwrap_or_default();
    let each = if topics.len() > 2 { 2 } else { SHOW_EACH };
    let mut v = Vec::new();
    if let Ok(f) = local(ed) {
        v.push((f, SHOW_EACH));
    }
    v.push((world(ed), SHOW_EACH));
    for t in &topics {
        v.push((topic(t, ed), each));
    }
    v
}

fn cache_path(key: &str) -> PathBuf {
    let k: String = key
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    cache_dir().join("news").join(format!("{k}.json"))
}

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

fn read_cache(key: &str) -> Option<Cached> {
    serde_json::from_str::<Cached>(&std::fs::read_to_string(cache_path(key)).ok()?).ok()
}

fn items(f: &Feed) -> Result<Vec<Item>> {
    let now = now_secs();
    match read_cache(&f.key) {
        Some(c) if now.saturating_sub(c.at) < f.ttl => Ok(c.items),
        stale => {
            if stale.is_some() {
                let _ = std::fs::remove_file(cache_path(&f.key));
            }
            refresh(f).with_context(|| format!("No news for {} right now", f.label))
        }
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
    for it in items.iter().filter(|i| i.at.is_none_or(|a| now.saturating_sub(a) < MAX_AGE)) {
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Story {
    pub summary: String,
    #[serde(default)]
    pub links: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestSection {
    pub key: String,
    pub label: String,
    pub stories: Vec<Story>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Digest {
    pub at: u64,
    pub by: String,
    pub lang: String,
    pub sections: Vec<DigestSection>,
}

pub struct Material {
    pub key: String,
    pub label: String,
    pub stories: Vec<Item>,
}

pub const DIGEST_EVERY: u64 = 4 * 3600;
const DIGEST_SHOWN: u64 = 6 * 3600;

fn digest_path() -> PathBuf {
    cache_dir().join("news-digest.json")
}

pub fn digest() -> Option<Digest> {
    serde_json::from_str(&std::fs::read_to_string(digest_path()).ok()?).ok()
}

pub fn save_digest(d: &Digest) -> Result<()> {
    let p = digest_path();
    std::fs::create_dir_all(p.parent().unwrap_or(&cache_dir()))?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(d)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

pub fn page_keys() -> Vec<String> {
    page_feeds(&user_edition()).iter().map(|(f, _)| f.key.clone()).collect()
}

pub fn digest_due() -> bool {
    let keys = page_keys();
    match digest() {
        Some(d) => {
            now_secs().saturating_sub(d.at) >= DIGEST_EVERY
                || keys.iter().any(|k| !d.sections.iter().any(|s| &s.key == k))
                || d.lang != user_edition().lang
        }
        None => true,
    }
}

fn fresh_items(items: &[Item], n: usize, now: u64) -> Vec<Item> {
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|i| i.at.is_none_or(|a| now.saturating_sub(a) < MAX_AGE))
        .filter(|i| seen.insert(i.title.to_lowercase().chars().filter(|c| c.is_alphanumeric()).take(40).collect::<String>()))
        .take(n)
        .cloned()
        .collect()
}

pub fn material() -> (String, Vec<Material>) {
    let ed = user_edition();
    let feeds = page_feeds(&ed);
    let now = now_secs();
    let out = std::thread::scope(|sc| {
        let hs: Vec<_> = feeds
            .iter()
            .map(|(f, n)| {
                sc.spawn(move || {
                    let items = refresh(f).or_else(|_| items(f)).ok()?;
                    let stories = fresh_items(&items, (*n + 2).max(5), now);
                    (!stories.is_empty()).then(|| Material { key: f.key.clone(), label: f.label.clone(), stories })
                })
            })
            .collect();
        hs.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
    });
    (ed.lang.to_string(), out)
}

pub fn links(it: &Item, n: usize) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let all = std::iter::once((it.source.clone(), it.link.clone())).chain(it.related.iter().map(|r| (r.source.clone(), r.link.clone())));
    for (s, l) in all {
        if l.is_empty() || out.iter().any(|(x, _)| x.eq_ignore_ascii_case(&s)) {
            continue;
        }
        let name = if s.is_empty() { "source".to_string() } else { s };
        out.push((name, l));
        if out.len() >= n {
            break;
        }
    }
    out
}

fn summarized(d: &DigestSection, n: usize) -> String {
    let mut out = vec![format!("{}:", d.label)];
    for st in d.stories.iter().take(n) {
        out.push(format!("• {}", st.summary.trim()));
        if !st.links.is_empty() {
            let l: Vec<String> = st.links.iter().map(|(name, url)| format!("[{name}]({url})")).collect();
            out.push(format!("  {}", l.join(" · ")));
        }
    }
    out.join("\n")
}

fn section(f: &Feed, n: usize) -> Result<String> {
    let items = items(f)?;
    let out = render(&f.label, &items, n, now_secs());
    if !out.contains('\n') {
        bail!("No fresh news for {} right now", f.label);
    }
    Ok(out)
}

fn page(ed: &Edition) -> Result<String> {
    let feeds = page_feeds(ed);
    let dg = digest().filter(|d| now_secs().saturating_sub(d.at) < DIGEST_SHOWN && d.lang == ed.lang);
    let dg = &dg;
    let parts: Vec<Result<String>> = std::thread::scope(|sc| {
        let hs: Vec<_> = feeds
            .iter()
            .map(|(f, n)| {
                sc.spawn(move || match dg.as_ref().and_then(|d| d.sections.iter().find(|s| s.key == f.key)) {
                    Some(s) if s.stories.is_empty() => Ok(format!("{}:\n• Nothing newsworthy in the last day", s.label)),
                    Some(s) => Ok(summarized(s, *n)),
                    None => section(f, *n),
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow!("news fetch crashed")))
            })
            .collect()
    });
    let ok: Vec<String> = parts.iter().filter_map(|p| p.as_ref().ok().cloned()).collect();
    if ok.is_empty() {
        return Err(parts.into_iter().find_map(|p| p.err()).unwrap_or_else(|| anyhow!("No news right now")));
    }
    Ok(ok.join("\n\n"))
}

pub fn finish(output: &str) -> Result<String> {
    let ed = user_edition();
    match parse(output)? {
        Scope::All | Scope::World | Scope::Local => page(&ed),
        Scope::About(t) => {
            let label = title_case(&t);
            let mut f = topic(&Topic::custom(&t, None, false), &ed);
            f.label = label;
            f.ttl = (ttl() / 4).max(600);
            f.key = format!("about-{}-{}", slug(&t), ed.query);
            section(&f, SHOW)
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

fn prune() {
    let now = now_secs();
    let Ok(rd) = std::fs::read_dir(cache_dir().join("news")) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let old = std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str::<Cached>(&s).ok())
            .is_none_or(|c| now.saturating_sub(c.at) >= ttl());
        if old {
            let _ = std::fs::remove_file(&p);
        }
    }
}

const RECHECK: Duration = Duration::from_secs(300);

pub fn keep_fresh() {
    loop {
        let ed = user_edition();
        let soon = ttl().saturating_sub(RECHECK.as_secs() * 2);
        let now = now_secs();
        for (f, _) in page_feeds(&ed) {
            let due = read_cache(&f.key).is_none_or(|c| now.saturating_sub(c.at) >= soon);
            if due && let Err(e) = refresh(&f) {
                eprintln!("oh: news refresh {}: {e:#}", f.label);
            }
        }
        prune();
        std::thread::sleep(RECHECK);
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
        old.push(Item { title: "Ancient".into(), source: "X".into(), at: Some(at - 5 * 86_400), ..Default::default() });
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
        assert_eq!(edition_for("uk", "UA").query, "hl=uk&gl=UA&ceid=UA:uk");
        assert_eq!(edition_for("en", "US").query, "hl=en-US&gl=US&ceid=US:en");
        assert_eq!(edition_for("en", "GB").query, "hl=en-GB&gl=GB&ceid=GB:en");
        assert_eq!(edition_for("en", "UA").query, "hl=en-US&gl=US&ceid=US:en");
        assert_eq!(edition_for("uk", "DE").query, "hl=uk&gl=UA&ceid=UA:uk");
        assert_eq!(edition_for("pt", "BR").query, "hl=pt-BR&gl=BR&ceid=BR:pt-419");
        assert_eq!(edition_for("es", "CO").query, "hl=es-419&gl=MX&ceid=MX:es-419");
        assert_eq!(edition_for("zh-Hant", "HK").query, "hl=zh-HK&gl=HK&ceid=HK:zh-Hant");
        assert_eq!(edition_for("da", "DK").lang, "en");
    }

    #[test]
    fn languages_and_topics() {
        assert_eq!(normalize_code("ru-UA", "UA"), "ru");
        assert_eq!(normalize_code("zh-TW", "TW"), "zh-Hant");
        assert_eq!(normalize_code("nb", "NO"), "no");
        let names = |v: Vec<&Lang>| v.into_iter().map(|l| l.code).collect::<Vec<_>>();
        assert_eq!(names(find_langs("ukr")), vec!["uk"]);
        assert_eq!(names(find_langs("укр")), vec!["uk"]);
        assert_eq!(names(find_langs("chinese")), vec!["zh-Hans", "zh-Hant"]);
        assert!(find_langs("danish").is_empty());
        assert!(unsupported("danish"));
    }
}
