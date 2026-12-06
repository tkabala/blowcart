use std::collections::{HashMap, HashSet};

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
    },
    RemoveManaged {
        row: GameRow,
    },
    MarkOrphaned {
        row: GameRow,
    },
    Skip {
        rom_id: u64,
        reason: SkipReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SkipReason {
    MultiFile,
    NameCollision,
    Unmapped,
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

/// Decides what to do for each remote game (in input order), then for each
/// state row no remote game claimed.
///
/// 1. Multi-file (or a folder holding one file) → skip until M3.
/// 2. `(system, fs_name)` already taken in this run → skip (name collision).
/// 3. Known `rom_id` → update.
/// 4. A row at the same path under another id that RomM no longer has → relink
///    (RomM re-added the game under a new id).
/// 5. Otherwise by what's on disk: a real file → link; nothing, or a
///    placeholder with no row (an interrupted run) → create.
pub fn plan(remote: &[RemoteGame], state: &[GameRow], fs: &dyn Fs) -> Vec<Action> {
    let by_id: HashMap<u64, &GameRow> = state.iter().map(|r| (r.rom_id, r)).collect();
    let by_path: HashMap<(&str, &str), &GameRow> = state
        .iter()
        .map(|r| ((r.system.as_str(), r.rel_path.as_str()), r))
        .collect();
    let remote_ids: HashSet<u64> = remote.iter().map(|g| g.rom.id).collect();

    let mut actions = Vec::new();
    let mut claimed: HashSet<(&str, &str)> = HashSet::new();
    let mut kept: HashSet<u64> = HashSet::new();

    for game in remote {
        let rom = &game.rom;
        let skip = |reason| Action::Skip {
            rom_id: rom.id,
            reason,
        };
        if rom.has_multiple_files || rom.has_nested_single_file {
            actions.push(skip(SkipReason::MultiFile));
            continue;
        }
        let key = (game.system.as_str(), rom.fs_name.as_str());
        if !claimed.insert(key) {
            actions.push(skip(SkipReason::NameCollision));
            continue;
        }
        if let Some(row) = by_id.get(&rom.id) {
            kept.insert(rom.id);
            actions.push(Action::UpdateMeta {
                game: game.clone(),
                row: (*row).clone(),
            });
        } else if let Some(row) = by_path.get(&key) {
            if remote_ids.contains(&row.rom_id) {
                // The path belongs to another game RomM still has.
                actions.push(skip(SkipReason::NameCollision));
            } else {
                kept.insert(row.rom_id);
                actions.push(Action::Relink {
                    old_id: row.rom_id,
                    game: game.clone(),
                    row: (*row).clone(),
                });
            }
        } else {
            actions.push(match fs.kind(key.0, key.1) {
                FileKind::Real => Action::LinkLocal { game: game.clone() },
                FileKind::Missing | FileKind::Placeholder(_) => {
                    Action::CreatePlaceholder { game: game.clone() }
                }
            });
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
