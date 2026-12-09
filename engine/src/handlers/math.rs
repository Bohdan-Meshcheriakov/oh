use super::calc;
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

pub fn fast_path(text: &str) -> Option<String> {
    let mut s = format!(" {} ", text.to_lowercase());
    s = THOUSANDS.replace_all(&s, "$1$2").into_owned();
    s = DECIMAL_COMMA.replace_all(&s, "$1.$2").into_owned();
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

pub fn eval(expr: &str) -> Result<String> {
    let clean: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    let v = calc::evaluate(&clean).map_err(|e| anyhow::anyhow!("{} ({e})", pretty(&clean)))?;
    Ok(calc::format(v.value))
}

pub fn pretty(expr: &str) -> String {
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
