//! The full-screen window: draws the model, feeds it buttons and worker
//! messages, and runs the job on a worker thread.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, ViewportCommand};

use crate::APP;
use crate::progress::{Progress, mb};
use crate::ui::channel::{ChannelProgress, finish};
use crate::ui::info::GameInfo;
use crate::ui::model::{Action, Button, Exit, Finish, Model, Msg, Screen};

/// How long after the window shows input is ignored.
const GATE: Duration = Duration::from_millis(250);
/// The longest wait between frames, so ticks and worker messages are seen.
const FRAME: Duration = Duration::from_millis(50);
/// The layout is designed for a canvas of at least this many points.
const CANVAS: egui::Vec2 = egui::vec2(960.0, 540.0);
/// For how many frames a window smaller than the monitor is asked to grow.
const GROW_FRAMES: u64 = 60;

const TITLE: f32 = 40.0;
const BODY: f32 = 22.0;
const SMALL: f32 = 18.0;

const BACKGROUND: Color32 = Color32::from_rgb(14, 15, 18);
const TEXT: Color32 = Color32::from_rgb(235, 235, 240);
const DIM: Color32 = Color32::from_rgb(150, 152, 160);
const ACCENT: Color32 = Color32::from_rgb(80, 160, 255);
const A_COLOR: Color32 = Color32::from_rgb(70, 170, 90);
const B_COLOR: Color32 = Color32::from_rgb(200, 70, 70);

pub type Job<T> = Arc<dyn Fn(&mut dyn Progress) -> anyhow::Result<Option<T>> + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
pub enum UiOutcome<T> {
    /// The job finished; start the game.
    Ready(T),
    /// The user cancelled, or the window was lost mid-job.
    Cancelled,
    /// The user backed out of the error screen.
    Back,
    /// No window could be opened and nothing was started.
    NoWindow,
}

/// Drops input for the first moments after the window shows, so the press
/// that launched the game in ES-DE does not act on it.
struct InputGate {
    opened: Instant,
}

impl InputGate {
    fn accept(&self, now: Instant) -> bool {
        now.duration_since(self.opened) >= GATE
    }
}

/// One run of the job. Each run has its own channel, cancel flag and slot, so
/// nothing from an earlier run can reach a later one.
struct Worker<T> {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<T>>>,
    /// Sent `Finished`, or hung up without it.
    done: bool,
}

fn spawn<T: Send + 'static>(job: &Job<T>) -> Worker<T> {
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let slot = Arc::new(Mutex::new(None));
    let (job, w_tx, w_cancel, w_slot) = (job.clone(), tx.clone(), cancel.clone(), slot.clone());
    let spawned = std::thread::Builder::new()
        .name(format!("{APP}-job"))
        .spawn(move || {
            let mut progress = ChannelProgress::new(w_tx.clone(), w_cancel);
            let result = job(&mut progress);
            let f = finish(&result);
            // Fill the slot before saying Ready, so the UI finds it there.
            if let Ok(Some(t)) = result {
                *w_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
            }
            let _ = w_tx.send(Msg::Finished(f));
        });
    if let Err(e) = spawned {
        let _ = tx.send(Msg::Finished(Finish::Failed {
            message: "could not start the download".to_string(),
            detail: Some(e.to_string()),
            retry: true,
        }));
    }
    Worker {
        rx,
        cancel,
        slot,
        done: false,
    }
}

/// The state the window and `run` share. Lives on the main thread.
struct Core<T> {
    model: Model,
    job: Job<T>,
    worker: Option<Worker<T>>,
    exit: Option<Exit>,
}

impl<T: Send + 'static> Core<T> {
    fn start(&mut self) {
        self.worker = Some(spawn(&self.job));
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Cancel => {
                if let Some(w) = &self.worker {
                    w.cancel.store(true, Ordering::Relaxed);
                }
            }
            Action::Retry => self.start(),
            Action::Close(e) => self.exit = Some(e),
        }
    }

    /// The worker's next message, if one is waiting (or arrives within `wait`).
    fn next_msg(&mut self, wait: Option<Duration>) -> Option<Msg> {
        let w = self.worker.as_mut().filter(|w| !w.done)?;
        let msg = match wait {
            None => w.rx.try_recv().map_err(|e| e == TryRecvError::Disconnected),
            Some(d) => {
                w.rx.recv_timeout(d)
                    .map_err(|e| e == RecvTimeoutError::Disconnected)
            }
        };
        match msg {
            Ok(m) => {
                w.done = matches!(m, Msg::Finished(_));
                Some(m)
            }
            Err(false) => None,
            // The worker died without a word (a panic in the job).
            Err(true) => {
                w.done = true;
                Some(Msg::Finished(Finish::Failed {
                    message: "the download stopped unexpectedly".to_string(),
                    detail: None,
                    retry: false,
                }))
            }
        }
    }

    /// Feeds waiting worker messages, then `buttons`, then a tick to the
    /// model, stopping at the first decision to close.
    fn step(&mut self, buttons: &[Button], now: Instant) {
        while self.exit.is_none()
            && let Some(m) = self.next_msg(None)
        {
            let a = self.model.worker(m, now);
            self.act(a);
        }
        for &b in buttons {
            if self.exit.is_some() {
                return;
            }
            let a = self.model.button(b, now);
            self.act(a);
        }
        if self.exit.is_none() {
            let a = self.model.tick(now);
            self.act(a);
        }
    }

    /// The window is gone with no decision made: cancel, wait as the abandon
    /// rule allows, and report `Cancelled`.
    fn settle(&mut self) -> Exit {
        if matches!(self.model.screen(), Screen::Progress { .. }) {
            let a = self.model.button(Button::B, Instant::now());
            self.act(a);
        }
        while self.exit.is_none() && matches!(self.model.screen(), Screen::Cancelling) {
            if let Some(m) = self.next_msg(Some(FRAME)) {
                let a = self.model.worker(m, Instant::now());
                self.act(a);
            }
            let a = self.model.tick(Instant::now());
            self.act(a);
        }
        Exit::Cancelled
    }
}

/// Shows the window and runs `job` on a worker thread until the user or the
/// job closes it. Returns only after the window has closed. On `Cancelled` a
/// stalled worker may still be running: the caller should exit soon.
pub fn run<T: Send + 'static>(info: GameInfo, job: Job<T>) -> UiOutcome<T> {
    run_with(info, job, None)
}

/// `run`, pressing A by itself once an error has shown for `auto_a`: lets
/// `examples/ui_demo.rs` walk the retry path without input.
#[doc(hidden)]
pub fn run_demo<T: Send + 'static>(info: GameInfo, job: Job<T>, auto_a: Duration) -> UiOutcome<T> {
    run_with(info, job, Some(auto_a))
}

fn run_with<T: Send + 'static>(
    info: GameInfo,
    job: Job<T>,
    auto_a: Option<Duration>,
) -> UiOutcome<T> {
    let core = Rc::new(RefCell::new(Core {
        model: Model::new(Instant::now()),
        job,
        worker: None,
        exit: None,
    }));
    let app_core = core.clone();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_fullscreen(true)
            .with_title(format!("{} - {APP}", info.title)),
        ..Default::default()
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        eframe::run_native(
            APP,
            options,
            Box::new(move |cc| {
                // Only a window that opened starts the job.
                let mut window = Window::new(&cc.egui_ctx, info, app_core.clone());
                window.auto_a = auto_a;
                app_core.borrow_mut().start();
                Ok(Box::new(window))
            }),
        )
    }));
    let mut core = core.borrow_mut();
    let failed = match &result {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("the window panicked".to_string()),
    };
    if core.worker.is_none() {
        if let Some(e) = failed {
            eprintln!("{APP}: no window: {e}");
        }
        return UiOutcome::NoWindow;
    }
    if let Some(e) = &failed {
        eprintln!("{APP}: the window failed: {e}");
    }
    let exit = match core.exit {
        Some(e) => e,
        None => core.settle(),
    };
    match exit {
        Exit::Ready => {
            let slot = core.worker.as_ref().map(|w| w.slot.clone());
            match slot.and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).take()) {
                Some(t) => UiOutcome::Ready(t),
                None => UiOutcome::Cancelled,
            }
        }
        Exit::Cancelled => UiOutcome::Cancelled,
        Exit::Back => UiOutcome::Back,
    }
}

struct Window<T> {
    core: Rc<RefCell<Core<T>>>,
    info: GameInfo,
    cover: Option<egui::TextureHandle>,
    gilrs: Option<gilrs::Gilrs>,
    gate: Option<InputGate>,
    frames: u64,
    closing: bool,
    /// Demo only: press A once an error has shown this long.
    auto_a: Option<Duration>,
    error_since: Option<Instant>,
}

impl<T: Send + 'static> Window<T> {
    fn new(ctx: &egui::Context, info: GameInfo, core: Rc<RefCell<Core<T>>>) -> Self {
        ctx.set_visuals(egui::Visuals::dark());
        let cover = info.cover.as_deref().and_then(|p| load_cover(ctx, p));
        let gilrs = match gilrs::Gilrs::new() {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("{APP}: no gamepad input: {e}");
                None
            }
        };
        Window {
            core,
            info,
            cover,
            gilrs,
            gate: None,
            frames: 0,
            closing: false,
            auto_a: None,
            error_since: None,
        }
    }

    /// Button presses since the last frame. Every pending event is drained,
    /// so presses held back by the gate are dropped, not delayed.
    fn buttons(&mut self, ctx: &egui::Context, now: Instant) -> Vec<Button> {
        let mut out = Vec::new();
        if let Some(g) = self.gilrs.as_mut() {
            while let Some(ev) = g.next_event() {
                match ev.event {
                    gilrs::EventType::ButtonPressed(gilrs::Button::South, _) => out.push(Button::A),
                    gilrs::EventType::ButtonPressed(gilrs::Button::East, _) => out.push(Button::B),
                    _ => {}
                }
            }
        }
        ctx.input(|i| {
            for ev in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    ..
                } = ev
                {
                    match key {
                        egui::Key::Enter => out.push(Button::A),
                        egui::Key::Escape | egui::Key::Backspace => out.push(Button::B),
                        _ => {}
                    }
                }
            }
        });
        if let (Some(after), Some(since)) = (self.auto_a, self.error_since)
            && now.duration_since(since) >= after
        {
            self.error_since = None;
            out.push(Button::A);
        }
        let gate = self.gate.get_or_insert(InputGate { opened: now });
        if !gate.accept(now) {
            out.clear();
        }
        out
    }

    /// Fills the monitor and scales the canvas to the window.
    fn fit(&mut self, ctx: &egui::Context) {
        let ppp = ctx.pixels_per_point();
        let window_px = ctx.content_rect().size() * ppp;
        if self.frames < GROW_FRAMES
            && self.frames.is_multiple_of(10)
            && let Some(monitor) = ctx.input(|i| i.viewport().monitor_size)
        {
            // `monitor_size` is in points at the current scale.
            let monitor_px = monitor * ppp;
            if window_px.x + 1.0 < monitor_px.x || window_px.y + 1.0 < monitor_px.y {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(monitor));
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            }
        }
        // At least 960×540 points: 2.0 on a 1080p screen, whatever the
        // system scale says.
        let want = (window_px.x / CANVAS.x).min(window_px.y / CANVAS.y);
        if want.is_finite() && want > 0.1 && (want - ppp).abs() > 0.01 {
            ctx.set_pixels_per_point(want);
        }
    }
}

/// What the window draws besides the model.
struct View<'a> {
    info: &'a GameInfo,
    cover: Option<&'a egui::TextureHandle>,
}

impl View<'_> {
    /// Draws `screen`; returns the space the content took.
    fn draw(&self, ui: &mut egui::Ui, screen: &Screen) -> egui::Rect {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BACKGROUND).inner_margin(40.0))
            .show(ui, |ui| {
                self.screen(ui, screen);
                ui.min_rect()
            })
            .inner
    }

    fn screen(&self, ui: &mut egui::Ui, screen: &Screen) {
        match screen {
            Screen::Progress {
                stage,
                done,
                total,
                speed,
                eta,
            } => self.draw_progress(ui, stage, *done, *total, *speed, *eta),
            Screen::Cancelling => {
                self.heading(ui);
                ui.add_space(40.0);
                ui.label(RichText::new("Cancelling…").size(BODY).color(TEXT));
            }
            Screen::Error {
                message,
                detail,
                retry,
            } => {
                self.heading(ui);
                ui.add_space(32.0);
                ui.label(RichText::new(message).size(BODY).color(TEXT));
                if let Some(d) = detail {
                    ui.add_space(8.0);
                    ui.label(RichText::new(d).size(SMALL).color(DIM));
                }
                hints(
                    ui,
                    if *retry {
                        &[HINT_RETRY, HINT_BACK]
                    } else {
                        &[HINT_BACK]
                    },
                );
            }
        }
    }

    fn heading(&self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new(&self.info.title)
                .size(TITLE)
                .color(TEXT)
                .strong(),
        );
        ui.label(RichText::new(&self.info.system).size(BODY).color(DIM));
    }

    fn draw_progress(
        &self,
        ui: &mut egui::Ui,
        stage: &str,
        done: u64,
        total: Option<u64>,
        speed: f64,
        eta: Option<u64>,
    ) {
        let hint_room = 60.0;
        let height = (ui.available_height() - hint_room).max(100.0);
        ui.horizontal_top(|ui| {
            if let Some(tex) = self.cover {
                ui.add(
                    egui::Image::from_texture(tex)
                        .max_size(egui::vec2(ui.available_width() * 0.35, height))
                        .corner_radius(6.0),
                );
                ui.add_space(32.0);
            }
            ui.vertical(|ui| {
                self.heading(ui);
                ui.add_space(40.0);
                let fraction = total
                    .filter(|t| *t > 0)
                    .map(|t| (done as f64 / t as f64).clamp(0.0, 1.0) as f32);
                ui.add(
                    egui::ProgressBar::new(fraction.unwrap_or(0.0))
                        .desired_height(20.0)
                        .fill(ACCENT)
                        .animate(fraction.is_none()),
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(stats(done, total, speed, eta))
                        .size(BODY)
                        .color(TEXT),
                );
                ui.add_space(6.0);
                ui.label(RichText::new(stage).size(BODY).color(DIM));
            });
        });
        hints(ui, &[HINT_CANCEL]);
    }
}

impl<T: Send + 'static> eframe::App for Window<T> {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        let buttons = self.buttons(&ctx, now);
        let screen = {
            let mut core = self.core.borrow_mut();
            core.step(&buttons, now);
            if core.exit.is_some() && !self.closing {
                self.closing = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            core.model.screen().clone()
        };
        if matches!(screen, Screen::Error { .. }) {
            self.error_since.get_or_insert(now);
        } else {
            self.error_since = None;
        }
        self.fit(&ctx);
        self.frames += 1;
        let view = View {
            info: &self.info,
            cover: self.cover.as_ref(),
        };
        view.draw(ui, &screen);
        ctx.request_repaint_after(FRAME);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::from(BACKGROUND).to_array()
    }
}

/// `12.0 MB / 48.0 MB · 3.1 MB/s · 0:12 left`
fn stats(done: u64, total: Option<u64>, speed: f64, eta: Option<u64>) -> String {
    let mut parts = vec![match total.filter(|t| *t > 0) {
        Some(t) => format!("{} / {}", mb(done), mb(t)),
        None => mb(done),
    }];
    if speed > 0.0 {
        parts.push(format!("{}/s", mb(speed as u64)));
    }
    if let Some(s) = eta {
        parts.push(format!("{}:{:02} left", s / 60, s % 60));
    }
    parts.join(" · ")
}

type Hint = (&'static str, Color32, &'static str);
const HINT_RETRY: Hint = ("A", A_COLOR, "Retry");
const HINT_BACK: Hint = ("B", B_COLOR, "Back");
const HINT_CANCEL: Hint = ("B", B_COLOR, "Cancel");

/// Button hints along the bottom: a filled circle with the letter, then the
/// label (the default fonts lack Ⓐ and Ⓑ).
fn hints(ui: &mut egui::Ui, hints: &[Hint]) {
    ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
        ui.horizontal(|ui| {
            for &(letter, color, label) in hints {
                let d = 30.0;
                let (rect, _) = ui.allocate_exact_size(egui::vec2(d, d), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), d / 2.0, color);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    letter,
                    egui::FontId::proportional(SMALL),
                    Color32::WHITE,
                );
                ui.label(RichText::new(label).size(BODY).color(TEXT));
                ui.add_space(24.0);
            }
        });
    });
}

/// Decodes a cover; one that can't be read or decoded is no cover.
fn load_cover(ctx: &egui::Context, path: &Path) -> Option<egui::TextureHandle> {
    let img = match image::open(path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("{APP}: cover {}: {e}", path.display());
            return None;
        }
    };
    let img = if img.width() > 1024 || img.height() > 1024 {
        img.thumbnail(1024, 1024)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Some(ctx.load_texture("cover", color, egui::TextureOptions::LINEAR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_gate_ignores_first_250ms() {
        let t0 = Instant::now();
        let g = InputGate { opened: t0 };
        assert!(!g.accept(t0));
        assert!(!g.accept(t0 + Duration::from_millis(249)));
        assert!(g.accept(t0 + Duration::from_millis(250)));
    }

    /// Draws `screen` on a canvas of `size` points; returns the content's
    /// rect after layout has settled.
    fn layout(screen: &Screen, size: egui::Vec2, with_cover: bool) -> egui::Rect {
        let ctx = egui::Context::default();
        let cover = with_cover.then(|| {
            let img = egui::ColorImage::filled([300, 420], Color32::GRAY);
            ctx.load_texture("cover", img, egui::TextureOptions::LINEAR)
        });
        let info = GameInfo {
            title: "The Legend of Zelda - A Link to the Past & Four Swords (USA, Europe) (Rev 1)"
                .to_string(),
            system: "Nintendo Game Boy Advance".to_string(),
            cover: None,
        };
        let view = View {
            info: &info,
            cover: cover.as_ref(),
        };
        let mut rect = egui::Rect::NOTHING;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| rect = view.draw(ui, screen));
            out.textures_delta.clear();
        }
        rect
    }

    #[test]
    fn nothing_clipped_on_the_smallest_canvas() {
        let screens = [
            Screen::Progress {
                stage: "downloading and verifying the archive".into(),
                done: 1234 << 20,
                total: Some(40960 << 20),
                speed: 123.4 * 1048576.0,
                eta: Some(35999),
            },
            Screen::Cancelling,
            Screen::Error {
                message: "not enough free space on the SD card for this game: 40.0 GB needed, \
                          1.2 GB free (keeping 5.0 GB spare)"
                    .into(),
                detail: Some(
                    "error sending request for url (http://romm.local:8080/api/roms/1234/content/x.zip): \
                     connection refused"
                        .into(),
                ),
                retry: true,
            },
        ];
        // 960×540 is the smallest canvas `fit` allows; 960×720 is an 800×600
        // window.
        for size in [CANVAS, egui::vec2(960.0, 720.0)] {
            let canvas = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            for screen in &screens {
                for cover in [true, false] {
                    let r = layout(screen, size, cover);
                    assert!(
                        canvas.contains_rect(r),
                        "{screen:?} (cover {cover}) at {size:?} drew {r:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn stats_line() {
        assert_eq!(
            stats(12 << 20, Some(48 << 20), 3.1 * 1048576.0, Some(12)),
            "12.0 MB / 48.0 MB · 3.1 MB/s · 0:12 left"
        );
        assert_eq!(stats(1 << 20, None, 0.0, None), "1.0 MB");
    }
}
