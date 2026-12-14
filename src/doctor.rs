//! `doctor`: checks the setup and repairs what it can.

use std::fs;
use std::path::Path;

use crate::cli;
use crate::config::Config;
use crate::esde::{paths, running, systems};
use crate::progress::mb;
use crate::recover;
use crate::state::State;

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

    out.push(retroarch_check(&cfg));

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
                Ok(_) => {
                    out.push(check(Level::Ok, "state.db opens"));
                    let mut r = recover::sweep(&paths, &st);
                    r.extend(recover::stale_downloads(&paths, &mut st, &mut |id| {
                        romm.rom_files(id)
                    }));
                    out.extend(r.fixed.into_iter().map(|t| check(Level::Fixed, t)));
                    out.extend(r.warnings.into_iter().map(|t| check(Level::Warn, t)));
                    st.all().unwrap_or_default()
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

    if changed && running::esde_running() {
        out.push(check(Level::Warn, "restart ES-DE to use it"));
    }
    out
}

/// Reports whether RetroArch Cloud Sync points at this RomM. Never repairs.
fn retroarch_check(cfg: &Config) -> Check {
    use crate::retroarch::{self, SyncState};
    let Some(path) = retroarch::config_path(&cli::home(), &cli::xdg_config_home()) else {
        return check(Level::Warn, "RetroArch config not found");
    };
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            return check(
                Level::Warn,
                format!("RetroArch config {}: {e}", path.display()),
            );
        }
    };
    match retroarch::sync_state(&text, &cli::retroarch_url(&cfg.romm.url)) {
        SyncState::On => check(Level::Ok, "RetroArch Cloud Sync to RomM is on"),
        SyncState::Off => check(
            Level::Warn,
            "RetroArch Cloud Sync is off: run 'blowcart retroarch enable' to sync saves",
        ),
        SyncState::Elsewhere(u) => check(
            Level::Warn,
            format!("RetroArch Cloud Sync points at {u}, not this RomM"),
        ),
    }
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

/// Reports what resumable downloads hold: `tmp/<id>.part` files and
/// `tmp/<id>/` stage folders (the sweep has deleted the rest).
fn part_files(paths: &paths::EsdePaths, out: &mut Vec<Check>) {
    let tmp = paths.tmp_dir();
    let Ok(entries) = fs::read_dir(&tmp) else {
        return;
    };
    let (mut n, mut bytes) = (0u64, 0u64);
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        let path = e.path();
        if kind.is_file() && path.extension().is_some_and(|x| x == "part") {
            n += 1;
            bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
        } else if kind.is_dir() {
            n += 1;
            bytes += dir_size(&path);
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

/// Total size of the files under `dir`, not following links.
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(k) if k.is_dir() => dir_size(&e.path()),
            Ok(k) if k.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}
