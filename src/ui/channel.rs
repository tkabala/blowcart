//! The worker side of the UI channel: a `Progress` that sends messages and
//! watches the cancel flag.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use crate::error::{Transient, is_retryable};
use crate::progress::Progress;
use crate::romm::Flow;
use crate::ui::model::{Finish, Msg};

pub struct ChannelProgress {
    tx: Sender<Msg>,
    cancel: Arc<AtomicBool>,
}

impl ChannelProgress {
    pub fn new(tx: Sender<Msg>, cancel: Arc<AtomicBool>) -> Self {
        ChannelProgress { tx, cancel }
    }
}

impl Progress for ChannelProgress {
    fn stage(&mut self, text: &str) {
        let _ = self.tx.send(Msg::Stage(text.to_string()));
    }

    fn update(&mut self, done: u64, total: Option<u64>) -> Flow {
        let _ = self.tx.send(Msg::Bytes { done, total });
        if self.cancel.load(Ordering::Relaxed) {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    /// Errors reach the UI through `Finish::Failed`, not here.
    fn error(&mut self, _message: &str) {}
}

/// The chain's messages, outermost first. A `Transient` already prints its
/// inner chain, so descend into it instead of printing it twice.
fn messages(e: &anyhow::Error) -> Vec<String> {
    let mut out = Vec::new();
    for cause in e.chain() {
        if let Some(t) = cause.downcast_ref::<Transient>() {
            out.extend(messages(&t.0));
            break;
        }
        out.push(cause.to_string());
    }
    out
}

pub fn finish<T>(r: &anyhow::Result<Option<T>>) -> Finish {
    match r {
        Ok(Some(_)) => Finish::Ready,
        Ok(None) => Finish::Cancelled,
        Err(e) => {
            let mut parts = messages(e).into_iter();
            let message = parts.next().unwrap_or_default();
            let rest: Vec<String> = parts.collect();
            Finish::Failed {
                message,
                detail: (!rest.is_empty()).then(|| rest.join(": ")),
                retry: is_retryable(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::Shortfall;
    use crate::error::transient;
    use anyhow::anyhow;
    use std::sync::mpsc::channel;

    #[test]
    fn cancel_flag_reaches_update() {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut p = ChannelProgress::new(tx, cancel.clone());
        assert_eq!(p.update(1, Some(2)), Flow::Continue);
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(p.update(2, Some(2)), Flow::Cancel);
        assert_eq!(rx.try_iter().count(), 2);
    }

    #[test]
    fn finish_maps_results() {
        assert_eq!(finish(&Ok(Some(1))), Finish::Ready);
        assert_eq!(finish::<()>(&Ok(None)), Finish::Cancelled);
        let e = Err::<Option<()>, _>(anyhow!("inner").context("outer"));
        assert_eq!(
            finish(&e),
            Finish::Failed {
                message: "outer".into(),
                detail: Some("inner".into()),
                retry: false
            }
        );
        let s = Err::<Option<()>, _>(anyhow::Error::new(Shortfall {
            needed: 10,
            free: 1,
            min_free: 0,
        }));
        assert!(matches!(finish(&s), Finish::Failed { retry: false, .. }));
    }

    #[test]
    fn finish_splits_through_transient() {
        let e = Err::<Option<()>, _>(transient(
            anyhow!("connection reset").context("download interrupted"),
        ));
        assert_eq!(
            finish(&e),
            Finish::Failed {
                message: "download interrupted".into(),
                detail: Some("connection reset".into()),
                retry: true
            }
        );
    }
}
