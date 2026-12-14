//! Progress reporting for a download: a zenity window when there is a display,
//! otherwise one line on stderr.

use std::io::{self, Write};
use std::process::{Child, Command, Stdio};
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

/// Picks zenity when a display and the binary exist (and `BLOWCART_HEADLESS` is
/// not `1`), else stderr. `title` is the game name.
pub fn open(title: &str) -> Box<dyn Progress> {
    let headless = std::env::var("BLOWCART_HEADLESS").is_ok_and(|v| v == "1");
    let display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if !headless
        && display
        && on_path("zenity")
        && let Ok(z) = ZenityProgress::spawn(title)
    {
        return Box::new(z);
    }
    Box::new(StderrProgress::new())
}

pub(crate) fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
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

/// Escapes text for zenity's Pango markup (`--progress` always parses it).
fn escape_markup(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub struct ZenityProgress {
    child: Child,
    rate: Rate,
    cancelled: bool,
}

impl ZenityProgress {
    pub fn spawn(title: &str) -> io::Result<ZenityProgress> {
        let mut cmd = Command::new("zenity");
        cmd.arg("--progress")
            .arg(format!("--title={APP}"))
            .arg(format!("--text={}", escape_markup(title)))
            .args(["--percentage=0", "--time-remaining"]);
        Self::spawn_with(cmd)
    }

    /// Test seam: runs `cmd` (stdin is forced to a pipe) as the progress window.
    pub fn spawn_with(mut cmd: Command) -> io::Result<ZenityProgress> {
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(ZenityProgress {
            child,
            rate: Rate::new(),
            cancelled: false,
        })
    }

    /// Only a non-zero exit (the user closed the window) or a failed write
    /// while the child still runs counts as a cancel. A zero exit just stops
    /// the updates.
    fn send(&mut self, text: &str) -> Flow {
        if self.cancelled {
            return Flow::Cancel;
        }
        match self.child.try_wait() {
            Ok(None) => {}
            Ok(Some(st)) if st.success() => return Flow::Continue,
            _ => {
                self.cancelled = true;
                return Flow::Cancel;
            }
        }
        let ok = self
            .child
            .stdin
            .as_mut()
            .is_some_and(|s| s.write_all(text.as_bytes()).and_then(|_| s.flush()).is_ok());
        if ok {
            return Flow::Continue;
        }
        if matches!(self.child.try_wait(), Ok(Some(st)) if st.success()) {
            return Flow::Continue;
        }
        self.cancelled = true;
        Flow::Cancel
    }

    fn close(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Progress for ZenityProgress {
    fn stage(&mut self, text: &str) {
        self.send(&format!("#{text}\n"));
    }

    fn update(&mut self, done: u64, total: Option<u64>) -> Flow {
        let pct = match total {
            Some(t) if t > 0 => (done * 100 / t).min(99),
            _ => 0,
        };
        let line = self.rate.line(done, total);
        self.send(&format!("{pct}\n#{line}\n"))
    }

    fn error(&mut self, message: &str) {
        self.close();
        let _ = Command::new("zenity")
            .args(["--error", "--no-wrap", "--no-markup"])
            .arg(format!("--title={APP}"))
            .arg(format!("--text={message}"))
            .status();
    }
}

impl Drop for ZenityProgress {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_escaped() {
        assert_eq!(escape_markup("A & <B>"), "A &amp; &lt;B&gt;");
    }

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

    #[test]
    fn zenity_exit_zero_is_not_cancel() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read l; exit 0"]);
        let mut z = ZenityProgress::spawn_with(cmd).unwrap();
        for _ in 0..20 {
            assert_eq!(z.update(1, Some(10)), Flow::Continue);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn zenity_cancel_detected() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read l; exit 1"]);
        let mut z = ZenityProgress::spawn_with(cmd).unwrap();
        let mut flow = Flow::Continue;
        for _ in 0..100 {
            flow = z.update(1, Some(10));
            if flow == Flow::Cancel {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(flow, Flow::Cancel);
    }
}
