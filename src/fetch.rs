//! Turns a placeholder into the real game file: download, verify, put in place.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha1::{Digest, Sha1};

use crate::esde::paths::EsdePaths;
use crate::placeholder::{self, Placeholder};
use crate::progress::Progress;
use crate::romm::{Download, Romm};
use crate::state::{State, Status};

const MIB: u64 = 1024 * 1024;
/// Free space to leave on top of the download itself.
const HEADROOM: u64 = 64 * MIB;

#[derive(Debug)]
pub enum Fetched {
    Ready(PathBuf),
    Cancelled,
}

/// Test seams.
pub struct FetchEnv<'a> {
    pub free_space: &'a dyn Fn(&Path) -> u64,
    pub before_rename: &'a dyn Fn(),
    /// Moves the part onto the target. The default is `fs::rename`.
    pub rename: &'a dyn Fn(&Path, &Path) -> io::Result<()>,
    /// Runs after the cross-device copy, before the final rename.
    pub after_copy: &'a dyn Fn(),
}

fn real_free_space(p: &Path) -> u64 {
    fs4::available_space(p).unwrap_or(u64::MAX)
}

impl Default for FetchEnv<'static> {
    fn default() -> Self {
        FetchEnv {
            free_space: &real_free_space,
            before_rename: &|| {},
            rename: &|a, b| fs::rename(a, b),
            after_copy: &|| {},
        }
    }
}

pub fn fetch(
    paths: &EsdePaths,
    state: &mut State,
    romm: &Romm,
    rom_path: &Path,
    progress: &mut dyn Progress,
) -> Result<Fetched> {
    fetch_with(paths, state, romm, rom_path, progress, &FetchEnv::default())
}

pub fn fetch_with(
    paths: &EsdePaths,
    state: &mut State,
    romm: &Romm,
    rom_path: &Path,
    progress: &mut dyn Progress,
    env: &FetchEnv,
) -> Result<Fetched> {
    let not_ours = || anyhow!("{} is not a blowcart game: run sync", rom_path.display());
    let ph = placeholder::read(rom_path)
        .ok()
        .flatten()
        .ok_or_else(not_ours)?;
    let row = state.by_rom_id(ph.rom_id)?.ok_or_else(not_ours)?;
    if paths.system_dir(&row.system).join(&row.rel_path) != rom_path {
        return Err(not_ours());
    }
    let file_name = rom_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("ROM path has no file name")?;

    let tmp = paths.roms_dir.join(format!(".{}/tmp", crate::APP));
    fs::create_dir_all(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    let lock = File::create(tmp.join(format!("{}.lock", ph.rom_id)))?;
    if lock.try_lock().is_err() {
        bail!("already downloading this game");
    }
    let part = tmp.join(format!("{}.part", ph.rom_id));

    let have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let needed = ph.size.saturating_sub(have) + HEADROOM;
    let free = (env.free_space)(&tmp);
    if free < needed {
        bail!(
            "not enough free space: need {} MB, {} MB free",
            needed / MIB,
            free / MIB
        );
    }

    state.set_status(ph.rom_id, Status::Downloading)?;
    let result = run(romm, &ph, file_name, rom_path, &part, progress, env);
    match result {
        Ok(Fetched::Ready(p)) => {
            state.set_status(ph.rom_id, Status::Local)?;
            Ok(Fetched::Ready(p))
        }
        other => {
            state.set_status(ph.rom_id, Status::Remote)?;
            other
        }
    }
}

fn run(
    romm: &Romm,
    ph: &Placeholder,
    file_name: &str,
    rom_path: &Path,
    part: &Path,
    progress: &mut dyn Progress,
    env: &FetchEnv,
) -> Result<Fetched> {
    if fs::metadata(part).is_ok_and(|m| m.len() > ph.size) {
        let _ = fs::remove_file(part);
    }
    let mut last_err = None;
    for _ in 0..2 {
        let outcome = romm.download(ph.rom_id, file_name, part, &mut |d, t| {
            progress.update(d, t.or(Some(ph.size)))
        })?;
        if matches!(outcome, Download::Cancelled) {
            return Ok(Fetched::Cancelled);
        }
        progress.stage("verifying");
        match verify(part, ph) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) => {
                let _ = fs::remove_file(part);
                last_err = Some(e);
            }
        }
    }
    if let Some(e) = last_err {
        return Err(e);
    }

    (env.before_rename)();
    if !still_ours(rom_path, ph) {
        let _ = fs::remove_file(part);
        bail!("{} changed while downloading", rom_path.display());
    }
    put_in_place(part, rom_path, ph, env)?;
    Ok(Fetched::Ready(rom_path.to_path_buf()))
}

/// The file is still the placeholder the download started from (sync may have
/// rewritten it for a changed game, which this download no longer matches).
fn still_ours(rom_path: &Path, ph: &Placeholder) -> bool {
    matches!(placeholder::read(rom_path), Ok(Some(p)) if p == *ph)
}

fn verify(part: &Path, ph: &Placeholder) -> Result<()> {
    let len = fs::metadata(part)?.len();
    if len != ph.size {
        bail!("size mismatch: got {len} bytes, expected {}", ph.size);
    }
    if let Some(want) = &ph.sha1 {
        let mut f = File::open(part)?;
        let mut hasher = Sha1::new();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let got: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if !got.eq_ignore_ascii_case(want) {
            bail!("sha1 mismatch: got {got}, expected {want}");
        }
    }
    Ok(())
}

fn put_in_place(part: &Path, dest: &Path, ph: &Placeholder, env: &FetchEnv) -> Result<()> {
    match (env.rename)(part, dest) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("game");
            let beside = dest.with_file_name(format!(".{name}.{}-part", crate::APP));
            let copied = (|| -> Result<()> {
                fs::copy(part, &beside)?;
                File::open(&beside)?.sync_all()?;
                (env.after_copy)();
                // The copy can take minutes: a real file may have appeared.
                if !still_ours(dest, ph) {
                    bail!("{} changed while downloading", dest.display());
                }
                fs::rename(&beside, dest)?;
                Ok(())
            })();
            if let Err(e) = copied {
                let _ = fs::remove_file(&beside);
                let _ = fs::remove_file(part);
                return Err(e).context("moving the download into place");
            }
            let _ = fs::remove_file(part);
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("moving the download to {}", dest.display())),
    }
}
