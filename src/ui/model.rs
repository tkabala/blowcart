//! The screen state machine: no window, no I/O. The window draws it and feeds
//! it buttons; the worker feeds it messages.

use std::time::{Duration, Instant};

use crate::progress::Rate;

/// After B, how long a stalled download gets before the window gives up on it.
const ABANDON_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    A,
    B,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Stage(String),
    Bytes { done: u64, total: Option<u64> },
    Finished(Finish),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Finish {
    Ready,
    Cancelled,
    Failed {
        message: String,
        detail: Option<String>,
        retry: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Screen {
    Progress {
        stage: String,
        done: u64,
        total: Option<u64>,
        speed: f64,
        eta: Option<u64>,
    },
    Cancelling,
    Error {
        message: String,
        detail: Option<String>,
        retry: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Ready,
    Cancelled,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Cancel,
    Retry,
    Close(Exit),
}

/// What the worker last said: decides whether it can be abandoned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Worker {
    Silent,
    /// Last message was a byte update: the download checks the cancel flag.
    Interruptible,
    /// Last message was a stage: local work that must not be cut short.
    Local,
}

pub struct Model {
    screen: Screen,
    rate: Rate,
    worker: Worker,
    cancelled_at: Option<Instant>,
}

fn connecting() -> Screen {
    Screen::Progress {
        stage: "connecting".to_string(),
        done: 0,
        total: None,
        speed: 0.0,
        eta: None,
    }
}

impl Model {
    pub fn new(_now: Instant) -> Model {
        Model {
            screen: connecting(),
            rate: Rate::new(),
            worker: Worker::Silent,
            cancelled_at: None,
        }
    }

    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    pub fn worker(&mut self, msg: Msg, _now: Instant) -> Action {
        // Track the worker on every screen: while cancelling, `tick` needs to
        // know whether it is mid local work.
        match &msg {
            Msg::Stage(_) => self.worker = Worker::Local,
            Msg::Bytes { .. } => self.worker = Worker::Interruptible,
            Msg::Finished(_) => {}
        }
        match (&mut self.screen, msg) {
            (Screen::Progress { stage, .. }, Msg::Stage(s)) => {
                *stage = s;
                self.worker = Worker::Local;
                Action::None
            }
            (
                Screen::Progress {
                    done: d,
                    total: t,
                    speed,
                    eta,
                    stage,
                    ..
                },
                Msg::Bytes { done, total },
            ) => {
                let (s, e) = self.rate.sample(done, total);
                (*d, *t, *speed, *eta) = (done, total, s, e);
                *stage = "downloading".to_string();
                self.worker = Worker::Interruptible;
                Action::None
            }
            (Screen::Progress { .. }, Msg::Finished(f)) => match f {
                Finish::Ready => Action::Close(Exit::Ready),
                Finish::Cancelled => Action::Close(Exit::Cancelled),
                Finish::Failed {
                    message,
                    detail,
                    retry,
                } => {
                    self.screen = Screen::Error {
                        message,
                        detail,
                        retry,
                    };
                    Action::None
                }
            },
            (Screen::Cancelling, Msg::Finished(_)) => Action::Close(Exit::Cancelled),
            _ => Action::None,
        }
    }

    pub fn button(&mut self, b: Button, now: Instant) -> Action {
        match (&self.screen, b) {
            (Screen::Progress { .. }, Button::B) => {
                self.screen = Screen::Cancelling;
                self.cancelled_at = Some(now);
                Action::Cancel
            }
            (Screen::Error { retry: true, .. }, Button::A) => {
                self.screen = connecting();
                self.rate = Rate::new();
                self.worker = Worker::Silent;
                self.cancelled_at = None;
                Action::Retry
            }
            (Screen::Error { .. }, Button::B) => Action::Close(Exit::Back),
            _ => Action::None,
        }
    }

    pub fn tick(&mut self, now: Instant) -> Action {
        if let (Screen::Cancelling, Some(at)) = (&self.screen, self.cancelled_at)
            && self.worker != Worker::Local
            && now.duration_since(at) >= ABANDON_AFTER
        {
            return Action::Close(Exit::Cancelled);
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(retry: bool) -> Msg {
        Msg::Finished(Finish::Failed {
            message: "boom".into(),
            detail: None,
            retry,
        })
    }

    fn bytes(done: u64) -> Msg {
        Msg::Bytes {
            done,
            total: Some(100),
        }
    }

    #[test]
    fn bytes_show_downloading() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        let stage = |m: &Model| match m.screen() {
            Screen::Progress { stage, .. } => stage.clone(),
            other => panic!("not progress: {other:?}"),
        };
        assert_eq!(stage(&m), "connecting");
        m.worker(bytes(1), t0);
        assert_eq!(stage(&m), "downloading");
        m.worker(Msg::Stage("verifying".into()), t0);
        assert_eq!(stage(&m), "verifying");
        m.worker(bytes(2), t0);
        assert_eq!(stage(&m), "downloading");
    }

    #[test]
    fn cancel_then_cancelled_closes() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        assert_eq!(m.button(Button::B, t0), Action::Cancel);
        assert_eq!(*m.screen(), Screen::Cancelling);
        assert_eq!(
            m.worker(Msg::Finished(Finish::Cancelled), t0),
            Action::Close(Exit::Cancelled)
        );
    }

    #[test]
    fn cancel_wins_over_ready() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.button(Button::B, t0);
        assert_eq!(
            m.worker(Msg::Finished(Finish::Ready), t0),
            Action::Close(Exit::Cancelled)
        );
    }

    #[test]
    fn failure_shows_error() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        assert_eq!(m.worker(failed(true), t0), Action::None);
        assert_eq!(
            *m.screen(),
            Screen::Error {
                message: "boom".into(),
                detail: None,
                retry: true
            }
        );
    }

    #[test]
    fn retry_restarts_progress() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(bytes(50), t0);
        m.worker(failed(true), t0);
        assert_eq!(m.button(Button::A, t0), Action::Retry);
        assert_eq!(*m.screen(), connecting());
    }

    #[test]
    fn no_retry_on_permanent_error() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(failed(false), t0);
        assert_eq!(m.button(Button::A, t0), Action::None);
        assert!(matches!(m.screen(), Screen::Error { .. }));
    }

    #[test]
    fn back_from_error() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(failed(true), t0);
        assert_eq!(m.button(Button::B, t0), Action::Close(Exit::Back));
    }

    #[test]
    fn abandon_after_two_seconds_while_downloading() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(bytes(10), t0);
        m.button(Button::B, t0);
        assert_eq!(m.tick(t0 + Duration::from_millis(1900)), Action::None);
        assert_eq!(
            m.tick(t0 + Duration::from_secs(2)),
            Action::Close(Exit::Cancelled)
        );
    }

    #[test]
    fn abandon_when_worker_silent() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.button(Button::B, t0);
        assert_eq!(
            m.tick(t0 + Duration::from_secs(2)),
            Action::Close(Exit::Cancelled)
        );
    }

    #[test]
    fn no_abandon_during_local_stage() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(bytes(10), t0);
        m.worker(Msg::Stage("installing".into()), t0);
        m.button(Button::B, t0);
        assert_eq!(m.tick(t0 + Duration::from_secs(10)), Action::None);
    }

    #[test]
    fn stage_after_cancel_blocks_abandon() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(bytes(10), t0);
        m.button(Button::B, t0);
        m.worker(Msg::Stage("verifying".into()), t0);
        assert_eq!(m.tick(t0 + Duration::from_secs(10)), Action::None);
    }

    #[test]
    fn stage_then_request_allows_abandon() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(Msg::Stage("verifying".into()), t0);
        m.worker(bytes(0), t0);
        m.button(Button::B, t0);
        assert_eq!(m.tick(t0 + Duration::from_millis(1900)), Action::None);
        assert_eq!(
            m.tick(t0 + Duration::from_secs(2)),
            Action::Close(Exit::Cancelled)
        );
    }

    #[test]
    fn bytes_after_cancel_allows_abandon() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.worker(Msg::Stage("installing".into()), t0);
        m.button(Button::B, t0);
        assert_eq!(m.tick(t0 + Duration::from_secs(10)), Action::None);
        m.worker(bytes(10), t0);
        assert_eq!(
            m.tick(t0 + Duration::from_secs(2)),
            Action::Close(Exit::Cancelled)
        );
    }

    #[test]
    fn progress_ignores_a_and_buttons_in_cancelling() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        assert_eq!(m.button(Button::A, t0), Action::None);
        m.button(Button::B, t0);
        assert_eq!(m.button(Button::A, t0), Action::None);
        assert_eq!(m.button(Button::B, t0), Action::None);
    }
}
