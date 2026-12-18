use crate::config::cache_dir;
use crate::geo::{self, Home, Place};
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_PLACE_WORDS: usize = 4;
const PREPS: [&str; 5] = ["in", "for", "at", "near", "around"];
const NOUNS: [&str; 5] = ["weather", "forecast", "temperature", "temp", "temps"];
const WEEKDAYS: [[&str; 2]; 7] = [
    ["monday", "mon"],
    ["tuesday", "tue"],
    ["wednesday", "wed"],
    ["thursday", "thu"],
    ["friday", "fri"],
    ["saturday", "sat"],
    ["sunday", "sun"],
];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

const FILLER: &[&str] = &[
    "weather", "forecast", "temperature", "temp", "temps", "what", "whats", "what's", "how", "hows", "how's", "is",
    "it", "its", "it's", "be", "will", "would", "going", "gonna", "supposed", "to", "the", "a", "an", "like", "there",
    "any", "do", "does", "did", "i", "we", "you", "need", "should", "take", "bring", "wear", "umbrella", "jacket",
    "coat", "rain", "raining", "rainy", "snow", "snowing", "snowy", "sun", "sunny", "cloud", "cloudy", "clouds",
    "wind", "windy", "storm", "storms", "stormy", "hot", "cold", "warm", "chilly", "freezing", "nice", "outside",
    "out", "here", "now", "right", "currently", "current", "today", "tonight", "tomorrow", "morning", "afternoon",
    "evening", "night", "this", "next", "on", "at", "in", "for", "near", "around", "weekend", "week", "day", "days",
    "after", "me", "tell", "check", "get", "show", "please", "pls", "hey", "bro", "yo", "of", "and", "or", "expected",
    "expect", "chance", "chances", "precipitation", "humid", "humidity", "fog", "foggy", "frost", "ice", "icy",
    "hail", "thunder", "thunderstorm", "degrees", "celsius", "fahrenheit", "much", "many", "high", "low", "max",
    "min", "are", "am", "was", "my", "our", "area", "location", "so", "too", "very", "really", "ok", "okay",
    "can", "could", "may", "might", "still", "later", "soon", "outdoors", "walk", "run", "go", "going", "rainfall",
    "shorts", "sunglasses", "sunscreen", "drizzle", "gloves", "hat", "scarf", "mon", "tue", "wed", "thu", "fri",
    "sat", "sun", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday", "with", "about",
];

static IN_DAYS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" in (\d+) days? ").unwrap());
static CANON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^weather\((.+), ([a-z0-9+]+)\)$").unwrap());
static REFRESHING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn words(text: &str) -> Vec<String> {
    let clean: String = text
        .to_lowercase()
        .replace('’', "'")
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '\'' || c == '-' { c } else { ' ' })
        .collect();
    clean.split_whitespace().map(|w| w.trim_matches(|c| c == '\'' || c == '-').to_string()).filter(|w| !w.is_empty()).collect()
}

fn filler(w: &str) -> bool {
    FILLER.contains(&w) || w.chars().all(|c| c.is_ascii_digit())
}

fn run_from(w: &[String], start: usize) -> Vec<&str> {
    w.iter().skip(start).take_while(|x| !filler(x)).take(MAX_PLACE_WORDS).map(String::as_str).collect()
}

fn place_of(w: &[String]) -> String {
    for (i, x) in w.iter().enumerate() {
        if PREPS.contains(&x.as_str()) || NOUNS.contains(&x.as_str()) {
            let run = run_from(w, i + 1);
            if !run.is_empty() {
                return run.join(" ");
            }
        }
    }
    let lead = run_from(w, 0);
    if lead.is_empty() { "here".into() } else { format!("{}?", lead.join(" ")) }
}

fn when_of(w: &[String]) -> String {
    let has = |s: &str| w.iter().any(|x| x == s);
    let joined = format!(" {} ", w.join(" "));
    if joined.contains(" day after tomorrow ") {
        return "+2".into();
    }
    if let Some(c) = IN_DAYS.captures(&joined)
        && let Ok(n) = c[1].parse::<u32>()
    {
        return format!("+{n}");
    }
    if has("tomorrow") {
        return "tomorrow".into();
    }
    if has("tonight") || joined.contains(" this evening ") || joined.contains(" this night ") {
        return "tonight".into();
    }
    if has("weekend") {
        return "weekend".into();
    }
    if has("week") || joined.contains(" next days ") || joined.contains(" 7 days ") {
        return "week".into();
    }
    if let Some(d) = WEEKDAYS.iter().find(|d| has(d[0]) || has(d[1])) {
        return d[1].into();
    }
    if has("now") || has("currently") || has("current") || has("outside") {
        return "now".into();
    }
    "today".into()
}

pub fn fast_path(text: &str) -> Option<String> {
    let w = words(text);
    if w.is_empty() {
        return None;
    }
    Some(format!("weather({}, {})", place_of(&w), when_of(&w)))
}

pub fn needs_home(text: &str) -> bool {
    let Some((target, _)) = fast_path(text).and_then(|o| parse(&o).ok()) else {
        return false;
    };
    match target.strip_suffix('?') {
        _ if target == "here" => true,
        Some(name) => geo::index().map(|i| i.search(name).is_empty()).unwrap_or(true),
        None => false,
    }
}

fn parse(output: &str) -> Result<(String, String)> {
    let c = CANON.captures(output.trim()).ok_or_else(|| anyhow!("not a weather request: {output}"))?;
    Ok((c[1].to_string(), c[2].to_string()))
}

fn home_or_bail(home: &Option<Home>) -> Result<Place> {
    match home {
        Some(Home::Set(p)) => Ok(p.clone()),
        Some(Home::Declined) => {
            bail!("You chose not to save a location. Name a place (weather in Lviv), or run `oh config` to set one")
        }
        None => bail!("No location saved yet. Run `oh config` to set it, or name a place: weather in Lviv"),
    }
}

fn resolve(target: &str, home: &Option<Home>) -> Result<Place> {
    if target == "here" {
        return home_or_bail(home);
    }
    let weak = target.ends_with('?');
    let name = target.trim_end_matches('?');
    let mine = match home {
        Some(Home::Set(p)) => Some(p),
        _ => None,
    };
    let idx = geo::index()?;
    if let Some(p) = geo::prefer(&idx.search(name), mine) {
        return Ok(p.clone());
    }
    if weak {
        return home_or_bail(home);
    }
    bail!("Don't know a place called \"{name}\" (cities over 15,000 people). Try a bigger city nearby, or add the country: weather in Paris, France")
}

fn label(p: &Place, home: Option<&Place>) -> String {
    match home {
        Some(h) if h.id == p.id || h.cc == p.cc => p.name.clone(),
        _ if p.country.is_empty() => p.name.clone(),
        _ => format!("{}, {}", p.name, p.country),
    }
}

pub fn finish(output: &str) -> Result<String> {
    let (target, when) = parse(output)?;
    let home = geo::home();
    let place = resolve(&target, &home)?;
    let mine = match &home {
        Some(Home::Set(p)) => Some(p),
        _ => None,
    };
    let imperial = mine.unwrap_or(&place).imperial();
    let f = forecast(&place, imperial)?;
    render(&f, &label(&place, mine), &when, now_secs())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Hourly {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default)]
    pub temperature_2m: Vec<Option<f64>>,
    #[serde(default)]
    pub precipitation_probability: Vec<Option<f64>>,
    #[serde(default)]
    pub weather_code: Vec<Option<f64>>,
    #[serde(default)]
    pub wind_speed_10m: Vec<Option<f64>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Daily {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default)]
    pub weather_code: Vec<Option<f64>>,
    #[serde(default)]
    pub temperature_2m_max: Vec<Option<f64>>,
    #[serde(default)]
    pub temperature_2m_min: Vec<Option<f64>>,
    #[serde(default)]
    pub precipitation_probability_max: Vec<Option<f64>>,
    #[serde(default)]
    pub precipitation_sum: Vec<Option<f64>>,
    #[serde(default)]
    pub wind_speed_10m_max: Vec<Option<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Forecast {
    pub utc_offset_seconds: i64,
    pub hourly: Hourly,
    pub daily: Daily,
    #[serde(default)]
    pub daily_units: HashMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Cached {
    fetched: u64,
    place: Place,
    forecast: Forecast,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn ttl() -> u64 {
    let h = std::env::var("OH_WEATHER_TTL_H").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(12.0);
    (h.max(0.0) * 3600.0) as u64
}

fn cache_path(p: &Place, imperial: bool) -> PathBuf {
    cache_dir().join("weather").join(format!("{}-{}.json", p.id, if imperial { "us" } else { "metric" }))
}

fn url(p: &Place, imperial: bool) -> String {
    let base = std::env::var("OH_WEATHER_URL").unwrap_or_else(|_| "https://api.open-meteo.com/v1/forecast".into());
    let units = if imperial { "&temperature_unit=fahrenheit&wind_speed_unit=mph&precipitation_unit=inch" } else { "" };
    format!(
        "{base}?latitude={:.2}&longitude={:.2}&hourly=temperature_2m,precipitation_probability,weather_code,wind_speed_10m&daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,precipitation_sum,wind_speed_10m_max&timezone=auto&forecast_days=8{units}",
        p.lat, p.lon
    )
}

pub fn refresh(p: &Place, imperial: bool) -> Result<Forecast> {
    let u = url(p, imperial);
    let body = ureq::get(&u)
        .config()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .call()
        .context("weather service unreachable")?
        .into_body()
        .read_to_string()?;
    let forecast: Forecast = serde_json::from_str(&body).context("weather service sent an unexpected answer")?;
    let path = cache_path(p, imperial);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let c = Cached { fetched: now_secs(), place: p.clone(), forecast };
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(&c)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(c.forecast)
}

fn refresh_in_background(p: &Place, imperial: bool) {
    let path = cache_path(p, imperial);
    if !REFRESHING.lock().map(|mut s| s.insert(path.clone())).unwrap_or(false) {
        return;
    }
    let p = p.clone();
    std::thread::spawn(move || {
        if let Err(e) = refresh(&p, imperial) {
            eprintln!("oh: weather refresh for {} failed: {e:#}", p.name);
        }
        if let Ok(mut s) = REFRESHING.lock() {
            s.remove(&path);
        }
    });
}

fn covers_today(f: &Forecast, now: u64) -> bool {
    let (today, _) = local(now, f.utc_offset_seconds);
    f.daily.time.contains(&date_str(today))
}

pub fn forecast(p: &Place, imperial: bool) -> Result<Forecast> {
    let now = now_secs();
    let cached: Option<Cached> =
        std::fs::read_to_string(cache_path(p, imperial)).ok().and_then(|s| serde_json::from_str(&s).ok());
    match cached {
        Some(c) if now.saturating_sub(c.fetched) < ttl() => Ok(c.forecast),
        Some(c) if covers_today(&c.forecast, now) => {
            refresh_in_background(p, imperial);
            Ok(c.forecast)
        }
        _ => refresh(p, imperial),
    }
}

pub fn prefetch_home() {
    if let Some(p) = geo::home_place()
        && let Err(e) = forecast(&p, p.imperial())
    {
        eprintln!("oh: weather prefetch for {} failed: {e:#}", p.name);
    }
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
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn date_str(days: i64) -> String {
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn weekday(days: i64) -> usize {
    (days + 3).rem_euclid(7) as usize
}

fn day_name(days: i64) -> String {
    let (_, m, d) = civil(days);
    let wd = WEEKDAYS[weekday(days)][1];
    format!("{}{} {d} {}", wd[..1].to_uppercase(), &wd[1..], MONTHS[(m - 1) as usize])
}

fn local(now: u64, offset: i64) -> (i64, u32) {
    let t = now as i64 + offset;
    (t.div_euclid(86_400), (t.rem_euclid(86_400) / 3600) as u32)
}

fn describe(code: f64) -> &'static str {
    match code as i64 {
        0 => "clear",
        1 => "mostly clear",
        2 => "partly cloudy",
        3 => "overcast",
        45 | 48 => "fog",
        51 | 53 | 55 => "drizzle",
        56 | 57 => "freezing drizzle",
        61 => "light rain",
        63 => "rain",
        65 => "heavy rain",
        66 | 67 => "freezing rain",
        71 => "light snow",
        73 => "snow",
        75 => "heavy snow",
        77 => "snow grains",
        80 => "light showers",
        81 => "showers",
        82 => "heavy showers",
        85 | 86 => "snow showers",
        95 => "thunderstorm",
        96 | 99 => "thunderstorm with hail",
        _ => "mixed",
    }
}

fn snowy(code: f64) -> bool {
    matches!(code as i64, 71 | 73 | 75 | 77 | 85 | 86)
}

fn wet(code: f64) -> bool {
    code as i64 >= 51
}

struct Units {
    temp: String,
    wind: String,
    precip: String,
    windy: f64,
}

fn units(f: &Forecast) -> Units {
    let u = |k: &str, d: &str| f.daily_units.get(k).cloned().unwrap_or_else(|| d.to_string());
    let wind = u("wind_speed_10m_max", "km/h").replace("mp/h", "mph");
    let windy = if wind == "mph" { 12.0 } else { 20.0 };
    Units { temp: u("temperature_2m_max", "°C"), wind, precip: u("precipitation_sum", "mm"), windy }
}

fn at(v: &[Option<f64>], i: usize) -> Option<f64> {
    v.get(i).copied().flatten()
}

fn deg(t: f64) -> String {
    let r = t.round();
    format!("{}", if r == 0.0 { 0 } else { r as i64 })
}

fn temps(lo: f64, hi: f64, u: &Units) -> String {
    if deg(lo) == deg(hi) { format!("{} {}", deg(hi), u.temp) } else { format!("{}…{} {}", deg(lo), deg(hi), u.temp) }
}

fn precip(code: f64, prob: Option<f64>, sum: Option<f64>, u: &Units) -> String {
    let amount = sum.filter(|s| *s >= 0.1).map(|s| format!(" ({s:.1} {})", u.precip)).unwrap_or_default();
    match prob {
        Some(p) if wet(code) && p >= 20.0 => format!(", {p:.0}% chance{amount}"),
        Some(p) if p >= 20.0 => format!(", {} {p:.0}%{amount}", if snowy(code) { "snow" } else { "rain" }),
        _ if !amount.is_empty() => format!(",{amount}"),
        _ => String::new(),
    }
}

fn day_line(f: &Forecast, i: usize, u: &Units) -> Result<String> {
    let d = &f.daily;
    let (lo, hi) = at(&d.temperature_2m_min, i).zip(at(&d.temperature_2m_max, i)).ok_or_else(|| anyhow!("no forecast for that day"))?;
    let code = at(&d.weather_code, i).unwrap_or(-1.0);
    let mut s = format!("{}, {}", temps(lo, hi, u), describe(code));
    s.push_str(&precip(code, at(&d.precipitation_probability_max, i), at(&d.precipitation_sum, i), u));
    if let Some(w) = at(&d.wind_speed_10m_max, i).filter(|w| *w >= u.windy) {
        s.push_str(&format!(", wind up to {w:.0} {}", u.wind));
    }
    Ok(s)
}

fn hour_idx(f: &Forecast, days: i64, hour: u32) -> Option<usize> {
    let key = format!("{}T{hour:02}:00", date_str(days));
    f.hourly.time.iter().position(|t| *t == key)
}

fn now_line(f: &Forecast, today: i64, hour: u32, u: &Units) -> Option<String> {
    let h = &f.hourly;
    let i = hour_idx(f, today, hour)?;
    let t = at(&h.temperature_2m, i)?;
    let code = at(&h.weather_code, i).unwrap_or(-1.0);
    let mut s = format!("{} {}, {}", deg(t), u.temp, describe(code));
    if let Some(w) = at(&h.wind_speed_10m, i) {
        s.push_str(&format!(", wind {w:.0} {}", u.wind));
    }
    if !wet(code) {
        let next: Vec<usize> = (i + 1..=i + 3).filter(|j| *j < h.time.len()).collect();
        let p = next.iter().filter_map(|j| at(&h.precipitation_probability, *j)).fold(0.0, f64::max);
        if p >= 40.0 {
            let snow = next.iter().filter_map(|j| at(&h.weather_code, *j)).any(snowy);
            s.push_str(&format!(", {} likely within 3h ({p:.0}%)", if snow { "snow" } else { "rain" }));
        }
    }
    Some(s)
}

fn tonight(f: &Forecast, today: i64, hour: u32, u: &Units) -> Result<String> {
    let h = &f.hourly;
    let start = hour_idx(f, today, hour.max(18)).ok_or_else(|| anyhow!("no forecast for tonight"))?;
    let end = (start + 12).min(h.time.len());
    let slice = |v: &[Option<f64>]| (start..end).filter_map(|j| at(v, j)).collect::<Vec<f64>>();
    let t = slice(&h.temperature_2m);
    if t.is_empty() {
        bail!("no forecast for tonight");
    }
    let lo = t.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = t.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let code = slice(&h.weather_code).into_iter().fold(-1.0, f64::max);
    let prob = slice(&h.precipitation_probability).into_iter().reduce(f64::max);
    Ok(format!("{}, {}{}", temps(lo, hi, u), describe(code), precip(code, prob, None, u)))
}

pub fn render(f: &Forecast, label: &str, when: &str, now: u64) -> Result<String> {
    let u = units(f);
    let (today, hour) = local(now, f.utc_offset_seconds);
    let ahead = f.daily.time.len().saturating_sub(1);
    let day = |off: i64| -> Result<usize> {
        let d = date_str(today + off);
        f.daily.time.iter().position(|t| *t == d).ok_or_else(|| anyhow!("The forecast only covers the next {ahead} days"))
    };
    let dated = |off: i64| -> Result<String> { Ok(format!("{}: {}", day_name(today + off), day_line(f, day(off)?, &u)?)) };
    let wd = weekday(today) as i64;
    Ok(match when {
        "now" => format!("{label} now: {}", now_line(f, today, hour, &u).ok_or_else(|| anyhow!("no forecast for this hour"))?),
        "today" => {
            let mut s = format!("{label} today: {}", day_line(f, day(0)?, &u)?);
            if let Some(n) = now_line(f, today, hour, &u) {
                s.push_str(&format!(" · now {n}"));
            }
            s
        }
        "tonight" => format!("{label} tonight: {}", tonight(f, today, hour, &u)?),
        "tomorrow" => format!("{label} tomorrow, {}", dated(1)?),
        "weekend" => {
            let offs: Vec<i64> = if wd == 6 { vec![0] } else { vec![5 - wd, 6 - wd] };
            let lines = offs.iter().map(|o| dated(*o)).collect::<Result<Vec<_>>>()?;
            format!("{label} weekend:\n{}", lines.join("\n"))
        }
        "week" => {
            let lines: Vec<String> = (0..7.min(ahead as i64 + 1)).filter_map(|o| dated(o).ok()).collect();
            format!("{label} this week:\n{}", lines.join("\n"))
        }
        w if w.starts_with('+') => {
            let off: i64 = w[1..].parse().map_err(|_| anyhow!("bad day offset {w}"))?;
            format!("{label} {}", dated(off)?)
        }
        w => {
            let target = WEEKDAYS.iter().position(|d| d[1] == w).ok_or_else(|| anyhow!("unknown time {w}"))? as i64;
            format!("{label} {}", dated((target - wd).rem_euclid(7))?)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(s: &str) -> String {
        fast_path(s).unwrap()
    }

    #[test]
    fn reads_place_and_time() {
        assert_eq!(fp("will it rain tomorrow"), "weather(here, tomorrow)");
        assert_eq!(fp("what's the weather like"), "weather(here, today)");
        assert_eq!(fp("is it cold outside"), "weather(here, now)");
        assert_eq!(fp("weather in Lviv this weekend"), "weather(lviv, weekend)");
        assert_eq!(fp("how's the weather in New York City tomorrow?"), "weather(new york city, tomorrow)");
        assert_eq!(fp("will it snow in kyiv on friday"), "weather(kyiv, fri)");
        assert_eq!(fp("kyiv weather"), "weather(kyiv?, today)");
        assert_eq!(fp("weather paris france next week"), "weather(paris france, week)");
        assert_eq!(fp("do I need an umbrella in 3 days"), "weather(here, +3)");
        assert_eq!(fp("forecast for the day after tomorrow"), "weather(here, +2)");
        assert_eq!(fp("rain tonight?"), "weather(here, tonight)");
    }

    #[test]
    fn knows_when_home_is_needed() {
        assert!(needs_home("will it rain tomorrow"));
        assert!(!needs_home("weather in lviv"));
    }

    #[test]
    fn calendar_math() {
        assert_eq!(date_str(0), "1970-01-01");
        assert_eq!(weekday(0), 3);
        let d = 20_437;
        assert_eq!(date_str(d), "2025-12-15");
        assert_eq!(day_name(d), "Mon 15 Dec");
        assert_eq!(date_str(d + 17), "2026-01-01");
    }

    fn sample() -> Forecast {
        let days: Vec<String> = (0..8).map(|i| date_str(20_437 + i)).collect();
        let hours: Vec<String> = (0..8 * 24).map(|i| format!("{}T{:02}:00", date_str(20_437 + i / 24), i % 24)).collect();
        let n = hours.len();
        let mut code = vec![Some(3.0); n];
        code[13] = Some(61.0);
        let mut prob = vec![Some(10.0); n];
        prob[13] = Some(70.0);
        Forecast {
            utc_offset_seconds: 7200,
            hourly: Hourly {
                time: hours,
                temperature_2m: (0..n).map(|i| Some(i as f64 % 24.0 / 4.0 - 2.0)).collect(),
                precipitation_probability: prob,
                weather_code: code,
                wind_speed_10m: vec![Some(11.6); n],
            },
            daily: Daily {
                time: days,
                weather_code: vec![Some(3.0), Some(71.0), Some(0.0), Some(61.0), Some(3.0), Some(2.0), Some(1.0), Some(0.0)],
                temperature_2m_max: vec![Some(2.4); 8],
                temperature_2m_min: vec![Some(-3.2); 8],
                precipitation_probability_max: vec![Some(10.0), Some(80.0), Some(0.0), Some(55.0), Some(25.0), Some(0.0), Some(0.0), Some(0.0)],
                precipitation_sum: vec![Some(0.0), Some(2.3), Some(0.0), Some(1.0), Some(0.0), Some(0.0), Some(0.0), Some(0.0)],
                wind_speed_10m_max: vec![Some(25.0), Some(10.0), Some(10.0), Some(10.0), Some(10.0), Some(10.0), Some(10.0), Some(10.0)],
            },
            daily_units: HashMap::new(),
        }
    }

    const MON_10_LOCAL: u64 = 20_437 * 86_400 + 8 * 3600;

    #[test]
    fn renders_essentials() {
        let f = sample();
        assert_eq!(
            render(&f, "Kyiv", "today", MON_10_LOCAL).unwrap(),
            "Kyiv today: -3…2 °C, overcast, wind up to 25 km/h · now 1 °C, overcast, wind 12 km/h, rain likely within 3h (70%)"
        );
        assert_eq!(render(&f, "Kyiv", "tomorrow", MON_10_LOCAL).unwrap(), "Kyiv tomorrow, Tue 16 Dec: -3…2 °C, light snow, 80% chance (2.3 mm)");
        assert_eq!(render(&f, "Kyiv", "thu", MON_10_LOCAL).unwrap(), "Kyiv Thu 18 Dec: -3…2 °C, light rain, 55% chance (1.0 mm)");
        assert_eq!(render(&f, "Kyiv", "+4", MON_10_LOCAL).unwrap(), "Kyiv Fri 19 Dec: -3…2 °C, overcast, rain 25%");
        let we = render(&f, "Kyiv", "weekend", MON_10_LOCAL).unwrap();
        assert!(we.starts_with("Kyiv weekend:\nSat 20 Dec:") && we.contains("\nSun 21 Dec:"));
        assert_eq!(render(&f, "Kyiv", "week", MON_10_LOCAL).unwrap().lines().count(), 8);
        assert!(render(&f, "Kyiv", "tonight", MON_10_LOCAL).unwrap().starts_with("Kyiv tonight: "));
        assert!(render(&f, "Kyiv", "+9", MON_10_LOCAL).is_err());
    }

    #[test]
    fn parses_canonical_form() {
        assert_eq!(parse("weather(new york, +3)").unwrap(), ("new york".into(), "+3".into()));
        assert!(parse("2+2").is_err());
    }
}
