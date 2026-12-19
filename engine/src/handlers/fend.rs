use anyhow::{Result, anyhow, bail};
use regex::Regex;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(2);

struct Deadline(Instant);

impl fend_core::Interrupt for Deadline {
    fn should_interrupt(&self) -> bool {
        Instant::now() > self.0
    }
}

static DP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*\S)\s+to\s+(\d{1,2})\s*dp\s*$").unwrap());
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(-?\d+(?:\.\d+)?(?:e-?\d+)?)\s*(.*)$").unwrap());

pub struct Answer {
    pub value: Option<f64>,
    pub unit: String,
    pub text: String,
}

pub fn split_dp(expr: &str) -> (&str, Option<u32>) {
    match DP.captures(expr) {
        Some(c) => (c.get(1).map_or(expr, |m| m.as_str()), c[2].parse().ok()),
        None => (expr, None),
    }
}

pub fn evaluate(expr: &str) -> Result<Answer> {
    let (body, dp) = split_dp(expr.trim());
    if body.is_empty() {
        bail!("empty expression");
    }
    let mut ctx = fend_core::Context::new();
    let r = fend_core::evaluate_with_interrupt(body, &mut ctx, &Deadline(Instant::now() + LIMIT))
        .map_err(|e| anyhow!("{e}"))?;
    if r.output_is_empty() {
        bail!("no result");
    }
    let raw = r.get_main_result().trim();
    let raw = raw.strip_prefix("approx. ").unwrap_or(raw).trim();
    let Some(c) = NUMBER.captures(raw) else {
        return Ok(Answer { value: None, unit: String::new(), text: raw.to_string() });
    };
    let v: f64 = c[1].parse()?;
    if !v.is_finite() {
        bail!("result out of range");
    }
    let unit = c[2].trim().to_string();
    let n = match dp {
        Some(d) => round_dp(v, d),
        None if unit.is_empty() => trim(&format!("{v:.10}")),
        None => short(v),
    };
    let text = if unit.is_empty() {
        n
    } else if unit == "%" {
        format!("{n}%")
    } else {
        format!("{n} {unit}")
    };
    Ok(Answer { value: Some(v), unit, text })
}

fn trim(s: &str) -> String {
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s };
    if s == "-0" { "0".into() } else { s.to_string() }
}

fn round_dp(v: f64, d: u32) -> String {
    trim(&format!("{v:.*}", d as usize))
}

fn short(v: f64) -> String {
    let a = v.abs();
    if a >= 1.0 || a == 0.0 {
        return round_dp(v, 4);
    }
    let digits = (-a.log10().floor()) as usize + 3;
    trim(&format!("{v:.*}", digits.min(12)))
}

pub fn readable(a: &Answer) -> String {
    let Some(v) = a.value else { return a.text.clone() };
    let extra = match a.unit.as_str() {
        "hours" | "hour" | "h" if v.fract() != 0.0 && v.abs() < 10_000.0 => {
            let m = (v.abs() * 60.0).round() as i64;
            let (h, m) = (m / 60, m % 60);
            Some(match (h, m) {
                (0, m) => format!("{m} min"),
                (h, 0) => format!("{h} h"),
                (h, m) => format!("{h} h {m} min"),
            })
        }
        "minutes" | "minute" | "min" | "mins" if v.fract() != 0.0 && v.abs() < 100_000.0 => {
            let s = (v.abs() * 60.0).round() as i64;
            let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
            Some(if h > 0 { format!("{h} h {m} min") } else { format!("{m} min {s} s") })
        }
        "minutes / km" | "mins / km" | "min / km" => {
            let s = (v * 60.0).round() as i64;
            return format!("{}:{:02} min/km", s / 60, s % 60);
        }
        _ => None,
    };
    match extra {
        Some(e) => format!("{} ({e})", a.text),
        None => a.text.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(e: &str) -> String {
        readable(&evaluate(e).unwrap())
    }

    #[test]
    fn everyday() {
        assert_eq!(r("22% of 1 month to days"), "6.6961 days");
        assert_eq!(r("22% of 1 month to days to 1 dp"), "6.7 days");
        assert_eq!(r("80 km/h to mph to 2 dp"), "49.71 mph");
        assert_eq!(r("233 psi to bar to 1 dp"), "16.1 bar");
        assert_eq!(r("3 weeks + 2 days to hours"), "552 hours");
        assert_eq!(r("5000 * (1 + 30%)"), "6500");
        assert_eq!(r("45 / 60 to %"), "75%");
        assert_eq!(r("(17 hours + 15 minutes) - (9 hours + 40 minutes) - 45 minutes to hours"), "6.8333 hours (6 h 50 min)");
        assert_eq!(r("350 km / (90 km/h) to hours"), "3.8889 hours (3 h 53 min)");
        assert_eq!(r("(43 minutes + 11 seconds) / (10 km) to minutes / km"), "4:19 min/km");
        assert_eq!(r("@2026-03-01 + 90 days"), "Saturday, 30 May 2026");
        assert_eq!(r("255 to hex"), "ff");
        assert_eq!(r("1 / 3"), "0.3333333333");
        assert_eq!(r("5 mm to inches"), "0.1969 inches");
        assert_eq!(r("1 day / 3 to hours"), "8 hours");
    }

    #[test]
    fn errors_and_limits() {
        assert!(evaluate("1 m to kg").is_err());
        assert!(evaluate("12 in to cm").is_err());
        assert!(evaluate("").is_err());
        assert!(evaluate("2^2^2^2^2^2").is_err());
    }
}
