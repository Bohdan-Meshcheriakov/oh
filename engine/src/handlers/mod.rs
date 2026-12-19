use anyhow::{Result, bail};

pub mod aspects;
pub mod calc;
pub mod clock;
pub mod convert;
pub mod facts;
pub mod fend;
pub mod math;
pub mod news;
pub mod topics;
pub mod weather;

pub fn fast_path(handler: Option<&str>, text: &str) -> Option<String> {
    match handler {
        Some("math") => math::fast_path(text),
        Some("weather") => weather::fast_path(text),
        Some("facts") => facts::fast_path(text),
        Some("news") => news::fast_path(text),
        Some("convert") => convert::fast_path(text),
        _ => None,
    }
}

pub type Gen<'a> = &'a dyn Fn(&str) -> Result<String>;

pub fn no_gen(_: &str) -> Result<String> {
    bail!("no answer model")
}

pub fn usable(handler: Option<&str>, output: &str) -> bool {
    match handler {
        Some("weather") => true,
        Some("news") => news::parse(output).is_ok(),
        Some("facts") => facts::parse(output).is_ok(),
        Some("convert") => convert::parse(output).is_ok(),
        _ => finish(handler, output, "", &no_gen, &crate::Hints::default()).is_ok(),
    }
}

pub fn finish(
    handler: Option<&str>,
    output: &str,
    text: &str,
    generate: Gen,
    hints: &crate::Hints,
) -> Result<String> {
    match handler {
        Some("math") => math::eval(output),
        Some("weather") => weather::finish(output),
        Some("facts") => facts::finish(output, text, generate, hints),
        Some("news") => news::finish(output),
        Some("convert") => convert::finish(output),
        None | Some("echo") => Ok(output.trim().to_string()),
        Some(h) => bail!("unknown handler {h}"),
    }
}

pub fn failure(handler: Option<&str>, e: &anyhow::Error) -> String {
    match handler {
        Some("weather") | Some("facts") | Some("news") | Some("convert") => format!("{e:#}"),
        _ => format!("Couldn't work that out: {e:#}. Try rephrasing"),
    }
}

pub fn display(handler: Option<&str>, output: &str, result: &str) -> String {
    match handler {
        Some("math") if clock::plain(output) => result.to_string(),
        Some("math") => format!("{} = {result}", math::pretty(output)),
        Some("facts") => facts::display(result),
        Some("convert") => convert::display(output, result),
        Some("weather") | Some("news") => result.to_string(),
        _ if output.trim() == result => result.to_string(),
        _ => format!("{} = {result}", output.trim()),
    }
}
