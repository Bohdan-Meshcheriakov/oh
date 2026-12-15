use anyhow::Result;
use std::sync::OnceLock;

const SERVICE: &str = "oh";
pub const JEV_KEY: &str = "JEV_API_KEY";

static SOURCE: OnceLock<&'static str> = OnceLock::new();

fn env_set(k: &str) -> bool {
    std::env::var(k).is_ok_and(|v| !v.trim().is_empty())
}

fn keyring_enabled() -> bool {
    !env_set("OH_NO_KEYRING")
}

pub fn get() -> Option<String> {
    store::get().filter(|v| !v.trim().is_empty())
}

pub fn set(value: &str) -> Result<()> {
    store::set(value.trim())
}

pub fn delete() -> Result<bool> {
    store::delete()
}

pub fn place() -> &'static str {
    store::PLACE
}

#[cfg(target_os = "macos")]
mod store {
    use super::{JEV_KEY, SERVICE};
    use anyhow::{Result, anyhow, bail};
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub const PLACE: &str = "your macOS Keychain";
    const SECURITY: &str = "/usr/bin/security";
    const NOT_FOUND: i32 = 44;

    fn quote(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub fn get() -> Option<String> {
        let out = Command::new(SECURITY)
            .args(["find-generic-password", "-s", SERVICE, "-a", JEV_KEY, "-w"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    pub fn set(value: &str) -> Result<()> {
        if value.contains('\n') {
            bail!("key must be a single line");
        }
        delete().ok();
        let mut child = Command::new(SECURITY)
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| anyhow!("cannot run {SECURITY}: {e}"))?;
        let cmd = format!("add-generic-password -U -s {} -a {} -w {}\n", quote(SERVICE), quote(JEV_KEY), quote(value));
        child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?.write_all(cmd.as_bytes())?;
        let out = child.wait_with_output()?;
        if get().as_deref() != Some(value) {
            bail!("keychain write failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    pub fn delete() -> Result<bool> {
        let out = Command::new(SECURITY)
            .args(["delete-generic-password", "-s", SERVICE, "-a", JEV_KEY])
            .output()
            .map_err(|e| anyhow!("cannot run {SECURITY}: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(NOT_FOUND) => Ok(false),
            _ => bail!("keychain delete failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::quote;

        #[test]
        fn quotes_specials() {
            assert_eq!(quote(r#"a"b\c"#), r#""a\"b\\c""#);
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod store {
    use super::{JEV_KEY, SERVICE};
    use anyhow::{Result, anyhow};

    pub const PLACE: &str = "your system keyring";

    fn entry() -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, JEV_KEY).map_err(|e| anyhow!("keyring: {e}"))
    }

    pub fn get() -> Option<String> {
        entry().ok()?.get_password().ok()
    }

    pub fn set(value: &str) -> Result<()> {
        entry()?.set_password(value).map_err(|e| anyhow!("keyring: {e}"))
    }

    pub fn delete() -> Result<bool> {
        match entry()?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(anyhow!("keyring: {e}")),
        }
    }
}

static KEYS: OnceLock<(Option<String>, Option<String>)> = OnceLock::new();

fn nonempty(v: Option<String>) -> Option<String> {
    v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

pub fn init() {
    let from_env = nonempty(std::env::var(JEV_KEY).ok());
    if let Err(e) = oh_engine::config::load_env() {
        crate::ui::fail(&format!("Could not read settings: {e:#}"));
    }
    let from_file = if from_env.is_none() { nonempty(std::env::var(JEV_KEY).ok()) } else { None };
    KEYS.get_or_init(|| (from_env, from_file));
}

pub fn jev_key() -> Option<String> {
    let (env, file) = KEYS.get().cloned().unwrap_or_default();
    if let Some(k) = env {
        SOURCE.get_or_init(|| "env");
        return Some(k);
    }
    if keyring_enabled()
        && let Some(k) = get()
    {
        SOURCE.get_or_init(|| "keychain");
        return Some(k);
    }
    if let Some(k) = file {
        SOURCE.get_or_init(|| "env file");
        return Some(k);
    }
    None
}

pub fn source() -> &'static str {
    SOURCE.get().copied().unwrap_or("missing")
}
