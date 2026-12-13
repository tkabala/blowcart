//! The download cache: which games to evict to make room (spec §6), and how.

use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use crate::config::gib;
use crate::esde::gamelist;
use crate::esde::paths::EsdePaths;
use crate::fsutil;
use crate::manifest;
use crate::placeholder::{self, Placeholder};
use crate::state::{GameRow, State, Status};
use crate::swap::STAGE_STAMP;
use crate::sync::apply::remove_covers;

/// A download that doesn't fit, even after evicting everything we may.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortfall {
    pub needed: u64,
    pub free: u64,
    pub min_free: u64,
}

impl fmt::Display for Shortfall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "not enough free space: need {}, {} free, keeping {} free",
            gib(self.needed),
            gib(self.free),
            gib(self.min_free)
        )
    }
}

impl std::error::Error for Shortfall {}

/// Candidates in eviction order, oldest first: `local` games, then (when
/// asked) `orphaned` ones; within each, by last played or else download time,
/// never-touched first.
fn candidates(rows: &[GameRow], protect: Option<u64>, include_orphaned: bool) -> Vec<&GameRow> {
    let evictable = |r: &GameRow| match r.status {
        Status::Local => true,
        Status::Orphaned => include_orphaned,
        _ => false,
    };
    let mut c: Vec<&GameRow> = rows
        .iter()
        .filter(|r| !r.pinned && Some(r.rom_id) != protect && evictable(r))
        .collect();
    c.sort_by_key(|r| order_key(r));
    c
}

/// Takes games from `cands` until `free + freed >= goal`. The second value is
/// whether the goal was reached; if not, every candidate is taken.
fn take_until(cands: &[&GameRow], free: u64, goal: u128) -> (Vec<u64>, bool, u128) {
    let mut have = free as u128;
    let mut picked = vec![];
    for r in cands {
        if have >= goal {
            break;
        }
        have += r.size as u128;
        picked.push(r.rom_id);
    }
    (picked, have >= goal, have)
}

/// The games `blowcart cache` lists, in eviction order: `local` then
/// `orphaned`, pinned ones included.
pub fn listing(rows: &[GameRow]) -> Vec<&GameRow> {
    let mut l: Vec<&GameRow> = rows
        .iter()
        .filter(|r| matches!(r.status, Status::Local | Status::Orphaned))
        .collect();
    l.sort_by_key(|r| order_key(r));
    l
}

fn order_key(r: &GameRow) -> (bool, Option<i64>, u64) {
    (
        r.status == Status::Orphaned,
        r.last_played.or(r.local_since),
        r.rom_id,
    )
}

/// The game `arg` names: a RomM id when it is all digits, else a path (a
/// folder game's inner file counts). A relative path is tried from the
/// current directory, then from the ROM directory.
pub fn resolve(state: &State, paths: &EsdePaths, arg: &str) -> Result<GameRow> {
    let found = if !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_digit()) {
        match arg.parse() {
            Ok(id) => state.by_rom_id(id)?,
            Err(_) => None,
        }
    } else {
        let p = Path::new(arg);
        let mut tries = vec![std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())];
        if p.is_relative() {
            tries.push(paths.roms_dir.join(p));
        }
        tries
            .iter()
            .find_map(|p| crate::launch::row_for_path(state, paths, p))
    };
    found.ok_or_else(|| anyhow!("no blowcart game at {arg}"))
}

/// `YYYY-MM-DD` in UTC for unix seconds.
pub fn utc_date(secs: i64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Picks the games to evict so a download of `needed` bytes leaves `min_free`
/// free. Callers pass rows without the games whose lock is held. The floor
/// only drives eviction: when it is out of reach but the download fits, every
/// candidate is returned; `Err` only when it doesn't fit at all.
pub fn plan_eviction(
    rows: &[GameRow],
    needed: u64,
    free: u64,
    min_free: u64,
    protect: Option<u64>,
    include_orphaned: bool,
) -> Result<Vec<u64>, Shortfall> {
    let cands = candidates(rows, protect, include_orphaned);
    let goal = needed as u128 + min_free as u128;
    let (picked, _, have) = take_until(&cands, free, goal);
    if have >= needed as u128 {
        Ok(picked)
    } else {
        Err(Shortfall {
            needed,
            free,
            min_free,
        })
    }
}

/// Best effort for `cache trim`: evicts toward `min_free`, orphaned games
/// after local ones. When the floor is out of reach it takes every candidate
/// and says how short it fell.
pub fn trim_plan(rows: &[GameRow], free: u64, min_free: u64) -> (Vec<u64>, Option<Shortfall>) {
    let cands = candidates(rows, None, true);
    let (picked, reached, _) = take_until(&cands, free, min_free as u128);
    let shortfall = (!reached).then_some(Shortfall {
        needed: 0,
        free,
        min_free,
    });
    (picked, shortfall)
}

/// Why the downloaded folder game `row` can't be evicted: deleting the
/// folder would take files blowcart didn't put there (a `.sbi`, a patch, a
/// save), or there is no manifest to tell them apart. `None` for a game that
/// is a single file, or a folder holding only what its manifest lists (and
/// the stage stamp).
pub fn eviction_blocker(paths: &EsdePaths, state: &State, row: &GameRow) -> Option<String> {
    let dir = paths.system_dir(&row.system).join(&row.rel_path);
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let m = match manifest::read(&state.manifest_path(row.rom_id)) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return Some("it has no manifest, so blowcart can't tell its files from yours".into());
        }
        Err(e) => return Some(format!("its manifest is unreadable ({e:#})")),
    };
    let listed: Vec<&str> = m.files.iter().map(|e| e.path.as_str()).collect();
    let mut extra = Vec::new();
    unlisted(&dir, "", &listed, &mut extra);
    if extra.is_empty() {
        return None;
    }
    Some(format!(
        "it holds files blowcart didn't download: {}",
        extra.join(", ")
    ))
}

/// Collects into `out` what in `dir` (at `prefix` in the game folder) the
/// manifest doesn't list: files not listed, anything not a plain file or
/// folder, folders holding nothing listed.
fn unlisted(dir: &Path, prefix: &str, listed: &[&str], out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else {
        out.push(format!("{prefix}(unreadable)"));
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let rel = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if prefix.is_empty() && rel == STAGE_STAMP {
            continue;
        }
        match entry.file_type() {
            Ok(t) if t.is_dir() => {
                let sub = format!("{rel}/");
                if listed.iter().any(|p| p.starts_with(&sub)) {
                    unlisted(&entry.path(), &sub, listed, out);
                } else {
                    out.push(sub);
                }
            }
            Ok(t) if t.is_file() && listed.contains(&rel.as_str()) => {}
            _ => out.push(rel),
        }
    }
}

/// The rows whose system folder is on the filesystem `target` (`fs_of`
/// gives a system's): evicting a game elsewhere frees nothing where the
/// download goes, e.g. with one system folder on an SD card.
pub fn on_filesystem(
    rows: Vec<GameRow>,
    fs_of: &dyn Fn(&str) -> Option<u64>,
    target: Option<u64>,
) -> Vec<GameRow> {
    rows.into_iter()
        .filter(|r| fs_of(&r.system) == target)
        .collect()
}

/// One filesystem's part of `cache trim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrimGroup {
    /// A system whose folder is on this filesystem (the first in order).
    pub system: String,
    pub free: u64,
    /// The games to evict here, as `trim_plan` picks them.
    pub ids: Vec<u64>,
    pub shortfall: Option<Shortfall>,
}

/// `trim_plan` for each filesystem the games' system folders are on
/// (`fs_of` gives a system's; `free_of` the free space on a system's
/// folder): each filesystem is trimmed toward `min_free` on its own.
pub fn trim_plan_by_fs(
    rows: &[GameRow],
    min_free: u64,
    fs_of: &dyn Fn(&str) -> Option<u64>,
    free_of: &dyn Fn(&str) -> u64,
) -> Vec<TrimGroup> {
    let mut groups: Vec<(Option<u64>, Vec<GameRow>)> = Vec::new();
    for r in rows {
        let key = fs_of(&r.system);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, g)) => g.push(r.clone()),
            None => groups.push((key, vec![r.clone()])),
        }
    }
    groups
        .into_iter()
        .map(|(_, g)| {
            let system = g[0].system.clone();
            let free = free_of(&system);
            let (ids, shortfall) = trim_plan(&g, free, min_free);
            TrimGroup {
                system,
                free,
                ids,
                shortfall,
            }
        })
        .collect()
}

/// Turns a downloaded game back into its placeholder (spec §6). The gamelist
/// entry is left alone, so favorites and play counts survive.
pub fn evict_local(paths: &EsdePaths, state: &mut State, row: &GameRow) -> Result<()> {
    if row.status != Status::Local {
        bail!("{} is not a downloaded game", row.rel_path);
    }
    let Some(_lock) = fsutil::try_game_lock(paths, row.rom_id)
        .with_context(|| format!("locking game {}", row.rom_id))?
    else {
        bail!("{} is in use", row.rel_path);
    };
    if let Some(why) = eviction_blocker(paths, state, row) {
        bail!("{}: not evicted: {why}", row.rel_path);
    }
    let path = paths.system_dir(&row.system).join(&row.rel_path);
    if !placeholder::is_placeholder(&path) {
        delete_game(&path)?;
    }
    let ph = Placeholder {
        rom_id: row.rom_id,
        sha1: row.sha1.clone(),
        size: row.size,
    };
    placeholder::write(&path, &ph)
        .with_context(|| format!("writing the placeholder {}", path.display()))?;
    state.set_remote(row.rom_id)?;
    remove_manifest(state, row.rom_id)
}

/// Deletes a game gone from RomM: its files, our gamelist entry, covers,
/// manifest and row. The caller guarantees ES-DE isn't running.
pub fn evict_orphaned(paths: &EsdePaths, state: &mut State, row: &GameRow) -> Result<()> {
    if row.status != Status::Orphaned {
        bail!("{} is not an orphaned game", row.rel_path);
    }
    let Some(_lock) = fsutil::try_game_lock(paths, row.rom_id)
        .with_context(|| format!("locking game {}", row.rom_id))?
    else {
        bail!("{} is in use", row.rel_path);
    };
    if let Some(why) = eviction_blocker(paths, state, row) {
        bail!("{}: not evicted: {why}", row.rel_path);
    }
    // Prepare the gamelist first: one we can't parse leaves the game whole.
    let list = paths.gamelist(&row.system);
    let merged = match fs::read_to_string(&list) {
        Ok(text) => Some(
            gamelist::merge(Some(&text), &[], std::slice::from_ref(&row.rel_path))
                .with_context(|| format!("{}", list.display()))?,
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", list.display())),
    };
    delete_game(&paths.system_dir(&row.system).join(&row.rel_path))?;
    if let Some(merged) = merged {
        fsutil::write_atomic(&list, merged.as_bytes())?;
    }
    remove_covers(paths, &row.system, &row.rel_path, None);
    remove_manifest(state, row.rom_id)?;
    state.remove(row.rom_id)
}

/// Removes a file, or a folder with everything in it. Already gone is fine.
fn delete_game(path: &Path) -> Result<()> {
    let gone = match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match gone {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("deleting {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn remove_manifest(state: &State, rom_id: u64) -> Result<()> {
    let m = state.manifest_path(rom_id);
    match fs::remove_file(&m) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("deleting {}", m.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Layout;

    fn row(id: u64, status: Status, size: u64, played: Option<i64>, since: Option<i64>) -> GameRow {
        GameRow {
            rom_id: id,
            system: "snes".into(),
            rel_path: format!("{id}.sfc"),
            sha1: None,
            size,
            status,
            pinned: false,
            last_played: played,
            layout: Layout::File,
            local_since: since,
        }
    }

    fn local(id: u64, size: u64, played: Option<i64>, since: Option<i64>) -> GameRow {
        row(id, Status::Local, size, played, since)
    }

    #[test]
    fn order_last_played_then_local_since() {
        let rows = [
            local(1, 10, Some(9), Some(1)),
            local(2, 10, Some(5), Some(1)),
            local(3, 10, None, Some(3)),
        ];
        assert_eq!(
            plan_eviction(&rows, 30, 0, 0, None, false).unwrap(),
            [3, 2, 1]
        );
    }

    #[test]
    fn stops_at_floor() {
        let rows = [local(1, 10, Some(1), None), local(2, 10, Some(2), None)];
        // free 0, need 5, floor 10: one game gets 10 >= 15? no; two: 20 >= 15.
        assert_eq!(plan_eviction(&rows, 5, 0, 10, None, false).unwrap(), [1, 2]);
        // floor 5: one game is 10 >= 10.
        assert_eq!(plan_eviction(&rows, 5, 0, 5, None, false).unwrap(), [1]);
    }

    #[test]
    fn already_enough_is_empty() {
        let rows = [local(1, 10, Some(1), None)];
        assert!(
            plan_eviction(&rows, 5, 20, 15, None, false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn protects() {
        let mut pinned = local(1, 10, Some(1), None);
        pinned.pinned = true;
        let rows = [
            pinned,
            local(2, 10, Some(2), None),
            row(3, Status::Downloading, 10, None, None),
            row(4, Status::Remote, 10, None, None),
            local(5, 10, Some(3), None),
        ];
        assert_eq!(plan_eviction(&rows, 10, 0, 0, Some(2), false).unwrap(), [5]);
    }

    #[test]
    fn never_evicts_linked() {
        let rows = [row(1, Status::LinkedLocal, 100, None, None)];
        assert!(plan_eviction(&rows, 10, 0, 0, None, true).is_err());
        assert!(plan_eviction(&rows, 10, 0, 0, None, false).is_err());
    }

    #[test]
    fn floor_out_of_reach_but_fits_evicts_all() {
        let rows = [local(1, 10, Some(1), None), local(2, 10, Some(2), None)];
        // need 15, free 5: fits after both (25 >= 15) but the floor of 100 is out of reach.
        assert_eq!(
            plan_eviction(&rows, 15, 5, 100, None, false).unwrap(),
            [1, 2]
        );
    }

    #[test]
    fn not_enough_is_err_and_empty() {
        let rows = [local(1, 10, Some(1), None)];
        let err = plan_eviction(&rows, 50, 5, 7, None, false).unwrap_err();
        assert_eq!(
            err,
            Shortfall {
                needed: 50,
                free: 5,
                min_free: 7
            }
        );
        assert!(err.to_string().starts_with("not enough free space: need "));
    }

    #[test]
    fn orphaned_only_when_included_and_last() {
        let rows = [
            row(1, Status::Orphaned, 10, None, Some(0)),
            local(2, 10, Some(100), None),
        ];
        assert_eq!(plan_eviction(&rows, 10, 0, 0, None, false).unwrap(), [2]);
        assert_eq!(plan_eviction(&rows, 20, 0, 0, None, true).unwrap(), [2, 1]);
    }

    #[test]
    fn trim_best_effort() {
        let rows = [
            local(1, 10, Some(1), None),
            row(2, Status::Orphaned, 10, None, None),
        ];
        let (ids, short) = trim_plan(&rows, 0, 100);
        assert_eq!(ids, [1, 2]);
        assert_eq!(
            short,
            Some(Shortfall {
                needed: 0,
                free: 0,
                min_free: 100
            })
        );
        let (ids, short) = trim_plan(&rows, 0, 10);
        assert_eq!(ids, [1]);
        assert_eq!(short, None);
    }

    #[test]
    fn blocker_compares_folder_with_manifest() {
        let t = tempfile::tempdir().unwrap();
        let paths = EsdePaths {
            esde_dir: t.path().join("ES-DE"),
            roms_dir: t.path().join("roms"),
            media_dir: t.path().join("media"),
        };
        let state = State::open(&t.path().join("data/state.db")).unwrap();
        let mut g = row(7, Status::Local, 10, None, None);
        g.system = "psx".into();
        g.rel_path = "Game.m3u".into();
        let dir = paths.system_dir("psx").join("Game.m3u");
        fs::create_dir_all(dir.join("disc 2")).unwrap();
        fs::write(dir.join("Game.m3u"), "x").unwrap();
        fs::write(dir.join("disc 2/b.bin"), "b").unwrap();
        let why = eviction_blocker(&paths, &state, &g).unwrap();
        assert!(why.contains("no manifest"), "{why}");

        let m = manifest::of_dir(&dir).unwrap();
        manifest::write(&state.manifest_path(7), &m).unwrap();
        fs::write(dir.join(STAGE_STAMP), "- 10\n").unwrap();
        assert_eq!(eviction_blocker(&paths, &state, &g), None);

        fs::create_dir_all(dir.join("saves")).unwrap();
        fs::write(dir.join("disc 2/b.sbi"), "mine").unwrap();
        let why = eviction_blocker(&paths, &state, &g).unwrap();
        assert!(why.ends_with(": disc 2/b.sbi, saves/"), "{why}");

        // A single-file game is never blocked.
        g.rel_path = "Other.bin".into();
        assert_eq!(eviction_blocker(&paths, &state, &g), None);
    }

    fn on(id: u64, system: &str, played: i64) -> GameRow {
        let mut r = local(id, 10, Some(played), None);
        r.system = system.into();
        r
    }

    /// psx on an SD card (device 2), the rest on the internal drive (1).
    fn sd_card(system: &str) -> Option<u64> {
        Some(if system == "psx" { 2 } else { 1 })
    }

    #[test]
    fn eviction_candidates_on_other_filesystems_are_dropped() {
        let rows = vec![on(1, "psx", 1), on(2, "snes", 2), on(3, "psx", 3)];
        let psx = on_filesystem(rows.clone(), &sd_card, Some(2));
        let ids: Vec<u64> = psx.iter().map(|r| r.rom_id).collect();
        assert_eq!(ids, [1, 3]);
        // A psx launch needing 15 bytes evicts the two psx games, not snes's
        // older-played one.
        assert_eq!(plan_eviction(&psx, 15, 0, 0, None, false).unwrap(), [1, 3]);
        let snes = on_filesystem(rows, &sd_card, Some(1));
        assert_eq!(snes.len(), 1);
        assert!(plan_eviction(&snes, 15, 0, 0, None, false).is_err());
    }

    #[test]
    fn trim_each_filesystem_toward_its_own_floor() {
        let rows = [
            on(1, "psx", 1),
            on(2, "snes", 2),
            on(3, "psx", 3),
            on(4, "gba", 4),
        ];
        // The SD card has 5 free, the internal drive 100; floor 15.
        let free_of = |s: &str| if s == "psx" { 5 } else { 100 };
        let groups = trim_plan_by_fs(&rows, 15, &sd_card, &free_of);
        assert_eq!(
            groups,
            [
                TrimGroup {
                    system: "psx".into(),
                    free: 5,
                    ids: vec![1],
                    shortfall: None,
                },
                TrimGroup {
                    system: "snes".into(),
                    free: 100,
                    ids: vec![],
                    shortfall: None,
                },
            ]
        );
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_796_083_200 + 86_399), "2026-12-01");
        assert_eq!(utc_date(951_782_400), "2000-02-29");
    }
}
