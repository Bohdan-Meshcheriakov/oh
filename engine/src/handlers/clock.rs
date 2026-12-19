use super::fend;
use crate::geo;
use anyhow::{Result, anyhow, bail};
use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};
use regex::{Captures, Regex};
use std::sync::LazyLock;

static ANY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@\d|\[|\bnow\b|\btoday\b|\b\d{2}:\d{2}\b").unwrap());
static MOMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"@(?:(\d{4})-)?(\d{2})-(\d{2})(?:\s+(\d{2}):(\d{2}))?(?:\s+\[([^\[\]]+)\])?",
        r"|\b(\d{2}):(\d{2})\b(?:\s+\[([^\[\]]+)\])?",
        r"|\b(now|today)\b"
    ))
    .unwrap()
});
static TARGET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*\S)\s+to\s+\[([^\[\]]+)\]\s*$").unwrap());

static PLAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:now|today)(?: to \[[^\[\]]+\])?$").unwrap());

pub fn has_time(expr: &str) -> bool {
    ANY.is_match(expr)
}

pub fn plain(expr: &str) -> bool {
    PLAIN.is_match(expr.trim())
}

#[derive(Clone)]
pub struct Place {
    pub name: String,
    pub tz: TimeZone,
}

pub struct Ctx<'a> {
    pub now: Timestamp,
    pub home: TimeZone,
    pub place: &'a dyn Fn(&str) -> Result<Place>,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Kind {
    Duration,
    Moment,
}

pub struct Resolved {
    pub fend: String,
    pub kind: Kind,
    pub dates: bool,
    pub places: bool,
    pub target: Option<Place>,
}

fn sign_at(s: &str, pos: usize, skip: &[(usize, usize)]) -> i32 {
    let mut stack = vec![1i32];
    let mut cur = 1;
    let b = s.as_bytes();
    let mut i = 0;
    while i < pos {
        if let Some(&(_, e)) = skip.iter().find(|(st, _)| *st == i) {
            i = e;
            continue;
        }
        match b[i] {
            b'(' => {
                let top = *stack.last().unwrap_or(&1);
                stack.push(top * cur);
                cur = 1;
            }
            b')' => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            b'+' => cur = 1,
            b'-' => cur = -1,
            _ => {}
        }
        i += 1;
    }
    stack.last().unwrap_or(&1) * cur
}

fn scaled(s: &str, start: usize, end: usize) -> bool {
    let before = s[..start].trim_end().chars().last();
    let after = s[end..].trim_start().chars().next();
    matches!(before, Some('*' | '/' | '^')) || matches!(after, Some('*' | '/' | '^'))
}

fn num(c: &Captures, i: usize) -> Option<i8> {
    c.get(i).and_then(|m| m.as_str().parse().ok())
}

fn zoned(date: Date, h: i8, m: i8, tz: &TimeZone) -> Result<Zoned> {
    date.at(h, m, 0, 0).to_zoned(tz.clone()).map_err(|e| anyhow!("{e}"))
}

pub fn resolve(expr: &str, ctx: &Ctx) -> Result<Resolved> {
    let (body, dp) = fend::split_dp(expr.trim());
    let (body, target) = match TARGET.captures(body) {
        Some(c) => (c.get(1).map_or(body, |m| m.as_str()), Some((ctx.place)(&c[2])?)),
        None => (body, None),
    };
    let (calc, unit) = match body.rsplit_once(" to ") {
        Some((a, u)) if !has_time(u) => (a, Some(u.trim())),
        _ => (body, None),
    };
    let found: Vec<Captures> = MOMENT.captures_iter(calc).collect();
    if found.is_empty() {
        bail!("no time or date in {expr}");
    }
    let spans: Vec<(usize, usize)> = found.iter().map(|c| c.get(0).map_or((0, 0), |m| (m.start(), m.end()))).collect();
    let net: i32 = spans.iter().map(|&(start, _)| sign_at(calc, start, &spans)).sum();
    let naive = net == 0 && target.is_none() && found.iter().all(|c| c.get(7).is_some() && c.get(9).is_none());
    let calendar = found.iter().all(|c| {
        c.get(10).is_some_and(|w| w.as_str() == "today") || (c.get(2).is_some() && c.get(4).is_none() && c.get(6).is_none())
    });
    let home_today = ctx.now.to_zoned(ctx.home.clone()).date();
    let (mut out, mut last, mut dates, mut places) = (String::new(), 0, true, false);
    for (c, &(start, end)) in found.iter().zip(&spans) {
        if scaled(calc, start, end) {
            bail!("a time or date can't be multiplied or divided");
        }
        let place = c.get(6).or(c.get(9)).map(|m| (ctx.place)(m.as_str())).transpose()?;
        places |= place.is_some();
        let tz = place.as_ref().map_or(ctx.home.clone(), |p| p.tz.clone());
        let secs = if let Some(w) = c.get(10) {
            if w.as_str() == "now" {
                dates = false;
                ctx.now.as_second()
            } else {
                let tz = if calendar { TimeZone::UTC } else { ctx.home.clone() };
                zoned(home_today, 0, 0, &tz)?.timestamp().as_second()
            }
        } else if c.get(2).is_some() {
            let today = home_today;
            let tz = if calendar { TimeZone::UTC } else { tz };
            let (mo, d) = (num(c, 2).unwrap_or(0), num(c, 3).unwrap_or(0));
            let year: Option<i16> = c.get(1).and_then(|m| m.as_str().parse().ok());
            let mut date = Date::new(year.unwrap_or(today.year()), mo, d).map_err(|e| anyhow!("{e}"))?;
            if year.is_none() && date < today {
                date = Date::new(today.year() + 1, mo, d).map_err(|e| anyhow!("{e}"))?;
            }
            if c.get(4).is_some() {
                dates = false;
            }
            zoned(date, num(c, 4).unwrap_or(0), num(c, 5).unwrap_or(0), &tz)?.timestamp().as_second()
        } else {
            dates = false;
            let (h, m) = (num(c, 7).unwrap_or(0), num(c, 8).unwrap_or(0));
            if h > 23 || m > 59 {
                bail!("{}:{:02} is not a clock time", h, m);
            }
            let tz = if naive { TimeZone::UTC } else { tz };
            zoned(home_today, h, m, &tz)?.timestamp().as_second()
        };
        out.push_str(&calc[last..start]);
        out.push_str(&format!("({secs} seconds)"));
        last = end;
    }
    out.push_str(&calc[last..]);
    if out.contains('[') || out.contains(']') {
        bail!("a place goes after a clock time or date: 15:00 [Kyiv], or at the end: now to [Tokyo]");
    }
    let kind = match net {
        0 => Kind::Duration,
        1 => Kind::Moment,
        _ => bail!("can't add two times or dates together"),
    };
    let tail = match (kind, unit) {
        (Kind::Moment, Some(u)) => bail!("a time or date can't be shown in {u}"),
        (Kind::Moment, None) => " to seconds".to_string(),
        (Kind::Duration, _) if target.is_some() => bail!("only a time can be shown in another place"),
        (Kind::Duration, Some(u)) => format!(" to {u}"),
        (Kind::Duration, None) if dates => " to days".to_string(),
        (Kind::Duration, None) => " to hours".to_string(),
    };
    let dp = dp.map(|d| format!(" to {d} dp")).unwrap_or_default();
    Ok(Resolved { fend: format!("{out}{tail}{dp}"), kind, dates: dates && calendar, places, target })
}

fn ahead(secs: i32) -> String {
    let (h, m) = (secs.abs() / 3600, secs.abs() % 3600 / 60);
    let span = match (h, m) {
        (h, 0) => format!("{h} h"),
        (0, m) => format!("{m} min"),
        (h, m) => format!("{h} h {m} min"),
    };
    format!("{span} {} you", if secs > 0 { "ahead of" } else { "behind" })
}

fn weekday(w: Weekday) -> &'static str {
    match w {
        Weekday::Monday => "Monday",
        Weekday::Tuesday => "Tuesday",
        Weekday::Wednesday => "Wednesday",
        Weekday::Thursday => "Thursday",
        Weekday::Friday => "Friday",
        Weekday::Saturday => "Saturday",
        Weekday::Sunday => "Sunday",
    }
}

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];

fn long_date(d: Date) -> String {
    format!("{}, {} {} {}", weekday(d.weekday()), d.day(), MONTHS[(d.month() - 1) as usize], d.year())
}

fn days_from(today: Date, d: Date) -> i32 {
    d.since(today).map(|s| s.get_days()).unwrap_or(0)
}

fn relative(today: Date, d: Date) -> String {
    match days_from(today, d) {
        0 => "today".into(),
        1 => "tomorrow".into(),
        -1 => "yesterday".into(),
        n if n > 0 => format!("in {n} days"),
        n => format!("{} days ago", -n),
    }
}

pub fn show(r: &Resolved, a: &fend::Answer, ctx: &Ctx) -> Result<String> {
    if r.kind == Kind::Duration {
        return Ok(fend::readable(a));
    }
    let secs = a.value.ok_or_else(|| anyhow!("not a time: {}", a.text))?.round() as i64;
    let ts = Timestamp::from_second(secs).map_err(|e| anyhow!("{e}"))?;
    let tz = match &r.target {
        Some(p) => p.tz.clone(),
        None if r.dates => TimeZone::UTC,
        None => ctx.home.clone(),
    };
    let z = ts.to_zoned(tz);
    let today = ctx.now.to_zoned(ctx.home.clone()).date();
    if r.dates {
        return Ok(format!("{} ({})", long_date(z.date()), relative(today, z.date())));
    }
    let mut s = format!("{:02}:{:02}", z.hour(), z.minute());
    match days_from(today, z.date()) {
        0 => {}
        1 => s.push_str(" tomorrow"),
        -1 => s.push_str(" yesterday"),
        _ => s.push_str(&format!(", {}", long_date(z.date()))),
    }
    match &r.target {
        Some(p) => {
            s.push_str(&format!(" in {}", p.name));
            let diff = z.offset().seconds() - ts.to_zoned(ctx.home.clone()).offset().seconds();
            if diff != 0 {
                s.push_str(&format!(" ({})", ahead(diff)));
            }
        }
        None if r.places => s.push_str(" your time"),
        None => {}
    }
    Ok(s)
}

pub fn home_tz() -> TimeZone {
    geo::home_place()
        .and_then(|p| TimeZone::get(&p.tz).ok())
        .or_else(|| geo::system_tz().and_then(|t| TimeZone::get(&t).ok()))
        .unwrap_or_else(TimeZone::system)
}

pub fn lookup(name: &str) -> Result<Place> {
    let n = name.trim();
    if n.eq_ignore_ascii_case("utc") || n.eq_ignore_ascii_case("gmt") {
        return Ok(Place { name: n.to_uppercase(), tz: TimeZone::UTC });
    }
    if n.contains('/')
        && let Ok(tz) = TimeZone::get(n)
    {
        return Ok(Place { name: n.to_string(), tz });
    }
    let idx = geo::index()?;
    let home = geo::home_place();
    let p = geo::prefer(&idx.search(n), home.as_ref())
        .or_else(|| idx.country_code(n).and_then(|cc| idx.biggest_in_country(&cc)))
        .ok_or_else(|| anyhow!("don't know the place {n}"))?;
    let tz = TimeZone::get(&p.tz).map_err(|e| anyhow!("time zone {} for {n}: {e}", p.tz))?;
    Ok(Place { name: n.to_string(), tz })
}

pub fn eval(expr: &str) -> Result<String> {
    let ctx = Ctx { now: Timestamp::now(), home: home_tz(), place: &lookup };
    let r = resolve(expr, &ctx)?;
    let a = fend::evaluate(&r.fend)?;
    show(&r, &a, &ctx)
}

static NOW_HERE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:what\s+time\s+is\s+it|what'?s\s+the\s+time|current\s+time|time\s+now|the\s+time|time|local\s+time)(?:\s+now|\s+right\s+now)?\s*\??$").unwrap()
});
static NOW_THERE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:what\s+time\s+is\s+it|what'?s\s+the\s+time|current\s+time|local\s+time|time\s+now|time)(?:\s+now|\s+right\s+now)?\s+in\s+([a-z][a-z .'-]{1,40}?)(?:\s+now|\s+right\s+now)?\s*\??$").unwrap()
});
static TODAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:what'?s\s+the\s+date|what\s+is\s+the\s+date|today'?s\s+date|date\s+today|what\s+day\s+is\s+it|what\s+day\s+is\s+today|what'?s\s+today'?s\s+date)(?:\s+today)?\s*\??$").unwrap()
});

fn title(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn fast_path(text: &str) -> Option<String> {
    let t = text.trim().to_lowercase();
    if NOW_HERE.is_match(&t) {
        return Some("now".into());
    }
    if TODAY.is_match(&t) {
        return Some("today".into());
    }
    let c = NOW_THERE.captures(&t)?;
    Some(format!("now to [{}]", title(c[1].trim())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(n: &str) -> Result<Place> {
        let tz = match n {
            "Kyiv" => "Europe/Kyiv",
            "London" => "Europe/London",
            "New York" => "America/New_York",
            "Tokyo" => "Asia/Tokyo",
            "Kathmandu" => "Asia/Kathmandu",
            _ => bail!("don't know the place {n}"),
        };
        Ok(Place { name: n.into(), tz: TimeZone::get(tz)? })
    }

    fn at(now: &str, e: &str) -> Result<String> {
        let ctx = Ctx { now: now.parse().unwrap(), home: TimeZone::get("Europe/Kyiv").unwrap(), place: &place };
        let r = resolve(e, &ctx)?;
        show(&r, &fend::evaluate(&r.fend)?, &ctx)
    }

    fn at_home(home: &str, now: &str, e: &str) -> String {
        let ctx = Ctx { now: now.parse().unwrap(), home: TimeZone::get(home).unwrap(), place: &place };
        let r = resolve(e, &ctx).unwrap();
        show(&r, &fend::evaluate(&r.fend).unwrap(), &ctx).unwrap()
    }

    #[test]
    fn west_of_utc() {
        let ny = "America/New_York";
        assert_eq!(at_home(ny, "2026-12-20T02:00:00Z", "today"), "Saturday, 19 December 2026 (today)");
        assert_eq!(at_home(ny, "2026-12-20T02:00:00Z", "today + 1 days"), "Sunday, 20 December 2026 (tomorrow)");
        assert_eq!(at_home(ny, "2026-12-20T02:00:00Z", "@12-25 - today"), "6 days");
        assert_eq!(at_home(ny, "2026-12-20T02:00:00Z", "now"), "21:00");
    }

    const DEC: &str = "2026-12-19T16:05:00Z";
    const JUN: &str = "2026-06-15T09:00:00Z";

    #[test]
    fn places_and_offsets() {
        assert_eq!(at(DEC, "now").unwrap(), "18:05");
        assert_eq!(at(DEC, "now to [Tokyo]").unwrap(), "01:05 tomorrow in Tokyo (7 h ahead of you)");
        assert_eq!(at(DEC, "15:00 [Kyiv] to [New York]").unwrap(), "08:00 in New York (7 h behind you)");
        assert_eq!(at(JUN, "15:00 [Kyiv] to [New York]").unwrap(), "08:00 in New York (7 h behind you)");
        assert_eq!(at(DEC, "10:00 [Tokyo]").unwrap(), "03:00 your time");
        assert_eq!(at(DEC, "now to [Kathmandu]").unwrap(), "21:50 in Kathmandu (3 h 45 min ahead of you)");
        assert_eq!(at(DEC, "00:00 [New York] - 00:00 [Tokyo] to hours").unwrap(), "14 hours");
        assert_eq!(at(JUN, "00:00 [New York] - 00:00 [Tokyo] to hours").unwrap(), "13 hours");
        assert_eq!(at(DEC, "17:00 [London] - 09:00 [Kyiv] - 30 minutes to hours").unwrap(), "9.5 hours (9 h 30 min)");
        assert_eq!(at(DEC, "13:00 [New York] - 10:00 [London]").unwrap(), "8 hours");
    }

    #[test]
    fn dates() {
        assert_eq!(at(DEC, "today").unwrap(), "Saturday, 19 December 2026 (today)");
        assert_eq!(at(DEC, "@12-25 - today to days").unwrap(), "6 days");
        assert_eq!(at(DEC, "@12-25 - today").unwrap(), "6 days");
        assert_eq!(at(DEC, "@02-14 - today to weeks").unwrap(), "8.1429 weeks");
        assert_eq!(at(DEC, "today + 90 days").unwrap(), "Friday, 19 March 2027 (in 90 days)");
        assert_eq!(at(DEC, "today - 3 weeks").unwrap(), "Saturday, 28 November 2026 (21 days ago)");
        assert_eq!(at(DEC, "@2027-03-01").unwrap(), "Monday, 1 March 2027 (in 72 days)");
        assert_eq!(at(DEC, "@2026-07-15 - @2026-03-01").unwrap(), "136 days");
        assert_eq!(at(DEC, "@2026-03-01 + 9 * 7 days").unwrap(), "Sunday, 3 May 2026 (230 days ago)");
        assert_eq!(at(DEC, "today - @1990-05-14 to years to 1 dp").unwrap(), "36.6 years");
    }

    #[test]
    fn clock_spans_ignore_dst() {
        assert_eq!(at(DEC, "17:15 - 09:40 - 45 minutes to hours").unwrap(), "6.8333 hours (6 h 50 min)");
        assert_eq!(at("2026-03-29T12:00:00Z", "07:15 - 01:00").unwrap(), "6.25 hours (6 h 15 min)");
        assert_eq!(at(DEC, "07:15 - 23:30 + 24 hours").unwrap(), "7.75 hours (7 h 45 min)");
        assert_eq!(at(DEC, "17:00 - now to hours").unwrap(), "-1.0833 hours (1 h 5 min)");
        assert_eq!(at(DEC, "22:15 + 2 hours + 30 minutes").unwrap(), "00:45 tomorrow");
        assert_eq!(at(DEC, "20:00 to [Tokyo]").unwrap(), "03:00 tomorrow in Tokyo (7 h ahead of you)");
    }

    #[test]
    fn mistakes() {
        assert!(at(DEC, "now + now").is_err());
        assert!(at(DEC, "now * 2").is_err());
        assert!(at(DEC, "now to hours").is_err());
        assert!(at(DEC, "@12-25 - today to [Tokyo]").is_err());
        assert!(at(DEC, "[Tokyo]").is_err());
        assert!(at(DEC, "now to [Atlantis]").is_err());
        assert!(at(DEC, "25:00 - 09:00").is_err());
    }

    #[test]
    fn spotting() {
        assert!(has_time("now to [Tokyo]"));
        assert!(has_time("17:15 - 09:40 to hours"));
        assert!(!has_time("5 km to miles"));
        assert!(!has_time("30% of 80"));
        assert_eq!(fast_path("what time is it").as_deref(), Some("now"));
        assert_eq!(fast_path("What time is it in new york?").as_deref(), Some("now to [New York]"));
        assert_eq!(fast_path("time in tokyo").as_deref(), Some("now to [Tokyo]"));
        assert_eq!(fast_path("whats the date today").as_deref(), Some("today"));
        assert!(fast_path("what time does the shop close").is_none());
        assert!(plain("now to [New York]") && plain("today") && !plain("today + 3 days"));
    }
}
