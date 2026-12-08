//! `doctor`: checks the setup and repairs what it can.

use std::fs;
use std::path::Path;

use crate::cli;
use crate::config::Config;
use crate::esde::{paths, running, systems};
use crate::progress::{mb, on_path};
use crate::state::{State, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Fixed,
    Warn,
    Fail,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Fixed => "fixed",
            Level::Warn => "warn",
            Level::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub level: Level,
    pub text: String,
}

fn check(level: Level, text: impl Into<String>) -> Check {
    Check {
        level,
        text: text.into(),
    }
}

/// Runs every check, repairing what it can. `exe` is the path the launch
/// wrapper points at.
pub fn run(exe: &Path) -> Vec<Check> {
    let mut out = Vec::new();
    let (cfg, romm) = match cli::connect() {
        Ok(c) => c,
        Err(e) => {
            out.push(check(Level::Fail, format!("{e:#}")));
            return out;
        }
    };
    out.push(check(Level::Ok, "config and token found"));

    match romm.platforms() {
        Ok(p) => out.push(check(
            Level::Ok,
            format!("RomM reachable at {} ({} platforms)", cfg.romm.url, p.len()),
        )),
        Err(e) => out.push(check(
            Level::Fail,
            format!("can't use RomM at {}: {e:#}", cfg.romm.url),
        )),
    }

    let paths = match paths::discover(&cli::home(), &cfg.esde) {
        Ok(p) => p,
        Err(e) => {
            out.push(check(Level::Fail, format!("ES-DE settings: {e:#}")));
            return out;
        }
    };
    if paths.roms_dir.is_dir() {
        out.push(check(
            Level::Ok,
            format!("ROMs directory {}", paths.roms_dir.display()),
        ));
    } else {
        out.push(check(
            Level::Fail,
            format!("ROMs directory {} does not exist", paths.roms_dir.display()),
        ));
    }

    let rows = if cli::state_path().exists() {
        match State::open(&cli::state_path()) {
            Ok(mut st) => match st.all() {
                Ok(rows) => {
                    out.push(check(Level::Ok, "state.db opens"));
                    stale_downloads(&mut st, &rows, &paths, &mut out);
                    rows
                }
                Err(e) => {
                    out.push(check(Level::Fail, format!("state.db: {e:#}")));
                    Vec::new()
                }
            },
            Err(e) => {
                out.push(check(Level::Fail, format!("state.db: {e:#}")));
                Vec::new()
            }
        }
    } else {
        out.push(check(Level::Ok, "no state.db yet: run sync"));
        Vec::new()
    };

    let changed = wrapper(&cfg, &paths, &rows, exe, &mut out);
    part_files(&paths, &mut out);

    if on_path("zenity") {
        out.push(check(Level::Ok, "zenity found"));
    } else {
        out.push(check(
            Level::Warn,
            "zenity not found: download progress shows only in the terminal",
        ));
    }
    if changed && running::esde_running() {
        out.push(check(Level::Warn, "restart ES-DE to use it"));
    }
    out
}

fn wrapper(
    cfg: &Config,
    paths: &paths::EsdePaths,
    rows: &[crate::state::GameRow],
    exe: &Path,
    out: &mut Vec<Check>,
) -> bool {
    let home = cli::home();
    match systems::builtin_xml(&home, &cfg.esde) {
        Ok(_) => out.push(check(Level::Ok, "ES-DE's own systems file found")),
        Err(e) => out.push(check(
            Level::Warn,
            format!("ES-DE's own systems file: {e:#}"),
        )),
    }
    let mut names: Vec<String> = rows.iter().map(|r| r.system.clone()).collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        return false;
    }
    match systems::ensure(paths, &home, &cfg.esde, &names, exe) {
        Err(e) => {
            out.push(check(Level::Fail, format!("launch wrapper: {e:#}")));
            false
        }
        Ok(w) => {
            if !w.missing.is_empty() {
                let why = w
                    .builtin_error
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default();
                out.push(check(
                    Level::Fail,
                    format!(
                        "launch wrapper can't be added to {}{why}; games there will not download",
                        w.missing.join(", ")
                    ),
                ));
            }
            if w.changed.is_empty() {
                if w.missing.is_empty() {
                    out.push(check(
                        Level::Ok,
                        format!("launch wrapper in place for {} systems", names.len()),
                    ));
                }
                false
            } else {
                for system in &w.changed {
                    out.push(check(
                        Level::Fixed,
                        format!("launch wrapper re-added to {system}"),
                    ));
                }
                true
            }
        }
    }
}

/// Downloading rows with no live downloader: back to Remote when the file is
/// still the placeholder, to Local when it is the real, complete file.
fn stale_downloads(
    st: &mut State,
    rows: &[crate::state::GameRow],
    paths: &paths::EsdePaths,
    out: &mut Vec<Check>,
) {
    let tmp = paths.roms_dir.join(format!(".{}/tmp", crate::APP));
    for row in rows.iter().filter(|r| r.status == Status::Downloading) {
        if let Ok(lock) = fs::File::open(tmp.join(format!("{}.lock", row.rom_id)))
            && lock.try_lock().is_err()
        {
            continue; // a download is running right now
        }
        let path = paths.system_dir(&row.system).join(&row.rel_path);
        let target = match crate::placeholder::read(&path) {
            Ok(Some(_)) => Some(Status::Remote),
            Ok(None) if fs::metadata(&path).is_ok_and(|m| m.len() == row.size) => {
                Some(Status::Local)
            }
            _ => None,
        };
        match target {
            Some(s) => match st.set_status(row.rom_id, s) {
                Ok(()) => out.push(check(
                    Level::Fixed,
                    format!("{} was stuck downloading; now {}", row.rel_path, s.as_str()),
                )),
                Err(e) => out.push(check(Level::Fail, format!("state.db: {e:#}"))),
            },
            None => out.push(check(
                Level::Warn,
                format!(
                    "{} is marked downloading but {} is missing or incomplete; run sync or fetch it again",
                    row.rel_path,
                    path.display()
                ),
            )),
        }
    }
}

fn part_files(paths: &paths::EsdePaths, out: &mut Vec<Check>) {
    let tmp = paths.roms_dir.join(format!(".{}/tmp", crate::APP));
    let Ok(entries) = fs::read_dir(&tmp) else {
        return;
    };
    let (mut n, mut bytes) = (0u64, 0u64);
    for e in entries.flatten() {
        if e.path().extension().is_some_and(|x| x == "part") {
            n += 1;
            bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    if n > 0 {
        out.push(check(
            Level::Warn,
            format!(
                "{n} unfinished download{} ({}) in {}",
                if n == 1 { "" } else { "s" },
                mb(bytes),
                tmp.display()
            ),
        ));
    }
}
