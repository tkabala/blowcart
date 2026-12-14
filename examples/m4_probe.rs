//! Throwaway M4 Task 0 probe: same argv shape as `blowcart launch <rom> -- <cmd...>`.
//! Shows a full-screen eframe window, logs input to ~/blowcart-probe.log.
use std::cell::Cell;
use std::io::Write;
use std::process::{Command, exit};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn log(msg: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let line = format!("[{secs:.3}] {msg}\n");
    eprint!("{line}");
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let path = std::path::Path::new(&home).join("blowcart-probe.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Choice {
    A,
    B,
}

struct Probe {
    gilrs: Option<gilrs::Gilrs>,
    choice: Rc<Cell<Option<Choice>>>,
    first_frame: bool,
    sizes: String,
}

impl Probe {
    fn decide(&mut self, ctx: &eframe::egui::Context, c: Choice) {
        if self.choice.get().is_none() {
            log(&format!("decision: {c:?}"));
            self.choice.set(Some(c));
            ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for Probe {
    fn ui(&mut self, ui: &mut eframe::egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ppp = ctx.pixels_per_point();
        let screen = ctx.content_rect();
        if self.first_frame {
            self.first_frame = false;
            let monitor = ctx.input(|i| i.viewport().monitor_size);
            log(&format!(
                "first frame: screen {}x{} pt, {}x{} px, pixels_per_point {ppp}, monitor_size {monitor:?}",
                screen.width(),
                screen.height(),
                screen.width() * ppp,
                screen.height() * ppp,
            ));
        }
        self.sizes = format!(
            "{:.0}x{:.0} pt  =  {:.0}x{:.0} px  (ppp {ppp})",
            screen.width(),
            screen.height(),
            screen.width() * ppp,
            screen.height() * ppp
        );

        // egui key events
        let events = ctx.input(|i| i.events.clone());
        for ev in &events {
            if let eframe::egui::Event::Key {
                key,
                pressed,
                repeat,
                ..
            } = ev
            {
                log(&format!(
                    "egui key {key:?} pressed={pressed} repeat={repeat}"
                ));
                if *pressed && !*repeat {
                    match key {
                        eframe::egui::Key::Enter => self.decide(&ctx, Choice::A),
                        eframe::egui::Key::Escape | eframe::egui::Key::Backspace => {
                            self.decide(&ctx, Choice::B)
                        }
                        _ => {}
                    }
                }
            }
        }

        // gilrs events
        let mut decisions = Vec::new();
        if let Some(g) = self.gilrs.as_mut() {
            while let Some(ev) = g.next_event() {
                log(&format!("gilrs event: id {} {:?}", ev.id, ev.event));
                if let gilrs::EventType::ButtonPressed(b, _) = ev.event {
                    match b {
                        gilrs::Button::South => decisions.push(Choice::A),
                        gilrs::Button::East => decisions.push(Choice::B),
                        _ => {}
                    }
                }
            }
        }
        for d in decisions {
            self.decide(&ctx, d);
        }

        eframe::egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(screen.height() * 0.25);
                ui.label(eframe::egui::RichText::new("A: start game   B: back").size(64.0));
                ui.add_space(30.0);
                ui.label(eframe::egui::RichText::new(&self.sizes).size(36.0));
                ui.label(
                    eframe::egui::RichText::new(format!(
                        "gamepads: {}",
                        self.gilrs.as_ref().map_or(0, |g| g.gamepads().count())
                    ))
                    .size(36.0),
                );
            });
        });
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    log(&format!("argv: {args:?}"));
    for k in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_SESSION_TYPE",
        "SteamGameId",
    ] {
        log(&format!("{k}={:?}", std::env::var(k).ok()));
    }
    log("renderer backend: glow (x11, compiled-in; no wgpu)");

    let Some(sep) = args.iter().position(|a| a == "--") else {
        log("usage: m4_probe <rom> -- <cmd...>");
        exit(2);
    };
    let cmd: Vec<String> = args[sep + 1..].to_vec();
    if cmd.is_empty() {
        log("no command after --");
        exit(2);
    }

    let gilrs = match gilrs::Gilrs::new() {
        Ok(g) => Some(g),
        Err(e) => {
            log(&format!("gilrs init failed: {e}; keyboard only"));
            None
        }
    };
    if let Some(g) = &gilrs {
        let mut n = 0;
        for (id, pad) in g.gamepads() {
            n += 1;
            log(&format!(
                "gamepad: id {id} name {:?} uuid {} mapping_source {:?} connected {}",
                pad.name(),
                uuid_hex(&pad.uuid()),
                pad.mapping_source(),
                pad.is_connected()
            ));
        }
        log(&format!("gamepads found: {n}"));
    }

    let choice = Rc::new(Cell::new(None));
    let app_choice = choice.clone();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_fullscreen(true)
            .with_title("blowcart probe"),
        ..Default::default()
    };
    let res = eframe::run_native(
        "blowcart probe",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(Probe {
                gilrs,
                choice: app_choice,
                first_frame: true,
                sizes: String::new(),
            }))
        }),
    );
    if let Err(e) = res {
        log(&format!("eframe::run_native error: {e}"));
        exit(2);
    }
    log("window closed");

    match choice.get() {
        Some(Choice::A) => {
            log(&format!("spawning {cmd:?}"));
            match Command::new(&cmd[0]).args(&cmd[1..]).status() {
                Ok(st) => {
                    let code = st.code().unwrap_or(1);
                    log(&format!("command exited with {code} ({st})"));
                    exit(code);
                }
                Err(e) => {
                    log(&format!("spawn failed: {e}"));
                    exit(127);
                }
            }
        }
        _ => {
            log("exit 1 (back or window closed)");
            exit(1);
        }
    }
}

fn uuid_hex(u: &[u8; 16]) -> String {
    u.iter().map(|b| format!("{b:02x}")).collect()
}
