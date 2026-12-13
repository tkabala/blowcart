use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

use blowcart::config::BaseUrl;
use blowcart::esde::paths::EsdePaths;
use blowcart::fetch::{FetchEnv, Fetched, fetch, fetch_with};
use blowcart::placeholder::{self, Placeholder};
use blowcart::progress::Progress;
use blowcart::romm::{Flow, Romm};
use blowcart::state::{GameRow, Layout, State, Status};
use sha1::{Digest, Sha1};

const BODY: &[u8] = b"0123456789abcdefghij";

struct Fake {
    cancel: bool,
    updates: Vec<(u64, Option<u64>)>,
    errors: Vec<String>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            cancel: false,
            updates: vec![],
            errors: vec![],
        }
    }
}

impl Progress for Fake {
    fn stage(&mut self, _text: &str) {}
    fn update(&mut self, done: u64, total: Option<u64>) -> Flow {
        self.updates.push((done, total));
        if self.cancel {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }
    fn error(&mut self, message: &str) {
        self.errors.push(message.to_string());
    }
}

struct Env {
    _dir: tempfile::TempDir,
    paths: EsdePaths,
    state: State,
    rom: PathBuf,
    tmp: PathBuf,
}

fn sha1_hex(b: &[u8]) -> String {
    Sha1::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn setup(sha1: Option<String>, size: u64) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let paths = EsdePaths {
        esde_dir: dir.path().join("ES-DE"),
        roms_dir: dir.path().join("roms"),
        media_dir: dir.path().join("media"),
    };
    fs::create_dir_all(paths.system_dir("snes")).unwrap();
    let rom = paths.system_dir("snes").join("A.sfc");
    placeholder::write(
        &rom,
        &Placeholder {
            rom_id: 7,
            sha1: sha1.clone(),
            size,
        },
    )
    .unwrap();
    let mut state = State::open(&dir.path().join("state.db")).unwrap();
    state
        .upsert(&GameRow {
            rom_id: 7,
            system: "snes".into(),
            rel_path: "A.sfc".into(),
            sha1,
            size,
            status: Status::Remote,
            pinned: false,
            last_played: None,
            layout: Layout::File,
            local_since: None,
        })
        .unwrap();
    let tmp = paths.roms_dir.join(".blowcart/tmp");
    Env {
        _dir: dir,
        paths,
        state,
        rom,
        tmp,
    }
}

fn good() -> Env {
    setup(Some(sha1_hex(BODY)), BODY.len() as u64)
}

fn client(server: &mockito::Server) -> Romm {
    Romm::new(BaseUrl::parse(&server.url()).unwrap(), Some("tok".into())).unwrap()
}

fn mock_ok(server: &mut mockito::Server, body: &[u8]) -> mockito::Mock {
    server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(body)
        .create()
}

fn status(e: &Env) -> Status {
    e.state.by_rom_id(7).unwrap().unwrap().status
}

fn env_default() -> FetchEnv<'static> {
    FetchEnv::default()
}

fn names(dir: &Path) -> Vec<String> {
    match fs::read_dir(dir) {
        Ok(rd) => rd
            .map(|e| e.unwrap().file_name().to_string_lossy().into())
            .collect(),
        Err(_) => vec![],
    }
}

#[test]
fn fetch_replaces_placeholder() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(ref x) if x == &e.rom));
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
    assert_eq!(status(&e), Status::Local);
    let left: Vec<_> = names(&e.tmp)
        .into_iter()
        .filter(|n| !n.ends_with(".lock"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn fetch_resumes_part() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(mockito::Matcher::Any)
        .match_header("range", "bytes=10-")
        .with_status(206)
        .with_header("content-range", "bytes 10-19/20")
        .with_body(&BODY[10..])
        .create();
    let mut e = good();
    fs::create_dir_all(&e.tmp).unwrap();
    fs::write(e.tmp.join("7.part"), &BODY[..10]).unwrap();
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)));
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
    m.assert();
}

#[test]
fn fetch_size_mismatch_retries_once_then_fails() {
    let mut server = mockito::Server::new();
    let m = mock_ok(&mut server, &BODY[..19]).expect(2);
    let mut e = good();
    let before = fs::read(&e.rom).unwrap();
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap_err();
    assert!(format!("{err:#}").contains("size"), "{err:#}");
    m.assert();
    assert_eq!(fs::read(&e.rom).unwrap(), before);
    assert_eq!(status(&e), Status::Remote);
    assert!(!e.tmp.join("7.part").exists());
}

#[test]
fn fetch_sha1_mismatch_fails() {
    let mut server = mockito::Server::new();
    let m = mock_ok(&mut server, b"0123456789abcdefghiX").expect(2);
    let mut e = good();
    let before = fs::read(&e.rom).unwrap();
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap_err();
    assert!(format!("{err:#}").contains("sha1"), "{err:#}");
    m.assert();
    assert_eq!(fs::read(&e.rom).unwrap(), before);
    assert_eq!(status(&e), Status::Remote);
    assert!(!e.tmp.join("7.part").exists());
}

#[test]
fn fetch_without_sha1_checks_size_only() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = setup(None, BODY.len() as u64);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)));
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
}

#[test]
fn fetch_cancel_keeps_part() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let before = fs::read(&e.rom).unwrap();
    let mut p = Fake::new();
    p.cancel = true;
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap();
    assert!(matches!(r, Fetched::Cancelled));
    assert!(e.tmp.join("7.part").exists());
    assert_eq!(fs::read(&e.rom).unwrap(), before);
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn fetch_error_resets_downloading() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(mockito::Matcher::Any)
        .with_status(500)
        .create();
    let mut e = good();
    let mut p = Fake::new();
    assert!(fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).is_err());
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn fetch_refuses_when_target_changed() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let rom = e.rom.clone();
    let swap = move || fs::write(&rom, b"user's real rom").unwrap();
    let free = |_: &Path| u64::MAX;
    let env = FetchEnv {
        free_space: &free,
        before_rename: &swap,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    let err = fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        &mut p,
        &env,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("changed"), "{err:#}");
    assert_eq!(fs::read(&e.rom).unwrap(), b"user's real rom");
    assert!(!e.tmp.join("7.part").exists());
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn fetch_second_writer_fails_fast() {
    let server = mockito::Server::new();
    let mut e = good();
    fs::create_dir_all(&e.tmp).unwrap();
    let lock = fs::File::create(e.tmp.join("7.lock")).unwrap();
    lock.lock().unwrap();
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap_err();
    assert!(
        format!("{err:#}").contains("already downloading"),
        "{err:#}"
    );
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn fetch_not_enough_space() {
    let server = mockito::Server::new();
    let mut e = setup(None, 100 * 1024 * 1024);
    let asked = Cell::new(false);
    let free = |_: &Path| {
        asked.set(true);
        50 * 1024 * 1024
    };
    let nop = || {};
    let env = FetchEnv {
        free_space: &free,
        before_rename: &nop,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    let err = fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        &mut p,
        &env,
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(asked.get());
    assert!(msg.contains("164 MB") && msg.contains("50 MB"), "{msg}");
    assert_eq!(status(&e), Status::Remote);
    let _ = env_default();
}

#[test]
fn fetch_exdev_rechecks_target_after_copy() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let rom = e.rom.clone();
    let swap = move || fs::write(&rom, b"user's real rom").unwrap();
    let exdev = |_: &Path, _: &Path| Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices));
    let env = FetchEnv {
        rename: &exdev,
        after_copy: &swap,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    let err = fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        &mut p,
        &env,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("changed"), "{err:#}");
    assert_eq!(fs::read(&e.rom).unwrap(), b"user's real rom");
    assert!(!e.tmp.join("7.part").exists());
    assert!(
        !names(e.rom.parent().unwrap())
            .iter()
            .any(|n| n.ends_with("-part"))
    );
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn fetch_refuses_when_placeholder_rewritten() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let rom = e.rom.clone();
    let new = Placeholder {
        rom_id: 7,
        sha1: Some("ab".repeat(20)),
        size: 999,
    };
    let rewrite = {
        let new = new.clone();
        move || placeholder::write(&rom, &new).unwrap()
    };
    let free = |_: &Path| u64::MAX;
    let env = FetchEnv {
        free_space: &free,
        before_rename: &rewrite,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    let err = fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        &mut p,
        &env,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("changed"), "{err:#}");
    assert_eq!(placeholder::read(&e.rom).unwrap(), Some(new));
}

#[test]
fn progress_total_falls_back_to_placeholder_size() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_chunked_body(|w| w.write_all(BODY))
        .create();
    let mut e = good();
    let mut p = Fake::new();
    fetch(&e.paths, &mut e.state, &client(&server), &e.rom, &mut p).unwrap();
    assert!(!p.updates.is_empty());
    assert!(
        p.updates.iter().all(|u| u.1 == Some(BODY.len() as u64)),
        "{:?}",
        p.updates
    );
}
