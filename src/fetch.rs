//! Turns a placeholder into the real game file: download, verify, put in place.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::cache;
use crate::config::gib;
use crate::error::transient;
use crate::esde::paths::EsdePaths;
use crate::fsutil;
use crate::layout::{self, Launch};
use crate::manifest;
use crate::placeholder::{self, Placeholder};
use crate::progress::Progress;
use crate::romm::{Download, Flow, RomFile, Romm};
use crate::state::{Layout, State, Status};
use crate::swap::{self, STAGE_STAMP, SwapEnv};
use crate::sync::safe_name;
use crate::unzip;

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
    /// The filesystem a folder is on. The default is `fsutil::device_of`.
    pub device: &'a dyn Fn(&Path) -> Option<u64>,
    /// Every rename of a folder swap (`SwapEnv::rename`). The default is
    /// `fs::rename`.
    pub swap_rename: &'a dyn Fn(&Path, &Path) -> io::Result<()>,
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
            device: &fsutil::device_of,
            swap_rename: &|a, b| fs::rename(a, b),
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
    min_free: u64,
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

    // Before our own lock: a stray copy beside a part is only deleted while
    // no game's lock is held.
    let swept = crate::recover::sweep(paths, state);
    for f in &swept.fixed {
        eprintln!("{}: fixed: {f}", crate::APP);
    }
    for w in &swept.warnings {
        eprintln!("{}: warning: {w}", crate::APP);
    }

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
        env,
    };
    let manifest = state.manifest_path(ph.rom_id);
    let mut started = false;
    let mut begin = |bytes: u64, progress: &mut dyn Progress| -> Result<()> {
        let needed = bytes + HEADROOM;
        // The download is staged in tmp/: on another filesystem than the
        // game's folder, it must fit there too (nothing is evicted for it).
        let target_fs = (env.device)(&system_dir);
        if (env.device)(&tmp) != target_fs {
            let free = (env.free_space)(&tmp);
            if free < needed {
                bail!(
                    "not enough free space in {} for the download: need {}, {} free",
                    tmp.display(),
                    gib(needed),
                    gib(free)
                );
            }
        }
        let free = (env.free_space)(&system_dir);
        if free < needed.saturating_add(min_free) {
            let room = Room {
                launched: ph.rom_id,
                needed,
                free,
                min_free,
                target_fs,
            };
            make_room(paths, state, &room, env, progress)?;
        }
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
        Layout::Unpack => (|| {
            let files = checked(romm.rom_files(ph.rom_id)?)?;
            let [zip] = files.as_slice() else {
                bail!(
                    "RomM lists {} files for this game, expected one zip: run sync",
                    files.len()
                );
            };
            if layout::lower_ext(&zip.file_name) != ".zip" {
                bail!(
                    "RomM lists {:?} for this game, expected a zip: run sync",
                    zip.file_name
                );
            }
            let part = tmp.join(format!("{}.part", ph.rom_id));
            let get = |dest: &Path, cb: &mut OnProgress| {
                romm.download_file(zip.id, &zip.file_name, dest, cb)
            };
            let stage = paths.stage_dir(ph.rom_id);
            // The zip and what comes out of it sit on disk together.
            let unpacked = zip
                .archive_members
                .iter()
                .flatten()
                .map(|m| m.size)
                .sum::<u64>();
            let unpack = Unpack {
                stage: &stage,
                manifest_path: &manifest,
                unpacked,
            };
            fetch_unpack(&job, &part, &get, &unpack, progress, &mut begin)
        })(),
    };
    match result {
        Ok(Fetched::Ready(p)) => {
            state.set_local(ph.rom_id, crate::launch::now())?;
            Ok(Fetched::Ready(p))
        }
        Err(e) if started && e.downcast_ref::<swap::FailedAfterSwap>().is_some() => {
            // The swap failed after step 4: the folder is the game now, only
            // its `.blowcart-old` is left, for recovery to clean.
            if let Err(e) = swap::remove_stamp(rom_path) {
                eprintln!("warning: {e:#}");
            }
            write_manifest(rom_path, &manifest);
            state.set_local(ph.rom_id, crate::launch::now())?;
            Err(e)
        }
        other => {
            if started {
                state.set_remote(ph.rom_id)?;
            }
            other
        }
    }
}

/// Called with the bytes about to be downloaded: frees space, then marks the
/// game as downloading.
type Begin<'a> = dyn FnMut(u64, &mut dyn Progress) -> Result<()> + 'a;
type OnProgress<'a> = dyn FnMut(u64, Option<u64>) -> Flow + 'a;
/// Downloads one file into the given path, resuming it if it exists.
type Get<'a> = dyn Fn(&Path, &mut OnProgress) -> Result<Download> + 'a;

/// What every layout needs to know.
struct Job<'a> {
    romm: &'a Romm,
    ph: &'a Placeholder,
    rom_path: &'a Path,
    env: &'a FetchEnv<'a>,
}

/// What a launch needs freed.
struct Room {
    launched: u64,
    /// Bytes the download needs.
    needed: u64,
    /// Free on the game's system folder.
    free: u64,
    min_free: u64,
    /// The filesystem of the game's system folder.
    target_fs: Option<u64>,
}

/// Evicts the games `cache::plan_eviction` picks so `needed` bytes fit
/// (spec §6), only among games on the same filesystem. Fails, evicting
/// nothing, when they can't.
fn make_room(
    paths: &EsdePaths,
    state: &mut State,
    room: &Room,
    env: &FetchEnv,
    progress: &mut dyn Progress,
) -> Result<()> {
    let rows: Vec<_> = state
        .all()?
        .into_iter()
        .filter(|r| r.status == Status::Local && !fsutil::lock_held(paths, r.rom_id))
        .collect();
    let fs_of = |system: &str| (env.device)(&paths.system_dir(system));
    let rows: Vec<_> = cache::on_filesystem(rows, &fs_of, room.target_fs)
        .into_iter()
        // A folder holding the user's files (or without a manifest) stays.
        .filter(|r| cache::eviction_blocker(paths, state, r).is_none())
        .collect();
    let ids = cache::plan_eviction(
        &rows,
        room.needed,
        room.free,
        room.min_free,
        Some(room.launched),
        false,
    )?;
    if ids.is_empty() {
        return Ok(());
    }
    let victims: Vec<_> = rows.iter().filter(|r| ids.contains(&r.rom_id)).collect();
    let n = victims.len();
    let bytes: u64 = victims.iter().map(|r| r.size).sum();
    progress.stage(&format!(
        "Freeing space: removing {n} game{} ({})",
        if n == 1 { "" } else { "s" },
        gib(bytes)
    ));
    for id in ids {
        if let Some(row) = victims.iter().find(|r| r.rom_id == id) {
            cache::evict_local(paths, state, row)?;
        }
    }
    Ok(())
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

/// Whether RomM's SHA-1 for a file with this name covers what is inside it
/// rather than the file itself. Such archives are checked by size alone.
pub(crate) fn hashed_by_content(name: &str) -> bool {
    matches!(
        layout::lower_ext(name).as_str(),
        ".zip" | ".7z" | ".rar" | ".tar" | ".gz" | ".tgz" | ".bz2" | ".xz"
    )
}

/// A game that is one file: downloaded to `part`, then moved onto the placeholder.
fn fetch_file(
    job: &Job,
    part: &Path,
    get: &Get,
    progress: &mut dyn Progress,
    begin: &mut Begin,
) -> Result<Fetched> {
    let name = job
        .rom_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let (size, sha1) = (job.ph.size, job.ph.sha1.as_deref());
    let check = |p: &Path| verify_named(p, name, size, sha1);
    if !download_verified(job, part, get, 0, &check, progress, begin)? {
        return Ok(Fetched::Cancelled);
    }
    let (ph, rom_path) = (job.ph, job.rom_path);
    (job.env.before_rename)();
    if !still_ours(rom_path, ph) {
        let _ = fs::remove_file(part);
        bail!("{} changed while downloading", rom_path.display());
    }
    put_in_place(part, rom_path, ph, job.env)?;
    Ok(Fetched::Ready(rom_path.to_path_buf()))
}

/// Downloads the placeholder's one file into `part` (resuming it) and checks
/// it with `check`, retrying once. False when the user cancelled. `extra` is
/// further space the game needs once the download is done.
fn download_verified(
    job: &Job,
    part: &Path,
    get: &Get,
    extra: u64,
    check: &dyn Fn(&Path) -> Result<()>,
    progress: &mut dyn Progress,
    begin: &mut Begin,
) -> Result<bool> {
    let ph = job.ph;
    let have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    begin(ph.size.saturating_sub(have) + extra, progress)?;

    if fs::metadata(part).is_ok_and(|m| m.len() > ph.size) {
        let _ = fs::remove_file(part);
    }
    let mut last_err = None;
    for _ in 0..2 {
        // The request below can stall for a long time: tell the UI the worker
        // is in a download again (so cancelling needn't wait) and honour a
        // cancel that came in meanwhile.
        let have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        if matches!(progress.update(have, Some(ph.size)), Flow::Cancel) {
            return Ok(false);
        }
        let outcome = get(part, &mut |d, t| progress.update(d, t.or(Some(ph.size))))?;
        if matches!(outcome, Download::Cancelled) {
            return Ok(false);
        }
        progress.stage("verifying");
        match check(part) {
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
    match last_err {
        Some(e) => Err(e),
        None => Ok(true),
    }
}

#[derive(Clone, Copy)]
struct Unpack<'a> {
    stage: &'a Path,
    manifest_path: &'a Path,
    /// Total size of the zip's members.
    unpacked: u64,
}

/// A zip the system can't read (spec §5.2): downloaded to `part`, unpacked
/// into `stage`; one member goes over the placeholder, several become a
/// folder named like the placeholder. `part` is deleted once the game is in
/// place, or when the zip will never unpack.
fn fetch_unpack(
    job: &Job,
    part: &Path,
    get: &Get,
    unpack: &Unpack,
    progress: &mut dyn Progress,
    begin: &mut Begin,
) -> Result<Fetched> {
    let Unpack {
        stage,
        manifest_path,
        unpacked,
    } = *unpack;
    // RomM's hash of a zip covers its contents, not the zip: only the size is
    // checked here; the zip's CRCs check the members on unpack (a zip that
    // fails them is deleted), and a single member is checked against the
    // game's SHA-1 below.
    let size = job.ph.size;
    let check = |p: &Path| verify(p, size, None);
    if !download_verified(job, part, get, unpacked, &check, progress, begin)? {
        return Ok(Fetched::Cancelled);
    }
    progress.stage("unpacking");
    if fs::symlink_metadata(stage).is_ok() {
        fs::remove_dir_all(stage).with_context(|| format!("deleting {}", stage.display()))?;
    }
    let members = match unzip::extract(part, stage) {
        Ok(m) => m,
        Err(e) => {
            if e.downcast_ref::<unzip::Unextractable>().is_some() {
                let _ = fs::remove_file(part);
            }
            return Err(e);
        }
    };
    if let ([only], Some(want)) = (members.as_slice(), job.ph.sha1.as_deref()) {
        let got = fsutil::sha1_file(&stage.join(only))?;
        if !got.eq_ignore_ascii_case(want) {
            let _ = fs::remove_file(part);
            let _ = fs::remove_dir_all(stage);
            return Err(transient(anyhow!(
                "sha1 mismatch in {only}: got {got}, expected {want}"
            )));
        }
    }
    let installed = install_unpacked(job, stage, &members, manifest_path, progress);
    let _ = fs::remove_dir_all(stage);
    match &installed {
        Ok(_) => {
            let _ = fs::remove_file(part);
        }
        Err(_) if !still_ours(job.rom_path, job.ph) => {
            // A newer game version is coming: this zip is no use.
            let _ = fs::remove_file(part);
        }
        Err(_) => {}
    }
    installed
}

/// Puts the members unpacked into `stage` in place of the placeholder. The
/// launch member follows the plan's ruling: the one whose extension is the
/// placeholder's, renamed to its name, or a generated m3u.
fn install_unpacked(
    job: &Job,
    stage: &Path,
    members: &[String],
    manifest_path: &Path,
    progress: &mut dyn Progress,
) -> Result<Fetched> {
    let (ph, rom_path) = (job.ph, job.rom_path);
    let inner = rom_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("ROM path has no file name")?;
    let want = layout::lower_ext(inner);
    let mismatch = || anyhow!("the zip's contents don't match {inner}: run sync");

    if let [only] = members {
        if layout::lower_ext(only) != want {
            return Err(mismatch());
        }
        (job.env.before_rename)();
        if !still_ours(rom_path, ph) {
            bail!("{} changed while downloading", rom_path.display());
        }
        put_in_place(&stage.join(only), rom_path, ph, job.env)?;
        return Ok(Fetched::Ready(rom_path.to_path_buf()));
    }

    let names: Vec<&str> = members.iter().map(String::as_str).collect();
    match layout::launch_entry(&names, &|e| e == want) {
        Some(Launch::File(n)) if layout::lower_ext(&n) == want => {
            if n != inner {
                let (from, to) = (stage.join(&n), stage.join(inner));
                // Case-only renames are fine; another member by that name is not.
                if !n.eq_ignore_ascii_case(inner) && fs::symlink_metadata(&to).is_ok() {
                    bail!("the zip holds both {n:?} and {inner:?}: run sync");
                }
                fs::rename(&from, &to)
                    .with_context(|| format!("renaming {} to {}", from.display(), to.display()))?;
            }
        }
        Some(Launch::M3u(lines)) if want == ".m3u" => {
            fsutil::write_atomic(&stage.join(inner), layout::m3u_text(&lines).as_bytes())?;
        }
        _ => return Err(mismatch()),
    }

    // A swap this game left half done (we hold its lock).
    swap::recover(rom_path, stage)?;
    progress.stage("installing");
    let swap_env = SwapEnv {
        rename: job.env.swap_rename,
    };
    swap::install_dir(stage, rom_path, ph, &swap_env)?;
    write_manifest(rom_path, manifest_path);
    Ok(Fetched::Ready(rom_path.join(inner)))
}

/// The game is in place, whatever happens to its manifest: a missing
/// manifest is a warning, and recovery can rebuild it from the folder.
fn write_manifest(dir: &Path, manifest_path: &Path) {
    let written = manifest::of_dir(dir).and_then(|m| manifest::write(manifest_path, &m));
    if let Err(e) = written {
        eprintln!(
            "warning: {}: can't write the manifest: {e:#}",
            dir.display()
        );
    }
}

/// A multi-file game (spec §5.1): every file into the stage folder, an m3u
/// named like the folder, then the folder swapped in for the placeholder.
fn fetch_dir(
    job: &Job,
    stage: &Path,
    manifest_path: &Path,
    progress: &mut dyn Progress,
    begin: &mut Begin,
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
    swap::recover(rom_path, stage)?;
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
    begin(left, progress)?;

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
            // See `download_verified`: the request may stall.
            let have = size_of(&part).unwrap_or(0);
            if matches!(progress.update(base + have, Some(total)), Flow::Cancel) {
                return Ok(Fetched::Cancelled);
            }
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
            match verify_named(&part, &f.file_name, size, f.sha1_hash.as_deref()) {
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
    // The stamp travels with the folder, so a swap undone by recovery leaves
    // a stage the next download can resume from.
    let swap_env = SwapEnv {
        rename: job.env.swap_rename,
    };
    swap::install_dir(stage, rom_path, ph, &swap_env)?;
    if let Err(e) = swap::remove_stamp(rom_path) {
        eprintln!("warning: {e:#}");
    }
    write_manifest(rom_path, manifest_path);
    Ok(Fetched::Ready(rom_path.join(inner)))
}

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

/// The downloaded file `path`, named `name` in the game, has `size` bytes
/// and RomM's `sha1` for it. RomM hashes an archive by what is inside it,
/// so an archive is checked by size, and a zip also by its CRCs.
pub(crate) fn verify_named(path: &Path, name: &str, size: u64, sha1: Option<&str>) -> Result<()> {
    if !hashed_by_content(name) {
        return verify(path, size, sha1);
    }
    verify(path, size, None)?;
    if layout::lower_ext(name) == ".zip" {
        unzip::check(path)?;
    }
    Ok(())
}

/// `part` has `size` bytes and, when given, that SHA-1.
pub(crate) fn verify(part: &Path, size: u64, sha1: Option<&str>) -> Result<()> {
    let len = fs::metadata(part)?.len();
    if len != size {
        return Err(transient(anyhow!(
            "size mismatch: got {len} bytes, expected {size}"
        )));
    }
    if let Some(want) = sha1 {
        let got = fsutil::sha1_file(part)?;
        if !got.eq_ignore_ascii_case(want) {
            return Err(transient(anyhow!(
                "sha1 mismatch: got {got}, expected {want}"
            )));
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
