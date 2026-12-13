//! Turns a placeholder into the real game file: download, verify, put in place.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::esde::paths::EsdePaths;
use crate::fsutil;
use crate::layout;
use crate::manifest;
use crate::placeholder::{self, Placeholder};
use crate::progress::Progress;
use crate::romm::{Download, Flow, RomFile, Romm};
use crate::state::{Layout, State, Status};
use crate::swap::{self, SwapEnv};
use crate::sync::safe_name;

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
    min_free: u64,
    progress: &mut dyn Progress,
) -> Result<Fetched> {
    let env = FetchEnv::default();
    fetch_with(paths, state, romm, rom_path, min_free, progress, &env)
}

/// Downloads the game whose placeholder is at `rom_path` and puts it in
/// place. `Ready` holds the path to launch: `rom_path` for a file, the file
/// inside the folder for a folder game.
pub fn fetch_with(
    paths: &EsdePaths,
    state: &mut State,
    romm: &Romm,
    rom_path: &Path,
    // Drives eviction (spec §6), not yet.
    _min_free: u64,
    progress: &mut dyn Progress,
    env: &FetchEnv,
) -> Result<Fetched> {
    let not_ours = || anyhow!("{} is not a blowcart game: run sync", rom_path.display());
    let ph = placeholder::read(rom_path)
        .ok()
        .flatten()
        .ok_or_else(not_ours)?;
    let row = state.by_rom_id(ph.rom_id)?.ok_or_else(not_ours)?;
    let system_dir = paths.system_dir(&row.system);
    if system_dir.join(&row.rel_path) != rom_path {
        return Err(not_ours());
    }
    let file_name = rom_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("ROM path has no file name")?;

    let tmp = paths.tmp_dir();
    let Some(_lock) = fsutil::try_game_lock(paths, ph.rom_id)
        .with_context(|| format!("locking in {}", tmp.display()))?
    else {
        bail!("already downloading this game");
    };

    let job = Job {
        romm,
        ph: &ph,
        rom_path,
        system_dir: &system_dir,
        env,
    };
    let manifest = state.manifest_path(ph.rom_id);
    let mut started = false;
    let mut begin = || -> Result<()> {
        state.set_status(ph.rom_id, Status::Downloading)?;
        started = true;
        Ok(())
    };
    let result = match row.layout {
        Layout::File => {
            let part = tmp.join(format!("{}.part", ph.rom_id));
            let get =
                |dest: &Path, cb: &mut OnProgress| romm.download(ph.rom_id, file_name, dest, cb);
            fetch_file(&job, &part, &get, progress, &mut begin)
        }
        Layout::Nested => (|| {
            let files = checked(romm.rom_files(ph.rom_id)?)?;
            let [file] = files.as_slice() else {
                bail!(
                    "RomM lists {} files for this game, expected one: run sync",
                    files.len()
                );
            };
            let part = tmp.join(format!("{}.part", ph.rom_id));
            let get = |dest: &Path, cb: &mut OnProgress| {
                romm.download_file(file.id, &file.file_name, dest, cb)
            };
            fetch_file(&job, &part, &get, progress, &mut begin)
        })(),
        Layout::M3uDir => {
            let stage = paths.stage_dir(ph.rom_id);
            fetch_dir(&job, &stage, &manifest, progress, &mut begin)
        }
        Layout::Unpack => Err(anyhow!("unpacking zips is not supported yet")),
    };
    match result {
        Ok(Fetched::Ready(p)) => {
            state.set_local(ph.rom_id, crate::launch::now())?;
            Ok(Fetched::Ready(p))
        }
        other => {
            if started {
                state.set_remote(ph.rom_id)?;
            }
            other
        }
    }
}

type OnProgress<'a> = dyn FnMut(u64, Option<u64>) -> Flow + 'a;
/// Downloads one file into the given path, resuming it if it exists.
type Get<'a> = dyn Fn(&Path, &mut OnProgress) -> Result<Download> + 'a;

/// What every layout needs to know.
struct Job<'a> {
    romm: &'a Romm,
    ph: &'a Placeholder,
    rom_path: &'a Path,
    system_dir: &'a Path,
    env: &'a FetchEnv<'a>,
}

impl Job<'_> {
    /// Fails unless `bytes` more (plus headroom) fit where the game goes.
    fn check_space(&self, bytes: u64) -> Result<()> {
        let needed = bytes + HEADROOM;
        let free = (self.env.free_space)(self.system_dir);
        if free < needed {
            bail!(
                "not enough free space: need {} MB, {} MB free",
                needed / MIB,
                free / MIB
            );
        }
        Ok(())
    }
}

/// RomM's file list for a game, refused when it is empty or has a name we
/// would not write (sync checked both; this is a defence).
fn checked(files: Vec<RomFile>) -> Result<Vec<RomFile>> {
    if files.is_empty() {
        bail!("RomM lists no files for this game: run sync");
    }
    if let Some(f) = files.iter().find(|f| !safe_name(&f.file_name)) {
        bail!(
            "RomM lists a file named {:?}: refusing to write it",
            f.file_name
        );
    }
    Ok(files)
}

/// A game that is one file: downloaded to `part`, then moved onto the placeholder.
fn fetch_file(
    job: &Job,
    part: &Path,
    get: &Get,
    progress: &mut dyn Progress,
    begin: &mut dyn FnMut() -> Result<()>,
) -> Result<Fetched> {
    let ph = job.ph;
    let have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    job.check_space(ph.size.saturating_sub(have))?;
    begin()?;

    if fs::metadata(part).is_ok_and(|m| m.len() > ph.size) {
        let _ = fs::remove_file(part);
    }
    let mut last_err = None;
    for _ in 0..2 {
        let outcome = get(part, &mut |d, t| progress.update(d, t.or(Some(ph.size))))?;
        if matches!(outcome, Download::Cancelled) {
            return Ok(Fetched::Cancelled);
        }
        progress.stage("verifying");
        match verify(part, ph.size, ph.sha1.as_deref()) {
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

    let rom_path = job.rom_path;
    (job.env.before_rename)();
    if !still_ours(rom_path, ph) {
        let _ = fs::remove_file(part);
        bail!("{} changed while downloading", rom_path.display());
    }
    put_in_place(part, rom_path, ph, job.env)?;
    Ok(Fetched::Ready(rom_path.to_path_buf()))
}

/// A multi-file game (spec §5.1): every file into the stage folder, an m3u
/// named like the folder, then the folder swapped in for the placeholder.
fn fetch_dir(
    job: &Job,
    stage: &Path,
    manifest_path: &Path,
    progress: &mut dyn Progress,
    begin: &mut dyn FnMut() -> Result<()>,
) -> Result<Fetched> {
    let (ph, rom_path) = (job.ph, job.rom_path);
    let inner = rom_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("ROM path has no file name")?;
    let files = checked(job.romm.rom_files(ph.rom_id)?)?;
    let m3us: Vec<&RomFile> = files
        .iter()
        .filter(|f| layout::lower_ext(&f.file_name) == ".m3u")
        .collect();
    let generated = match m3us.as_slice() {
        [] => {
            let names: Vec<&str> = files.iter().map(|f| f.file_name.as_str()).collect();
            let lines = layout::m3u_lines(&names)
                .context("RomM lists no disc files to put in an .m3u: run sync")?;
            Some(layout::m3u_text(&lines))
        }
        [_] => None,
        _ => bail!("RomM lists several .m3u files for this game"),
    };
    if files.iter().any(|f| f.file_name == STAGE_STAMP) {
        bail!("RomM lists a file named {STAGE_STAMP:?}: refusing to write it");
    }

    // A swap this game left half done (we hold its lock).
    swap::recover(rom_path)?;
    prepare_stage(stage, ph, &files)?;
    let size_of = |p: &Path| fs::metadata(p).ok().map(|m| m.len());
    let finished = |f: &RomFile| size_of(&stage.join(&f.file_name)) == Some(f.file_size_bytes);
    let part_of = |f: &RomFile| stage.join(format!("{}.part", f.file_name));
    let total: u64 = files.iter().map(|f| f.file_size_bytes).sum();
    let left: u64 = files
        .iter()
        .filter(|f| !finished(f))
        .map(|f| {
            let have = size_of(&part_of(f)).unwrap_or(0);
            f.file_size_bytes.saturating_sub(have)
        })
        .sum();
    job.check_space(left)?;
    begin()?;

    let mut base = 0;
    for f in &files {
        let size = f.file_size_bytes;
        if finished(f) {
            base += size;
            continue;
        }
        let part = part_of(f);
        if size_of(&part).is_some_and(|n| n > size) {
            let _ = fs::remove_file(&part);
        }
        let mut last_err = None;
        for _ in 0..2 {
            let outcome = job
                .romm
                .download_file(f.id, &f.file_name, &part, &mut |d, _| {
                    progress.update(base + d, Some(total))
                })
                .with_context(|| format!("downloading {}", f.file_name))?;
            if matches!(outcome, Download::Cancelled) {
                return Ok(Fetched::Cancelled);
            }
            progress.stage("verifying");
            match verify(&part, size, f.sha1_hash.as_deref()) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    let _ = fs::remove_file(&part);
                    last_err = Some(e);
                }
            }
        }
        if let Some(e) = last_err {
            return Err(e.context(format!("downloading {}", f.file_name)));
        }
        let done = stage.join(&f.file_name);
        fs::rename(&part, &done)
            .with_context(|| format!("renaming {} to {}", part.display(), done.display()))?;
        base += size;
    }

    let m3u = stage.join(inner);
    match (&generated, m3us.first()) {
        (Some(text), _) => fsutil::write_atomic(&m3u, text.as_bytes())?,
        // Through memory, not `fs::copy`: on a case-insensitive filesystem
        // (exFAT SD cards) `game.M3U` and `Game.m3u` are the same file.
        (None, Some(theirs)) if theirs.file_name != inner => {
            let from = stage.join(&theirs.file_name);
            let bytes = fs::read(&from).with_context(|| format!("reading {}", from.display()))?;
            fsutil::write_atomic(&m3u, &bytes)?;
        }
        (None, _) => {}
    }

    progress.stage("installing");
    let stamp = stage.join(STAGE_STAMP);
    fs::remove_file(&stamp).with_context(|| format!("deleting {}", stamp.display()))?;
    swap::install_dir(stage, rom_path, ph, &SwapEnv::default())?;
    // The game is in place now, whatever happens to its manifest: a missing
    // manifest is a warning, and recovery can rebuild it from the folder.
    let written = manifest::of_dir(rom_path).and_then(|m| manifest::write(manifest_path, &m));
    if let Err(e) = written {
        eprintln!(
            "warning: {}: can't write the manifest: {e:#}",
            rom_path.display()
        );
    }
    Ok(Fetched::Ready(rom_path.join(inner)))
}

/// Marks what game version a stage folder holds (`tmp/<id>/.blowcart-stage`).
const STAGE_STAMP: &str = ".blowcart-stage";

fn stamp_text(ph: &Placeholder) -> String {
    format!("{} {}\n", ph.sha1.as_deref().unwrap_or("-"), ph.size)
}

/// Gets `stage` ready to resume a download of `files` for `ph`: emptied when
/// it was stamped for another version of the game (or not at all), then
/// cleared of anything but the listed files and their `.part`s, and stamped.
fn prepare_stage(stage: &Path, ph: &Placeholder, files: &[RomFile]) -> Result<()> {
    let stamp = stage.join(STAGE_STAMP);
    let want = stamp_text(ph);
    if fs::read_to_string(&stamp).ok().as_deref() != Some(want.as_str())
        && fs::symlink_metadata(stage).is_ok()
    {
        fs::remove_dir_all(stage).with_context(|| format!("deleting {}", stage.display()))?;
    }
    fs::create_dir_all(stage).with_context(|| format!("creating {}", stage.display()))?;
    let keep = |name: &str| {
        name == STAGE_STAMP
            || files.iter().any(|f| {
                name == f.file_name || name.strip_suffix(".part").is_some_and(|n| n == f.file_name)
            })
    };
    for entry in fs::read_dir(stage).with_context(|| format!("reading {}", stage.display()))? {
        let entry = entry?;
        let keep_it = entry.file_name().to_str().is_some_and(keep);
        if keep_it {
            continue;
        }
        let path = entry.path();
        let gone = if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        gone.with_context(|| format!("deleting {}", path.display()))?;
    }
    fsutil::write_atomic(&stamp, want.as_bytes())
}

/// The file is still the placeholder the download started from (sync may have
/// rewritten it for a changed game, which this download no longer matches).
fn still_ours(rom_path: &Path, ph: &Placeholder) -> bool {
    matches!(placeholder::read(rom_path), Ok(Some(p)) if p == *ph)
}

fn verify(part: &Path, size: u64, sha1: Option<&str>) -> Result<()> {
    let len = fs::metadata(part)?.len();
    if len != size {
        bail!("size mismatch: got {len} bytes, expected {size}");
    }
    if let Some(want) = sha1 {
        let got = fsutil::sha1_file(part)?;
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
