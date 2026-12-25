//! Panic reporting: a panic anywhere (UI pass, frame workers, background jobs) is written to a
//! crash log with its thread, location and backtrace, and the last one is kept for the in-app
//! error window. Without this a panic on the UI thread closes the app silently and one in a
//! worker leaves a monitor blank with no trace.
//!
//! A panic that repeats the last reported one within a minute is only kept for [`take_last`]: the
//! UI pass is caught and runs again, so a broken panel can panic in every frame, and one report
//! says all of it. Text a panic message quotes between backticks is left out everywhere the
//! message goes: the standard library quotes the string it was handling, which can be the user's
//! writing, and crash logs are sent to others.

use std::sync::{LazyLock, Mutex, PoisonError};

/// The most recent panic, as shown to the user: message, `file:line`, thread.
static LAST: Mutex<Option<String>> = Mutex::new(None);
/// What the hook reported last.
static REPORTS: Mutex<Reports> = Mutex::new(Reports { last: None, count: 0 });
/// Where crash logs go (desktop); `None` = stderr only (web, tests).
static LOG_DIR: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
/// The start of the monotonic clock the reports are timed with.
static START: LazyLock<web_time::Instant> = LazyLock::new(web_time::Instant::now);

/// The seconds after a report in which the same panic is not reported again.
const REPEAT_SECS: f64 = 60.0;
/// The seconds after a failed write of a report before a repeat tries the crash log again.
const RETRY_SECS: f64 = 1.0;

/// The panic the hook reported last.
struct Report {
    /// Its number in the process, so a write that fails late leaves a later report alone.
    number: u64,
    summary: String,
    /// The Unix day of the crash log it is in.
    day: u64,
    /// When, on the monotonic clock: a change of the system clock moves no repeat's minute.
    at: f64,
    /// The crash log could not take it: when a repeat may write it.
    retry_at: Option<f64>,
}

/// Decides which panics are reported (times in seconds).
struct Reports {
    last: Option<Report>,
    count: u64,
}

impl Reports {
    /// The number of the report the panic `summary` gets at the Unix time `unix` and the monotonic
    /// time `now`. `None` while it repeats the last one, but for once in [`REPEAT_SECS`] and on
    /// another day, whose crash log has nothing of it.
    fn report(&mut self, summary: &str, unix: u64, now: f64) -> Option<u64> {
        let day = unix / 86_400;
        if self.last.as_ref().is_some_and(|l| l.summary == summary && l.day == day && now - l.at < REPEAT_SECS) {
            return None;
        }
        self.count = self.count.wrapping_add(1);
        self.last = Some(Report { number: self.count, summary: summary.to_owned(), day, at: now, retry_at: None });
        Some(self.count)
    }

    /// The number of the report the crash log could not take, when a repeat of it at `now` writes
    /// it; one repeat gets the answer.
    fn retry(&mut self, summary: &str, now: f64) -> Option<u64> {
        let last = self.last.as_mut().filter(|l| l.summary == summary && l.retry_at.is_some_and(|at| at <= now))?;
        last.retry_at = None;
        Some(last.number)
    }

    /// The write of report `number` failed at `now`: a repeat may write it a little later.
    fn failed(&mut self, number: u64, now: f64) {
        if let Some(last) = self.last.as_mut().filter(|l| l.number == number) {
            last.retry_at = Some(now + RETRY_SECS);
        }
    }
}

/// `message` with each backticked span replaced by `…`. An unpaired backtick leaves the rest of
/// the message out too.
fn redact_quoted(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    for (i, part) in message.split('`').enumerate() {
        if i % 2 == 1 {
            out.push_str("`…");
        } else {
            if i > 0 {
                out.push('`');
            }
            out.push_str(part);
        }
    }
    out
}

fn unix_secs() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Install the panic hook (idempotent). Reported panics are also passed to the previous hook, so
/// they still reach stderr / the browser console (with their whole message).
pub fn install(log_dir: Option<std::path::PathBuf>) {
    *LOG_DIR.lock().unwrap_or_else(PoisonError::into_inner) = log_dir;
    // a new directory's log gets the next panic, whatever it is
    REPORTS.lock().unwrap_or_else(PoisonError::into_inner).last = None;
    LazyLock::force(&START);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let msg = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
            let summary = format!("{} (at {at}, thread {thread})", redact_quoted(&msg));
            *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(summary.clone());
            let now = START.elapsed().as_secs_f64();
            let (report, retry) = {
                let mut reports = REPORTS.lock().unwrap_or_else(PoisonError::into_inner);
                let report = reports.report(&summary, unix_secs(), now);
                (report, if report.is_none() { reports.retry(&summary, now) } else { None })
            };
            if let Some(number) = report.or(retry)
                && write_log(&summary).is_err()
            {
                REPORTS.lock().unwrap_or_else(PoisonError::into_inner).failed(number, START.elapsed().as_secs_f64());
            }
            if report.is_some() {
                prev(info);
            }
        }));
    });
}

/// Deliberately panic: the fault-injection hooks (`ui.injectPanic` and the frame-job equivalent)
/// use this to prove the guard above keeps the session alive.
#[allow(clippy::panic)]
pub fn injected_fault(what: &str) -> ! {
    panic!("{what}")
}

/// Write a non-panic fatal error (e.g. the window could not be created) to the crash log.
pub fn record(msg: &str) {
    let _ = write_log(msg);
}

/// Take the last panic summary (the error window shows it once).
pub fn take_last() -> Option<String> {
    LAST.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// The crash log file for today, if logging to disk.
pub fn log_path() -> Option<std::path::PathBuf> {
    let dir = LOG_DIR.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
    Some(dir.join(format!("crash-{}.log", unix_secs() / 86_400)))
}

/// Append `summary` with a backtrace to today's crash log; without a directory there is nothing to
/// write.
#[cfg(not(target_arch = "wasm32"))]
fn write_log(summary: &str) -> std::io::Result<()> {
    use std::io::Write;
    let Some(path) = log_path() else { return Ok(()) };
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    let bt = std::backtrace::Backtrace::force_capture();
    // one write: a log that takes no more bytes gets no start of an entry for each try
    f.write_all(format!("=== {} FilmCraft {} (unix {})\n{summary}\n{bt}\n\n", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"), unix_secs()).as_bytes())
}

#[cfg(target_arch = "wasm32")]
fn write_log(_summary: &str) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Reports, redact_quoted};

    /// A panel that panics in every frame gets one report a minute, and one in each day's log; a
    /// different panic is reported at once.
    #[test]
    fn a_repeated_panic_is_reported_once_a_minute() {
        let noon = 86_400 * 100 + 43_200;
        let mut r = Reports { last: None, count: 0 };
        assert!(r.report("the frame failed", noon, 0.0).is_some());
        for k in 1..3600 {
            assert_eq!(r.report("the frame failed", noon, f64::from(k) / 60.0), None, "frame {k}");
        }
        assert!(r.report("the frame failed", noon + 60, 60.0).is_some(), "a minute later");
        assert!(r.report("another one", noon + 61, 61.0).is_some(), "a different panic");
        assert!(r.report("another one", noon + 43_200, 62.0).is_some(), "the next day's log");
        assert_eq!(r.report("another one", noon + 43_201, 63.0), None);
    }

    /// A report the crash log could not take is written by one repeat, a second later; a write that
    /// fails late leaves the report made since alone.
    #[test]
    fn a_failed_write_is_tried_again_by_a_repeat() {
        let mut r = Reports { last: None, count: 0 };
        let first = r.report("the frame failed", 0, 0.0).unwrap();
        r.failed(first, 0.0);
        assert_eq!(r.retry("the frame failed", 0.5), None, "not due yet");
        assert_eq!(r.retry("another one", 2.0), None);
        assert_eq!(r.retry("the frame failed", 2.0), Some(first));
        assert_eq!(r.retry("the frame failed", 2.0), None, "one repeat writes it");
        let later = r.report("the frame failed", 60, 60.0).unwrap();
        r.failed(first, 61.0);
        assert_eq!(r.retry("the frame failed", 70.0), None, "the later report has its own write");
        r.failed(later, 70.0);
        assert_eq!(r.retry("the frame failed", 71.0), Some(later));
    }

    /// The user's text, which the standard library quotes in some messages, stays out.
    #[test]
    fn quoted_text_is_left_out() {
        assert_eq!(
            redact_quoted("byte index 5 is not a char boundary; it is inside 'é' of `Dear Ms Smith`"),
            "byte index 5 is not a char boundary; it is inside 'é' of `…`"
        );
        assert_eq!(redact_quoted("of `a` and `b`"), "of `…` and `…`");
        assert_eq!(redact_quoted("of `half a sentence"), "of `…");
        assert_eq!(redact_quoted("index out of bounds: the len is 3"), "index out of bounds: the len is 3");
    }

    #[test]
    fn hook_records_and_logs_worker_panics() {
        let dir = std::env::temp_dir().join(format!("fc-crash-{}", std::process::id()));
        super::install(Some(dir.clone()));
        let _ = super::take_last();
        let r = std::thread::Builder::new().name("filmcraft-test-worker".into()).spawn(|| panic!("boom in a worker")).unwrap().join();
        assert!(r.is_err());
        let last = super::take_last().expect("recorded");
        assert!(last.contains("boom in a worker") && last.contains("filmcraft-test-worker"), "{last}");
        let log = std::fs::read_to_string(super::log_path().unwrap()).unwrap();
        assert!(log.contains("boom in a worker"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
