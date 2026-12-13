//! Recovery (spec §7): the sweep of what interrupted downloads and swaps
//! left behind, and `downloading` rows nobody is downloading any more.
//!
//! Nothing here deletes a file blowcart didn't make: only `tmp/` entries
//! named after a game id, `.<name>.blowcart-part` copies, and what
//! `swap::recover` may delete. A `linked-local` game is never touched.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use crate::esde::paths::EsdePaths;
use crate::fetch;
use crate::fsutil;
use crate::layout;
use crate::manifest;
use crate::placeholder;
use crate::romm::RomFile;
use crate::state::{GameRow, Layout, State, Status};
use crate::swap::{self, Recovered, STAGE_STAMP};
use crate::sync::safe_name;

/// What a recovery pass did (`fixed`) and what it had to leave (`warnings`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub fixed: Vec<String>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn extend(&mut self, other: Report) {
        self.fixed.extend(other.fixed);
        self.warnings.extend(other.warnings);
    }
}

/// `sys/rel_path`, as the user sees the game under the ROM directory.
fn shown(row: &GameRow) -> String {
    format!("{}/{}", row.system, row.rel_path)
}

/// Whether a game's leftovers may still be used: a placeholder whose
/// download can resume.
fn resumable(row: &GameRow) -> bool {
    matches!(row.status, Status::Remote | Status::Downloading)
}

/// The sweep (spec §7 and the plan's rulings): finishes or undoes
/// interrupted swaps, deletes `tmp/<id>.part` and `tmp/<id>/` that no game
/// can resume, and stray `.<name>.blowcart-part` copies when no game's lock
/// is held. A held lock always wins: that game is left as it is.
pub fn sweep(paths: &EsdePaths, state: &State) -> Report {
    let mut r = Report::default();
    let rows = match state.all() {
        Ok(rows) => rows,
        Err(e) => {
            r.warnings.push(format!("state.db: {e:#}"));
            return r;
        }
    };
    recover_swaps(paths, &rows, &mut r);
    sweep_tmp(paths, &rows, &mut r);
    sweep_strays(paths, &rows, &mut r);
    r
}

/// The systems state knows about.
fn systems(rows: &[GameRow]) -> BTreeSet<&str> {
    rows.iter().map(|r| r.system.as_str()).collect()
}

/// Names in `dir`, with their types (not following links). Empty when the
/// folder can't be read.
fn entries(dir: &Path) -> Vec<(String, fs::FileType)> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.file_type().ok()?)))
        .collect()
}

/// `swap::recover` on every `<name>.blowcart-new`/`-old` in a system folder
/// whose `<name>` is a placeholder game's path and whose lock is free, and
/// on a `-old` beside a `local` game's installed folder (a swap that failed
/// at its last step; `swap::recover` deletes it only if it is a placeholder).
fn recover_swaps(paths: &EsdePaths, rows: &[GameRow], r: &mut Report) {
    let new_suffix = format!(".{}-new", crate::APP);
    let old_suffix = format!(".{}-old", crate::APP);
    for sys in systems(rows) {
        let mut games = BTreeSet::new();
        let dir = paths.system_dir(sys);
        for (name, _) in entries(&dir) {
            let (base, old) = match (
                name.strip_suffix(new_suffix.as_str()),
                name.strip_suffix(old_suffix.as_str()),
            ) {
                (Some(base), _) => (base, false),
                (_, Some(base)) => (base, true),
                _ => continue,
            };
            let installed = |row: &GameRow| {
                old && row.status == Status::Local && dir.join(&row.rel_path).is_dir()
            };
            let row = rows.iter().find(|row| {
                row.system == sys && row.rel_path == base && (resumable(row) || installed(row))
            });
            if let Some(row) = row {
                games.insert(row.rom_id);
            }
        }
        for row in rows.iter().filter(|row| games.contains(&row.rom_id)) {
            match recover_swap(paths, row) {
                Ok(Some(msg)) => r.fixed.push(msg),
                Ok(None) => {}
                Err(e) => r.warnings.push(format!("{}: {e:#}", shown(row))),
            }
        }
    }
}

/// Recovers one game's swap under its lock. `None`: nothing to do, or the
/// lock is held.
fn recover_swap(paths: &EsdePaths, row: &GameRow) -> Result<Option<String>> {
    let Some(_lock) = fsutil::try_game_lock(paths, row.rom_id)? else {
        return Ok(None);
    };
    let dest = paths.system_dir(&row.system).join(&row.rel_path);
    let stage = paths.stage_dir(row.rom_id);
    let what = match swap::recover(&dest, &stage)? {
        Recovered::Nothing => return Ok(None),
        Recovered::RolledBack => "put the placeholder back after an unfinished install".into(),
        Recovered::Finished => "finished an interrupted install".into(),
        Recovered::Discarded => "deleted an unfinished install beside the placeholder".into(),
        Recovered::Unstaged => format!(
            "moved an unfinished install back to {} to resume it",
            stage.display()
        ),
    };
    Ok(Some(format!("{}: {what}", shown(row))))
}

/// Deletes `tmp/<id>.part` and `tmp/<id>/` when no game `<id>` can resume
/// them and `<id>`'s lock is free (taken while deleting).
fn sweep_tmp(paths: &EsdePaths, rows: &[GameRow], r: &mut Report) {
    let tmp = paths.tmp_dir();
    for (name, kind) in entries(&tmp) {
        let id = match name.strip_suffix(".part") {
            Some(stem) if kind.is_file() => stem.parse::<u64>().ok(),
            None if kind.is_dir() => name.parse::<u64>().ok(),
            _ => None,
        };
        let Some(id) = id else { continue };
        if rows.iter().any(|row| row.rom_id == id && resumable(row)) {
            continue;
        }
        let path = tmp.join(&name);
        let deleted = (|| -> Result<bool> {
            let Some(_lock) = fsutil::try_game_lock(paths, id)? else {
                return Ok(false);
            };
            if kind.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
            Ok(true)
        })();
        match deleted {
            Ok(true) => r
                .fixed
                .push(format!("deleted {}, no game resumes it", path.display())),
            Ok(false) => {}
            Err(e) => r
                .warnings
                .push(format!("can't delete {}: {e:#}", path.display())),
        }
    }
}

/// Deletes `<sys>/.<name>.blowcart-part` (left by an interrupted
/// cross-device copy) when no game's lock is held: the name doesn't say
/// which game it belongs to. Every lock is held while deleting.
fn sweep_strays(paths: &EsdePaths, rows: &[GameRow], r: &mut Report) {
    let suffix = format!(".{}-part", crate::APP);
    let strays: Vec<_> = systems(rows)
        .into_iter()
        .flat_map(|sys| {
            let dir = paths.system_dir(sys);
            entries(&dir)
                .into_iter()
                .filter(|(n, kind)| {
                    kind.is_file() && n.starts_with('.') && n.ends_with(suffix.as_str())
                })
                .map(move |(n, _)| dir.join(n))
        })
        .collect();
    if strays.is_empty() {
        return;
    }
    let mut locks: Vec<File> = Vec::new();
    for (name, _) in entries(&paths.tmp_dir()) {
        let Some(id) = name.strip_suffix(".lock").and_then(|s| s.parse().ok()) else {
            continue;
        };
        match fsutil::try_game_lock(paths, id) {
            Ok(Some(lock)) => locks.push(lock),
            Ok(None) => return, // a download (and maybe its copy) is running
            Err(e) => {
                r.warnings.push(format!("locking game {id}: {e:#}"));
                return;
            }
        }
    }
    for path in strays {
        match fs::remove_file(&path) {
            Ok(()) => r.fixed.push(format!(
                "deleted {}, left by an interrupted copy",
                path.display()
            )),
            Err(e) => r
                .warnings
                .push(format!("can't delete {}: {e:#}", path.display())),
        }
    }
}

/// Settles one `downloading` row nobody is downloading (spec §7): swap
/// recovery first when a swap was left, then the placeholder makes it
/// `remote`, and the verified game makes it `local`. A single file is
/// checked against the row's size and SHA-1 (an unpacked one against its
/// zip member's); a folder against its manifest, or RomM's file list
/// (`files`) when there is none, writing the manifest. `Ok(None)`: left
/// alone because the row isn't `downloading` or its lock is held. An error
/// says why the row stays `downloading`.
pub fn settle(
    paths: &EsdePaths,
    state: &mut State,
    row: &GameRow,
    files: &mut dyn FnMut(u64) -> Result<Vec<RomFile>>,
) -> Result<Option<Status>> {
    let id = row.rom_id;
    if row.status != Status::Downloading {
        return Ok(None);
    }
    let Some(_lock) = fsutil::try_game_lock(paths, id)
        .with_context(|| format!("locking in {}", paths.tmp_dir().display()))?
    else {
        return Ok(None);
    };
    // The row as it is now that we hold the lock.
    let Some(row) = state.by_rom_id(id)? else {
        return Ok(None);
    };
    if row.status != Status::Downloading {
        return Ok(None);
    }
    let dest = paths.system_dir(&row.system).join(&row.rel_path);
    swap::recover(&dest, &paths.stage_dir(id))?;

    let meta =
        fs::symlink_metadata(&dest).with_context(|| format!("{} is missing", dest.display()))?;
    if meta.is_dir() {
        check_folder(state, &row, &dest, files)?;
    } else {
        if placeholder::read(&dest)
            .with_context(|| format!("reading {}", dest.display()))?
            .is_some()
        {
            state.set_remote(id)?;
            return Ok(Some(Status::Remote));
        }
        check_file(&row, &dest, files)?;
    }
    state.set_local(id, crate::launch::now())?;
    Ok(Some(Status::Local))
}

/// A downloaded single file: the row's size and SHA-1, or for an unpacked
/// zip, its one member's.
fn check_file(
    row: &GameRow,
    dest: &Path,
    files: &mut dyn FnMut(u64) -> Result<Vec<RomFile>>,
) -> Result<()> {
    let checked = match row.layout {
        Layout::File | Layout::Nested => {
            let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("");
            fetch::verify_named(dest, name, row.size, row.sha1.as_deref())
        }
        Layout::Unpack => {
            let members = zip_members(row, files)?;
            let [only] = members.as_slice() else {
                bail!("RomM lists {} members in its zip", members.len());
            };
            fetch::verify(dest, only.size, only.sha1_hash.as_deref())
        }
        Layout::M3uDir => bail!("{} should be a folder", dest.display()),
    };
    checked.with_context(|| format!("{}", dest.display()))
}

/// The members of the game's one zip, from RomM.
fn zip_members(
    row: &GameRow,
    files: &mut dyn FnMut(u64) -> Result<Vec<RomFile>>,
) -> Result<Vec<crate::romm::ArchiveMember>> {
    let list = files(row.rom_id).context("asking RomM for the game's files")?;
    let [zip] = list.as_slice() else {
        bail!("RomM lists {} files, expected one zip", list.len());
    };
    zip.archive_members
        .clone()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| anyhow!("RomM doesn't list what is in {}", zip.file_name))
}

/// A downloaded folder: every file of its manifest, or when there is none,
/// every file RomM lists (others ignored), then the manifest is written.
fn check_folder(
    state: &State,
    row: &GameRow,
    dest: &Path,
    files: &mut dyn FnMut(u64) -> Result<Vec<RomFile>>,
) -> Result<()> {
    let manifest_path = state.manifest_path(row.rom_id);
    if let Some(m) = manifest::read(&manifest_path)? {
        return manifest::verify(dest, &m);
    }
    // (path in the folder, size, SHA-1) for each file RomM knows.
    let want: Vec<(String, u64, Option<String>)> = match row.layout {
        Layout::M3uDir => {
            let list = files(row.rom_id).context("asking RomM for the game's files")?;
            list.into_iter()
                .map(|f| (f.file_name, f.file_size_bytes, f.sha1_hash))
                .collect()
        }
        Layout::Unpack => {
            let inner = row.rel_path.rsplit('/').next().unwrap_or(&row.rel_path);
            zip_members(row, files)?
                .into_iter()
                .map(|m| {
                    // The launch member was renamed to the folder's name.
                    let name = if !dest.join(&m.name).exists()
                        && layout::lower_ext(&m.name) == layout::lower_ext(inner)
                    {
                        inner.to_string()
                    } else {
                        m.name
                    };
                    (name, m.size, m.sha1_hash)
                })
                .collect()
        }
        Layout::File | Layout::Nested => bail!("{} is a folder, not a file", dest.display()),
    };
    if want.is_empty() {
        bail!("RomM lists no files to check {} against", dest.display());
    }
    for (name, size, sha1) in &want {
        if !safe_name(name) {
            bail!("RomM lists a file named {name:?}");
        }
        let path = dest.join(name);
        let checked = match row.layout {
            // RomM's files, archives hashed by what is inside them.
            Layout::M3uDir => fetch::verify_named(&path, name, *size, sha1.as_deref()),
            // Zip members, hashed as they are.
            _ => fetch::verify(&path, *size, sha1.as_deref()),
        };
        checked.with_context(|| format!("{}", path.display()))?;
    }
    let mut m = manifest::of_dir(dest)?;
    m.files.retain(|e| e.path != STAGE_STAMP);
    manifest::write(&manifest_path, &m)
}

/// `settle` on every `downloading` row.
pub fn stale_downloads(
    paths: &EsdePaths,
    state: &mut State,
    files: &mut dyn FnMut(u64) -> Result<Vec<RomFile>>,
) -> Report {
    let mut r = Report::default();
    let rows = match state.all() {
        Ok(rows) => rows,
        Err(e) => {
            r.warnings.push(format!("state.db: {e:#}"));
            return r;
        }
    };
    for row in rows.iter().filter(|r| r.status == Status::Downloading) {
        match settle(paths, state, row, files) {
            Ok(Some(s)) => r.fixed.push(format!(
                "{} was stuck downloading; now {}",
                shown(row),
                s.as_str()
            )),
            Ok(None) => {}
            Err(e) => r.warnings.push(format!(
                "{} is marked downloading but isn't complete: {e:#}; launch or fetch it again",
                shown(row)
            )),
        }
    }
    r
}
