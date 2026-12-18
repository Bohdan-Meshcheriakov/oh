use anyhow::{Context, Result, bail};
use oh_engine::config::cache_dir;
use std::path::{Path, PathBuf};
use std::process::Command;

const LABEL: &str = "dev.oh.refresh";
const UNIT: &str = "oh-refresh";
const CRON_MARK: &str = "# oh-refresh";
const TASK: &str = "oh refresh";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn exe() -> Result<PathBuf> {
    let me = std::env::current_exe().context("can't find the oh binary")?;
    let real = me.canonicalize().unwrap_or(me.clone());
    if let Some(paths) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&paths) {
            let c = d.join(if cfg!(windows) { "oh.exe" } else { "oh" });
            if c.canonicalize().is_ok_and(|r| r == real) {
                return Ok(c);
            }
        }
    }
    Ok(real)
}

fn log_path() -> PathBuf {
    cache_dir().join("refresh.log")
}

fn env_pairs() -> Vec<(String, String)> {
    ["PATH", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()).map(|v| (k.to_string(), v)))
        .collect()
}

fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let o = Command::new(cmd).args(args).output().with_context(|| format!("can't run {cmd}"))?;
    if !o.status.success() {
        bail!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).to_string())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn scheduler() -> &'static str {
    if cfg!(target_os = "macos") {
        "launchd"
    } else if cfg!(windows) {
        "Task Scheduler"
    } else if systemd() {
        "systemd"
    } else {
        "cron"
    }
}

fn systemd() -> bool {
    Command::new("systemctl").args(["--user", "show-environment"]).output().is_ok_and(|o| o.status.success())
}

fn plist_path() -> PathBuf {
    home().join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

fn uid() -> String {
    run("id", &["-u"]).map(|s| s.trim().to_string()).unwrap_or_else(|_| "501".into())
}

pub fn plist(exe: &Path, env: &[(String, String)], log: &Path) -> String {
    let env: String = env.iter().map(|(k, v)| format!("    <key>{}</key><string>{}</string>\n", xml(k), xml(v))).collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>refresh</string>
  </array>
  <key>StartInterval</key><integer>3600</integer>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>LowPriorityIO</key><true/>
  <key>Nice</key><integer>10</integer>
  <key>EnvironmentVariables</key>
  <dict>
{env}  </dict>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        xml(&exe.display().to_string()),
        log = xml(&log.display().to_string()),
    )
}

fn systemd_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("systemd/user")
}

fn quote_systemd(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn units(exe: &Path, env: &[(String, String)]) -> (String, String) {
    let env: String = env.iter().map(|(k, v)| format!("Environment={}\n", quote_systemd(&format!("{k}={v}")))).collect();
    let service = format!(
        "[Unit]\nDescription=oh: refresh news summaries, exchange rates and weather\n\n[Service]\nType=oneshot\nExecStart={} refresh\n{env}Nice=10\n",
        quote_systemd(&exe.display().to_string())
    );
    let timer = "[Unit]\nDescription=oh: hourly background refresh\n\n[Timer]\nOnCalendar=hourly\nRandomizedDelaySec=300\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n".to_string();
    (service, timer)
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn cron_line(exe: &Path, env: &[(String, String)], log: &Path) -> String {
    let env: String = env.iter().map(|(k, v)| format!("{k}={} ", sh_quote(v))).collect();
    format!(
        "17 * * * * {env}{} refresh >> {} 2>&1 {CRON_MARK}",
        sh_quote(&exe.display().to_string()),
        sh_quote(&log.display().to_string())
    )
}

fn crontab() -> String {
    run("crontab", &["-l"]).unwrap_or_default()
}

fn set_crontab(text: &str) -> Result<()> {
    use std::io::Write;
    let mut c = Command::new("crontab").arg("-").stdin(std::process::Stdio::piped()).spawn().context("can't run crontab")?;
    c.stdin.take().context("crontab stdin")?.write_all(text.as_bytes())?;
    if !c.wait()?.success() {
        bail!("crontab refused the new table");
    }
    Ok(())
}

fn without_mark(tab: &str) -> String {
    tab.lines().filter(|l| !l.contains(CRON_MARK)).map(|l| format!("{l}\n")).collect()
}

pub fn task_xml(exe: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>oh: refresh news summaries, exchange rates and weather</Description></RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <Repetition><Interval>PT1H</Interval><StopAtDurationEnd>false</StopAtDurationEnd></Repetition>
      <StartBoundary>2025-01-01T00:17:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
    <LogonTrigger><Enabled>true</Enabled><Delay>PT5M</Delay></LogonTrigger>
  </Triggers>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>true</RunOnlyIfNetworkAvailable>
    <ExecutionTimeLimit>PT30M</ExecutionTimeLimit>
    <Hidden>true</Hidden>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>{}</Command><Arguments>refresh</Arguments></Exec>
  </Actions>
</Task>
"#,
        xml(&exe.display().to_string())
    )
}

pub fn installed() -> bool {
    if cfg!(target_os = "macos") {
        plist_path().exists()
    } else if cfg!(windows) {
        Command::new("schtasks").args(["/Query", "/TN", TASK]).output().is_ok_and(|o| o.status.success())
    } else {
        systemd_dir().join(format!("{UNIT}.timer")).exists() || crontab().contains(CRON_MARK)
    }
}

fn job_text() -> Option<String> {
    if cfg!(target_os = "macos") {
        std::fs::read_to_string(plist_path()).ok()
    } else if cfg!(windows) {
        None
    } else {
        std::fs::read_to_string(systemd_dir().join(format!("{UNIT}.service")))
            .ok()
            .or_else(|| crontab().lines().find(|l| l.contains(CRON_MARK)).map(String::from))
    }
}

pub fn install() -> Result<()> {
    let exe = exe()?;
    let env = env_pairs();
    std::fs::create_dir_all(cache_dir())?;
    let log = log_path();
    if cfg!(target_os = "macos") {
        let p = plist_path();
        std::fs::create_dir_all(p.parent().context("LaunchAgents folder")?)?;
        std::fs::write(&p, plist(&exe, &env, &log))?;
        let domain = format!("gui/{}", uid());
        let _ = run("launchctl", &["bootout", &format!("{domain}/{LABEL}")]);
        run("launchctl", &["bootstrap", &domain, &p.display().to_string()])?;
    } else if cfg!(windows) {
        let p = std::env::temp_dir().join("oh-refresh-task.xml");
        let mut bytes = vec![0xFF, 0xFE];
        for u in task_xml(&exe).encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&p, bytes)?;
        let r = run("schtasks", &["/Create", "/TN", TASK, "/XML", &p.display().to_string(), "/F"]);
        let _ = std::fs::remove_file(&p);
        r?;
    } else if systemd() {
        let dir = systemd_dir();
        std::fs::create_dir_all(&dir)?;
        let (service, timer) = units(&exe, &env);
        std::fs::write(dir.join(format!("{UNIT}.service")), service)?;
        std::fs::write(dir.join(format!("{UNIT}.timer")), timer)?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run("systemctl", &["--user", "enable", "--now", &format!("{UNIT}.timer")])?;
    } else {
        let mut tab = without_mark(&crontab());
        tab.push_str(&cron_line(&exe, &env, &log));
        tab.push('\n');
        set_crontab(&tab)?;
    }
    Ok(())
}

pub fn remove() -> Result<()> {
    if cfg!(target_os = "macos") {
        let _ = run("launchctl", &["bootout", &format!("gui/{}/{LABEL}", uid())]);
        let p = plist_path();
        if p.exists() {
            std::fs::remove_file(p)?;
        }
    } else if cfg!(windows) {
        let _ = run("schtasks", &["/Delete", "/TN", TASK, "/F"]);
    } else {
        let dir = systemd_dir();
        if dir.join(format!("{UNIT}.timer")).exists() {
            let _ = run("systemctl", &["--user", "disable", "--now", &format!("{UNIT}.timer")]);
            let _ = std::fs::remove_file(dir.join(format!("{UNIT}.timer")));
            let _ = std::fs::remove_file(dir.join(format!("{UNIT}.service")));
            let _ = run("systemctl", &["--user", "daemon-reload"]);
        }
        let tab = crontab();
        if tab.contains(CRON_MARK) {
            set_crontab(&without_mark(&tab))?;
        }
    }
    Ok(())
}

pub fn heal() {
    if !installed() {
        return;
    }
    let (Some(text), Ok(exe)) = (job_text(), exe()) else { return };
    if !text.contains(&exe.display().to_string()) && install().is_err() {
        crate::ui::note("oh's background refresh points to an old oh binary; run `oh config` to fix it.");
    }
}

pub fn describe() -> String {
    if !installed() {
        return "off (turn on: background = true in oh config)".into();
    }
    format!("on, hourly via {}, last run {}", scheduler(), crate::refresh::describe())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_quote_paths() {
        let env = vec![("PATH".to_string(), "/usr/bin:/a b".to_string())];
        let p = plist(Path::new("/opt/o&h/oh"), &env, Path::new("/tmp/log"));
        assert!(p.contains("<string>/opt/o&amp;h/oh</string>"));
        assert!(p.contains("<key>PATH</key><string>/usr/bin:/a b</string>"));
        let (s, t) = units(Path::new("/home/u/.cargo/bin/oh"), &env);
        assert!(s.contains("ExecStart=\"/home/u/.cargo/bin/oh\" refresh"));
        assert!(s.contains("Environment=\"PATH=/usr/bin:/a b\""));
        assert!(t.contains("Persistent=true"));
        let c = cron_line(Path::new("/x/it's/oh"), &env, Path::new("/l"));
        assert!(c.starts_with("17 * * * * PATH='/usr/bin:/a b' '/x/it'\\''s/oh' refresh >> '/l' 2>&1 # oh-refresh"));
        assert_eq!(without_mark("a\nb # oh-refresh\nc\n"), "a\nc\n");
    }
}
