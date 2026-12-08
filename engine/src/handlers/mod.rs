use anyhow::{Result, bail};

pub mod calc;
pub mod math;

pub fn fast_path(handler: Option<&str>, text: &str) -> Option<String> {
    match handler {
        Some("math") => math::fast_path(text),
        _ => None,
    }
}

pub fn finish(handler: Option<&str>, output: &str) -> Result<String> {
    match handler {
        Some("math") => math::eval(output),
        None | Some("echo") => Ok(output.trim().to_string()),
        Some(h) => bail!("unknown handler {h}"),
    }
}

pub fn display(handler: Option<&str>, output: &str, result: &str) -> String {
    match handler {
        Some("math") => format!("{} = {result}", math::pretty(output)),
        _ if output.trim() == result => result.to_string(),
        _ => format!("{} = {result}", output.trim()),
    }
}
