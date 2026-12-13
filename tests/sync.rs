use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use blowcart::config::{BaseUrl, EsdeOverrides};
use blowcart::esde::paths::discover;
use blowcart::esde::systems;
use blowcart::romm::{Rom, Romm};
use blowcart::state::{GameRow, Layout, State, Status};
use blowcart::sync::{
    Action, FileKind, Fs, RealFs, RemoteGame, SkipReason, apply, plan, removal_guard, resolve,
};

// ---- plan ----------------------------------------------------------------

#[derive(Default)]
struct FakeFs(HashMap<(String, String), FileKind>);

impl FakeFs {
    fn with(mut self, rel: &str, k: FileKind) -> Self {
        self.0.insert(("snes".into(), rel.into()), k);
        self
    }
}

impl Fs for FakeFs {
    fn kind(&self, system: &str, rel: &str) -> FileKind {
        *self
            .0
            .get(&(system.into(), rel.into()))
            .unwrap_or(&FileKind::Missing)
    }
}

fn rom(id: u64, fs_name: &str) -> Rom {
    Rom {
        id,
        platform_id: 2,
        fs_name: fs_name.into(),
        name: Some(fs_name.trim_end_matches(".sfc").into()),
        summary: None,
        sha1_hash: Some(format!("sha{id}")),
        fs_size_bytes: 1024,
        has_multiple_files: false,
        has_nested_single_file: false,
        path_cover_large: None,
        metadatum: None,
    }
}

fn game(id: u64, fs_name: &str) -> RemoteGame {
    RemoteGame::plain(rom(id, fs_name), "snes".into())
}

fn row(id: u64, rel: &str, status: Status) -> GameRow {
    GameRow {
        rom_id: id,
        system: "snes".into(),
        rel_path: rel.into(),
        sha1: Some(format!("sha{id}")),
        size: 1024,
        status,
        pinned: false,
        last_played: None,
        layout: Layout::File,
        local_since: None,
    }
}

#[test]
fn new_game_creates_placeholder() {
    let a = plan(&[game(1, "A.sfc")], &[], &FakeFs::default());
    assert_eq!(
        a,
        [Action::CreatePlaceholder {
            game: game(1, "A.sfc")
        }]
    );
}

#[test]
fn real_file_is_linked_not_overwritten() {
    let fs = FakeFs::default().with("A.sfc", FileKind::Real);
    let a = plan(&[game(1, "A.sfc")], &[], &fs);
    assert_eq!(
        a,
        [Action::LinkLocal {
            game: game(1, "A.sfc")
        }]
    );
}

#[test]
fn resolved_skips_are_planned_as_skips() {
    let mut g = game(1, "Multi");
    g.skip = Some(SkipReason::NoM3u);
    let mut n = game(2, "Nested");
    n.skip = Some(SkipReason::NoM3u);
    let a = plan(&[g, n], &[], &FakeFs::default());
    assert_eq!(
        a,
        [
            Action::Skip {
                rom_id: 1,
                path: "snes/Multi".into(),
                reason: SkipReason::NoM3u
            },
            Action::Skip {
                rom_id: 2,
                path: "snes/Nested".into(),
                reason: SkipReason::NoM3u
            },
        ]
    );
}

#[test]
fn name_collision_second_skipped() {
    let a = plan(
        &[game(1, "A.sfc"), game(2, "A.sfc")],
        &[],
        &FakeFs::default(),
    );
    assert_eq!(
        a,
        [
            Action::CreatePlaceholder {
                game: game(1, "A.sfc")
            },
            Action::Skip {
                rom_id: 2,
                path: "snes/A.sfc".into(),
                reason: SkipReason::NameCollision
            },
        ]
    );
}

#[test]
fn known_game_updates_meta() {
    let r = row(1, "A.sfc", Status::Remote);
    let fs = FakeFs::default().with("A.sfc", FileKind::Placeholder(1));
    let a = plan(&[game(1, "A.sfc")], std::slice::from_ref(&r), &fs);
    assert_eq!(
        a,
        [Action::UpdateMeta {
            game: game(1, "A.sfc"),
            row: r
        }]
    );
}

#[test]
fn relink_on_changed_id() {
    // RomM re-added the game under a new id; same path, same hash.
    let old = GameRow {
        sha1: Some("sha9".into()),
        ..row(1, "A.sfc", Status::Remote)
    };
    let fs = FakeFs::default().with("A.sfc", FileKind::Placeholder(1));
    let a = plan(&[game(9, "A.sfc")], std::slice::from_ref(&old), &fs);
    assert_eq!(
        a,
        [Action::Relink {
            old_id: 1,
            game: game(9, "A.sfc"),
            row: old,
            link_gone: false
        }]
    );
}

#[test]
fn relink_onto_a_gone_linked_file_says_so() {
    let old = row(1, "A.sfc", Status::LinkedLocal);
    let a = plan(
        &[game(9, "A.sfc")],
        std::slice::from_ref(&old),
        &FakeFs::default(),
    );
    assert_eq!(
        a,
        [Action::Relink {
            old_id: 1,
            game: game(9, "A.sfc"),
            row: old,
            link_gone: true
        }]
    );
}

#[test]
fn gone_placeholder_removed() {
    let r = row(1, "A.sfc", Status::Remote);
    let a = plan(&[], std::slice::from_ref(&r), &FakeFs::default());
    assert_eq!(a, [Action::RemoveManaged { row: r }]);
}

#[test]
fn gone_linked_local_removed_from_state_only() {
    let r = row(1, "A.sfc", Status::LinkedLocal);
    let a = plan(&[], std::slice::from_ref(&r), &FakeFs::default());
    assert_eq!(a, [Action::RemoveManaged { row: r }]);
}

#[test]
fn gone_downloaded_orphaned() {
    let r = row(1, "A.sfc", Status::Local);
    let a = plan(&[], std::slice::from_ref(&r), &FakeFs::default());
    assert_eq!(a, [Action::MarkOrphaned { row: r }]);
    // Already orphaned: nothing more to do.
    let o = row(1, "A.sfc", Status::Orphaned);
    assert_eq!(plan(&[], &[o], &FakeFs::default()), []);
}

#[test]
fn interrupted_run_recreates() {
    let fs = FakeFs::default().with("A.sfc", FileKind::Placeholder(7));
    let a = plan(&[game(7, "A.sfc")], &[], &fs);
    assert_eq!(
        a,
        [Action::CreatePlaceholder {
            game: game(7, "A.sfc")
        }]
    );
}

fn in_system(mut g: RemoteGame, system: &str) -> RemoteGame {
    g.system = system.into();
    g
}

fn skip(id: u64, path: &str, reason: SkipReason) -> Action {
    Action::Skip {
        rom_id: id,
        path: path.into(),
        reason,
    }
}

#[test]
fn system_change_moves_placeholder() {
    // The platform now maps to another ES-DE system.
    let r = row(1, "A.md", Status::Remote);
    let fs = FakeFs::default().with("A.md", FileKind::Placeholder(1));
    let g = in_system(game(1, "A.md"), "megadrive");
    let a = plan(std::slice::from_ref(&g), std::slice::from_ref(&r), &fs);
    assert_eq!(
        a,
        [
            Action::Vacate { row: r },
            Action::CreatePlaceholder { game: g }
        ]
    );
}

#[test]
fn system_change_of_linked_game_links_in_new_system() {
    let r = row(1, "A.md", Status::LinkedLocal);
    let mut fs = FakeFs::default().with("A.md", FileKind::Real);
    fs.0.insert(("megadrive".into(), "A.md".into()), FileKind::Real);
    let g = in_system(game(1, "A.md"), "megadrive");
    let a = plan(std::slice::from_ref(&g), std::slice::from_ref(&r), &fs);
    assert_eq!(
        a,
        [Action::Vacate { row: r }, Action::LinkLocal { game: g }]
    );
}

#[test]
fn system_change_keeps_downloaded_game_where_its_file_is() {
    let r = row(1, "A.md", Status::Local);
    let fs = FakeFs::default().with("A.md", FileKind::Real);
    let a = plan(
        &[in_system(game(1, "A.md"), "megadrive")],
        std::slice::from_ref(&r),
        &fs,
    );
    assert_eq!(
        a,
        [Action::UpdateMeta {
            game: game(1, "A.md"),
            row: r
        }]
    );
}

#[test]
fn known_game_keeps_its_path_whatever_the_order() {
    for status in [Status::Local, Status::Remote] {
        let r = row(1, "A.sfc", status);
        let fs = FakeFs::default().with(
            "A.sfc",
            match status {
                Status::Local => FileKind::Real,
                _ => FileKind::Placeholder(1),
            },
        );
        // A new game with the same name comes first in RomM's list.
        let a = plan(
            &[game(2, "A.sfc"), game(1, "A.sfc")],
            std::slice::from_ref(&r),
            &fs,
        );
        assert_eq!(
            a,
            [
                Action::UpdateMeta {
                    game: game(1, "A.sfc"),
                    row: r
                },
                skip(2, "snes/A.sfc", SkipReason::NameCollision),
            ],
            "{status:?}"
        );
    }
}

#[test]
fn rename_onto_a_taken_path_is_skipped_and_kept() {
    // RomM renamed game 1 to the name game 2 still holds.
    let r1 = row(1, "A.sfc", Status::Remote);
    let r2 = row(2, "B.sfc", Status::Remote);
    let fs = FakeFs::default()
        .with("A.sfc", FileKind::Placeholder(1))
        .with("B.sfc", FileKind::Placeholder(2));
    let a = plan(
        &[game(1, "B.sfc"), game(2, "B.sfc")],
        &[r1, r2.clone()],
        &fs,
    );
    assert_eq!(
        a,
        [
            skip(1, "snes/B.sfc", SkipReason::NameCollision),
            Action::UpdateMeta {
                game: game(2, "B.sfc"),
                row: r2
            },
        ]
    );
}

#[test]
fn unsafe_names_are_skipped() {
    let names = [
        "../x.sfc",
        "sub/x.sfc",
        "/x.sfc",
        "",
        ".",
        "..",
        "x/",
        "a\0b",
    ];
    let roms: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (rom(i as u64 + 1, n), "snes".to_string()))
        .collect();
    let remote = resolve(roms, &[], &HashMap::new(), &mut |_| unreachable!()).unwrap();
    let a = plan(&remote, &[], &FakeFs::default());
    assert_eq!(a.len(), names.len());
    for action in &a {
        assert!(
            matches!(
                action,
                Action::Skip {
                    reason: SkipReason::BadName,
                    ..
                }
            ),
            "{action:?}"
        );
    }
}

#[test]
fn linked_game_whose_file_is_gone_becomes_a_placeholder() {
    let r = row(1, "A.sfc", Status::LinkedLocal);
    let a = plan(&[game(1, "A.sfc")], &[r], &FakeFs::default());
    assert_eq!(
        a,
        [Action::CreatePlaceholder {
            game: game(1, "A.sfc")
        }]
    );
}

fn rows(system: &str, n: u64, first_id: u64) -> Vec<GameRow> {
    (0..n)
        .map(|i| GameRow {
            system: system.into(),
            ..row(first_id + i, &format!("G{i}.sfc"), Status::Remote)
        })
        .collect()
}

#[test]
fn removal_guard_stops_mass_removal() {
    // 30 snes + 30 gb games; RomM returns nothing.
    let mut state = rows("snes", 30, 1);
    state.extend(rows("gb", 30, 100));
    let a = plan(&[], &state, &FakeFs::default());
    let msg = removal_guard(&a, &state).expect("should refuse");
    assert!(msg.contains("60 of 60"), "{msg}");
}

#[test]
fn removal_guard_stops_a_whole_system_vanishing() {
    // gb (30) vanishes while 300 snes games stay: under half overall.
    let mut state = rows("snes", 300, 1);
    state.extend(rows("gb", 30, 1000));
    let remote: Vec<RemoteGame> = state[..300]
        .iter()
        .map(|r| game(r.rom_id, &r.rel_path))
        .collect();
    let a = plan(&remote, &state, &FakeFs::default());
    let msg = removal_guard(&a, &state).expect("should refuse");
    assert!(msg.contains("all 30 games in gb"), "{msg}");
}

#[test]
fn removal_guard_allows_normal_churn() {
    let state = rows("snes", 30, 1);
    // Five games gone, a small library emptied: both fine.
    let remote: Vec<RemoteGame> = state[..25]
        .iter()
        .map(|r| game(r.rom_id, &r.rel_path))
        .collect();
    assert_eq!(
        removal_guard(&plan(&remote, &state, &FakeFs::default()), &state),
        None
    );
    let small = rows("gb", 5, 100);
    assert_eq!(
        removal_guard(&plan(&[], &small, &FakeFs::default()), &small),
        None
    );
}

#[test]
fn skipped_known_game_keeps_its_row() {
    let r = row(1, "A.sfc", Status::Local);
    let mut g = game(1, "A.sfc");
    g.skip = Some(SkipReason::NoLaunchFile);
    let mut bad = game(2, "../B.sfc");
    bad.skip = Some(SkipReason::BadName);
    let r2 = row(2, "B.sfc", Status::Remote);
    let a = plan(&[g, bad], &[r, r2], &FakeFs::default());
    assert!(a.iter().all(|x| matches!(x, Action::Skip { .. })), "{a:?}");
}

#[test]
fn removal_guard_ignores_orphaned_rows() {
    let mut state = rows("snes", 30, 1);
    state.extend(rows("gb", 30, 100));
    state.push(GameRow {
        system: "gb".into(),
        ..row(999, "Old.gb", Status::Orphaned)
    });
    // gb vanishes from RomM; its orphan can't be removed and mustn't hide that.
    let remote: Vec<RemoteGame> = state[..30]
        .iter()
        .map(|r| game(r.rom_id, &r.rel_path))
        .collect();
    let a = plan(&remote, &state, &FakeFs::default());
    let msg = removal_guard(&a, &state).expect("should refuse");
    assert!(msg.contains("all 30 games in gb"), "{msg}");
}

// ---- apply, end to end ---------------------------------------------------

/// Every file under `dir` (following symlinks) with its contents.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.insert(
                    p.strip_prefix(base).unwrap().display().to_string(),
                    fs::read(&p).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

struct Env {
    home: tempfile::TempDir,
    _sd: tempfile::TempDir,
    server: mockito::ServerGuard,
}

/// A tempdir home whose `Emulation/roms` is a symlink to an "SD card" dir,
/// and a mock RomM serving the Task 7 fixtures.
fn env() -> Env {
    let home = tempfile::tempdir().unwrap();
    let sd = tempfile::tempdir().unwrap();
    fs::create_dir_all(sd.path().join("snes")).unwrap();
    fs::create_dir_all(home.path().join("Emulation")).unwrap();
    std::os::unix::fs::symlink(sd.path(), home.path().join("Emulation/roms")).unwrap();

    let mut server = mockito::Server::new();
    server
        .mock("GET", "/api/roms")
        .match_query(mockito::Matcher::UrlEncoded("offset".into(), "0".into()))
        .with_body(include_str!("fixtures/romm/roms_page1.json"))
        .create();
    server
        .mock("GET", "/api/roms")
        .match_query(mockito::Matcher::UrlEncoded("offset".into(), "2".into()))
        .with_body(include_str!("fixtures/romm/roms_page2.json"))
        .create();
    // ES-DE's built-in systems as the custom file: the extension lists.
    let custom = home.path().join("ES-DE/custom_systems");
    fs::create_dir_all(&custom).unwrap();
    fs::write(
        custom.join("es_systems.xml"),
        include_str!("fixtures/esde/es_systems_builtin_linux.xml"),
    )
    .unwrap();
    server
        .mock("GET", "/assets/romm/resources/roms/2/101/cover/big.png")
        .match_query(mockito::Matcher::Any)
        .with_body(b"PNGDATA")
        .create();
    Env {
        home,
        _sd: sd,
        server,
    }
}

fn romm(e: &Env) -> Romm {
    Romm::new(BaseUrl::parse(&e.server.url()).unwrap(), Some("t".into()))
        .unwrap()
        .with_page_size(2)
}

/// A game detail with `files` (ids 9001, 9002, ...); the first file gets
/// `members` as its archive members.
fn detail_body(files: &[&str], members: Option<&[&str]>) -> String {
    let files: Vec<serde_json::Value> = files
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let members = (i == 0).then_some(members).flatten().map(|m| {
                m.iter()
                    .map(|n| serde_json::json!({"name": n, "size": 10, "sha1_hash": null}))
                    .collect::<Vec<_>>()
            });
            serde_json::json!({
                "id": 9001 + i as u64,
                "file_name": name,
                "file_size_bytes": 10,
                "sha1_hash": null,
                "archive_members": members,
            })
        })
        .collect();
    serde_json::json!({ "files": files }).to_string()
}

/// `roms` in `system`, resolved against the temp ES-DE's extension lists,
/// the state and RomM's game details, as `sync` does.
fn resolve_as(e: &Env, roms: Vec<Rom>, system: &str) -> Vec<RemoteGame> {
    let paths = discover(e.home.path(), &EsdeOverrides::default()).unwrap();
    let rows = State::open(&e.home.path().join("state.db"))
        .unwrap()
        .all()
        .unwrap();
    let ov = EsdeOverrides::default();
    let (exts, _) = systems::extensions(&paths, e.home.path(), &ov, &[system.to_string()]);
    let romm = romm(e);
    let roms = roms.into_iter().map(|r| (r, system.to_string())).collect();
    resolve(roms, &rows, &exts, &mut |id| romm.rom_files(id)).unwrap()
}

/// The fixture's games, as if their platform mapped to `system`.
fn remote_as(e: &Env, system: &str) -> Vec<RemoteGame> {
    resolve_as(e, romm(e).roms(2).unwrap(), system)
}

fn sync_with(e: &Env, remote: &[RemoteGame]) -> blowcart::sync::Summary {
    let paths = discover(e.home.path(), &EsdeOverrides::default()).unwrap();
    let mut state = State::open(&e.home.path().join("state.db")).unwrap();
    let rows = state.all().unwrap();
    let actions = plan(remote, &rows, &RealFs { paths: &paths });
    apply(&actions, &paths, &mut state, &romm(e)).unwrap()
}

fn sync_once(e: &Env) -> blowcart::sync::Summary {
    sync_with(e, &remote_as(e, "snes"))
}

#[test]
fn sync_twice_settles() {
    let e = env();
    let first = sync_once(&e);
    assert_eq!(
        (first.created, first.linked, first.updated, first.removed),
        (2, 0, 0, 0)
    );
    assert_eq!(first.skipped.get(&SkipReason::NoM3u), Some(&1));
    assert!(first.warnings.is_empty(), "{:?}", first.warnings);

    let roms = e.home.path().join("Emulation/roms/snes");
    let ph = blowcart::placeholder::read(&roms.join("Chrono Trigger (USA).sfc"))
        .unwrap()
        .unwrap();
    assert_eq!(ph.rom_id, 101);
    assert!(blowcart::placeholder::is_placeholder(
        &roms.join("Pokémon & Friends (Japan).sfc")
    ));
    assert!(!roms.join("Multi Game (USA)").exists());

    let gl = fs::read_to_string(e.home.path().join("ES-DE/gamelists/snes/gamelist.xml")).unwrap();
    assert!(
        gl.contains("<path>./Chrono Trigger (USA).sfc</path>"),
        "{gl}"
    );
    assert!(
        gl.contains("<name>Pokémon &amp; Friends &lt;Test&gt;</name>"),
        "{gl}"
    );
    assert!(
        gl.contains("<releasedate>19950315T000000</releasedate>"),
        "{gl}"
    );
    assert!(gl.contains("<developer>Square</developer>"), "{gl}");
    let cover = e
        .home
        .path()
        .join("ES-DE/downloaded_media/snes/covers/Chrono Trigger (USA).png");
    assert_eq!(fs::read(cover).unwrap(), b"PNGDATA");

    let state = State::open(&e.home.path().join("state.db")).unwrap();
    let r = state.by_rom_id(101).unwrap().unwrap();
    assert_eq!(
        (r.system.as_str(), r.rel_path.as_str(), r.status),
        ("snes", "Chrono Trigger (USA).sfc", Status::Remote)
    );
    drop(state);

    let before = tree(e.home.path());
    let second = sync_once(&e);
    assert_eq!(
        (
            second.created,
            second.linked,
            second.updated,
            second.removed,
            second.orphaned
        ),
        (0, 0, 0, 0, 0)
    );
    assert!(second.warnings.is_empty(), "{:?}", second.warnings);
    let mut after = tree(e.home.path());
    // SQLite may touch its own files; compare everything else.
    after.retain(|k, _| !k.starts_with("state.db"));
    let mut before = before;
    before.retain(|k, _| !k.starts_with("state.db"));
    assert_eq!(before, after);
}

#[test]
fn real_local_file_is_linked_and_untouched() {
    let e = env();
    let roms = e.home.path().join("Emulation/roms/snes");
    fs::write(roms.join("Chrono Trigger (USA).sfc"), b"my own dump").unwrap();
    let gl_path = e.home.path().join("ES-DE/gamelists/snes/gamelist.xml");
    fs::create_dir_all(gl_path.parent().unwrap()).unwrap();
    let user_gl = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Chrono Trigger (USA).sfc</path>\n\t\t<name>My scrape</name>\n\t\t<favorite>true</favorite>\n\t</game>\n</gameList>\n";
    fs::write(&gl_path, user_gl).unwrap();

    let s = sync_once(&e);

    assert_eq!((s.created, s.linked), (1, 1));
    assert_eq!(
        fs::read(roms.join("Chrono Trigger (USA).sfc")).unwrap(),
        b"my own dump"
    );
    let gl = fs::read_to_string(&gl_path).unwrap();
    assert!(gl.contains("<name>My scrape</name>"), "{gl}");
    assert!(!gl.contains("<name>Chrono Trigger</name>"), "{gl}");
    let state = State::open(&e.home.path().join("state.db")).unwrap();
    assert_eq!(
        state.by_rom_id(101).unwrap().unwrap().status,
        Status::LinkedLocal
    );
}

#[test]
fn unparsable_gamelist_skips_system_untouched() {
    let e = env();
    let gl_path = e.home.path().join("ES-DE/gamelists/snes/gamelist.xml");
    fs::create_dir_all(gl_path.parent().unwrap()).unwrap();
    fs::write(&gl_path, "<gameList><game>").unwrap();

    let s = sync_once(&e);

    assert_eq!(s.created, 0);
    assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    assert_eq!(fs::read_to_string(&gl_path).unwrap(), "<gameList><game>");
    assert!(
        fs::read_dir(e.home.path().join("Emulation/roms/snes"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn changed_game_counts_as_updated() {
    let e = env();
    sync_once(&e);
    // Pretend RomM changed Chrono Trigger's size since the last sync.
    let mut state = State::open(&e.home.path().join("state.db")).unwrap();
    let mut r = state.by_rom_id(101).unwrap().unwrap();
    r.size += 1;
    state.upsert_all(&[r]).unwrap();
    drop(state);

    let second = sync_once(&e);
    assert_eq!(second.updated, 1);
    let state = State::open(&e.home.path().join("state.db")).unwrap();
    assert_eq!(state.by_rom_id(101).unwrap().unwrap().size, 4194304);
}

#[test]
fn system_change_moves_game_end_to_end() {
    let e = env();
    sync_once(&e);
    let moved = remote_as(&e, "sfc");
    let s = sync_with(&e, &moved);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);

    let h = e.home.path();
    assert!(
        !h.join("Emulation/roms/snes/Chrono Trigger (USA).sfc")
            .exists()
    );
    assert!(blowcart::placeholder::is_placeholder(
        &h.join("Emulation/roms/sfc/Chrono Trigger (USA).sfc")
    ));
    let old_gl = fs::read_to_string(h.join("ES-DE/gamelists/snes/gamelist.xml")).unwrap();
    assert!(!old_gl.contains("Chrono Trigger"), "{old_gl}");
    let new_gl = fs::read_to_string(h.join("ES-DE/gamelists/sfc/gamelist.xml")).unwrap();
    assert!(
        new_gl.contains("<path>./Chrono Trigger (USA).sfc</path>"),
        "{new_gl}"
    );
    let state = State::open(&h.join("state.db")).unwrap();
    assert_eq!(state.by_rom_id(101).unwrap().unwrap().system, "sfc");
    drop(state);

    let again = sync_with(&e, &moved);
    assert_eq!(
        (again.created, again.linked, again.updated, again.removed),
        (0, 0, 0, 0)
    );
}

#[test]
fn a_failing_system_does_not_stop_the_others() {
    let e = env();
    // Something that isn't a directory where "aaa"'s ROM folder should go.
    fs::write(e.home.path().join("Emulation/roms/aaa"), b"x").unwrap();
    let mut remote: Vec<RemoteGame> = remote_as(&e, "aaa")
        .into_iter()
        .map(|mut g| {
            g.rom.id += 1000;
            g
        })
        .collect();
    remote.extend(remote_as(&e, "snes"));

    let s = sync_with(&e, &remote);

    assert_eq!(s.created, 2, "{s:?}");
    assert!(
        s.warnings.iter().any(|w| w.starts_with("aaa: not synced")),
        "{:?}",
        s.warnings
    );
    assert!(
        e.home
            .path()
            .join("Emulation/roms/snes/Chrono Trigger (USA).sfc")
            .exists()
    );
}

#[test]
fn removed_game_keeps_entry_when_the_user_replaced_the_placeholder() {
    let e = env();
    sync_once(&e);
    let h = e.home.path();
    let rom = h.join("Emulation/roms/snes/Chrono Trigger (USA).sfc");
    fs::write(&rom, b"my own dump").unwrap();

    let s = sync_with(&e, &[]);

    assert_eq!(s.removed, 2);
    assert_eq!(fs::read(&rom).unwrap(), b"my own dump");
    let gl = fs::read_to_string(h.join("ES-DE/gamelists/snes/gamelist.xml")).unwrap();
    assert!(
        gl.contains("<path>./Chrono Trigger (USA).sfc</path>"),
        "{gl}"
    );
    assert!(!gl.contains("Pokémon"), "{gl}");
}

#[test]
fn name_collision_is_warned_by_name() {
    let e = env();
    let mut remote = remote_as(&e, "snes");
    let mut twin = remote[0].clone();
    twin.rom.id = 999;
    remote.push(twin);
    let s = sync_with(&e, &remote);
    assert!(
        s.warnings
            .iter()
            .any(|w| w.contains("snes/Chrono Trigger (USA).sfc") && w.contains("same file name")),
        "{:?}",
        s.warnings
    );
}

#[test]
fn failed_vacate_keeps_the_game_in_its_old_system_until_it_works() {
    let e = env();
    sync_once(&e);
    let h = e.home.path();
    let old_gl = h.join("ES-DE/gamelists/snes/gamelist.xml");
    let good = fs::read_to_string(&old_gl).unwrap();
    fs::write(&old_gl, "<gameList><game>").unwrap();

    // The platform now maps to "zzz", but snes can't be vacated.
    let moved = remote_as(&e, "zzz");
    let s = sync_with(&e, &moved);
    assert!(s.failed_systems.contains(&"snes".to_string()), "{s:?}");
    assert_eq!(s.created, 0, "{s:?}");
    assert!(
        !h.join("Emulation/roms/zzz/Chrono Trigger (USA).sfc")
            .exists()
    );
    let state = State::open(&h.join("state.db")).unwrap();
    assert_eq!(state.by_rom_id(101).unwrap().unwrap().system, "snes");
    drop(state);

    // Fixed: the next run completes the move.
    fs::write(&old_gl, good).unwrap();
    let s = sync_with(&e, &moved);
    assert!(s.failed_systems.is_empty(), "{s:?}");
    assert!(
        !h.join("Emulation/roms/snes/Chrono Trigger (USA).sfc")
            .exists()
    );
    assert!(
        !fs::read_to_string(&old_gl)
            .unwrap()
            .contains("Chrono Trigger")
    );
    assert!(blowcart::placeholder::is_placeholder(
        &h.join("Emulation/roms/zzz/Chrono Trigger (USA).sfc")
    ));
}

#[test]
fn failed_system_is_reported_and_not_counted() {
    let e = env();
    let dir = e.home.path().join("Emulation/roms/snes");
    fs::remove_dir(&dir).unwrap();
    fs::write(&dir, b"x").unwrap();
    let s = sync_once(&e);
    assert_eq!(s.failed_systems, ["snes"]);
    assert_eq!((s.created, s.linked), (0, 0), "{s:?}");
}

#[test]
fn orphaned_game_back_in_romm_is_local_again() {
    let e = env();
    sync_once(&e);
    let h = e.home.path();
    // As if Chrono Trigger had been downloaded, then left RomM.
    let rom = h.join("Emulation/roms/snes/Chrono Trigger (USA).sfc");
    fs::write(&rom, b"downloaded").unwrap();
    let mut state = State::open(&h.join("state.db")).unwrap();
    let mut r = state.by_rom_id(101).unwrap().unwrap();
    r.status = Status::Orphaned;
    state.upsert_all(&[r]).unwrap();
    drop(state);

    sync_once(&e);
    let state = State::open(&h.join("state.db")).unwrap();
    assert_eq!(state.by_rom_id(101).unwrap().unwrap().status, Status::Local);
}

// ---- covers and one-run settling -------------------------------------------

const CT: &str = "Chrono Trigger (USA)";

fn cover_of(e: &Env, system: &str, stem: &str) -> std::path::PathBuf {
    discover(e.home.path(), &EsdeOverrides::default())
        .unwrap()
        .cover(system, stem, "png")
}

#[test]
fn removed_game_loses_its_cover() {
    let e = env();
    sync_once(&e);
    let cover = cover_of(&e, "snes", CT);
    assert!(cover.exists());

    sync_with(&e, &[]);

    let h = e.home.path();
    assert!(!h.join(format!("Emulation/roms/snes/{CT}.sfc")).exists());
    let gl = fs::read_to_string(h.join("ES-DE/gamelists/snes/gamelist.xml")).unwrap();
    assert!(!gl.contains("Chrono Trigger"), "{gl}");
    assert!(!cover.exists());
}

#[test]
fn vacated_and_renamed_games_move_their_cover() {
    let e = env();
    sync_once(&e);
    let old = cover_of(&e, "snes", CT);
    assert!(old.exists());

    // A system move.
    sync_with(&e, &remote_as(&e, "sfc"));
    assert!(!old.exists());
    let moved = cover_of(&e, "sfc", CT);
    assert!(moved.exists());

    // A rename in RomM.
    let mut renamed = remote_as(&e, "sfc");
    renamed[0].rom.fs_name = "Chrono Trigger (Renamed).sfc".into();
    renamed[0].name = renamed[0].rom.fs_name.clone();
    sync_with(&e, &renamed);
    assert!(!moved.exists());
    assert!(cover_of(&e, "sfc", "Chrono Trigger (Renamed)").exists());
}

#[test]
fn linked_and_local_covers_are_kept() {
    // LinkedLocal, removed from RomM.
    let e = env();
    let rom = e.home.path().join(format!("Emulation/roms/snes/{CT}.sfc"));
    fs::write(&rom, b"mine").unwrap();
    sync_once(&e);
    let cover = cover_of(&e, "snes", CT);
    fs::create_dir_all(cover.parent().unwrap()).unwrap();
    fs::write(&cover, b"my cover").unwrap();
    sync_with(&e, &[]);
    assert_eq!(fs::read(&cover).unwrap(), b"my cover");

    // Local, orphaned.
    let e = env();
    sync_once(&e);
    let mut state = State::open(&e.home.path().join("state.db")).unwrap();
    state.set_status(101, Status::Local).unwrap();
    drop(state);
    let cover = cover_of(&e, "snes", CT);
    assert!(cover.exists());
    sync_with(&e, &[]);
    assert!(cover.exists());
}

#[test]
fn rename_onto_real_file_removes_old_placeholder() {
    let e = env();
    sync_once(&e);
    let h = e.home.path();
    let snes = h.join("Emulation/roms/snes");
    fs::write(snes.join("B.sfc"), b"real").unwrap();
    let mut remote = remote_as(&e, "snes");
    remote[0].rom.fs_name = "B.sfc".into();
    remote[0].name = remote[0].rom.fs_name.clone();

    sync_with(&e, &remote);

    assert!(!snes.join(format!("{CT}.sfc")).exists());
    assert_eq!(fs::read(snes.join("B.sfc")).unwrap(), b"real");
    let gl = fs::read_to_string(h.join("ES-DE/gamelists/snes/gamelist.xml")).unwrap();
    assert!(!gl.contains(&format!("./{CT}.sfc")), "{gl}");
    let row = State::open(&h.join("state.db"))
        .unwrap()
        .by_rom_id(101)
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.status, row.rel_path.as_str()),
        (Status::LinkedLocal, "B.sfc")
    );
}

#[test]
fn relink_onto_gone_linked_file_creates_placeholder() {
    let e = env();
    let h = e.home.path();
    let mut state = State::open(&h.join("state.db")).unwrap();
    state.upsert(&row(1, "A.sfc", Status::LinkedLocal)).unwrap();
    drop(state);
    let mut remote = remote_as(&e, "snes");
    remote.truncate(1);
    remote[0].rom.id = 2;
    remote[0].rom.fs_name = "A.sfc".into();
    remote[0].name = remote[0].rom.fs_name.clone();

    sync_with(&e, &remote);

    let p = h.join("Emulation/roms/snes/A.sfc");
    assert_eq!(blowcart::placeholder::read(&p).unwrap().unwrap().rom_id, 2);
    let state = State::open(&h.join("state.db")).unwrap();
    assert!(state.by_rom_id(1).unwrap().is_none());
    assert_eq!(state.by_rom_id(2).unwrap().unwrap().status, Status::Remote);
}

#[test]
fn a_cover_shared_by_two_games_survives_one_leaving() {
    let e = env();
    sync_once(&e);
    let cover = cover_of(&e, "snes", CT);
    // Another game with the same stem and the same cover.
    let mut remote = remote_as(&e, "snes");
    let mut twin = remote[0].clone();
    twin.rom.id = 500;
    twin.rom.fs_name = format!("{CT}.smc");
    twin.name = twin.rom.fs_name.clone();
    remote.push(twin);
    sync_with(&e, &remote);
    assert!(cover.exists());

    // The first leaves RomM, the second stays.
    sync_with(&e, &remote[2..]);
    assert!(
        !e.home
            .path()
            .join(format!("Emulation/roms/snes/{CT}.sfc"))
            .exists()
    );
    assert!(cover.exists());

    // Renaming the survivor to another stem moves its cover.
    let mut renamed = remote[2..].to_vec();
    renamed[1].rom.fs_name = "Other.smc".into();
    renamed[1].name = renamed[1].rom.fs_name.clone();
    sync_with(&e, &renamed);
    assert!(!cover.exists());
    assert!(cover_of(&e, "snes", "Other").exists());
}

#[test]
fn moving_or_renaming_removes_only_the_exact_cover_extension() {
    let e = env();
    sync_once(&e);
    let jpg = |sys: &str, stem: &str| {
        discover(e.home.path(), &EsdeOverrides::default())
            .unwrap()
            .cover(sys, stem, "jpg")
    };
    let mine = jpg("snes", CT);
    fs::write(&mine, b"mine").unwrap();
    sync_with(&e, &remote_as(&e, "sfc"));
    assert!(!cover_of(&e, "snes", CT).exists());
    assert_eq!(fs::read(&mine).unwrap(), b"mine");

    let mine = jpg("sfc", CT);
    fs::write(&mine, b"mine").unwrap();
    let mut renamed = remote_as(&e, "sfc");
    renamed[0].rom.fs_name = "Renamed.sfc".into();
    renamed[0].name = renamed[0].rom.fs_name.clone();
    sync_with(&e, &renamed);
    assert!(!cover_of(&e, "sfc", CT).exists());
    assert_eq!(fs::read(&mine).unwrap(), b"mine");
}

fn row_of(e: &Env, id: u64) -> GameRow {
    State::open(&e.home.path().join("state.db"))
        .unwrap()
        .by_rom_id(id)
        .unwrap()
        .unwrap()
}

fn multi(id: u64, fs_name: &str) -> Rom {
    Rom {
        has_multiple_files: true,
        ..rom(id, fs_name)
    }
}

#[test]
fn multi_file_game_becomes_m3u_placeholder() {
    let mut e = env();
    e.server
        .mock("GET", "/api/roms/500")
        .with_body(detail_body(
            &[
                "Game (Disc 1).cue",
                "Game (Disc 1).bin",
                "Game (Disc 2).cue",
                "Game (Disc 2).bin",
            ],
            None,
        ))
        .create();
    let remote = resolve_as(&e, vec![multi(500, "Game")], "psx");
    let s = sync_with(&e, &remote);
    assert_eq!(s.created, 1, "{s:?}");
    let h = e.home.path();
    let ph = blowcart::placeholder::read(&h.join("Emulation/roms/psx/Game.m3u"))
        .unwrap()
        .unwrap();
    assert_eq!(ph.rom_id, 500);
    let r = row_of(&e, 500);
    assert_eq!(
        (r.layout, r.rel_path.as_str()),
        (Layout::M3uDir, "Game.m3u")
    );
    let gl = fs::read_to_string(h.join("ES-DE/gamelists/psx/gamelist.xml")).unwrap();
    assert!(gl.contains("<path>./Game.m3u</path>"), "{gl}");
}

#[test]
fn detail_called_only_when_new_or_changed() {
    let mut e = env();
    let m = e
        .server
        .mock("GET", "/api/roms/500")
        .with_body(detail_body(
            &["Game (Disc 1).cue", "Game (Disc 2).cue"],
            None,
        ))
        .expect(2)
        .create();
    let g = multi(500, "Game");
    sync_with(&e, &resolve_as(&e, vec![g.clone()], "psx"));
    let again = resolve_as(&e, vec![g.clone()], "psx");
    assert_eq!(
        (again[0].layout, again[0].name.as_str()),
        (Layout::M3uDir, "Game.m3u")
    );
    assert_eq!(again[0].skip, None);
    sync_with(&e, &again);
    let changed = Rom {
        sha1_hash: Some("new".into()),
        ..g
    };
    sync_with(&e, &resolve_as(&e, vec![changed], "psx"));
    m.assert();
    assert_eq!(row_of(&e, 500).sha1.as_deref(), Some("new"));
}

#[test]
fn zip_on_ps2_becomes_unpack() {
    let mut e = env();
    e.server
        .mock("GET", "/api/roms/600")
        .with_body(detail_body(&["Game.zip"], Some(&["Game.iso"])))
        .create();
    let remote = resolve_as(&e, vec![rom(600, "Game.zip")], "ps2");
    assert_eq!(
        (remote[0].layout, remote[0].name.as_str()),
        (Layout::Unpack, "Game.iso")
    );
    sync_with(&e, &remote);
    let h = e.home.path();
    assert!(blowcart::placeholder::is_placeholder(
        &h.join("Emulation/roms/ps2/Game.iso")
    ));
    let r = row_of(&e, 600);
    assert_eq!(
        (r.layout, r.rel_path.as_str()),
        (Layout::Unpack, "Game.iso")
    );
}

#[test]
fn zip_on_gba_stays_file() {
    let mut e = env();
    let m = e
        .server
        .mock("GET", "/api/roms/700")
        .with_body(detail_body(&["Game.zip"], Some(&["Game.gba"])))
        .expect(0)
        .create();
    let remote = resolve_as(&e, vec![rom(700, "Game.zip")], "gba");
    sync_with(&e, &remote);
    m.assert();
    let r = row_of(&e, 700);
    assert_eq!((r.layout, r.rel_path.as_str()), (Layout::File, "Game.zip"));
    assert!(blowcart::placeholder::is_placeholder(
        &e.home.path().join("Emulation/roms/gba/Game.zip")
    ));
}

#[test]
fn multi_file_game_with_repeated_file_names_is_skipped() {
    let mut e = env();
    // `Disc 1/Track 01.bin` and `Disc 2/Track 01.bin` in RomM.
    e.server
        .mock("GET", "/api/roms/500")
        .with_body(detail_body(
            &[
                "Game (Disc 1).cue",
                "Track 01.bin",
                "Game (Disc 2).cue",
                "Track 01.bin",
            ],
            None,
        ))
        .create();
    let remote = resolve_as(&e, vec![multi(500, "Game")], "psx");
    let s = sync_with(&e, &remote);
    assert_eq!(s.created, 0, "{s:?}");
    assert_eq!(s.skipped.get(&SkipReason::DuplicateName), Some(&1), "{s:?}");
    assert!(
        s.warnings.iter().any(|w| w.contains("same name")),
        "{:?}",
        s.warnings
    );
    assert!(!e.home.path().join("Emulation/roms/psx/Game.m3u").exists());
}

#[test]
fn remote_game_whose_path_became_a_folder_is_linked() {
    let e = env();
    sync_once(&e);
    let snes = e.home.path().join("Emulation/roms/snes");
    let path = snes.join("Chrono Trigger (USA).sfc");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("mine.txt"), b"the user's").unwrap();

    let s = sync_once(&e);

    assert_eq!(fs::read(path.join("mine.txt")).unwrap(), b"the user's");
    let r = row_of(&e, 101);
    assert_eq!(r.status, Status::LinkedLocal, "{s:?}");
    // And the next sync settles.
    sync_once(&e);
    assert_eq!(row_of(&e, 101).status, Status::LinkedLocal);
}
