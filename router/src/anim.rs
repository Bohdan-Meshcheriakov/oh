use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TRACK: usize = 24;
const LINES: usize = 3;
const SPIN: [char; 4] = ['|', '/', '-', '\\'];
const SAYS: [&str; 4] = ["oh", "oh oh", "oh oh oh", ""];

pub struct Anim {
    stop: Arc<AtomicBool>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl Anim {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let enabled = std::io::stderr().is_terminal() && std::env::var_os("OH_NO_ANIM").is_none();
        if !enabled {
            return Self { stop, handle: None };
        }
        let s = stop.clone();
        let handle = tokio::spawn(async move { run(s).await });
        Self { stop, handle: Some(handle) }
    }

    pub async fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.await;
        }
    }
}

impl Drop for Anim {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn frame(tick: usize, label: &str, elapsed: Duration) -> [String; LINES] {
    let step = tick / 2;
    let span = TRACK * 2;
    let pos = if step % span < TRACK { step % span } else { span - step % span };
    let pad = " ".repeat(pos);
    let mouth = if tick % 4 < 2 { 'o' } else { 'O' };
    let legs = if step % 2 == 0 { "/ \\" } else { "| |" };
    let says = SAYS[(tick / 6) % SAYS.len()];
    [
        format!("{pad}(^{mouth}^)  {says}"),
        format!("{pad} {legs}"),
        format!("{} {label}… {:.1}s", SPIN[tick % SPIN.len()], elapsed.as_secs_f32()),
    ]
}

fn clear() -> String {
    let mut out = format!("\x1b[{LINES}A");
    for _ in 0..LINES {
        out.push_str("\r\x1b[2K\n");
    }
    out.push_str(&format!("\x1b[{LINES}A"));
    out
}

async fn run(stop: Arc<AtomicBool>) {
    let client = reqwest::Client::new();
    let mut err = std::io::stderr();
    let mut since: Option<Instant> = None;
    let mut drawn = false;
    let mut label: Option<String> = None;
    let mut tick = 0usize;
    while !stop.load(Ordering::Relaxed) {
        if tick % 4 == 0 {
            label = crate::daemon::status(&client).await.filter(|s| s.starts_with("downloading"));
        }
        let mut out = String::new();
        match &label {
            Some(l) => {
                let start = *since.get_or_insert_with(Instant::now);
                if drawn {
                    out.push_str(&format!("\x1b[{LINES}A"));
                }
                for line in frame(tick, l, start.elapsed()) {
                    out.push_str("\r\x1b[2K");
                    out.push_str(&line);
                    out.push('\n');
                }
                drawn = true;
            }
            None if drawn => {
                out = clear();
                drawn = false;
                since = None;
            }
            None => {}
        }
        if !out.is_empty() {
            let _ = err.write_all(out.as_bytes());
            let _ = err.flush();
        }
        tick += 1;
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    if drawn {
        let _ = err.write_all(clear().as_bytes());
        let _ = err.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_stay_on_track() {
        for t in 0..500 {
            let f = frame(t, "model loading", Duration::from_millis(1234));
            assert!(f[0].len() <= TRACK + 20);
            assert!(f[2].contains("model loading"));
        }
    }
}
