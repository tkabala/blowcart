use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use blowcart::config::{BaseUrl, EsdeOverrides};
use blowcart::esde::paths::discover;
use blowcart::romm::{Rom, Romm};
use blowcart::state::{GameRow, State, Status};
use blowcart::sync::{Action, FileKind, Fs, RealFs, RemoteGame, SkipReason, apply, plan};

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
    RemoteGame {
        rom: rom(id, fs_name),
        system: "snes".into(),
    }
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
fn multi_skipped() {
    let mut g = game(1, "Multi");
    g.rom.has_multiple_files = true;
    let mut n = game(2, "Nested");
    n.rom.has_nested_single_file = true;
    let a = plan(&[g, n], &[], &FakeFs::default());
    assert_eq!(
        a,
        [
            Action::Skip {
                rom_id: 1,
                reason: SkipReason::MultiFile
            },
            Action::Skip {
                rom_id: 2,
                reason: SkipReason::MultiFile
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
            row: old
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

fn sync_once(e: &Env) -> blowcart::sync::Summary {
    let paths = discover(e.home.path(), &EsdeOverrides::default()).unwrap();
    let romm = Romm::new(BaseUrl::parse(&e.server.url()).unwrap(), Some("t".into()))
        .unwrap()
        .with_page_size(2);
    let remote: Vec<RemoteGame> = romm
        .roms(2)
        .unwrap()
        .into_iter()
        .map(|rom| RemoteGame {
            rom,
            system: "snes".into(),
        })
        .collect();
    let mut state = State::open(&e.home.path().join("state.db")).unwrap();
    let rows = state.all().unwrap();
    let actions = plan(&remote, &rows, &RealFs { paths: &paths });
    apply(&actions, &paths, &mut state, &romm).unwrap()
}

#[test]
fn sync_twice_settles() {
    let e = env();
    let first = sync_once(&e);
    assert_eq!(
        (first.created, first.linked, first.updated, first.removed),
        (2, 0, 0, 0)
    );
    assert_eq!(first.skipped.get(&SkipReason::MultiFile), Some(&1));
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
