//! `launch` and `fetch`: make sure the game is on disk, then run the emulator.
//!
//! A real file the user owns is passed straight through; the emulator runs
//! exactly as if blowcart weren't there.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};

use crate::cli::{config_path, connect, home, state_path};
use crate::config::{self, EsdeOverrides};
use crate::esde::paths::{self, EsdePaths};
use crate::fetch::{self, Fetched};
use crate::placeholder::{self, Placeholder};
use crate::progress::{self, Progress, StderrProgress};
use crate::state::{GameRow, State, Status};

/// Whether two paths name the same file: same device and inode, or the same
/// canonical path.
fn same_file(a: &Path, b: &Path) -> bool {
    if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b))
        && ma.dev() == mb.dev()
        && ma.ino() == mb.ino()
    {
        return true;
    }
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Finds the state row for a real file at `rom`: by relative path when it is
/// under the ROM directory, else by being the same file.
fn local_row(state: &State, paths: &EsdePaths, rom: &Path) -> Option<GameRow> {
    if let Ok(rel) = rom.strip_prefix(&paths.roms_dir) {
        let mut parts = rel.components();
        if let (Some(sys), rest) = (parts.next(), parts.as_path())
            && let (Some(sys), Some(rest)) = (sys.as_os_str().to_str(), rest.to_str())
            && let Ok(Some(row)) = state.by_path(sys, rest)
            && matches!(row.status, Status::Local | Status::LinkedLocal)
        {
            return Some(row);
        }
    }
    let name = rom.file_name()?;
    state.all().ok()?.into_iter().find(|row| {
        matches!(row.status, Status::Local | Status::LinkedLocal)
            && Path::new(&row.rel_path).file_name() == Some(name)
            && same_file(&paths.system_dir(&row.system).join(&row.rel_path), rom)
    })
}

fn esde_paths() -> Result<EsdePaths> {
    let path = config_path();
    let ov = if path.exists() {
        config::load(&path)?.esde
    } else {
        EsdeOverrides::default()
    };
    paths::discover(&home(), &ov)
}

/// The row for a real file we know, or `None` if it is not ours or anything
/// is off. Never fails: the caller runs the command either way. Opens the
/// database read-only so a running sync can't delay the game; an old schema
/// falls back to a normal open, which migrates it.
fn fast_path_lookup(rom: &Path) -> Option<GameRow> {
    let db = state_path();
    if !db.exists() {
        return None;
    }
    let state = State::open_readonly(&db)
        .or_else(|_| State::open(&db))
        .ok()?;
    let paths = esde_paths().ok()?;
    local_row(&state, &paths, rom)
}

/// Records a play after the command ran. Best effort, and never waits long.
fn record_last_played(rom_id: u64) {
    if let Ok(mut state) = State::open(&state_path()) {
        let _ = state.set_busy_timeout(Duration::from_millis(500));
        let _ = state.set_last_played(rom_id, now());
    }
}

/// Runs the command to completion and returns its exit code.
fn spawn_wait(cmd: &[OsString]) -> i32 {
    let Some((prog, args)) = cmd.split_first() else {
        eprintln!("{}: error: no command to run", crate::APP);
        return 1;
    };
    match Command::new(prog).args(args).status() {
        Ok(s) => s
            .code()
            .or_else(|| s.signal().map(|n| 128 + n))
            .unwrap_or(1),
        Err(e) => {
            eprintln!(
                "{}: error: can't run {}: {e}",
                crate::APP,
                prog.to_string_lossy()
            );
            1
        }
    }
}

fn exec(cmd: &[OsString]) -> i32 {
    let Some((prog, args)) = cmd.split_first() else {
        return 1;
    };
    let e = Command::new(prog).args(args).exec();
    eprintln!(
        "{}: error: can't run {}: {e}",
        crate::APP,
        prog.to_string_lossy()
    );
    1
}

pub fn run(rom: &Path, cmd: &[OsString]) -> i32 {
    let ph = match placeholder::read(rom) {
        Ok(None) => {
            return match fast_path_lookup(rom) {
                Some(row) => {
                    let code = spawn_wait(cmd);
                    record_last_played(row.rom_id);
                    code
                }
                None => exec(cmd),
            };
        }
        // Unreadable or missing: not ours to judge, let the emulator say so.
        Err(_) => return exec(cmd),
        Ok(Some(ph)) => ph,
    };

    let stem = rom
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut progress = progress::open(&stem);
    let fetched = prepare(rom, &ph, progress.as_mut());
    let (mut state, rom_id) = match fetched {
        Ok(Some(v)) => v,
        Ok(None) => return 1,
        Err(e) => {
            progress.error(&format!("{e:#}"));
            return 1;
        }
    };
    // The zenity window closes on drop; it must be gone before the game starts.
    drop(progress);

    let code = spawn_wait(cmd);
    let _ = state.set_last_played(rom_id, now());
    code
}

/// Downloads the placeholder at `rom`. `Ok(None)` means the user cancelled.
fn prepare(
    rom: &Path,
    ph: &Placeholder,
    progress: &mut dyn Progress,
) -> Result<Option<(State, u64)>> {
    let (cfg, romm) = connect()?;
    let paths = paths::discover(&home(), &cfg.esde)?;
    let mut state = State::open(&state_path())?;
    let expected = expected_path(&state, &paths, rom, ph)?;
    match fetch::fetch(
        &paths,
        &mut state,
        &romm,
        &expected,
        cfg.cache.min_free.bytes,
        progress,
    )? {
        Fetched::Ready(_) => Ok(Some((state, ph.rom_id))),
        Fetched::Cancelled => Ok(None),
    }
}

/// The path `fetch` expects for this placeholder, once we know `rom` is that
/// same file reached through another route (a symlinked ROM directory).
fn expected_path(
    state: &State,
    paths: &EsdePaths,
    rom: &Path,
    ph: &Placeholder,
) -> Result<PathBuf> {
    let not_ours = || anyhow!("{} is not a blowcart game: run sync", rom.display());
    let row = state.by_rom_id(ph.rom_id)?.ok_or_else(not_ours)?;
    let expected = paths.system_dir(&row.system).join(&row.rel_path);
    if expected != rom && !same_file(&expected, rom) {
        return Err(not_ours());
    }
    Ok(expected)
}

/// `blowcart fetch`: download each game, no launching.
pub fn fetch_many(roms: &[PathBuf]) -> i32 {
    let mut failed = false;
    for rom in roms {
        match fetch_one(rom) {
            Ok(msg) => println!("{}: {msg}", rom.display()),
            Err(e) => {
                eprintln!("error: {}: {e:#}", rom.display());
                failed = true;
            }
        }
    }
    i32::from(failed)
}

fn fetch_one(rom: &Path) -> Result<&'static str> {
    match placeholder::read(rom)? {
        None => Ok("already downloaded"),
        Some(ph) => {
            let mut progress = StderrProgress::new();
            match prepare(rom, &ph, &mut progress)? {
                Some(_) => Ok("downloaded"),
                None => bail!("cancelled"),
            }
        }
    }
}
