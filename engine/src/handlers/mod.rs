use anyhow::{Result, bail};

pub mod calc;
pub mod math;
pub mod weather;

pub fn fast_path(handler: Option<&str>, text: &str) -> Option<String> {
    match handler {
        Some("math") => math::fast_path(text),
        Some("weather") => weather::fast_path(text),
        _ => None,
    }
}

pub fn usable(handler: Option<&str>, output: &str) -> bool {
    match handler {
        Some("weather") => true,
        _ => finish(handler, output).is_ok(),
    }
}

pub fn finish(handler: Option<&str>, output: &str) -> Result<String> {
    match handler {
        Some("math") => math::eval(output),
        Some("weather") => weather::finish(output),
        None | Some("echo") => Ok(output.trim().to_string()),
        Some(h) => bail!("unknown handler {h}"),
    }
}

pub fn failure(handler: Option<&str>, e: &anyhow::Error) -> String {
    match handler {
        Some("weather") => format!("{e:#}"),
        _ => format!("Couldn't work that out: {e:#}. Try rephrasing"),
    }
}

pub fn display(handler: Option<&str>, output: &str, result: &str) -> String {
    match handler {
        Some("math") => format!("{} = {result}", math::pretty(output)),
        Some("weather") => result.to_string(),
        _ if output.trim() == result => result.to_string(),
        _ => format!("{} = {result}", output.trim()),
    }
}
