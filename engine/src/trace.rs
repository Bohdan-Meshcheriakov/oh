use std::cell::RefCell;

thread_local! {
    static STEPS: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

pub fn start(on: bool) {
    STEPS.with(|s| *s.borrow_mut() = on.then(Vec::new));
}

pub fn on() -> bool {
    STEPS.with(|s| s.borrow().is_some())
}

pub fn note(f: impl FnOnce() -> String) {
    STEPS.with(|s| {
        if let Some(v) = s.borrow_mut().as_mut() {
            v.push(f());
        }
    });
}

pub fn take() -> Vec<String> {
    STEPS.with(|s| s.borrow_mut().take().unwrap_or_default())
}

#[macro_export]
macro_rules! trace {
    ($($t:tt)*) => {
        $crate::trace::note(|| format!($($t)*))
    };
}

pub fn human(d: std::time::Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 1.0 {
        "<1ms".into()
    } else if ms < 1000.0 {
        format!("{ms:.0}ms")
    } else if ms < 60_000.0 {
        format!("{:.1}s", ms / 1000.0)
    } else {
        format!("{:.0}m{:.0}s", (ms / 60_000.0).floor(), (ms % 60_000.0) / 1000.0)
    }
}
