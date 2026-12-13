use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};

use anyhow::Result;

use crate::esde::systems::Exts;
use crate::layout::{self, Chosen};
use crate::romm::{Rom, RomFile};
use crate::state::{GameRow, Layout, Status};

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteGame {
    pub rom: Rom,
    /// ES-DE system name.
    pub system: String,
    pub layout: Layout,
    /// The game's entry in the system folder (`fs_name` when skipped).
    pub name: String,
    /// Why the game can't be put in ES-DE.
    pub skip: Option<SkipReason>,
}

impl RemoteGame {
    /// A single file named `fs_name`.
    pub fn plain(rom: Rom, system: String) -> RemoteGame {
        let name = rom.fs_name.clone();
        RemoteGame {
            rom,
            system,
            layout: Layout::File,
            name,
            skip: None,
        }
    }
}

/// Gives each game its layout and ES-DE name. The game's file list is asked
/// for (`files`) only when the choice needs it and the game is new or changed:
/// a row in the same system with RomM's hash and size and a layout other than
/// `file` is reused.
/// A system missing from `exts` makes the choice without an extension list.
/// A failed `files` call fails the whole resolve.
pub fn resolve(
    roms: Vec<(Rom, String)>,
    rows: &[GameRow],
    exts: &HashMap<String, Exts>,
    files: &mut dyn FnMut(u64) -> Result<Vec<RomFile>>,
) -> Result<Vec<RemoteGame>> {
    let by_id: HashMap<u64, &GameRow> = rows.iter().map(|r| (r.rom_id, r)).collect();
    let mut out = Vec::with_capacity(roms.len());
    for (rom, system) in roms {
        let ex = exts.get(&system);
        let reuse = by_id.get(&rom.id).filter(|r| {
            r.system == system
                && r.sha1 == rom.sha1_hash
                && r.size == rom.fs_size_bytes
                && r.layout != Layout::File
        });
        let chosen = if !layout::needs_files(&rom, ex) {
            layout::choose(&rom, None, ex)
        } else if let Some(row) = reuse {
            Ok(Chosen {
                layout: row.layout,
                name: row.rel_path.clone(),
            })
        } else {
            let list = files(rom.id)?;
            layout::choose(&rom, Some(&list), ex)
        };
        let mut game = RemoteGame::plain(rom, system);
        match chosen {
            Ok(c) => {
                game.layout = c.layout;
                game.name = c.name;
            }
            Err(reason) => game.skip = Some(reason),
        }
        out.push(game);
    }
    Ok(out)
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
        /// `system/name`, for the warning.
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
                    || (row.status == Status::Remote
                        && (row.rel_path != game.name || row.layout != game.layout))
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
    /// Two of a multi-file game's files have the same name (ignoring case),
    /// e.g. `Disc 1/Track 01.bin` and `Disc 2/Track 01.bin`: one folder
    /// can't hold both.
    DuplicateName,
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
/// 1. A game `resolve` skipped (`game.skip`) → skip. A skipped game we
///    already know keeps its row untouched. Paths below are `game.name`.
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
        path: format!("{}/{}", game.system, game.name),
        reason,
    };

    for game in remote {
        let rom = &game.rom;
        if let Some(reason) = game.skip {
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
                system: row.system.clone(),
                ..game.clone()
            };
            actions.push(Action::UpdateMeta { game, row });
            continue;
        }

        let target = (game.system.clone(), game.name.clone());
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
        let target = (game.system.clone(), game.name.clone());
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

    fn rom(id: u64, fs_name: &str) -> Rom {
        Rom {
            id,
            platform_id: 1,
            fs_name: fs_name.into(),
            name: None,
            summary: None,
            sha1_hash: None,
            fs_size_bytes: 1,
            has_multiple_files: false,
            has_nested_single_file: false,
            path_cover_large: None,
            metadatum: None,
        }
    }

    struct NoFiles;

    impl Fs for NoFiles {
        fn kind(&self, _: &str, _: &str) -> FileKind {
            FileKind::Missing
        }
    }

    #[test]
    fn reuse_needs_the_same_system() {
        let m3u: Exts = [".cue".to_string(), ".m3u".to_string()].into();
        let exts: HashMap<String, Exts> =
            [("psx".to_string(), m3u.clone()), ("ps2".to_string(), m3u)].into();
        let multi = Rom {
            has_multiple_files: true,
            ..rom(1, "Game")
        };
        let row = GameRow {
            rom_id: 1,
            system: "psx".into(),
            rel_path: "Game.m3u".into(),
            sha1: None,
            size: 1,
            status: Status::Remote,
            pinned: false,
            last_played: None,
            layout: Layout::M3uDir,
            local_since: None,
        };
        let disc = RomFile {
            id: 9,
            file_name: "Game.cue".into(),
            file_size_bytes: 1,
            sha1_hash: None,
            archive_members: None,
        };
        let mut calls = 0;
        let mut files = |_| {
            calls += 1;
            Ok(vec![disc.clone()])
        };
        let rows = std::slice::from_ref(&row);
        let same = vec![(multi.clone(), "psx".to_string())];
        let g = resolve(same, rows, &exts, &mut files).unwrap();
        assert_eq!(
            (g[0].layout, g[0].name.as_str()),
            (Layout::M3uDir, "Game.m3u")
        );
        let moved = vec![(multi, "ps2".to_string())];
        let g = resolve(moved, rows, &exts, &mut files).unwrap();
        assert_eq!((g[0].layout, g[0].skip), (Layout::M3uDir, None));
        assert_eq!(calls, 1);
    }

    #[test]
    fn collision_on_layout_name() {
        let file = RemoteGame::plain(rom(1, "Game.m3u"), "psx".into());
        let multi = RemoteGame {
            layout: Layout::M3uDir,
            name: "Game.m3u".into(),
            ..RemoteGame::plain(
                Rom {
                    has_multiple_files: true,
                    ..rom(2, "Game")
                },
                "psx".into(),
            )
        };
        let a = plan(&[file.clone(), multi], &[], &NoFiles);
        assert_eq!(
            a,
            [
                Action::CreatePlaceholder { game: file },
                Action::Skip {
                    rom_id: 2,
                    path: "psx/Game.m3u".into(),
                    reason: SkipReason::NameCollision
                },
            ]
        );
    }
}
