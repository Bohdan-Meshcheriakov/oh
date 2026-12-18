use crate::config::cache_dir;
use crate::geo;
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UNITS_TSV: &str = include_str!("../../data/units.tsv");
const CURRENCIES_TSV: &str = include_str!("../../data/currencies.tsv");
const MAJOR: [&str; 11] = ["USD", "EUR", "GBP", "JPY", "CNY", "CHF", "CAD", "AUD", "INR", "UAH", "PLN"];

pub struct Unit {
    pub cat: &'static str,
    pub sym: &'static str,
    factor: f64,
    pair: &'static str,
}

struct Currency {
    code: &'static str,
    name: &'static str,
}

static UNITS: LazyLock<Vec<Unit>> = LazyLock::new(|| {
    UNITS_TSV
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() == 5).then(|| Unit { cat: f[0], sym: f[1], factor: f[2].parse().unwrap_or(1.0), pair: f[4] })
        })
        .collect()
});

static UNIT_KEYS: LazyLock<HashMap<String, Vec<usize>>> = LazyLock::new(|| {
    let mut m: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, l) in UNITS_TSV.lines().enumerate() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() != 5 {
            continue;
        }
        for k in std::iter::once(f[1]).chain(f[3].split('|')) {
            let k = k.trim().to_lowercase();
            if !k.is_empty() {
                let v = m.entry(k).or_default();
                if !v.contains(&i) {
                    v.push(i);
                }
            }
        }
    }
    m
});

static CURRENCIES: LazyLock<Vec<Currency>> = LazyLock::new(|| {
    CURRENCIES_TSV
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 2).then(|| Currency { code: f[0], name: f[1] })
        })
        .collect()
});

static CURRENCY_KEYS: LazyLock<HashMap<String, Vec<&'static str>>> = LazyLock::new(|| {
    let mut m: HashMap<String, Vec<&'static str>> = HashMap::new();
    for l in CURRENCIES_TSV.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 4 {
            continue;
        }
        let keys = std::iter::once(f[0])
            .chain(f[2].split(','))
            .chain(f[3].split('|'));
        for k in keys {
            let k = k.trim().to_lowercase();
            if !k.is_empty() {
                let v = m.entry(k).or_default();
                if !v.contains(&f[0]) {
                    v.push(f[0]);
                }
            }
        }
    }
    m
});

#[derive(Debug, Clone, PartialEq)]
enum Thing {
    Unit(usize),
    Money(&'static str),
}

impl Thing {
    fn cat(&self) -> &'static str {
        match self {
            Thing::Unit(i) => UNITS[*i].cat,
            Thing::Money(_) => "currency",
        }
    }

    fn sym(&self) -> &'static str {
        match self {
            Thing::Unit(i) => UNITS[*i].sym,
            Thing::Money(c) => c,
        }
    }
}

fn singular(k: &str) -> Option<&str> {
    k.strip_suffix("es").filter(|s| s.len() > 2).or_else(|| k.strip_suffix('s').filter(|s| s.len() > 1))
}

fn lookup(raw: &str) -> Vec<Thing> {
    let k = raw.trim().trim_start_matches("degrees ").trim_start_matches("degree ").trim();
    let k = k.strip_prefix("the ").unwrap_or(k).trim();
    let mut out = Vec::new();
    for key in [Some(k), singular(k)].into_iter().flatten() {
        if let Some(v) = UNIT_KEYS.get(key) {
            out.extend(v.iter().map(|&i| Thing::Unit(i)));
        }
        if let Some(v) = CURRENCY_KEYS.get(key) {
            let mut codes = v.clone();
            let home = if codes.len() > 1 { home_currency() } else { String::new() };
            codes.sort_by_key(|c| {
                if *c == home {
                    0
                } else {
                    MAJOR.iter().position(|m| m == c).map(|p| p + 1).unwrap_or(99)
                }
            });
            if let Some(c) = codes.first() {
                out.push(Thing::Money(c));
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn by_sym(sym: &str) -> Option<Thing> {
    if let Some(c) = CURRENCIES.iter().find(|c| c.code == sym) {
        return Some(Thing::Money(c.code));
    }
    UNITS.iter().position(|u| u.sym == sym).map(Thing::Unit)
}

static THOUSANDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d),(\d{3})\b").unwrap());
static DECIMAL_COMMA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d),(\d)").unwrap());
static PREFIX_SYMBOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(us\$|c\$|ca\$|a\$|au\$|nz\$|hk\$|s\$|r\$|mx\$|[$€£¥₴₹₩₽₺₪₦₱₫฿₸₾])\s*(\d[\d.]*)").unwrap()
});
static FEET_INCHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(\d)\s*(['"″′])"#).unwrap());
static GLUED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d)([^\d\s.,'\x22″′%-])").unwrap());
static ARROWS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*(->|→|=>|=)\s*").unwrap());
static LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(please |pls |hey |oh |can you |could you |quickly |convert |conversion |change |calculate |what is |what's |whats |what are |tell me |show me |how much is |how much are |скільки буде |скільки |сколько будет |сколько |переведи |конвертуй )+").unwrap()
});
static TRAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\s+(please|pls|now|today|currently|right now|exchange rate|rate|conversion|converted|equivalent|approximately|roughly|exactly|is|are))+$").unwrap()
});

fn normalize(text: &str) -> String {
    let t = text.trim().to_lowercase().replace('º', "°").replace('²', "2").replace('³', "3").replace('×', "x");
    let t = t.trim_end_matches(['?', '.', '!', ' ']).to_string();
    let t = THOUSANDS.replace_all(&t, "$1$2");
    let t = THOUSANDS.replace_all(&t, "$1$2");
    let t = DECIMAL_COMMA.replace_all(&t, "$1.$2");
    let t = PREFIX_SYMBOL.replace_all(&t, "$2 $1");
    let t = FEET_INCHES.replace_all(&t, "$1 $2 ");
    let t = GLUED.replace_all(&t, "$1 $2");
    let t = ARROWS.replace_all(&t, " = ");
    let mut t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    loop {
        let n = LEAD.replace(&t, "").to_string();
        let n = TRAIL.replace(&n, "").to_string();
        if n == t {
            break;
        }
        t = n;
    }
    t
}

fn word_number(w: &str) -> Option<f64> {
    Some(match w {
        "a" | "an" | "one" => 1.0,
        "two" => 2.0,
        "three" => 3.0,
        "four" => 4.0,
        "five" => 5.0,
        "six" => 6.0,
        "seven" => 7.0,
        "eight" => 8.0,
        "nine" => 9.0,
        "ten" => 10.0,
        "dozen" => 12.0,
        "hundred" => 100.0,
        "thousand" => 1000.0,
        "half" => 0.5,
        "quarter" => 0.25,
        _ => return None,
    })
}

fn multiplier(w: &str) -> Option<f64> {
    Some(match w {
        "k" | "thousand" | "тис" | "тисяч" | "тысяч" => 1e3,
        "million" | "millions" | "mln" | "mil" | "млн" => 1e6,
        "billion" | "billions" | "bn" | "млрд" => 1e9,
        _ => return None,
    })
}

fn number(words: &[&str]) -> Option<(f64, usize)> {
    let w = *words.first()?;
    let (mut n, mut used) = if let Ok(x) = w.parse::<f64>() {
        (x, 1)
    } else if (w == "half" && matches!(words.get(1), Some(&"a") | Some(&"an")))
        || (matches!(w, "a" | "an") && matches!(words.get(1), Some(&"half")))
    {
        (0.5, 2)
    } else if matches!(w, "a" | "an") && words.get(1).and_then(|x| word_number(x)).is_some_and(|x| x >= 12.0) {
        (word_number(words[1])?, 2)
    } else {
        (word_number(w)?, 1)
    };
    if let Some(m) = words.get(used).and_then(|x| multiplier(x)) {
        n *= m;
        used += 1;
    }
    Some((n, used))
}

struct Part {
    amount: f64,
    things: Vec<Thing>,
}

fn unit_span(words: &[&str]) -> Option<(Vec<Thing>, usize)> {
    for len in (1..=words.len().min(5)).rev() {
        let things = lookup(&words[..len].join(" "));
        if !things.is_empty() {
            return Some((things, len));
        }
    }
    None
}

fn quantity(words: &[&str], need_number: bool) -> Option<Vec<Part>> {
    if words.is_empty() {
        return None;
    }
    let (amount, used) = match number(words) {
        Some(n) => n,
        None if need_number => return None,
        None => (1.0, 0),
    };
    let rest = &words[used..];
    if rest.first() == Some(&"of") {
        return quantity_tail(amount, &rest[1..]);
    }
    quantity_tail(amount, rest)
}

fn quantity_tail(amount: f64, rest: &[&str]) -> Option<Vec<Part>> {
    let (things, len) = unit_span(rest)?;
    if len == rest.len() {
        return Some(vec![Part { amount, things }]);
    }
    let mut tail = &rest[len..];
    if tail.first() == Some(&"and") {
        tail = &tail[1..];
    }
    let more = quantity(tail, true)?;
    let mut out = vec![Part { amount, things }];
    out.extend(more);
    Some(out)
}

fn target(words: &[&str]) -> Vec<Thing> {
    let mut w = words;
    for skip in [&["how", "many"][..], &["how", "much"], &["many"], &["much"]] {
        if w.starts_with(skip) {
            w = &w[skip.len()..];
        }
    }
    if w.is_empty() || w.len() > 5 {
        return Vec::new();
    }
    lookup(&w.join(" "))
}

fn choose(parts: &[Part], to: &[Thing]) -> Option<(f64, Thing, Option<Thing>)> {
    let first = parts.first()?;
    for a in &first.things {
        let Some(unit_chain) = parts.iter().skip(1).map(|p| p.things.iter().find(|t| t.cat() == a.cat()).cloned()).collect::<Option<Vec<_>>>() else {
            continue;
        };
        if parts.len() > 1 && a.cat() == "currency" {
            continue;
        }
        let target = if to.is_empty() {
            None
        } else {
            match to.iter().find(|b| b.cat() == a.cat()) {
                Some(b) => Some(b.clone()),
                None => continue,
            }
        };
        if unit_chain.is_empty() {
            return Some((first.amount, a.clone(), target));
        }
        let last = unit_chain.last()?.clone();
        let (Thing::Unit(li), Thing::Unit(ai)) = (&last, a) else { continue };
        let mut total = first.amount * UNITS[*ai].factor;
        for (p, t) in parts.iter().skip(1).zip(&unit_chain) {
            let Thing::Unit(i) = t else { return None };
            total += p.amount * UNITS[*i].factor;
        }
        return Some((total / UNITS[*li].factor, last, target));
    }
    None
}

const CONNECTORS: [&str; 10] = ["to", "in", "into", "as", "=", "equals", "is", "в", "у", "на"];

fn canonical(amount: f64, from: &Thing, to: Option<&Thing>) -> String {
    format!("convert({}; {}; {})", trim_num(amount), from.sym(), to.map(|t| t.sym()).unwrap_or(""))
}

fn trim_num(x: f64) -> String {
    let s = format!("{x:.10}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

pub fn fast_path(text: &str) -> Option<String> {
    let t = normalize(text);
    let words: Vec<&str> = t.split_whitespace().collect();
    if words.is_empty() || words.len() > 16 {
        return None;
    }
    let (reverse, body): (bool, &[&str]) = if words.starts_with(&["how", "many"]) || words.starts_with(&["how", "much"]) {
        (true, &words[2..])
    } else {
        (false, &words[..])
    };
    if reverse {
        for i in 1..body.len() {
            if !matches!(body[i], "in" | "is" | "are" | "per" | "make" | "makes" | "=" | "equals" | "to" | "fit") {
                continue;
            }
            let mut to = &body[..i];
            while let Some(l) = to.last() {
                if matches!(*l, "are" | "is" | "there") {
                    to = &to[..to.len() - 1];
                } else {
                    break;
                }
            }
            let mut rest = &body[i + 1..];
            while let Some(f) = rest.first() {
                if matches!(*f, "in" | "a" | "an" | "one") && rest.len() > 1 && number(rest).is_none_or(|_| *f == "in") {
                    rest = &rest[1..];
                } else {
                    break;
                }
            }
            let to_things = target(to);
            if to_things.is_empty() {
                continue;
            }
            if let Some(parts) = quantity(rest, false)
                && let Some((n, a, Some(b))) = choose(&parts, &to_things)
            {
                return Some(canonical(n, &a, Some(&b)));
            }
        }
        return None;
    }
    for i in 1..words.len() {
        if !CONNECTORS.contains(&words[i]) {
            continue;
        }
        let to_things = target(&words[i + 1..]);
        if to_things.is_empty() {
            continue;
        }
        if let Some(parts) = quantity(&words[..i], false)
            && let Some((n, a, Some(b))) = choose(&parts, &to_things)
        {
            return Some(canonical(n, &a, Some(&b)));
        }
    }
    let parts = quantity(&words, true)?;
    let (n, a, _) = choose(&parts, &[])?;
    Some(canonical(n, &a, None))
}

static CANON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^convert\(\s*(-?[0-9]+(?:\.[0-9]+)?)\s*;\s*([^;]+?)\s*;\s*([^;]*?)\s*\)$").unwrap());

pub struct Request {
    amount: f64,
    from: Thing,
    to: Option<Thing>,
}

pub fn parse(output: &str) -> Result<Request> {
    let c = CANON.captures(output.trim()).ok_or_else(|| anyhow!("not a conversion: {output}"))?;
    let amount: f64 = c[1].parse()?;
    let from = by_sym(&c[2]).or_else(|| lookup(&c[2].to_lowercase()).into_iter().next()).ok_or_else(|| anyhow!("unknown unit {}", &c[2]))?;
    let to = if c[3].is_empty() {
        None
    } else {
        Some(by_sym(&c[3]).or_else(|| lookup(&c[3].to_lowercase()).into_iter().next()).ok_or_else(|| anyhow!("unknown unit {}", &c[3]))?)
    };
    if let Some(t) = &to
        && t.cat() != from.cat()
    {
        bail!("can't convert {} ({}) to {} ({})", from.sym(), from.cat(), t.sym(), t.cat());
    }
    Ok(Request { amount, from, to })
}

fn to_base(u: &Unit, x: f64) -> f64 {
    match (u.cat, u.sym) {
        ("temperature", "°C") => x + 273.15,
        ("temperature", "°F") => (x + 459.67) * 5.0 / 9.0,
        ("temperature", "°R") => x * 5.0 / 9.0,
        ("fuel", "L/100km") => 100.0 / x,
        _ => x * u.factor,
    }
}

fn from_base(u: &Unit, x: f64) -> f64 {
    match (u.cat, u.sym) {
        ("temperature", "°C") => x - 273.15,
        ("temperature", "°F") => x * 9.0 / 5.0 - 459.67,
        ("temperature", "°R") => x * 9.0 / 5.0,
        ("fuel", "L/100km") => 100.0 / x,
        _ => x / u.factor,
    }
}

fn group(int: &str) -> String {
    let (sign, digits) = int.strip_prefix('-').map(|d| ("-", d)).unwrap_or(("", int));
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

pub fn format(x: f64, money: bool) -> String {
    if !x.is_finite() {
        return "∞".into();
    }
    let a = x.abs();
    if a != 0.0 && !(1e-6..1e15).contains(&a) {
        return format!("{x:.4e}");
    }
    let decimals = if money && a >= 1.0 {
        2
    } else if a == 0.0 {
        0
    } else {
        (5 - a.log10().floor() as i32).clamp(0, 10) as usize
    };
    let s = format!("{x:.decimals$}");
    let s = if money && a >= 1.0 { s } else if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    let (int, frac) = s.split_once('.').map(|(i, f)| (i.to_string(), Some(f.to_string()))).unwrap_or((s.clone(), None));
    let int = if int.trim_start_matches('-').len() > 4 || money { group(&int) } else { int };
    match frac {
        Some(f) => format!("{int}.{f}"),
        None => int,
    }
}

fn default_target(from: &Thing) -> Result<Thing> {
    match from {
        Thing::Money(c) => {
            let home = home_currency();
            let to = if *c != home { home } else if home == "USD" { "EUR".into() } else { "USD".into() };
            Ok(Thing::Money(CURRENCIES.iter().find(|x| x.code == to).map(|x| x.code).unwrap_or("USD")))
        }
        Thing::Unit(i) => {
            let u = &UNITS[*i];
            UNITS
                .iter()
                .position(|x| x.sym == u.pair && x.cat == u.cat)
                .map(Thing::Unit)
                .ok_or_else(|| anyhow!("convert {} to what? Name a unit, e.g. {} to …", u.sym, u.sym))
        }
    }
}

pub fn finish(output: &str) -> Result<String> {
    let r = parse(output)?;
    let to = match r.to {
        Some(t) => t,
        None => default_target(&r.from)?,
    };
    match (&r.from, &to) {
        (Thing::Money(a), Thing::Money(b)) => {
            let rates = rates()?;
            let rate = |c: &str| rates.rates.get(c).copied().ok_or_else(|| anyhow!("no exchange rate for {c} at {}", rates.source));
            let v = r.amount / rate(a)? * rate(b)?;
            Ok(format!("{} {b}", format(v, true)))
        }
        (Thing::Unit(a), Thing::Unit(b)) => {
            let v = from_base(&UNITS[*b], to_base(&UNITS[*a], r.amount));
            Ok(format!("{} {}", format(v, false), UNITS[*b].sym))
        }
        _ => bail!("can't convert {} to {}", r.from.sym(), to.sym()),
    }
}

pub fn display(output: &str, result: &str) -> String {
    let Ok(r) = parse(output) else { return result.to_string() };
    let money = matches!(r.from, Thing::Money(_));
    let left = format!("{} {}", format(r.amount, false), r.from.sym());
    if !money {
        return format!("{left} = {result}");
    }
    let when = load().map(|c| format!(" · rates of {} ({})", day(c.updated), c.source)).unwrap_or_default();
    format!("{left} = {result}{when}")
}

pub fn currency_name(code: &str) -> Option<&'static str> {
    CURRENCIES.iter().find(|c| c.code == code).map(|c| c.name)
}

fn day(unix: u64) -> String {
    let days = (unix / 86400) as i64;
    let (y, m, d) = civil(days);
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let _ = y;
    format!("{d} {}", M[(m - 1) as usize])
}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn home_currency() -> String {
    geo::home_place().and_then(|p| geo::country_currency(&p.cc)).unwrap_or_else(|| "USD".into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rates {
    pub at: u64,
    pub updated: u64,
    pub source: String,
    pub rates: HashMap<String, f64>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn rates_path() -> std::path::PathBuf {
    cache_dir().join("rates.json")
}

pub fn load() -> Option<Rates> {
    serde_json::from_str(&std::fs::read_to_string(rates_path()).ok()?).ok()
}

fn get(url: &str) -> Result<String> {
    let ua = format!("oh/{} (https://github.com/Bohdan-Meshcheriakov/oh)", env!("CARGO_PKG_VERSION"));
    let resp = ureq::get(url)
        .header("User-Agent", ua)
        .config()
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .call()
        .with_context(|| format!("fetch {url}"))?;
    Ok(resp.into_body().read_to_string()?)
}

fn from_er_api() -> Result<Rates> {
    let url = std::env::var("OH_RATES_URL").unwrap_or_else(|_| "https://open.er-api.com/v6/latest/USD".into());
    let v: serde_json::Value = serde_json::from_str(&get(&url)?)?;
    if v.get("result").and_then(|r| r.as_str()) != Some("success") {
        bail!("exchange rate API said {}", v.get("error-type").and_then(|e| e.as_str()).unwrap_or("no"));
    }
    let rates: HashMap<String, f64> = serde_json::from_value(v.get("rates").cloned().ok_or_else(|| anyhow!("no rates"))?)?;
    Ok(Rates {
        at: now(),
        updated: v.get("time_last_update_unix").and_then(|t| t.as_u64()).unwrap_or_else(now),
        source: "exchangerate-api.com".into(),
        rates,
    })
}

static ECB_RATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"currency='([A-Z]{3})'\s+rate='([0-9.]+)'").unwrap());
static ECB_TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"time='(\d{4})-(\d{2})-(\d{2})'").unwrap());

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn from_ecb() -> Result<Rates> {
    let xml = get("https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml")?;
    let mut eur: HashMap<String, f64> = ECB_RATE
        .captures_iter(&xml)
        .filter_map(|c| Some((c[1].to_string(), c[2].parse::<f64>().ok()?)))
        .collect();
    eur.insert("EUR".into(), 1.0);
    let usd = *eur.get("USD").ok_or_else(|| anyhow!("ECB rates have no USD"))?;
    let updated = ECB_TIME
        .captures(&xml)
        .map(|c| days_from_civil(c[1].parse().unwrap_or(1970), c[2].parse().unwrap_or(1), c[3].parse().unwrap_or(1)) as u64 * 86400 + 16 * 3600)
        .unwrap_or_else(now);
    Ok(Rates {
        at: now(),
        updated,
        source: "European Central Bank".into(),
        rates: eur.into_iter().map(|(k, v)| (k, v / usd)).collect(),
    })
}

pub fn refresh() -> Result<Rates> {
    let r = from_er_api().or_else(|e| {
        eprintln!("oh: exchange rates: {e:#}, trying the ECB");
        from_ecb()
    })?;
    let p = rates_path();
    std::fs::create_dir_all(p.parent().unwrap_or(&cache_dir()))?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(&r)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(r)
}

const REFRESH_AFTER: u64 = 6 * 3600;
const USE_UNTIL: u64 = 24 * 3600;

fn rates() -> Result<Rates> {
    match load() {
        Some(r) if now().saturating_sub(r.at) < USE_UNTIL => Ok(r),
        old => match refresh() {
            Ok(r) => Ok(r),
            Err(e) => old.ok_or_else(|| anyhow!("Couldn't get exchange rates: {e:#}")),
        },
    }
}

pub fn keep_fresh() {
    loop {
        if load().is_none_or(|r| now().saturating_sub(r.at) >= REFRESH_AFTER)
            && let Err(e) = refresh()
        {
            eprintln!("oh: exchange rates: {e:#}");
        }
        std::thread::sleep(Duration::from_secs(1800));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(s: &str) -> String {
        fast_path(s).unwrap_or_else(|| "-".into())
    }

    #[test]
    fn reads_unit_questions() {
        assert_eq!(fp("5 miles to km"), "convert(5; mi; km)");
        assert_eq!(fp("convert 10 kg into pounds"), "convert(10; kg; lb)");
        assert_eq!(fp("72°F in celsius"), "convert(72; °F; °C)");
        assert_eq!(fp("how many feet in a mile?"), "convert(1; mi; ft)");
        assert_eq!(fp("how many cups are in 2 liters"), "convert(2; l; cup)");
        assert_eq!(fp("5 ft 10 in to cm"), "convert(70; in; cm)");
        assert_eq!(fp("5'10\" in cm"), "convert(70; in; cm)");
        assert_eq!(fp("10 in in cm"), "convert(10; in; cm)");
        assert_eq!(fp("100 km/h to mph"), "convert(100; km/h; mph)");
        assert_eq!(fp("1,5 l to ml"), "convert(1.5; l; ml)");
        assert_eq!(fp("what is 1 gb in mb"), "convert(1; GB; MB)");
        assert_eq!(fp("30 square meters in sq ft"), "convert(30; m²; ft²)");
        assert_eq!(fp("6 l/100km to mpg"), "convert(6; L/100km; mpg)");
        assert_eq!(fp("90 degrees to radians"), "convert(90; °; rad)");
        assert_eq!(fp("3.5 hours in minutes"), "convert(3.5; h; min)");
        assert_eq!(fp("how many minutes in 3.5 hours"), "convert(3.5; h; min)");
        assert_eq!(fp("5 miles"), "convert(5; mi; )");
        assert_eq!(fp("half a cup in ml"), "convert(0.5; cup; ml)");
        assert_eq!(fp("1 mile is how many km"), "convert(1; mi; km)");
        assert_eq!(fp("200 pounds in kg"), "convert(200; lb; kg)");
        assert_eq!(fp("what's 12 x 3"), "-");
        assert_eq!(fp("weather in paris"), "-");
    }

    #[test]
    fn reads_money_questions() {
        assert_eq!(fp("100 usd to eur"), "convert(100; USD; EUR)");
        assert_eq!(fp("$50 in euros"), "convert(50; USD; EUR)");
        assert_eq!(fp("€20 to uah"), "convert(20; EUR; UAH)");
        assert_eq!(fp("1000 гривень в доларах"), "convert(1000; UAH; USD)");
        assert_eq!(fp("200 pounds in dollars"), "convert(200; GBP; USD)");
        assert_eq!(fp("usd to jpy rate"), "convert(1; USD; JPY)");
        assert_eq!(fp("5k yen in usd"), "convert(5000; JPY; USD)");
    }

    #[test]
    fn converts_units() {
        assert_eq!(finish("convert(5; mi; km)").unwrap(), "8.04672 km");
        assert_eq!(finish("convert(100; °C; °F)").unwrap(), "212 °F");
        assert_eq!(finish("convert(0; K; °C)").unwrap(), "-273.15 °C");
        assert_eq!(finish("convert(70; in; cm)").unwrap(), "177.8 cm");
        assert_eq!(finish("convert(6; L/100km; mpg)").unwrap(), "39.2024 mpg");
        assert_eq!(finish("convert(1; GiB; MB)").unwrap(), "1073.74 MB");
        assert_eq!(finish("convert(1; ly; km)").unwrap(), "9,460,730,472,581 km");
        assert!(finish("convert(1; kg; km)").is_err());
    }

    #[test]
    fn formats_numbers() {
        assert_eq!(format(1234567.891, true), "1,234,567.89");
        assert_eq!(format(0.006412, true), "0.006412");
        assert_eq!(format(12345.6789, false), "12,345.7");
        assert_eq!(format(2.0, false), "2");
    }
}
