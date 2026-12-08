use anyhow::{Result, anyhow, bail};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::{Decimal, MathematicalOps};

pub const FUNCS: [&str; 18] = [
    "sqrt", "cbrt", "abs", "round", "floor", "ceil", "min", "max", "mod", "sin", "cos", "tan", "asin", "acos",
    "atan", "log", "ln", "exp",
];
const MAX_FACTORIAL: u64 = 27;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(Decimal),
    Ident(String),
    Op(char),
}

fn lex(s: &str) -> Result<Vec<Tok>> {
    let cs: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() || (c == '.' && cs.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let st = i;
            while i < cs.len() && (cs[i].is_ascii_digit() || cs[i] == '.') {
                i += 1;
            }
            let t: String = cs[st..i].iter().collect();
            out.push(Tok::Num(t.parse().map_err(|_| anyhow!("bad number {t}"))?));
        } else if c.is_ascii_alphabetic() {
            let st = i;
            while i < cs.len() && cs[i].is_ascii_alphanumeric() {
                i += 1;
            }
            out.push(Tok::Ident(cs[st..i].iter().collect::<String>().to_lowercase()));
        } else if c == 'π' {
            out.push(Tok::Ident("pi".into()));
            i += 1;
        } else if c == '√' {
            out.push(Tok::Ident("sqrt".into()));
            i += 1;
        } else if "+-*/^()!,×÷".contains(c) {
            out.push(Tok::Op(match c {
                '×' => '*',
                '÷' => '/',
                o => o,
            }));
            i += 1;
        } else {
            bail!("unexpected '{c}'");
        }
    }
    Ok(out)
}

struct P {
    t: Vec<Tok>,
    i: usize,
    depth: usize,
    ops: usize,
}

fn overflow() -> anyhow::Error {
    anyhow!("number too large")
}

fn d(x: f64) -> Result<Decimal> {
    if !x.is_finite() {
        bail!("no finite answer");
    }
    Decimal::from_f64(x).ok_or_else(overflow)
}

fn f(x: Decimal) -> f64 {
    x.to_f64().unwrap_or(f64::NAN)
}

fn rad(x: Decimal) -> Result<Decimal> {
    x.checked_mul(Decimal::PI).and_then(|v| v.checked_div(Decimal::from(180))).ok_or_else(overflow)
}

fn deg(x: f64) -> f64 {
    x * 180.0 / std::f64::consts::PI
}

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(&Tok::Op(c)) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> Result<()> {
        if self.eat(c) { Ok(()) } else { bail!("expected '{c}'") }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            bail!("expression too deeply nested");
        }
        Ok(())
    }

    fn expr(&mut self) -> Result<Decimal> {
        self.enter()?;
        let mut v = self.term()?;
        loop {
            if self.eat('+') {
                self.ops += 1;
                v = v.checked_add(self.term()?).ok_or_else(overflow)?;
            } else if self.eat('-') {
                self.ops += 1;
                v = v.checked_sub(self.term()?).ok_or_else(overflow)?;
            } else {
                break;
            }
        }
        self.depth -= 1;
        Ok(v)
    }

    fn term(&mut self) -> Result<Decimal> {
        let mut v = self.unary()?;
        loop {
            if self.eat('*') {
                self.ops += 1;
                v = v.checked_mul(self.unary()?).ok_or_else(overflow)?;
            } else if self.eat('/') {
                self.ops += 1;
                let r = self.unary()?;
                if r.is_zero() {
                    bail!("division by zero");
                }
                v = v.checked_div(r).ok_or_else(overflow)?;
            } else {
                break;
            }
        }
        Ok(v)
    }

    fn unary(&mut self) -> Result<Decimal> {
        if self.eat('-') {
            self.enter()?;
            let v = -self.unary()?;
            self.depth -= 1;
            return Ok(v);
        }
        self.power()
    }

    fn power(&mut self) -> Result<Decimal> {
        let base = self.postfix()?;
        if !self.eat('^') {
            return Ok(base);
        }
        self.ops += 1;
        self.enter()?;
        let e = self.unary()?;
        self.depth -= 1;
        if e.fract().is_zero() && e.abs() <= Decimal::from(1000) {
            let n = e.to_i64().ok_or_else(overflow)?;
            if base.is_zero() && n < 0 {
                bail!("division by zero");
            }
            return base.checked_powi(n).ok_or_else(overflow);
        }
        if base.is_sign_negative() {
            bail!("fractional power of a negative number");
        }
        base.checked_powd(e).ok_or_else(overflow)
    }

    fn postfix(&mut self) -> Result<Decimal> {
        let mut v = self.atom()?;
        while self.eat('!') {
            self.ops += 1;
            if v.is_sign_negative() || !v.fract().is_zero() {
                bail!("factorial needs a whole number ≥ 0");
            }
            let n = v.to_u64().ok_or_else(overflow)?;
            if n > MAX_FACTORIAL {
                bail!("factorial too large (max {MAX_FACTORIAL}!)");
            }
            v = (1..=n).fold(Decimal::ONE, |a, k| a * Decimal::from(k));
        }
        Ok(v)
    }

    fn atom(&mut self) -> Result<Decimal> {
        match self.t.get(self.i).cloned() {
            Some(Tok::Num(n)) => {
                self.i += 1;
                Ok(n)
            }
            Some(Tok::Op('(')) => {
                self.i += 1;
                let v = self.expr()?;
                self.expect(')')?;
                Ok(v)
            }
            Some(Tok::Ident(id)) => {
                self.i += 1;
                if id == "pi" {
                    self.ops += 1;
                    return Ok(Decimal::PI);
                }
                if !FUNCS.contains(&id.as_str()) {
                    bail!("unknown function {id}");
                }
                self.ops += 1;
                self.expect('(')?;
                let mut args = vec![self.expr()?];
                while self.eat(',') {
                    args.push(self.expr()?);
                }
                self.expect(')')?;
                call(&id, &args)
            }
            Some(Tok::Op(c)) => bail!("unexpected '{c}'"),
            None => bail!("incomplete expression"),
        }
    }
}

fn call(name: &str, a: &[Decimal]) -> Result<Decimal> {
    let one = |a: &[Decimal]| -> Result<Decimal> {
        if a.len() != 1 {
            bail!("{name} takes one number");
        }
        Ok(a[0])
    };
    let two = |a: &[Decimal]| -> Result<(Decimal, Decimal)> {
        if a.len() != 2 {
            bail!("{name} takes two numbers");
        }
        Ok((a[0], a[1]))
    };
    Ok(match name {
        "sqrt" => {
            let x = one(a)?;
            if x.is_sign_negative() {
                bail!("square root of a negative number");
            }
            x.sqrt().ok_or_else(overflow)?
        }
        "cbrt" => d(f(one(a)?).cbrt())?,
        "abs" => one(a)?.abs(),
        "round" => match a.len() {
            1 => a[0].round(),
            2 => a[0].round_dp(a[1].to_u32().filter(|n| *n <= 20).ok_or_else(|| anyhow!("round digits must be 0-20"))?),
            _ => bail!("round takes a number and optional digits"),
        },
        "floor" => one(a)?.floor(),
        "ceil" => one(a)?.ceil(),
        "min" | "max" => {
            if a.is_empty() {
                bail!("{name} needs numbers");
            }
            let it = a.iter().copied();
            if name == "min" { it.min() } else { it.max() }.unwrap_or_default()
        }
        "mod" => {
            let (x, y) = two(a)?;
            if y.is_zero() {
                bail!("division by zero");
            }
            x.checked_rem(y).ok_or_else(overflow)?
        }
        "sin" => rad(one(a)?)?.checked_sin().ok_or_else(overflow)?,
        "cos" => rad(one(a)?)?.checked_cos().ok_or_else(overflow)?,
        "tan" => {
            let r = rad(one(a)?)?;
            let c = r.checked_cos().ok_or_else(overflow)?;
            if c.abs() < Decimal::new(1, 20) {
                bail!("tan is undefined there");
            }
            r.checked_sin().ok_or_else(overflow)?.checked_div(c).ok_or_else(overflow)?
        }
        "asin" | "acos" => {
            let x = f(one(a)?);
            if !(-1.0..=1.0).contains(&x) {
                bail!("{name} needs a value between -1 and 1");
            }
            d(deg(if name == "asin" { x.asin() } else { x.acos() }))?
        }
        "atan" => d(deg(f(one(a)?).atan()))?,
        "log" | "ln" => {
            let x = one(a)?;
            if x <= Decimal::ZERO {
                bail!("{name} needs a positive number");
            }
            if name == "log" { x.checked_log10() } else { x.checked_ln() }.ok_or_else(overflow)?
        }
        "exp" => one(a)?.checked_exp().ok_or_else(overflow)?,
        _ => bail!("unknown function {name}"),
    })
}

pub struct Value {
    pub value: Decimal,
    pub ops: usize,
}

pub fn evaluate(src: &str) -> Result<Value> {
    let t = lex(src)?;
    if t.is_empty() {
        bail!("empty expression");
    }
    let mut p = P { t, i: 0, depth: 0, ops: 0 };
    let v = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.expr()))
        .map_err(|_| anyhow!("calculation failed"))??;
    if p.i != p.t.len() {
        bail!("unexpected '{}'", show(&p.t[p.i]));
    }
    Ok(Value { value: v, ops: p.ops })
}

fn show(t: &Tok) -> String {
    match t {
        Tok::Num(n) => n.to_string(),
        Tok::Ident(s) => s.clone(),
        Tok::Op(c) => c.to_string(),
    }
}

pub fn format(v: Decimal) -> String {
    let r = v.round_dp(10).normalize();
    if r.is_zero() { "0".into() } else { r.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(s: &str) -> String {
        format(evaluate(s).unwrap().value)
    }

    #[test]
    fn precedence_and_exact_decimals() {
        assert_eq!(e("5+5*2"), "15");
        assert_eq!(e("-2^2"), "-4");
        assert_eq!(e("2^-1"), "0.5");
        assert_eq!(e("2^3^2"), "512");
        assert_eq!(e("0.1+0.2"), "0.3");
        assert_eq!(e("7/2"), "3.5");
        assert_eq!(e("12345678901234567890*10"), "123456789012345678900");
    }

    #[test]
    fn functions_and_geometry() {
        assert_eq!(e("sqrt(3^2+4^2)"), "5");
        assert_eq!(e("round(pi*5^2, 2)"), "78.54");
        assert_eq!(e("sin(30)"), "0.5");
        assert_eq!(e("cos(60)"), "0.5");
        assert_eq!(e("tan(45)"), "1");
        assert_eq!(e("round(atan(1), 6)"), "45");
        assert_eq!(e("round(4/3*pi*3^3, 3)"), "113.097");
        assert_eq!(e("cbrt(27)"), "3");
        assert_eq!(e("5!"), "120");
        assert_eq!(e("mod(17, 5)"), "2");
        assert_eq!(e("max(3, 9, 4)"), "9");
        assert_eq!(e("floor(2.7)+ceil(2.1)+abs(-1)"), "6");
        assert_eq!(e("log(1000)"), "3");
        assert_eq!(e("√(16)+π-pi"), "4");
    }

    #[test]
    fn errors() {
        for bad in ["1/0", "sqrt(-1)", "5+", "foo(1)", "2^1000000", "99!", "tan(90)", "asin(2)", "((((1", "1 2"] {
            assert!(evaluate(bad).is_err(), "{bad} should fail");
        }
    }
}
