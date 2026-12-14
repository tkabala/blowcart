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
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};

use crate::cli::{config_path, connect, home, state_path};
use crate::config::{self, EsdeOverrides, PlayConfig};
use crate::esde::paths::{self, EsdePaths};
use crate::fetch::{self, Fetched};
use crate::fsutil;
use crate::placeholder::{self, Placeholder};
use crate::play;
use crate::progress::{self, Progress, StderrProgress};
use crate::recover;
use crate::state::{GameRow, State, Status};
use crate::swap;
use crate::ui;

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

/// Finds the state row (any status) for the file at `rom`: by relative path
/// under the ROM directory, with `<sys>/X/X` meaning the folder game `X` when
/// `<sys>/X` is a directory; else by being the same file.
pub(crate) fn row_for_path(state: &State, paths: &EsdePaths, rom: &Path) -> Option<GameRow> {
    if let Ok(rel) = rom.strip_prefix(&paths.roms_dir) {
        let mut parts = rel.components();
        if let (Some(sys), rest) = (parts.next(), parts.as_path())
            && let (Some(sys), Some(rest)) = (sys.as_os_str().to_str(), rest.to_str())
        {
            if let Ok(Some(row)) = state.by_path(sys, rest) {
                return Some(row);
            }
            let mut inner = Path::new(rest).components();
            if let (Some(a), Some(b), None) = (inner.next(), inner.next(), inner.next())
                && a == b
                && let Some(x) = a.as_os_str().to_str()
                && paths.system_dir(sys).join(x).is_dir()
                && let Ok(Some(row)) = state.by_path(sys, x)
            {
                return Some(row);
            }
        }
    }
    let name = rom.file_name()?;
    state.all().ok()?.into_iter().find(|row| {
        Path::new(&row.rel_path).file_name() == Some(name)
            && same_file(&paths.system_dir(&row.system).join(&row.rel_path), rom)
    })
}

/// `cmd` with every entry equal to `from` replaced by `to`.
fn substitute(cmd: &[OsString], from: &Path, to: &Path) -> Vec<OsString> {
    cmd.iter()
        .map(|a| {
            if a.as_os_str() == from.as_os_str() {
                to.as_os_str().to_owned()
            } else {
                a.clone()
            }
        })
        .collect()
}

/// Finishes or undoes a swap that was interrupted at `rom`, if nobody holds
/// the game's lock. Best effort and silent: any failure falls through to the
/// normal flow.
fn recover_swap(rom: &Path) {
    if fs::symlink_metadata(swap::old_path(rom)).is_err()
        && fs::symlink_metadata(swap::new_path(rom)).is_err()
    {
        return;
    }
    let Ok(paths) = esde_paths() else { return };
    let ph = [rom.to_path_buf(), swap::old_path(rom)]
        .iter()
        .find_map(|p| placeholder::read(p).ok().flatten());
    let Some(ph) = ph else { return };
    if let Ok(Some(_lock)) = fsutil::try_game_lock(&paths, ph.rom_id) {
        let _ = swap::recover(rom, &paths.stage_dir(ph.rom_id));
    }
}

/// Settles the launched game when its row is stuck `downloading` and no
/// download runs (spec §7). RomM is only asked for a folder with no
/// manifest; when it can't be reached the row stays as it is. Best effort:
/// problems are warnings and the launch goes on.
fn settle_launched(rom: &Path) {
    let db = state_path();
    if !db.exists() {
        return;
    }
    let Ok(paths) = esde_paths() else { return };
    let row = State::open_readonly(&db)
        .or_else(|_| State::open(&db))
        .ok()
        .and_then(|state| row_for_path(&state, &paths, rom));
    let Some(row) = row.filter(|r| r.status == Status::Downloading) else {
        return;
    };
    let Ok(mut state) = State::open(&db) else {
        return;
    };
    let _ = state.set_busy_timeout(Duration::from_millis(500));
    let mut romm = None;
    let mut files = |id| {
        if romm.is_none() {
            romm = Some(connect()?.1);
        }
        romm.as_ref().expect("just set").rom_files(id)
    };
    match recover::settle(&paths, &mut state, &row, &mut files) {
        Ok(Some(s)) => eprintln!(
            "{}: {}/{} was stuck downloading; now {}",
            crate::APP,
            row.system,
            row.rel_path,
            s.as_str()
        ),
        Ok(None) => {}
        Err(e) => eprintln!(
            "{}: warning: {}/{} stays downloading: {e:#}",
            crate::APP,
            row.system,
            row.rel_path
        ),
    }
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
    lookup(rom).filter(|row| matches!(row.status, Status::Local | Status::LinkedLocal))
}

/// The row for `rom`, any status, read as `fast_path_lookup` does.
fn lookup(rom: &Path) -> Option<GameRow> {
    let db = state_path();
    if !db.exists() {
        return None;
    }
    let state = State::open_readonly(&db)
        .or_else(|_| State::open(&db))
        .ok()?;
    let paths = esde_paths().ok()?;
    row_for_path(&state, &paths, rom)
}

/// Longest any one RomM request may take after the game has ended.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

fn warn(e: &anyhow::Error) {
    eprintln!("{}: warning: {e:#}", crate::APP);
}

/// Runs the command, then records the play: `last_played`, a queued play
/// session, and an attempt to send the queue. Returns the command's exit
/// code whatever happens afterwards; problems are warnings.
fn play(rom_id: u64, cmd: &[OsString]) -> i32 {
    let start = SystemTime::now();
    let code = spawn_wait(cmd);
    let end = SystemTime::now();
    if let Err(e) = after_play(rom_id, start, end) {
        warn(&e);
    }
    code
}

fn after_play(rom_id: u64, start: SystemTime, end: SystemTime) -> Result<()> {
    let mut state = State::open(&state_path())?;
    state.set_busy_timeout(Duration::from_secs(2))?;
    let _ = state.set_last_played(rom_id, now());
    // Queue first: a config or token problem must not lose the session.
    let min_secs = config::load(&config_path())
        .map(|c| c.play.min_session_secs)
        .unwrap_or_else(|_| PlayConfig::default().min_session_secs);
    play::record(
        &mut state,
        rom_id,
        start,
        end,
        Duration::from_secs(min_secs),
    )?;
    if state.pending_sessions()?.is_empty() {
        return Ok(());
    }
    let (_, romm) = connect()?;
    let romm = romm.with_api_timeout(SEND_TIMEOUT)?;
    play::send_queue(&mut state, &config::config_dir(), &romm)?;
    Ok(())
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
    recover_swap(rom);
    settle_launched(rom);
    let ph = match placeholder::read(rom) {
        Ok(None) => {
            return match fast_path_lookup(rom) {
                Some(row) => play(row.rom_id, cmd),
                None => exec(cmd),
            };
        }
        // A folder game we installed, reached by the folder's own path (the
        // placeholder's, before recovery finished the swap): run its inner
        // file. Also when the row couldn't be settled (no manifest and RomM
        // down): the folder is there either way.
        Err(_) if rom.is_dir() => {
            let inner = rom.file_name().map(|n| rom.join(n));
            let ours = |s| matches!(s, Status::Local | Status::Downloading);
            return match (lookup(rom), inner) {
                (Some(row), Some(inner)) if ours(row.status) && inner.is_file() => {
                    play(row.rom_id, &substitute(cmd, rom, &inner))
                }
                _ => exec(cmd),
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
    let outcome = if progress::wants_window() {
        let info = lookup(rom)
            .zip(esde_paths().ok())
            .map(|(row, paths)| ui::game_info(&paths, &row))
            .unwrap_or_else(|| ui::GameInfo {
                title: stem.clone(),
                system: String::new(),
                cover: None,
            });
        let (rom, ph) = (rom.to_path_buf(), ph.clone());
        let job: ui::Job<_> = Arc::new(move |p: &mut dyn Progress| {
            let r = prepare(&rom, &ph, p);
            // The window shows the error, but ES-DE's log should have it too.
            if let Err(e) = &r {
                eprintln!("{}: error: {e:#}", crate::APP);
            }
            r
        });
        ui::run(info, job)
    } else {
        ui::UiOutcome::NoWindow
    };
    let (state, rom_id, ready) = match outcome {
        ui::UiOutcome::Ready(v) => v,
        ui::UiOutcome::Cancelled | ui::UiOutcome::Back => return 1,
        // The window showed any error itself; with no window, stderr does.
        ui::UiOutcome::NoWindow => {
            let mut progress = StderrProgress::new();
            match prepare(rom, &ph, &mut progress) {
                Ok(Some(v)) => v,
                Ok(None) => return 1,
                Err(e) => {
                    progress.error(&format!("{e:#}"));
                    return 1;
                }
            }
        }
    };

    // The download's connection to the database is done with; `play` opens
    // its own so the wait doesn't hold it.
    drop(state);
    if ready == rom {
        play(rom_id, cmd)
    } else {
        play(rom_id, &substitute(cmd, rom, &ready))
    }
}

/// Downloads the placeholder at `rom`. `Ok(None)` means the user cancelled.
fn prepare(
    rom: &Path,
    ph: &Placeholder,
    progress: &mut dyn Progress,
) -> Result<Option<(State, u64, PathBuf)>> {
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
        Fetched::Ready(ready) => {
            // Report the launch path under the route the caller used.
            let ready = match ready.strip_prefix(&expected) {
                Ok(inner) => rom.join(inner),
                Err(_) => ready,
            };
            Ok(Some((state, ph.rom_id, ready)))
        }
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
