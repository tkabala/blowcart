//! Shows the download window with a fake job: a stage, 10 s of byte updates,
//! a retryable failure, then success on retry.
//!
//! `cargo run --example ui_demo [cover.png]`. Enter = A, Escape = B.
//! With `UI_DEMO_AUTO=1`, A is pressed for you 3 s into the error screen, so
//! the retry path runs without input. Exits 0 on Ready, 1 otherwise.

use std::path::PathBuf;
use std::process::exit;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use blowcart::romm::Flow;
use blowcart::ui::{self, GameInfo, UiOutcome};

const TOTAL: u64 = 48 << 20;
const STEPS: u64 = 100;

fn main() {
    let auto = std::env::var("UI_DEMO_AUTO").is_ok_and(|v| v == "1");
    let runs = Arc::new(AtomicU32::new(0));
    let job: ui::Job<&'static str> = Arc::new(move |p| {
        let run = runs.fetch_add(1, Ordering::SeqCst);
        p.stage("downloading");
        // The first run fails halfway, the retry goes all the way.
        let steps = if run == 0 { STEPS / 2 } else { STEPS };
        for i in 1..=steps {
            std::thread::sleep(Duration::from_millis(100));
            if p.update(TOTAL * i / STEPS, Some(TOTAL)) == Flow::Cancel {
                return Ok(None);
            }
        }
        if run == 0 {
            return Err(blowcart::error::transient(
                anyhow::anyhow!("connection reset by peer").context("download interrupted"),
            ));
        }
        p.stage("verifying");
        std::thread::sleep(Duration::from_millis(500));
        Ok(Some("game.chd"))
    });
    let info = GameInfo {
        title: "Crash Bandicoot (USA)".to_string(),
        system: "Sony PlayStation".to_string(),
        cover: std::env::args().nth(1).map(PathBuf::from),
    };
    let outcome = if auto {
        ui::window::run_demo(info, job, Duration::from_secs(3))
    } else {
        ui::run(info, job)
    };
    match outcome {
        UiOutcome::Ready(t) => {
            println!("ready: {t}");
            exit(0)
        }
        UiOutcome::Cancelled => println!("cancelled"),
        UiOutcome::Back => println!("back"),
        UiOutcome::NoWindow => println!("no window"),
    }
    exit(1)
}
