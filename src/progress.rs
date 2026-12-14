//! Progress reporting for a download: the full-screen window (see `ui`) when
//! there is a display, otherwise one line on stderr.

use std::time::Instant;

use crate::APP;
use crate::romm::Flow;

pub trait Progress {
    /// A phase label such as "verifying".
    fn stage(&mut self, text: &str);
    /// Reports bytes so far. `Cancel` means the user closed the window.
    fn update(&mut self, done: u64, total: Option<u64>) -> Flow;
    /// Shows a failure the user must see.
    fn error(&mut self, message: &str);
}

/// Whether to show the full-screen window: a display is set and
/// `BLOWCART_HEADLESS` is not `1`. Otherwise progress goes to stderr.
pub fn wants_window() -> bool {
    let headless = std::env::var("BLOWCART_HEADLESS").is_ok_and(|v| v == "1");
    let display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    !headless && display
}

pub(crate) fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// `downloading: 12.0 MB / 48.0 MB (25%), 3.1 MB/s, 0:12 left`
pub fn format_line(done: u64, total: Option<u64>, speed_bps: f64, eta_secs: Option<u64>) -> String {
    let mut line = format!("downloading: {}", mb(done));
    if let Some(t) = total.filter(|t| *t > 0) {
        line.push_str(&format!(" / {} ({}%)", mb(t), done * 100 / t));
    }
    if speed_bps > 0.0 {
        line.push_str(&format!(", {}/s", mb(speed_bps as u64)));
    }
    if let Some(s) = eta_secs {
        line.push_str(&format!(", {}:{:02} left", s / 60, s % 60));
    }
    line
}

/// Speed from the start of this run, so a resumed download does not count
/// the bytes it already had.
pub(crate) struct Rate {
    start: Instant,
    first: Option<u64>,
}

impl Rate {
    pub(crate) fn new() -> Rate {
        Rate {
            start: Instant::now(),
            first: None,
        }
    }

    fn line(&mut self, done: u64, total: Option<u64>) -> String {
        let (speed, eta) = self.sample(done, total);
        format_line(done, total, speed, eta)
    }

    /// Bytes per second and seconds left, from the start of this run.
    pub(crate) fn sample(&mut self, done: u64, total: Option<u64>) -> (f64, Option<u64>) {
        // A retry restarts `done` near 0: take a fresh baseline.
        if self.first.is_some_and(|f| done < f) {
            self.first = None;
            self.start = Instant::now();
        }
        let first = *self.first.get_or_insert(done);
        let secs = self.start.elapsed().as_secs_f64();
        let speed = if secs > 0.2 {
            done.saturating_sub(first) as f64 / secs
        } else {
            0.0
        };
        let eta = match total {
            Some(t) if speed > 0.0 => Some((t.saturating_sub(done) as f64 / speed) as u64),
            _ => None,
        };
        (speed, eta)
    }
}

pub struct StderrProgress {
    rate: Rate,
}

impl StderrProgress {
    pub fn new() -> StderrProgress {
        StderrProgress { rate: Rate::new() }
    }
}

impl Default for StderrProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl Progress for StderrProgress {
    fn stage(&mut self, text: &str) {
        eprintln!("\n{APP}: {text}");
    }

    fn update(&mut self, done: u64, total: Option<u64>) -> Flow {
        eprint!("\r{APP}: {}   ", self.rate.line(done, total));
        Flow::Continue
    }

    fn error(&mut self, message: &str) {
        eprintln!("\n{APP}: error: {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_line_format() {
        let mb = 1024 * 1024;
        assert_eq!(
            format_line(12 * mb, Some(48 * mb), 3.1 * mb as f64, Some(12)),
            "downloading: 12.0 MB / 48.0 MB (25%), 3.1 MB/s, 0:12 left"
        );
        assert_eq!(format_line(5 * mb, None, 0.0, None), "downloading: 5.0 MB");
    }

    #[test]
    fn rate_survives_restart() {
        let mut r = Rate::new();
        r.line(50, Some(100));
        let line = r.line(10, Some(100));
        assert!(
            line.starts_with("downloading: 0.0 MB / 0.0 MB (10%)"),
            "{line}"
        );
    }
}
