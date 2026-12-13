use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};

use crate::romm::Rom;
use crate::state::{GameRow, Status};

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteGame {
    pub rom: Rom,
    /// ES-DE system name.
    pub system: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    CreatePlaceholder {
        game: RemoteGame,
    },
    LinkLocal {
        game: RemoteGame,
    },
    UpdateMeta {
        game: RemoteGame,
        row: GameRow,
    },
    Relink {
        old_id: u64,
        game: RemoteGame,
        row: GameRow,
        /// The old row is a linked file that is gone: write a placeholder
        /// (status Remote) in this run instead of settling one run late.
        link_gone: bool,
    },
    /// The game moved to another ES-DE system: remove our placeholder and
    /// entry from the old one. The state row is left for the action in the
    /// new system, which replaces it (same `rom_id`).
    Vacate {
        row: GameRow,
    },
    RemoveManaged {
        row: GameRow,
    },
    MarkOrphaned {
        row: GameRow,
    },
    Skip {
        rom_id: u64,
        /// `system/fs_name`, for the warning.
        path: String,
        reason: SkipReason,
    },
}

impl Action {
    /// Whether carrying this out changes what we know about a game already
    /// in `state` (what `Summary::updated` counts). Disk-dependent cases
    /// (a placeholder replaced by the user's file) are only known to `apply`.
    pub fn changes_known_game(&self) -> bool {
        match self {
            Action::Relink { .. } => true,
            Action::UpdateMeta { game, row } => {
                row.sha1 != game.rom.sha1_hash
                    || row.size != game.rom.fs_size_bytes
                    || (row.status == Status::Remote && row.rel_path != game.rom.fs_name)
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SkipReason {
    NameCollision,
    /// RomM's file name isn't a single plain path component.
    BadName,
    /// Multi-file game, but the system has no `.m3u`.
    NoM3u,
    /// A zip RomM hasn't listed the members of.
    UnknownArchive,
    /// A 7z/rar the system can't read, and we don't unpack.
    NeedsUnpack,
    /// Nothing in the game to launch.
    NoLaunchFile,
    /// The system's extension list couldn't be read.
    UnknownSystem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Missing,
    Placeholder(u64),
    Real,
}

pub trait Fs {
    fn kind(&self, system: &str, rel: &str) -> FileKind;
}

/// A file name we can safely put in a system directory: one normal path
/// component, no separators, no NUL, at most 255 bytes.
pub fn safe_name(name: &str) -> bool {
    // 255 bytes: the longest file name ext4, btrfs and exFAT allow.
    if name.is_empty() || name.len() > 255 || name.contains(['/', '\0']) {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// Decides what to do for each remote game, then for each state row no
/// remote game claimed.
///
/// 1. Multi-file (or a folder holding one file) → skip until M3. A file name
///    that isn't a plain name → skip. A skipped game we already know keeps
///    its row untouched.
/// 2. Every state row owns its current path. Games we already know are planned
///    first, so a path already ours never goes to a newcomer, whatever order
///    RomM lists games in.
/// 3. Known `rom_id`:
///    - downloaded (local, downloading, orphaned) → update in place, in the
///      row's system: the file stays where it is;
///    - the ES-DE system changed → vacate the old system, then create or
///      link in the new one;
///    - linked to the user's file and that file is gone → placeholder again;
///    - otherwise → update (a rename moves the placeholder).
///
///    A target path owned by another game → skip, and keep the row as is.
/// 4. New game on a path owned by a row whose game RomM no longer has →
///    relink (RomM re-added the game under a new id). Owned by a game RomM
///    still has, or by a newcomer earlier in the list → skip.
/// 5. Otherwise by what's on disk: a real file → link; nothing, or a
///    placeholder with no row (an interrupted run) → create.
pub fn plan(remote: &[RemoteGame], state: &[GameRow], fs: &dyn Fs) -> Vec<Action> {
    let by_id: HashMap<u64, &GameRow> = state.iter().map(|r| (r.rom_id, r)).collect();
    let remote_ids: HashSet<u64> = remote.iter().map(|g| g.rom.id).collect();
    // Path → the rom_id that owns it in this run.
    let mut owner: HashMap<(String, String), u64> = state
        .iter()
        .map(|r| ((r.system.clone(), r.rel_path.clone()), r.rom_id))
        .collect();

    let mut actions = Vec::new();
    let mut kept: HashSet<u64> = HashSet::new();
    let mut new_games = Vec::new();

    let skip = |game: &RemoteGame, reason| Action::Skip {
        rom_id: game.rom.id,
        path: format!("{}/{}", game.system, game.rom.fs_name),
        reason,
    };

    for game in remote {
        let rom = &game.rom;
        let reason = if rom.has_multiple_files || rom.has_nested_single_file {
            Some(SkipReason::NoM3u)
        } else if !safe_name(&rom.fs_name) {
            Some(SkipReason::BadName)
        } else {
            None
        };
        if let Some(reason) = reason {
            // RomM still has it: a known game keeps its row as it is.
            if by_id.contains_key(&rom.id) {
                kept.insert(rom.id);
            }
            actions.push(skip(game, reason));
            continue;
        }
        let Some(row) = by_id.get(&rom.id) else {
            new_games.push(game);
            continue;
        };
        kept.insert(rom.id);
        let row = (*row).clone();

        if matches!(
            row.status,
            Status::Local | Status::Downloading | Status::Orphaned
        ) {
            let game = RemoteGame {
                rom: rom.clone(),
                system: row.system.clone(),
            };
            actions.push(Action::UpdateMeta { game, row });
            continue;
        }

        let target = (game.system.clone(), rom.fs_name.clone());
        if owner.get(&target).is_some_and(|id| *id != rom.id) {
            actions.push(skip(game, SkipReason::NameCollision));
            continue;
        }
        owner.insert(target.clone(), rom.id);

        let moved = row.system != game.system;
        let link_gone = row.status == Status::LinkedLocal
            && fs.kind(&row.system, &row.rel_path) != FileKind::Real;
        if moved || link_gone {
            if moved {
                actions.push(Action::Vacate { row });
            }
            actions.push(by_disk(game, fs.kind(&target.0, &target.1)));
        } else {
            actions.push(Action::UpdateMeta {
                game: game.clone(),
                row,
            });
        }
    }

    for game in new_games {
        let rom = &game.rom;
        let target = (game.system.clone(), rom.fs_name.clone());
        match owner.get(&target).copied() {
            None => {
                owner.insert(target.clone(), rom.id);
                actions.push(by_disk(game, fs.kind(&target.0, &target.1)));
            }
            Some(old_id) if !remote_ids.contains(&old_id) && !kept.contains(&old_id) => {
                let row = by_id[&old_id];
                let link_gone = row.status == Status::LinkedLocal
                    && fs.kind(&row.system, &row.rel_path) != FileKind::Real;
                kept.insert(old_id);
                owner.insert(target, rom.id);
                actions.push(Action::Relink {
                    old_id,
                    game: game.clone(),
                    row: row.clone(),
                    link_gone,
                });
            }
            Some(_) => actions.push(skip(game, SkipReason::NameCollision)),
        }
    }

    for row in state.iter().filter(|r| !kept.contains(&r.rom_id)) {
        match row.status {
            Status::Remote | Status::Downloading | Status::LinkedLocal => {
                actions.push(Action::RemoveManaged { row: row.clone() })
            }
            Status::Local => actions.push(Action::MarkOrphaned { row: row.clone() }),
            Status::Orphaned => {}
        }
    }
    actions
}

/// Libraries smaller than this, and systems with fewer games, are never
/// guarded: emptying them is ordinary.
const GUARD_MIN_GAMES: usize = 20;

/// Why `actions` look like RomM answered with a broken or partial library
/// rather than real removals: more than half of all known games, or every
/// game of a system, would go. `None` when the removals look ordinary.
pub fn removal_guard(actions: &[Action], state: &[GameRow]) -> Option<String> {
    // Orphaned rows are never removed: leave them out of both counts.
    let state: Vec<&GameRow> = state
        .iter()
        .filter(|r| r.status != Status::Orphaned)
        .collect();
    let mut known: HashMap<&str, usize> = HashMap::new();
    for row in &state {
        *known.entry(row.system.as_str()).or_default() += 1;
    }
    let mut going: HashMap<&str, usize> = HashMap::new();
    for action in actions {
        if let Action::RemoveManaged { row } | Action::MarkOrphaned { row } = action {
            *going.entry(row.system.as_str()).or_default() += 1;
        }
    }
    let total: usize = going.values().sum();
    if state.len() >= GUARD_MIN_GAMES && total * 2 > state.len() {
        return Some(format!("{total} of {} games would be removed", state.len()));
    }
    let mut emptied: Vec<_> = going
        .iter()
        .filter(|(sys, n)| **n >= GUARD_MIN_GAMES && known.get(*sys) == Some(*n))
        .collect();
    emptied.sort();
    let (sys, n) = emptied.first()?;
    Some(format!("all {n} games in {sys} would be removed"))
}

/// Create or link a game whose path is free, by what's on disk.
fn by_disk(game: &RemoteGame, kind: FileKind) -> Action {
    match kind {
        FileKind::Real => Action::LinkLocal { game: game.clone() },
        FileKind::Missing | FileKind::Placeholder(_) => {
            Action::CreatePlaceholder { game: game.clone() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        for ok in [
            "A.sfc",
            "Pokémon & Friends (Japan).sfc",
            "..x",
            "a b",
            ".hidden",
        ] {
            assert!(safe_name(ok), "{ok:?}");
        }
        for bad in ["", ".", "..", "../x", "a/b", "/x", "x/", "a\0b"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
        // Longer than a file name may be (255 bytes on Linux filesystems).
        assert!(safe_name(&"a".repeat(255)));
        assert!(!safe_name(&"é".repeat(128)));
    }
}
