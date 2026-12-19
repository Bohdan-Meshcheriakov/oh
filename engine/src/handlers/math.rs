use super::{calc, clock, fend};
use anyhow::Result;
use regex::Regex;
use std::sync::LazyLock;

const NUMBER_WORDS: [(&str, &str); 28] = [
    ("zero", "0"),
    ("one", "1"),
    ("two", "2"),
    ("three", "3"),
    ("four", "4"),
    ("five", "5"),
    ("six", "6"),
    ("seven", "7"),
    ("eight", "8"),
    ("nine", "9"),
    ("ten", "10"),
    ("eleven", "11"),
    ("twelve", "12"),
    ("thirteen", "13"),
    ("fourteen", "14"),
    ("fifteen", "15"),
    ("sixteen", "16"),
    ("seventeen", "17"),
    ("eighteen", "18"),
    ("nineteen", "19"),
    ("twenty", "20"),
    ("thirty", "30"),
    ("forty", "40"),
    ("fifty", "50"),
    ("sixty", "60"),
    ("seventy", "70"),
    ("eighty", "80"),
    ("ninety", "90"),
];

const OP_WORDS: [(&str, &str); 12] = [
    ("multiplied by", "*"),
    ("divided by", "/"),
    ("to the power of", "^"),
    ("plus", "+"),
    ("minus", "-"),
    ("times", "*"),
    ("over", "/"),
    ("x", "*"),
    ("×", "*"),
    ("÷", "/"),
    ("·", "*"),
    ("−", "-"),
];

const FILLER: [&str; 22] = [
    "what's", "whats", "bro", "hey", "yo", "pls", "please", "what", "is", "the", "calc", "calculate", "compute",
    "how", "much", "equals", "equal", "result", "of", "tell", "me", "quick",
];

static THOUSANDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d),(\d{3})\b").unwrap());
static DECIMAL_COMMA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d),(\d)").unwrap());
static SPLIT_NUMBERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\d.)]\s+[\d.(]").unwrap());
static GLUED_X: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d)\s*x\s*(\d)").unwrap());
static PHRASES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"(?:square\s+root|sqrt|√)\s*(?:of\s+)?(\d+(?:\.\d+)?)", "sqrt($1)"),
        (r"(?:cube\s+root|cbrt)\s*(?:of\s+)?(\d+(?:\.\d+)?)", "cbrt($1)"),
        (r"(\d+(?:\.\d+)?)\s*squared", "$1^2"),
        (r"(\d+(?:\.\d+)?)\s*cubed", "$1^3"),
        (r"(\d+)\s*factorial", "$1!"),
        (r"factorial\s+(?:of\s+)?(\d+)", "$1!"),
    ]
    .into_iter()
    .map(|(re, to)| (Regex::new(re).unwrap(), to))
    .collect()
});

const N: &str = r"(\d+(?:\.\d+)?)";
const CUR: &str = r"\s*(?:[$€£¥₴]|usd|eur|uah|dollars?|euros?|bucks)?\s*";

static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?").unwrap());

struct Rule {
    re: Regex,
    build: fn(&regex::Captures) -> Option<String>,
}

fn num(c: &regex::Captures, i: usize) -> Option<f64> {
    c.get(i)?.as_str().parse().ok()
}

fn factor(pct: f64, up: bool) -> String {
    format_number(if up { 1.0 + pct / 100.0 } else { 1.0 - pct / 100.0 })
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let up = r"(?:more|higher|bigger|larger|over|above|extra|up)";
    let down = r"(?:less|cheaper|lower|smaller|under|below|off|down)";
    vec![
        Rule {
            re: Regex::new(&format!(r"{CUR}{N}\s*%\s*{up}\s*(?:than|on|from)?{CUR}{N}{CUR}")).unwrap(),
            build: |c| Some(format!("{}*{}", c.get(2)?.as_str(), factor(num(c, 1)?, true))),
        },
        Rule {
            re: Regex::new(&format!(r"{CUR}{N}\s*%\s*{down}\s*(?:than|on|from)?{CUR}{N}{CUR}")).unwrap(),
            build: |c| Some(format!("{}*{}", c.get(2)?.as_str(), factor(num(c, 1)?, false))),
        },
        Rule {
            re: Regex::new(&format!(r"{CUR}{N}\s*%\s*(?:of|from){CUR}{N}{CUR}")).unwrap(),
            build: |c| Some(format!("{}*{}/100", c.get(2)?.as_str(), c.get(1)?.as_str())),
        },
        Rule {
            re: Regex::new(&format!(r"{CUR}{N}{CUR}(?:minus|-|less|without)\s*(?:[a-z]+\s+){{0,2}}{N}\s*%")).unwrap(),
            build: |c| Some(format!("{}*{}", c.get(1)?.as_str(), factor(num(c, 2)?, false))),
        },
        Rule {
            re: Regex::new(&format!(r"{CUR}{N}{CUR}(?:plus|\+|with|and)\s*(?:[a-z]+\s+){{0,2}}{N}\s*%")).unwrap(),
            build: |c| Some(format!("{}*{}", c.get(1)?.as_str(), factor(num(c, 2)?, true))),
        },
        Rule {
            re: Regex::new(&format!(r"{CUR}{N}{CUR}.{{0,30}}?\b(?:at|with|by)\s+(?:an?\s+)?(?:exchange\s+)?rate\s*(?:of|=|:)?\s*{N}")).unwrap(),
            build: |c| Some(format!("{}*{}", c.get(1)?.as_str(), c.get(2)?.as_str())),
        },
    ]
});

fn pattern_rules(text: &str) -> Option<String> {
    let total = NUMBER.find_iter(text).count();
    RULES.iter().find_map(|r| {
        let c = r.re.captures(text)?;
        let inside = NUMBER.find_iter(c.get(0)?.as_str()).count();
        if inside != total {
            return None;
        }
        (r.build)(&c).filter(|e| eval(e).is_ok())
    })
}

const PERIOD: &str = r"(hours?|hrs?|h|workdays?|working\s+days?|days?|nights?|weeks?|months?|years?|yrs?)";

static RATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"{CUR}{N}{CUR}\s*(?:/|\bper\b|\ban?\b|\beach\b|\bevery\b)\s*{PERIOD}\b")).unwrap()
});
static RATE_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?:\b(?:per|an?|each|every|in\s+an?|by|the)\s+{PERIOD}\b|\b(hourly|daily|weekly|monthly|yearly|annually|annual)\b)"
    ))
    .unwrap()
});
static RATE_FOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\bfor\s+{N}\s*{PERIOD}\b")).unwrap());
static SHARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^\s*(?:[a-z]+\s+){{0,3}}{N}(?:\s*[a-z$€£]+)*(?:\s*(?:,|and|\+|plus)\s*{N}(?:\s*[a-z$€£]+)*)+\s+(?:spread|split|shared|divided|distributed)\s+(?:to|between|among|by|for|across|in)\s+{N}\s*(?:[a-z]+\s*){{0,2}}$"
    ))
    .unwrap()
});

fn period(w: &str) -> &'static str {
    let w = w.trim();
    if w.starts_with("work") {
        "workday"
    } else if w.starts_with('h') {
        "hour"
    } else if w.starts_with('d') || w.starts_with('n') || w == "daily" {
        "day"
    } else if w.starts_with('w') {
        "week"
    } else if w.starts_with('m') {
        "month"
    } else {
        "year"
    }
}

fn period_size(p: &str, mode: &str) -> &'static str {
    match (mode, p) {
        (_, "week") if mode == "plain" => "1",
        ("plain", "month") => "52/12",
        ("plain", "year") => "52",
        ("hour", "hour") => "1",
        ("hour", "day" | "workday") => "8",
        ("hour", "week") => "40",
        ("hour", "month") => "40*52/12",
        ("hour", "year") => "40*52",
        ("workday", "day" | "workday") => "1",
        ("workday", "week") => "5",
        ("workday", "month") => "5*52/12",
        ("workday", "year") => "5*52",
        ("day", "day") => "1",
        ("day", "week") => "7",
        ("day", "month") => "365/12",
        ("day", "year") => "365",
        _ => "1",
    }
}

fn convert(from: &str, to: &str) -> String {
    match (from, to) {
        ("month", "year") => return "*12".into(),
        ("year", "month") => return "/12".into(),
        ("week", "year") => return "*52".into(),
        ("year", "week") => return "/52".into(),
        _ => {}
    }
    let has = |p: &str| from == p || to == p;
    let mode = if has("hour") {
        "hour"
    } else if has("workday") {
        "workday"
    } else if has("day") {
        "day"
    } else {
        "plain"
    };
    let (s, t) = (period_size(from, mode), period_size(to, mode));
    let mut out = String::new();
    if t != "1" {
        out.push_str(&format!("*{t}"));
    }
    if s != "1" {
        out.push_str(&if s.contains(['*', '/']) { format!("/({s})") } else { format!("/{s}") });
    }
    out
}

fn rate_rule(text: &str) -> Option<String> {
    let c = RATE.captures(text)?;
    let amount = c.get(1)?.as_str();
    let from = period(c.get(2)?.as_str());
    let rest = format!("{} {}", &text[..c.get(0)?.start()], &text[c.get(0)?.end()..]);
    let total = NUMBER.find_iter(text).count();
    if let Some(f) = RATE_FOR.captures(&rest) {
        if total != 2 {
            return None;
        }
        let to = period(f.get(2)?.as_str());
        return Some(format!("{amount}*{}{}", f.get(1)?.as_str(), convert(from, to)));
    }
    if total != 1 {
        return None;
    }
    let t = RATE_TARGET.captures(&rest)?;
    let to = period(t.get(1).or(t.get(2))?.as_str());
    if to == from {
        return None;
    }
    Some(format!("{amount}{}", convert(from, to)))
}

fn share_rule(text: &str) -> Option<String> {
    if !SHARE.is_match(text) {
        return None;
    }
    let nums: Vec<&str> = NUMBER.find_iter(text).map(|m| m.as_str()).collect();
    let (by, parts) = nums.split_last()?;
    Some(format!("({})/{by}", parts.join("+")))
}

const TIME_UNITS: [(&str, &str); 7] = [
    ("seconds", "seconds|second|secs|sec|s"),
    ("minutes", "minutes|minute|mins|min"),
    ("hours", "hours|hour|hrs|hr|h"),
    ("days", "days|day|d"),
    ("weeks", "weeks|week|wks|wk"),
    ("months", "months|month|mos|mo"),
    ("years", "years|year|yrs|yr|y"),
];

fn time_unit(w: &str) -> Option<&'static str> {
    TIME_UNITS.iter().find(|(_, alts)| alts.split('|').any(|a| a == w)).map(|(u, _)| *u)
}

fn singular(u: &str) -> &str {
    u.strip_suffix('s').unwrap_or(u)
}

const FRACTIONS: [(&str, &str); 7] = [
    ("half", "/ 2"),
    ("a half", "/ 2"),
    ("a third", "/ 3"),
    ("one third", "/ 3"),
    ("a quarter", "/ 4"),
    ("two thirds", "* 2 / 3"),
    ("three quarters", "* 3 / 4"),
];

static TU: LazyLock<String> = LazyLock::new(|| {
    let mut all: Vec<&str> = TIME_UNITS.iter().flat_map(|(_, a)| a.split('|')).collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.len()));
    format!("({})", all.join("|"))
});

static PART_OF: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let tu = TU.as_str();
    let part = r"(\d+(?:\.\d+)?\s*(?:%|percent|pct)|half|a half|a third|one third|a quarter|two thirds|three quarters)";
    [
        format!(r"how\s+many\s+{tu}\s+(?:are|is|in|make|=|are\s+in|is\s+in)?\s*{part}\s+(?:of\s+)?(?:a|an|one|1)\s+{tu}\b"),
        format!(r"{part}\s+(?:of\s+)?(?:a|an|one|1)\s+{tu}\s+(?:in|to|into|as|=|is\s+how\s+many)\s*{tu}\b"),
    ]
    .iter()
    .map(|r| Regex::new(&format!(r"\b{r}")).unwrap())
    .collect()
});

static DURATION_SUM: LazyLock<Regex> = LazyLock::new(|| {
    let tu = TU.as_str();
    Regex::new(&format!(
        r"\b((?:\d+(?:\.\d+)?\s*{tu}\s*(?:\+|and|plus|,)?\s*){{2,}})\s*(?:in|to|into|=|as)\s*\??\s*{tu}\b"
    ))
    .unwrap()
});

static AMOUNT_UNIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(\d+(?:\.\d+)?)\s*{}\b", TU.as_str())).unwrap());

fn part_expr(part: &str, from: &str, to: &str) -> Option<String> {
    let (from, to) = (time_unit(from)?, time_unit(to)?);
    if from == to {
        return None;
    }
    let part = part.trim();
    if let Some((_, op)) = FRACTIONS.iter().find(|(w, _)| *w == part) {
        return Some(format!("1 {} {op} to {to}", singular(from)));
    }
    let n = NUMBER.find(part)?.as_str();
    Some(format!("{n}% of 1 {} to {to}", singular(from)))
}

static CLOCK_SPAN: LazyLock<Regex> = LazyLock::new(|| {
    let t = r"(\d{1,2})(?::(\d{2}))?\s*(am|pm)?";
    Regex::new(&format!(r"\b{t}\s*(?:to|till|until|-|–)\s*{t}(?:\s|$|,|\?)")).unwrap()
});
static BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)\s*(?:min|mins|minutes|m)\b[^\d]{0,12}?(?:lunch|break|pause)|(?:lunch|break|pause)\s*(?:of\s+)?(\d+)\s*(?:min|mins|minutes|m)\b").unwrap());

static MINUTES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bmin(?:ute)?s?\b").unwrap());

fn clock(h: &str, m: Option<&str>, ap: Option<&str>) -> Option<u32> {
    let mut h: u32 = h.parse().ok()?;
    let m: u32 = m.map_or(Some(0), |m| m.parse().ok())?;
    match ap {
        Some("pm") if h < 12 => h += 12,
        Some("am") if h == 12 => h = 0,
        _ => {}
    }
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn hm(min: u32) -> String {
    format!("{:02}:{:02}", min / 60, min % 60)
}

fn clock_span(s: &str) -> Option<String> {
    let c = CLOCK_SPAN.captures(s)?;
    let has_clock = c.get(2).is_some() || c.get(3).is_some() || c.get(5).is_some() || c.get(6).is_some();
    if !has_clock {
        return None;
    }
    let a = clock(&c[1], c.get(2).map(|m| m.as_str()), c.get(3).map(|m| m.as_str()))?;
    let b = clock(&c[4], c.get(5).map(|m| m.as_str()), c.get(6).map(|m| m.as_str()))?;
    if a == b {
        return None;
    }
    let mut e = if b > a { format!("{} - {}", hm(b), hm(a)) } else { format!("{} - {} + 24 hours", hm(b), hm(a)) };
    let total = if b > a { b - a } else { 24 * 60 - a + b };
    let br = BREAK.captures(s);
    let used = c.iter().skip(1).flatten().filter(|m| m.as_str().starts_with(|c: char| c.is_ascii_digit())).count()
        + br.is_some() as usize;
    if NUMBER.find_iter(s).count() != used {
        return None;
    }
    if let Some(br) = &br {
        let m: u32 = br.get(1).or(br.get(2))?.as_str().parse().ok()?;
        if m >= total {
            return None;
        }
        e.push_str(&format!(" - {m} minutes"));
    }
    let to = if MINUTES.is_match(&BREAK.replace_all(s, "")) { "minutes" } else { "hours" };
    Some(format!("{e} to {to}"))
}

fn time_rules(s: &str) -> Option<String> {
    if let Some(e) = clock_span(s) {
        return Some(e);
    }
    if let Some(c) = PART_OF[0].captures(s) {
        return part_expr(&c[2], &c[3], &c[1]);
    }
    if let Some(c) = PART_OF[1].captures(s) {
        return part_expr(&c[1], &c[2], &c[3]);
    }
    let c = DURATION_SUM.captures(s)?;
    let to = time_unit(&c[c.len() - 1])?;
    let parts: Vec<String> = AMOUNT_UNIT
        .captures_iter(&c[1])
        .map(|p| Some(format!("{} {}", &p[1], time_unit(&p[2])?)))
        .collect::<Option<_>>()?;
    (parts.len() >= 2).then(|| format!("{} to {to}", parts.join(" + ")))
}

pub fn fast_path(text: &str) -> Option<String> {
    let mut s = format!(" {} ", text.to_lowercase());
    s = THOUSANDS.replace_all(&s, "$1$2").into_owned();
    s = DECIMAL_COMMA.replace_all(&s, "$1.$2").into_owned();
    if let Some(e) = clock::fast_path(text).filter(|e| eval(e).is_ok()) {
        return Some(e);
    }
    if let Some(e) = time_rules(&s).filter(|e| eval(e).is_ok()) {
        return Some(e);
    }
    if let Some(e) = pattern_rules(&s)
        .or_else(|| rate_rule(&s))
        .or_else(|| share_rule(&s))
        .filter(|e| eval(e).is_ok())
    {
        return Some(e);
    }
    s = GLUED_X.replace_all(&s, "$1*$2").into_owned();
    for c in ['?', '!', '=', ',', ':'] {
        s = s.replace(c, " ");
    }
    for (w, op) in OP_WORDS {
        s = replace_word(&s, w, &format!(" {op} "));
    }
    for (w, n) in NUMBER_WORDS {
        s = replace_word(&s, w, n);
    }
    for (re, to) in PHRASES.iter() {
        s = re.replace_all(&s, *to).into_owned();
    }
    for w in FILLER {
        s = replace_word(&s, w, " ");
    }
    if SPLIT_NUMBERS.is_match(&s) {
        return None;
    }
    let expr: String = s.split_whitespace().collect();
    calc::evaluate(&expr).ok().filter(|v| v.ops > 0).map(|_| expr)
}

fn replace_word(s: &str, word: &str, with: &str) -> String {
    let re = if word.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '\'') {
        Regex::new(&format!(r"\b{}\b", regex::escape(word))).unwrap()
    } else {
        Regex::new(&regex::escape(word)).unwrap()
    };
    re.replace_all(s, with).into_owned()
}

fn compact(expr: &str) -> String {
    expr.chars().filter(|c| !c.is_whitespace()).collect()
}

fn classic(expr: &str) -> bool {
    calc::evaluate(&compact(expr)).is_ok()
}

pub fn eval(expr: &str) -> Result<String> {
    if clock::has_time(expr) {
        return clock::eval(expr).map_err(|e| anyhow::anyhow!("{} ({e:#})", pretty(expr)));
    }
    let clean = compact(expr);
    match calc::evaluate(&clean) {
        Ok(v) => Ok(calc::format(v.value)),
        Err(e) => match fend::evaluate(expr) {
            Ok(a) => Ok(fend::readable(&a)),
            Err(f) if FENDISH.is_match(expr) => Err(anyhow::anyhow!("{} ({f})", pretty(expr))),
            Err(_) => Err(anyhow::anyhow!("{} ({e})", pretty(&clean))),
        },
    }
}

static FENDISH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"%|@|\bto\b|\bof\b|\bmod\b|\d\s+[a-zA-Z°]").unwrap());

pub fn pretty(expr: &str) -> String {
    if !classic(expr) {
        let (body, _) = fend::split_dp(expr.trim());
        return body.replace(" * ", " × ").replace(['[', ']'], "");
    }
    let mut out = String::new();
    let mut prev: Option<char> = None;
    for c in expr.chars().filter(|c| !c.is_whitespace()) {
        let unary = c == '-' && matches!(prev, None | Some('(' | '+' | '-' | '*' | '/' | '^' | ','));
        match c {
            ',' => out.push_str(", "),
            '+' | '-' | '*' | '/' if !unary => {
                out.push(' ');
                out.push(match c {
                    '*' => '×',
                    '/' => '÷',
                    _ => c,
                });
                out.push(' ');
            }
            _ => out.push(c),
        }
        prev = Some(c);
    }
    out.replace("sqrt(", "√(").replace("pi", "π")
}

fn format_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.10}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence() {
        assert_eq!(eval("5+5*2").unwrap(), "15");
        assert_eq!(eval("(5+5)*2").unwrap(), "20");
        assert_eq!(eval("7/2").unwrap(), "3.5");
        assert_eq!(eval("2^10").unwrap(), "1024");
        assert_eq!(eval("-3+1").unwrap(), "-2");
    }

    #[test]
    fn pretty_spaces_ops() {
        assert_eq!(pretty("5+5*2"), "5 + 5 × 2");
        assert_eq!(pretty("(15+27)*2"), "(15 + 27) × 2");
        assert_eq!(pretty("-3/-1"), "-3 ÷ -1");
        assert_eq!(pretty("2^10"), "2^10");
        assert_eq!(pretty("sqrt(3^2+4^2)"), "√(3^2 + 4^2)");
        assert_eq!(pretty("round(pi*5^2,2)"), "round(π × 5^2, 2)");
        assert_eq!(pretty("max(-1,2)"), "max(-1, 2)");
    }

    #[test]
    fn rejects_non_math() {
        assert!(eval("system(1)").is_err());
        assert_eq!(eval("abs(-1)").unwrap(), "1");
        assert!(eval("1/0").is_err());
    }

    #[test]
    fn fast_path_casual() {
        assert_eq!(fast_path("bro what's 5 + 5 X 2?").unwrap(), "5+5*2");
        assert_eq!(fast_path("five plus three").unwrap(), "5+3");
        assert_eq!(fast_path("2,5 times 4").unwrap(), "2.5*4");
        assert_eq!(fast_path("1,000 / 8").unwrap(), "1000/8");
        assert_eq!(fast_path("12×3").unwrap(), "12*3");
        assert_eq!(fast_path("100 divided by eight").unwrap(), "100/8");
        for (q, want) in [
            ("30$/h how much pays per month on awerage", "5200"),
            ("I make 4500 a month, what's my hourly rate", "25.9615384615"),
            ("18 euro an hour, yearly full time", "37440"),
            ("rent 40 a night for 2 weeks", "560"),
            ("salary 3000 a month per year", "36000"),
            ("coffee 4$ every workday, per month", "86.6666666667"),
            ("60000 a year per hour", "28.8461538462"),
            ("50 breads and 50 milks spread to 3 people", "33.3333333333"),
            ("bill 120, 45 and 35 split between 4", "50"),
        ] {
            assert_eq!(fast_path(q).map(|e| eval(&e).unwrap()).as_deref(), Some(want), "{q}");
        }
        assert_eq!(fast_path("paid 25 per hour, 6 hours a day, per month"), None);
        assert_eq!(fast_path("cycling 20 km/h for 45 minutes"), None);
        assert_eq!(fast_path("square root of 144").unwrap(), "sqrt(144)");
        assert_eq!(fast_path("square root of sixteen plus 1").unwrap(), "sqrt(16)+1");
        assert_eq!(fast_path("7 squared minus 1").unwrap(), "7^2-1");
        assert_eq!(fast_path("5 factorial").unwrap(), "5!");
        assert_eq!(fast_path("0.1 + 0.2").map(|e| eval(&e).unwrap()).unwrap(), "0.3");
    }

    #[test]
    fn money_patterns() {
        let r = |t: &str| fast_path(t).and_then(|e| eval(&e).ok());
        assert_eq!(r("picture costs 30% more than 5000$").unwrap(), "6500");
        assert_eq!(r("laptop is 25% cheaper than $1600").unwrap(), "1200");
        assert_eq!(r("15% of 80").unwrap(), "12");
        assert_eq!(r("what's 15% from 80").unwrap(), "12");
        assert_eq!(r("salary 4200 minus tax 18%").unwrap(), "3444");
        assert_eq!(r("dinner 80 plus tip 15%").unwrap(), "92");
        assert_eq!(r("4200 minus 18%").unwrap(), "3444");
        assert_eq!(r("need to send 5000$ with rate 7.21 in yuan").unwrap(), "36050");
        assert_eq!(r("send 300 euro at exchange rate 1.08").unwrap(), "324");
        assert_eq!(r("2 pictures cost 30% more than 5000"), None);
    }

    #[test]
    fn time_units() {
        let r = |t: &str| fast_path(t).map(|e| (e.clone(), eval(&e).unwrap()));
        assert_eq!(r("how many days are 22% of a month").unwrap(), ("22% of 1 month to days".into(), "6.6961 days".into()));
        assert_eq!(r("22% of a month in days").unwrap().0, "22% of 1 month to days");
        assert_eq!(r("what is 15 percent of an hour in minutes").unwrap().1, "9 minutes");
        assert_eq!(r("a third of a year in weeks").unwrap().0, "1 year / 3 to weeks");
        assert_eq!(r("how many hours in half a day").unwrap().1, "12 hours");
        assert_eq!(r("3 weeks + 2 days in hours").unwrap(), ("3 weeks + 2 days to hours".into(), "552 hours".into()));
        assert_eq!(r("2h and 45 min in minutes").unwrap().1, "165 minutes");
        assert_eq!(r("1 day 6 hours to hours").unwrap().1, "30 hours");
        assert!(fast_path("22% of 80").map(|e| eval(&e).unwrap()).as_deref() == Some("17.6"));
        assert!(fast_path("how many days until christmas").is_none());
        assert_eq!(r("worked 8:30 to 17:15 with 45 min lunch, how many hours").unwrap().1, "8 hours");
        assert_eq!(r("how long from 9:40 to 17:15").unwrap().1, "7.5833 hours (7 h 35 min)");
        assert_eq!(r("slept from 23:30 to 7:15").unwrap().1, "7.75 hours (7 h 45 min)");
        assert_eq!(r("9am to 5pm").map(|x| x.0), Some("17:00 - 09:00 to hours".into()));
        assert!(fast_path("9am to 5pm minus 1 hour").is_none_or(|e| !e.contains("17:00 - 09:00")));
        assert_eq!(r("10:15 to 11:05 how many minutes").unwrap().1, "50 minutes");
        assert!(fast_path("5 to 7 apples").is_none());
    }

    #[test]
    fn fend_answers() {
        assert_eq!(eval("10 mod 3").unwrap(), "1");
        assert_eq!(eval("30% of 80").unwrap(), "24");
        assert_eq!(eval("5 km to miles to 2 dp").unwrap(), "3.11 miles");
        assert_eq!(pretty("2000 W * 3 hours * 30 to kWh"), "2000 W × 3 hours × 30 to kWh");
        assert_eq!(pretty("5 km to miles to 2 dp"), "5 km to miles");
        assert!(eval("12 in to cm").is_err());
    }

    #[test]
    fn fast_path_defers_to_model() {
        assert!(fast_path("half of 30").is_none());
        assert!(fast_path("refactor the auth module").is_none());
        assert!(fast_path("42").is_none());
        assert!(fast_path("5 apples plus 3 pears").is_none());
        assert!(fast_path("bro whats 5 + 5 10 times").is_none());
        assert!(fast_path("5 + 5 10").is_none());
        assert!(fast_path("5 +").is_none());
    }
}
