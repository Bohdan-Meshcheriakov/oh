use std::io::IsTerminal;

fn color(stderr: bool) -> bool {
    std::env::var_os("NO_COLOR").is_none()
        && if stderr { std::io::stderr().is_terminal() } else { std::io::stdout().is_terminal() }
}

fn paint(code: &str, s: &str, stderr: bool) -> String {
    if color(stderr) { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
}

#[derive(Debug)]
pub struct Friendly(pub String);

impl std::fmt::Display for Friendly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Friendly {}

pub fn ok(msg: &str) {
    eprintln!("{} {msg}", paint("32", "✓", true));
}

pub fn fail(msg: &str) {
    eprintln!("{} {msg}", paint("31", "✗", true));
}

pub fn dim(s: &str) -> String {
    paint("2", s, true)
}

pub fn note(msg: &str) {
    eprintln!("{}", paint("2", msg, true));
}

pub enum Picked {
    Num(usize),
    Default,
    Text(String),
    Cancel,
}

pub fn choose(prompt: &str, max: usize, zero: bool, text: bool) -> std::io::Result<Picked> {
    use std::io::{BufRead, Write};
    let mut err = std::io::stderr();
    write!(err, "{prompt}")?;
    err.flush()?;
    if !std::io::stdin().is_terminal() {
        let mut s = String::new();
        if std::io::stdin().lock().read_line(&mut s)? == 0 {
            return Ok(Picked::Cancel);
        }
        let s = s.trim();
        return Ok(match s.parse::<usize>() {
            _ if s.is_empty() => Picked::Default,
            Ok(n) if (n >= 1 && n <= max) || (zero && n == 0) => Picked::Num(n),
            _ if text => Picked::Text(s.to_string()),
            _ => Picked::Default,
        });
    }
    crossterm::terminal::enable_raw_mode()?;
    let r = keys(&mut err, max, zero, text);
    crossterm::terminal::disable_raw_mode()?;
    let r = r?;
    writeln!(err)?;
    Ok(r)
}

fn keys(err: &mut std::io::Stderr, max: usize, zero: bool, text: bool) -> std::io::Result<Picked> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
    use std::io::Write;
    let mut typed = String::new();
    loop {
        let Event::Key(k) = read()? else { continue };
        if k.kind != KeyEventKind::Press {
            continue;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('c') | KeyCode::Char('d') if ctrl => return Ok(Picked::Cancel),
            KeyCode::Esc => return Ok(Picked::Cancel),
            KeyCode::Enter if typed.is_empty() => return Ok(Picked::Default),
            KeyCode::Enter => return Ok(Picked::Text(typed.trim().to_string())),
            KeyCode::Backspace if !typed.is_empty() => {
                typed.pop();
                write!(err, "\x08 \x08")?;
            }
            KeyCode::Char(c) if typed.is_empty() && c.is_ascii_digit() => {
                let n = c.to_digit(10).unwrap_or(0) as usize;
                if (n >= 1 && n <= max) || (zero && n == 0) {
                    write!(err, "{c}")?;
                    return Ok(Picked::Num(n));
                }
            }
            KeyCode::Char(c) if text && !ctrl => {
                typed.push(c);
                write!(err, "{c}")?;
            }
            _ => {}
        }
        err.flush()?;
    }
}

pub fn copy(text: &str) -> bool {
    std::io::stdout().is_terminal() && copy_always(text)
}

pub fn copy_always(text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if std::env::var_os("OH_NO_COPY").is_some() {
        return false;
    }
    let tools: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(windows) {
        &[("clip", &[])]
    } else {
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])]
    };
    for (bin, args) in tools {
        let Ok(mut child) = Command::new(bin).args(*args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
            continue;
        };
        let wrote = child.stdin.take().is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
        if wrote && child.wait().is_ok_and(|s| s.success()) {
            return true;
        }
    }
    false
}

pub fn width() -> usize {
    terminal_size::terminal_size()
        .map(|(w, _)| w.0 as usize)
        .or_else(|| std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()))
        .unwrap_or(100)
        .max(40)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

pub fn table(headers: &[&str], rows: &[Vec<String>]) {
    let n = headers.len();
    let mut w: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate().take(n) {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let fixed: usize = w[..n - 1].iter().map(|x| x + 2).sum();
    w[n - 1] = w[n - 1].min(width().saturating_sub(fixed).max(10));
    let line = |cells: &[String]| {
        cells
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let c = truncate(c, w[i]);
                if i + 1 == n { c } else { format!("{c:<width$}", width = w[i]) }
            })
            .collect::<Vec<_>>()
            .join("  ")
    };
    let head: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
    println!("{}", paint("1", &line(&head), false));
    for r in rows {
        println!("{}", line(r));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_with_ellipsis() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
    }
}

static MD_LINK: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\[([^\]\n]+)\]\((https?://[^)\s]+)\)").unwrap());

pub fn links(s: &str) -> String {
    if !std::io::stdout().is_terminal() {
        return s.to_string();
    }
    let plain = std::env::var_os("NO_COLOR").is_some();
    MD_LINK
        .replace_all(s, |c: &regex::Captures| {
            let text = if plain { c[1].to_string() } else { format!("\x1b[4m{}\x1b[24m", &c[1]) };
            format!("\x1b]8;;{}\x1b\\{text}\x1b]8;;\x1b\\", &c[2])
        })
        .to_string()
}
