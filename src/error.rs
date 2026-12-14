//! Error classification: which failures are worth a retry.

use std::fmt;
use std::io::ErrorKind;

use crate::cache::Shortfall;

/// A failure that retrying can plausibly fix (flaky network, bad transfer).
/// Displays exactly as the wrapped error does.
#[derive(Debug)]
pub struct Transient(pub anyhow::Error);

impl fmt::Display for Transient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Transient {}

/// Marks `e` as retryable.
pub fn transient(e: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(Transient(e))
}

/// Whether offering "retry" for `e` makes sense.
pub fn is_retryable(e: &anyhow::Error) -> bool {
    classify(e).unwrap_or(false)
}

/// `Some(false)` as soon as a `Shortfall` shows (even inside a `Transient`),
/// `Some(true)` if any cause is retryable, else `None`.
fn classify(e: &anyhow::Error) -> Option<bool> {
    let mut retry = false;
    for cause in e.chain() {
        if cause.is::<Shortfall>() {
            return Some(false);
        }
        if let Some(t) = cause.downcast_ref::<Transient>() {
            if classify(&t.0) == Some(false) {
                return Some(false);
            }
            retry = true;
        } else if let Some(r) = cause.downcast_ref::<reqwest::Error>() {
            // A body that won't parse or a request we built wrong fails again.
            retry |= !(r.is_decode() || r.is_builder());
        } else if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            retry |= matches!(
                io.kind(),
                ErrorKind::TimedOut
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionRefused
                    | ErrorKind::NotConnected
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::NetworkDown
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
            );
        }
    }
    retry.then_some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, anyhow};

    #[test]
    fn shortfall_never_retryable() {
        let e = anyhow::Error::new(Shortfall {
            needed: 1,
            free: 0,
            min_free: 0,
        })
        .context("x");
        assert!(!is_retryable(&e));
        let t = transient(anyhow::Error::new(Shortfall {
            needed: 1,
            free: 0,
            min_free: 0,
        }));
        assert!(!is_retryable(&t));
    }

    #[test]
    fn transient_survives_context() {
        let e = transient(anyhow!("boom")).context("outer");
        assert!(is_retryable(&e));
        assert_eq!(format!("{e:#}"), "outer: boom");
    }

    #[test]
    fn decode_error_not_retryable() {
        let mut server = mockito::Server::new();
        let _m = server.mock("GET", "/").with_body("not json").create();
        let err = reqwest::blocking::get(server.url())
            .unwrap()
            .json::<Vec<u32>>()
            .unwrap_err();
        assert!(err.is_decode());
        let e = Err::<(), _>(err)
            .context("unexpected response from RomM")
            .unwrap_err();
        assert!(!is_retryable(&e));
    }

    #[test]
    fn connect_refused_retryable() {
        let err = reqwest::blocking::get("http://127.0.0.1:1").unwrap_err();
        let e = Err::<(), _>(err).context("can't reach").unwrap_err();
        assert!(is_retryable(&e));
    }

    #[test]
    fn plain_message_not_retryable() {
        assert!(!is_retryable(&anyhow!("not a blowcart game: run sync")));
    }

    #[test]
    fn disk_full_io_not_retryable() {
        let e = anyhow::Error::new(std::io::Error::from(ErrorKind::StorageFull));
        assert!(!is_retryable(&e));
    }
}
