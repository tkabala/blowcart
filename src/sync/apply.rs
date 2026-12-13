use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use anyhow::{Context, Result};

use super::plan::{Action, FileKind, Fs, RemoteGame, SkipReason};
use crate::esde::gamelist::{self, GameMeta};
use crate::esde::paths::EsdePaths;
use crate::placeholder::{self, Placeholder};
use crate::romm::{Rom, Romm};
use crate::state::{GameRow, State, Status};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub created: usize,
    pub linked: usize,
    /// Known games whose state changed (new id, hash, size, path or status).
    /// Unchanged games still get their gamelist entry and missing cover
    /// refreshed, but aren't counted.
    pub updated: usize,
    pub removed: usize,
    pub orphaned: usize,
    pub skipped: BTreeMap<SkipReason, usize>,
    /// Problems that didn't stop the sync: a cover download, a gamelist that
    /// doesn't parse, a skipped name, a system that failed.
    pub warnings: Vec<String>,
    /// Systems left unchanged this run (an error, or a gamelist that doesn't
    /// parse); their changes are retried on the next run.
    pub failed_systems: Vec<String>,
}

/// The real filesystem, under `paths.roms_dir`.
pub struct RealFs<'a> {
    pub paths: &'a EsdePaths,
}

impl Fs for RealFs<'_> {
    fn kind(&self, system: &str, rel: &str) -> FileKind {
        match placeholder::read(&self.paths.system_dir(system).join(rel)) {
            Ok(Some(p)) => FileKind::Placeholder(p.rom_id),
            Err(e) if e.kind() == io::ErrorKind::NotFound => FileKind::Missing,
            // A real file, or something we can't read: never overwrite it.
            Ok(None) | Err(_) => FileKind::Real,
        }
    }
}

/// The warning for a skipped game, if it needs one (multi-file games are
/// expected, so they don't). Shared by `apply` and the dry run.
pub fn skip_warning(action: &Action) -> Option<String> {
    let Action::Skip { reason, path, .. } = action else {
        return None;
    };
    match reason {
        SkipReason::NoM3u
        | SkipReason::UnknownArchive
        | SkipReason::NeedsUnpack
        | SkipReason::NoLaunchFile
        | SkipReason::UnknownSystem => None,
        SkipReason::NameCollision => Some(format!(
            "{path}: skipped (name collision), another RomM game has the same file name"
        )),
        SkipReason::BadName => Some(format!("{path:?}: skipped, not a plain file name")),
        SkipReason::DuplicateName => Some(format!(
            "{path}: skipped, two of its files have the same name"
        )),
    }
}

/// Carries out `actions`, one ES-DE system at a time: placeholder files, then
/// the state rows (one transaction), then `gamelist.xml`, then covers. A system
/// that fails, or whose `gamelist.xml` doesn't parse, is left as is, reported
/// in `failed_systems`, and doesn't stop the others.
///
/// Games moving between systems are vacated first, in a pass of their own: a
/// game whose old system can't be vacated isn't created in the new one, so its
/// state row keeps pointing at the old system and the next run retries the
/// whole move.
pub fn apply(
    actions: &[Action],
    paths: &EsdePaths,
    state: &mut State,
    romm: &Romm,
) -> Result<Summary> {
    let mut summary = Summary::default();
    let mut by_system: BTreeMap<&str, Vec<&Action>> = BTreeMap::new();
    for action in actions {
        let system = match action {
            Action::Skip { reason, .. } => {
                *summary.skipped.entry(*reason).or_default() += 1;
                summary.warnings.extend(skip_warning(action));
                continue;
            }
            Action::CreatePlaceholder { game }
            | Action::LinkLocal { game }
            | Action::UpdateMeta { game, .. }
            | Action::Relink { game, .. } => game.system.as_str(),
            Action::Vacate { row }
            | Action::RemoveManaged { row }
            | Action::MarkOrphaned { row } => row.system.as_str(),
        };
        by_system.entry(system).or_default().push(action);
    }

    // Each game's current Rom, for the exact cover extension of a vacated game.
    let roms: HashMap<u64, &Rom> = actions
        .iter()
        .filter_map(|a| match a {
            Action::CreatePlaceholder { game }
            | Action::LinkLocal { game }
            | Action::UpdateMeta { game, .. }
            | Action::Relink { game, .. } => Some((game.rom.id, &game.rom)),
            _ => None,
        })
        .collect();

    let mut run = |system: &str, actions: &[&Action], summary: &mut Summary| {
        let done = match apply_system(system, actions, paths, state, romm, &roms, summary) {
            Ok(done) => done,
            Err(e) => {
                summary
                    .warnings
                    .push(format!("{system}: not synced: {e:#}"));
                false
            }
        };
        if !done {
            summary.failed_systems.push(system.to_string());
        }
        done
    };

    // Pass 1: vacate the old systems of moved games.
    let mut stuck: HashSet<u64> = HashSet::new();
    for (system, actions) in &by_system {
        let vacates: Vec<&Action> = actions
            .iter()
            .copied()
            .filter(|a| matches!(a, Action::Vacate { .. }))
            .collect();
        if !vacates.is_empty() && !run(system, &vacates, &mut summary) {
            stuck.extend(vacates.iter().filter_map(|a| match a {
                Action::Vacate { row } => Some(row.rom_id),
                _ => None,
            }));
        }
    }

    // Pass 2: everything else, minus moves whose old system wasn't vacated.
    for (system, actions) in &by_system {
        if summary.failed_systems.iter().any(|f| f == system) {
            continue;
        }
        let mut rest = Vec::new();
        for action in actions {
            match action {
                Action::Vacate { .. } => {}
                Action::CreatePlaceholder { game } | Action::LinkLocal { game }
                    if stuck.contains(&game.rom.id) =>
                {
                    summary.warnings.push(format!(
                        "{system}/{}: not moved here yet, its old system failed",
                        game.name
                    ));
                }
                _ => rest.push(*action),
            }
        }
        if !rest.is_empty() {
            run(system, &rest, &mut summary);
        }
    }
    Ok(summary)
}

fn apply_system(
    system: &str,
    actions: &[&Action],
    paths: &EsdePaths,
    state: &mut State,
    romm: &Romm,
    roms: &HashMap<u64, &Rom>,
    summary: &mut Summary,
) -> Result<bool> {
    // Check the gamelist parses before touching anything for this system.
    let gl_path = paths.gamelist(system);
    let existing = match fs::read_to_string(&gl_path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", gl_path.display())),
    };
    if let Err(e) = gamelist::merge(existing.as_deref(), &[], &[]) {
        summary.warnings.push(format!(
            "{system}: skipped, {} does not parse ({e:#}); fix or remove it",
            gl_path.display()
        ));
        return Ok(false);
    }

    let dir = paths.system_dir(system);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

    // Counted into `summary` only once the state is committed.
    let mut n = Summary::default();
    let mut rows: Vec<GameRow> = Vec::new();
    let mut gone: Vec<u64> = Vec::new();
    let mut upserts: Vec<(String, GameMeta)> = Vec::new();
    let mut removals: Vec<String> = Vec::new();
    let mut covers: Vec<(String, &Rom)> = Vec::new();
    // Covers of placeholders we removed: (rom_id, rel path, exact extension if
    // the game is known). Deleted once the state is committed.
    let mut stale_covers: Vec<(u64, String, Option<String>)> = Vec::new();

    // Removals first, so a path freed in this run can be reused by a create.
    for action in actions {
        let (Action::RemoveManaged { row } | Action::Vacate { row }) = action else {
            continue;
        };
        // A linked game's file and entry are the user's: state only.
        if row.status != Status::LinkedLocal && remove_placeholder(&dir.join(&row.rel_path))? {
            removals.push(row.rel_path.clone());
            let ext = match action {
                Action::Vacate { .. } => roms.get(&row.rom_id).map(|r| cover_ext(r).to_string()),
                _ => None,
            };
            stale_covers.push((row.rom_id, row.rel_path.clone(), ext));
        }
        if let Action::RemoveManaged { .. } = action {
            gone.push(row.rom_id);
            n.removed += 1;
        }
    }

    for action in actions {
        match action {
            Action::RemoveManaged { .. } | Action::Vacate { .. } | Action::Skip { .. } => {}
            Action::CreatePlaceholder { game } => {
                let rel = &game.name;
                if write_placeholder(&dir.join(rel), &game.rom)? {
                    rows.push(new_row(game, Status::Remote));
                    upserts.push((rel.clone(), meta(&game.rom)));
                    covers.push((rel.clone(), &game.rom));
                    n.created += 1;
                } else {
                    rows.push(new_row(game, Status::LinkedLocal));
                    n.linked += 1;
                }
            }
            Action::LinkLocal { game } => {
                rows.push(new_row(game, Status::LinkedLocal));
                n.linked += 1;
            }
            Action::UpdateMeta { game, row } | Action::Relink { game, row, .. } => {
                let mut link_gone = false;
                if let Action::Relink {
                    old_id,
                    link_gone: lg,
                    ..
                } = action
                {
                    gone.push(*old_id);
                    link_gone = *lg;
                }
                let mut updated = GameRow {
                    rom_id: game.rom.id,
                    sha1: game.rom.sha1_hash.clone(),
                    size: game.rom.fs_size_bytes,
                    ..row.clone()
                };
                if row.status == Status::Orphaned {
                    // Back in RomM: ours again.
                    updated.status = Status::Local;
                }
                if row.status == Status::Remote || link_gone {
                    let target = &game.name;
                    updated.status = Status::Remote;
                    let written = write_placeholder(&dir.join(target), &game.rom)?;
                    // Renamed in RomM: the old placeholder, entry and cover
                    // go, whether the new name got a placeholder or a real
                    // file is already there.
                    if row.status == Status::Remote
                        && *target != row.rel_path
                        && remove_placeholder(&dir.join(&row.rel_path))?
                    {
                        removals.push(row.rel_path.clone());
                        if stem(&row.rel_path) != stem(target) {
                            let ext = Some(cover_ext(&game.rom).to_string());
                            stale_covers.push((row.rom_id, row.rel_path.clone(), ext));
                        }
                    }
                    if !written {
                        // The user put a real file there: it's theirs now.
                        updated.status = Status::LinkedLocal;
                    }
                    updated.rel_path = target.clone();
                    updated.layout = game.layout;
                }
                if matches!(updated.status, Status::Remote | Status::Local) {
                    upserts.push((updated.rel_path.clone(), meta(&game.rom)));
                    covers.push((updated.rel_path.clone(), &game.rom));
                }
                if matches!(action, Action::Relink { .. }) || updated != *row {
                    n.updated += 1;
                }
                rows.push(updated);
            }
            Action::MarkOrphaned { row } => {
                rows.push(GameRow {
                    status: Status::Orphaned,
                    ..row.clone()
                });
                n.orphaned += 1;
            }
        }
    }

    state.replace_all(&gone, &rows)?;
    // A cover is shared by games with the same stem (`Game.sfc`, `Game.smc`):
    // keep it while another game here still uses it.
    let now = state.all()?;
    for (id, rel, ext) in stale_covers {
        let shared = now
            .iter()
            .any(|r| r.rom_id != id && r.system == system && stem(&r.rel_path) == stem(&rel));
        if !shared {
            remove_covers(paths, system, &rel, ext.as_deref());
        }
    }
    summary.created += n.created;
    summary.linked += n.linked;
    summary.updated += n.updated;
    summary.removed += n.removed;
    summary.orphaned += n.orphaned;

    if !upserts.is_empty() || !removals.is_empty() {
        let xml = gamelist::merge(existing.as_deref(), &upserts, &removals)?;
        if existing.as_deref() != Some(xml.as_str()) {
            crate::fsutil::write_atomic(&gl_path, xml.as_bytes())?;
        }
    }

    for (rel, rom) in covers {
        if let Err(e) = fetch_cover(paths, system, &rel, rom, romm) {
            summary
                .warnings
                .push(format!("{system}/{rel}: cover not downloaded: {e:#}"));
        }
    }
    Ok(true)
}

/// Writes a placeholder for `rom`. `Ok(false)` means a real file is there.
fn write_placeholder(path: &Path, rom: &Rom) -> Result<bool> {
    let p = Placeholder {
        rom_id: rom.id,
        sha1: rom.sha1_hash.clone(),
        size: rom.fs_size_bytes,
    };
    match placeholder::write(path, &p) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("writing {}", path.display())),
    }
}

/// Deletes `path` only if it is one of our placeholders. `Ok(false)` means
/// a real file is there now (the user's): leave it and its gamelist entry.
fn remove_placeholder(path: &Path) -> Result<bool> {
    if placeholder::is_placeholder(path) {
        fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        return Ok(true);
    }
    Ok(!path.exists())
}

fn new_row(game: &RemoteGame, status: Status) -> GameRow {
    GameRow {
        rom_id: game.rom.id,
        system: game.system.clone(),
        rel_path: game.name.clone(),
        sha1: game.rom.sha1_hash.clone(),
        size: game.rom.fs_size_bytes,
        status,
        pinned: false,
        last_played: None,
        layout: game.layout,
        local_since: None,
    }
}

fn fetch_cover(paths: &EsdePaths, system: &str, rel: &str, rom: &Rom, romm: &Romm) -> Result<()> {
    // RomM sends "" (not null) for a game with no cover.
    let Some(url_path) = rom.path_cover_large.as_deref().filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let ext = cover_ext(rom);
    let dest = paths.cover(system, stem(rel), ext);
    if dest.exists() {
        return Ok(());
    }
    let bytes = romm.cover_bytes(url_path)?;
    let dir = dest.parent().context("cover path has no parent")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::Builder::new().prefix(".cover").tempfile_in(dir)?;
    io::Write::write_all(&mut tmp, &bytes)?;
    tmp.persist(&dest)?;
    Ok(())
}

/// The extension `fetch_cover` gives `rom`'s cover.
fn cover_ext(rom: &Rom) -> &str {
    let url_path = rom.path_cover_large.as_deref().unwrap_or_default();
    let file = url_path.split('?').next().unwrap_or(url_path);
    match file.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() && ext.len() <= 4 && !ext.contains('/') => ext,
        _ => "png",
    }
}

/// Deletes the cover we wrote for `rel`: the one with extension `ext`, or
/// with any extension we could have written when the game isn't known.
/// A missing cover is fine.
pub(crate) fn remove_covers(paths: &EsdePaths, system: &str, rel: &str, ext: Option<&str>) {
    let exts = match ext {
        Some(ext) => vec![ext],
        None => vec!["png", "jpg", "jpeg", "webp"],
    };
    for ext in exts {
        let _ = fs::remove_file(paths.cover(system, stem(rel), ext));
    }
}

/// The file name without its extension, as ES-DE names media files.
pub(crate) fn stem(rel: &str) -> &str {
    match rel.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => rel,
    }
}

fn meta(rom: &Rom) -> GameMeta {
    let md = rom.metadatum.clone().unwrap_or_default();
    let join = |v: &[String]| (!v.is_empty()).then(|| v.join(", "));
    GameMeta {
        name: rom
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| stem(&rom.fs_name).to_string()),
        desc: rom.summary.clone().filter(|s| !s.trim().is_empty()),
        release_date: md.first_release_date.map(esde_date),
        developer: join(&md.developers),
        publisher: join(&md.publishers),
        genre: join(&md.genres),
        players: md.player_count.filter(|p| !p.trim().is_empty()),
    }
}

/// Milliseconds since the epoch → ES-DE's `YYYYMMDDT000000`.
fn esde_date(ms: i64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T000000")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(esde_date(0), "19700101T000000");
        assert_eq!(esde_date(795_225_600_000), "19950315T000000");
        assert_eq!(esde_date(951_782_400_000), "20000229T000000");
        assert_eq!(esde_date(-86_400_000), "19691231T000000");
    }

    #[test]
    fn stems() {
        assert_eq!(stem("Chrono Trigger (USA).sfc"), "Chrono Trigger (USA)");
        assert_eq!(stem("noext"), "noext");
        assert_eq!(stem(".hidden"), ".hidden");
    }
}
