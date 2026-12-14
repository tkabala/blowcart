use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use blowcart::config::BaseUrl;
use blowcart::esde::paths::EsdePaths;
use blowcart::fetch::{FetchEnv, Fetched, fetch, fetch_with};
use blowcart::manifest;
use blowcart::placeholder::{self, Placeholder};
use blowcart::progress::Progress;
use blowcart::romm::{Flow, Romm};
use blowcart::state::{GameRow, Layout, State, Status};
use sha1::{Digest, Sha1};

const BODY: &[u8] = b"0123456789abcdefghij";

struct Fake {
    cancel: bool,
    /// Cancel on the first update past this many bytes.
    cancel_above: Option<u64>,
    /// Cancel on the first update after a "verifying" stage.
    cancel_after_verify: bool,
    updates: Vec<(u64, Option<u64>)>,
    errors: Vec<String>,
    stages: Vec<String>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            cancel: false,
            cancel_above: None,
            cancel_after_verify: false,
            updates: vec![],
            errors: vec![],
            stages: vec![],
        }
    }
}

impl Progress for Fake {
    fn stage(&mut self, text: &str) {
        self.stages.push(text.to_string());
    }
    fn update(&mut self, done: u64, total: Option<u64>) -> Flow {
        self.updates.push((done, total));
        if self.cancel
            || self.cancel_above.is_some_and(|n| done > n)
            || (self.cancel_after_verify && self.stages.iter().any(|s| s == "verifying"))
        {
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
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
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
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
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
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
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
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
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
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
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
    p.cancel_above = Some(0); // past the pre-request update
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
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
    assert!(fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).is_err());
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
        0,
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
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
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
    let asked = RefCell::new(None);
    let free = |p: &Path| {
        *asked.borrow_mut() = Some(p.to_path_buf());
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
        0,
        &mut p,
        &env,
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    // Measured where the game goes, not in tmp/.
    assert_eq!(asked.into_inner(), Some(e.paths.system_dir("snes")));
    assert!(
        msg.contains("need 0.2 GiB, 0.0 GiB free, keeping 0.0 GiB free"),
        "{msg}"
    );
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
        0,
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
        0,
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
    fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(!p.updates.is_empty());
    assert!(
        p.updates.iter().all(|u| u.1 == Some(BODY.len() as u64)),
        "{:?}",
        p.updates
    );
}

// ---- folder games (`m3u-dir`) and `nested` ----

/// One file of a multi-file game: RomM file id, name, contents.
struct RF {
    id: u64,
    name: &'static str,
    body: Vec<u8>,
}

fn rf(id: u64, name: &'static str, body: &[u8]) -> RF {
    RF {
        id,
        name,
        body: body.to_vec(),
    }
}

/// The path RomM serves a file at: `encode_segment` in `src/romm`.
fn file_url(f: &RF) -> String {
    let mut s = format!("/api/roms/{}/files/content/", f.id);
    for b in f.name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~()!'*".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

fn detail_json(files: &[RF]) -> String {
    let files: Vec<serde_json::Value> = files
        .iter()
        .map(|f| {
            serde_json::json!({
                "id": f.id,
                "file_name": f.name,
                "file_size_bytes": f.body.len(),
                "sha1_hash": sha1_hex(&f.body),
            })
        })
        .collect();
    serde_json::json!({ "id": 7, "files": files }).to_string()
}

fn mock_detail(server: &mut mockito::Server, files: &[RF]) -> mockito::Mock {
    server
        .mock("GET", "/api/roms/7")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(detail_json(files))
        .create()
}

fn mock_file(server: &mut mockito::Server, f: &RF) -> mockito::Mock {
    server
        .mock("GET", file_url(f).as_str())
        .with_status(200)
        .with_body(&f.body)
        .create()
}

/// A placeholder `<system>/<name>` for game 7 with the given layout.
fn setup_layout(system: &str, name: &str, layout: Layout, files: &[RF]) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let paths = EsdePaths {
        esde_dir: dir.path().join("ES-DE"),
        roms_dir: dir.path().join("roms"),
        media_dir: dir.path().join("media"),
    };
    fs::create_dir_all(paths.system_dir(system)).unwrap();
    let rom = paths.system_dir(system).join(name);
    let size: u64 = files.iter().map(|f| f.body.len() as u64).sum();
    let sha1 = (files.len() == 1).then(|| sha1_hex(&files[0].body));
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
            system: system.into(),
            rel_path: name.into(),
            sha1,
            size,
            status: Status::Remote,
            pinned: false,
            last_played: None,
            layout,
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

fn psx_game(files: &[RF]) -> Env {
    setup_layout("psx", "Game.m3u", Layout::M3uDir, files)
}

fn two_discs() -> Vec<RF> {
    vec![
        rf(
            9001,
            "Game (Disc 1).cue",
            b"FILE \"Game (Disc 1).bin\" BINARY\n",
        ),
        rf(9002, "Game (Disc 1).bin", &[1u8; 300]),
        rf(
            9003,
            "Game (Disc 2).cue",
            b"FILE \"Game (Disc 2).bin\" BINARY\n",
        ),
        rf(9004, "Game (Disc 2).bin", &[2u8; 400]),
    ]
}

fn sorted_names(dir: &Path) -> Vec<String> {
    let mut v = names(dir);
    v.sort();
    v
}

#[test]
fn dir_fetch_downloads_all_and_writes_m3u() {
    let mut server = mockito::Server::new();
    let files = two_discs();
    mock_detail(&mut server, &files);
    let mocks: Vec<_> = files.iter().map(|f| mock_file(&mut server, f)).collect();
    let mut e = psx_game(&files);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    let Fetched::Ready(path) = r else {
        panic!("{r:?}")
    };
    assert_eq!(path, e.rom.join("Game.m3u"));
    assert!(e.rom.is_dir());
    for f in &files {
        assert_eq!(fs::read(e.rom.join(f.name)).unwrap(), f.body, "{}", f.name);
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "Game (Disc 1).cue\nGame (Disc 2).cue\n"
    );
    assert_eq!(names(&e.rom).len(), 5);
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    assert_eq!(row.status, Status::Local);
    assert!(row.local_since.is_some());
    let m = manifest::read(&e.state.manifest_path(7)).unwrap().unwrap();
    assert_eq!(m.files.len(), 5);
    assert!(!e.paths.stage_dir(7).exists());
    for m in mocks {
        m.assert();
    }
    let total: u64 = files.iter().map(|f| f.body.len() as u64).sum();
    assert!(
        p.updates.iter().all(|u| u.1 == Some(total)),
        "{:?}",
        p.updates
    );
    assert_eq!(p.updates.last().unwrap().0, total);
}

#[test]
fn dir_fetch_awkward_names() {
    let mut server = mockito::Server::new();
    let files = vec![
        rf(
            9101,
            "Tomb & Raider #1 (Ünïcode) (Track 01).bin",
            b"track one",
        ),
        rf(
            9102,
            "Tomb & Raider #1 (Ünïcode) (Track 02).bin",
            b"track two",
        ),
        rf(9103, "Tomb & Raider #1 (Ünïcode).cue", b"cue sheet"),
    ];
    mock_detail(&mut server, &files);
    let mocks: Vec<_> = files.iter().map(|f| mock_file(&mut server, f)).collect();
    assert_eq!(
        file_url(&files[2]),
        "/api/roms/9103/files/content/Tomb%20%26%20Raider%20%231%20(%C3%9Cn%C3%AFcode).cue"
    );
    let mut e = psx_game(&files);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    let Fetched::Ready(path) = r else {
        panic!("{r:?}")
    };
    assert_eq!(
        fs::read(&path).unwrap(),
        "Tomb & Raider #1 (Ünïcode).cue\n".as_bytes()
    );
    for f in &files {
        assert_eq!(fs::read(e.rom.join(f.name)).unwrap(), f.body, "{}", f.name);
    }
    for m in mocks {
        m.assert();
    }
}

#[test]
fn dir_fetch_resumes_after_cancel() {
    let mut server = mockito::Server::new();
    // Bigger than one 64 KiB read, so the cancel leaves a partial file.
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let files = vec![
        rf(9001, "Game (Disc 1).cue", b"disc one"),
        rf(9002, "Game (Disc 2).cue", &big),
    ];
    let detail = mock_detail(&mut server, &files);
    let first = [
        mock_file(&mut server, &files[0]),
        mock_file(&mut server, &files[1]),
    ];
    let mut e = psx_game(&files);
    let mut p = Fake::new();
    p.cancel_above = Some(files[0].body.len() as u64);
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Cancelled), "{r:?}");
    assert_eq!(status(&e), Status::Remote);
    let stage = e.paths.stage_dir(7);
    assert_eq!(
        sorted_names(&stage),
        [
            ".blowcart-stage",
            "Game (Disc 1).cue",
            "Game (Disc 2).cue.part"
        ]
    );
    let have = fs::metadata(stage.join("Game (Disc 2).cue.part"))
        .unwrap()
        .len() as usize;
    assert!(have > 0 && have < big.len(), "{have}");
    assert!(placeholder::read(&e.rom).unwrap().is_some());
    for m in first {
        m.remove();
    }
    detail.remove();

    mock_detail(&mut server, &files);
    let one = mock_file(&mut server, &files[0]).expect(0);
    let two = server
        .mock("GET", file_url(&files[1]).as_str())
        .match_header("range", format!("bytes={have}-").as_str())
        .with_status(206)
        .with_header(
            "content-range",
            &format!("bytes {have}-{}/{}", big.len() - 1, big.len()),
        )
        .with_body(&big[have..])
        .create();
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)), "{r:?}");
    assert_eq!(fs::read(e.rom.join("Game (Disc 2).cue")).unwrap(), big);
    // Progress starts past what was already there and never goes back.
    let done: Vec<u64> = p.updates.iter().map(|u| u.0).collect();
    assert!(done[0] >= files[0].body.len() as u64, "{done:?}");
    assert!(done.windows(2).all(|w| w[0] <= w[1]), "{done:?}");
    assert_eq!(status(&e), Status::Local);
    one.assert();
    two.assert();
}

#[test]
fn dir_fetch_bad_file_fails_after_retry() {
    let mut server = mockito::Server::new();
    let files = two_discs();
    mock_detail(&mut server, &files);
    mock_file(&mut server, &files[0]);
    let bad = server
        .mock("GET", file_url(&files[1]).as_str())
        .with_status(200)
        .with_body([9u8; 300])
        .expect(2)
        .create();
    let mut e = psx_game(&files);
    let before = fs::read(&e.rom).unwrap();
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("Game (Disc 1).bin"), "{msg}");
    bad.assert();
    let stage = e.paths.stage_dir(7);
    assert_eq!(
        fs::read(stage.join("Game (Disc 1).cue")).unwrap(),
        files[0].body
    );
    assert!(!stage.join("Game (Disc 1).bin.part").exists());
    assert_eq!(fs::read(&e.rom).unwrap(), before);
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn dir_fetch_uses_romm_m3u() {
    for m3u_name in ["Game.m3u", "Custom.m3u"] {
        let mut server = mockito::Server::new();
        let custom = b"Game (Disc 2).cue\nGame (Disc 1).cue\n";
        let mut files = two_discs();
        files.push(rf(9005, m3u_name, custom));
        mock_detail(&mut server, &files);
        for f in &files {
            mock_file(&mut server, f);
        }
        let mut e = psx_game(&files);
        let mut p = Fake::new();
        let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
        let Fetched::Ready(path) = r else {
            panic!("{r:?}")
        };
        assert_eq!(fs::read(&path).unwrap(), custom, "{m3u_name}");
        // RomM's own file stays too when its name differs.
        assert_eq!(fs::read(e.rom.join(m3u_name)).unwrap(), custom);
        assert_eq!(
            names(&e.rom).len(),
            files.len() + usize::from(m3u_name != "Game.m3u")
        );
    }
}

#[test]
fn dir_fetch_refuses_bad_file_lists() {
    let cases: Vec<(Vec<RF>, &str)> = vec![
        (vec![], "no files"),
        (vec![rf(1, "..", b"x"), rf(2, "a.cue", b"y")], "\"..\""),
        (
            vec![
                rf(1, "a.m3u", b"x"),
                rf(2, "b.m3u", b"y"),
                rf(3, "a.cue", b"z"),
            ],
            "several .m3u",
        ),
        (vec![rf(1, "a.bin", b"x")], ".m3u"),
    ];
    for (files, want) in cases {
        let mut server = mockito::Server::new();
        mock_detail(&mut server, &files);
        let mut e = psx_game(&files);
        let before = fs::read(&e.rom).unwrap();
        let mut p = Fake::new();
        let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains(want), "{want}: {msg}");
        assert_eq!(fs::read(&e.rom).unwrap(), before);
        assert_eq!(status(&e), Status::Remote);
    }
}

#[test]
fn nested_fetch_uses_file_id() {
    let mut server = mockito::Server::new();
    let files = vec![rf(9100, "inner.iso", BODY)];
    mock_detail(&mut server, &files);
    let m = server
        .mock("GET", "/api/roms/9100/files/content/inner.iso")
        .with_status(200)
        .with_body(BODY)
        .create();
    let mut e = setup_layout("ps2", "inner.iso", Layout::Nested, &files);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(ref x) if x == &e.rom), "{r:?}");
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    assert_eq!(row.status, Status::Local);
    assert!(row.local_since.is_some());
    m.assert();
}

/// Game 7 as `psx_game`, fetched once and cancelled during file 2: the stage
/// holds finished file 1 and a part of file 2.
fn cancelled_in_file_2(server: &mut mockito::Server) -> (Env, Vec<RF>) {
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let files = vec![
        rf(9001, "Game (Disc 1).cue", b"disc one"),
        rf(9002, "Game (Disc 2).cue", &big),
    ];
    let mocks = [
        mock_detail(server, &files),
        mock_file(server, &files[0]),
        mock_file(server, &files[1]),
    ];
    let mut e = psx_game(&files);
    let mut p = Fake::new();
    p.cancel_above = Some(files[0].body.len() as u64);
    let r = fetch(&e.paths, &mut e.state, &client(server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Cancelled), "{r:?}");
    for m in mocks {
        m.remove();
    }
    (e, files)
}

#[test]
fn dir_fetch_prunes_unlisted_stage_files() {
    let mut server = mockito::Server::new();
    let (mut e, files) = cancelled_in_file_2(&mut server);
    let stage = e.paths.stage_dir(7);
    fs::write(stage.join("old.bin"), b"stale").unwrap();
    fs::write(stage.join("junk.part"), b"stale").unwrap();
    mock_detail(&mut server, &files);
    let one = mock_file(&mut server, &files[0]).expect(0);
    mock_file(&mut server, &files[1]);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)), "{r:?}");
    one.assert();
    assert_eq!(
        sorted_names(&e.rom),
        ["Game (Disc 1).cue", "Game (Disc 2).cue", "Game.m3u"]
    );
    let m = manifest::read(&e.state.manifest_path(7)).unwrap().unwrap();
    assert_eq!(m.files.len(), 3);
}

#[test]
fn dir_fetch_wipes_stage_when_game_changed() {
    let mut server = mockito::Server::new();
    let (mut e, files) = cancelled_in_file_2(&mut server);
    let size: u64 = files.iter().map(|f| f.body.len() as u64).sum();
    let changed = Placeholder {
        rom_id: 7,
        sha1: Some("ab".repeat(20)),
        size,
    };
    placeholder::write(&e.rom, &changed).unwrap();
    mock_detail(&mut server, &files);
    let one = mock_file(&mut server, &files[0]).expect(1);
    let two = server
        .mock("GET", file_url(&files[1]).as_str())
        .match_header("range", mockito::Matcher::Missing)
        .with_status(200)
        .with_body(&files[1].body)
        .create();
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)), "{r:?}");
    one.assert();
    two.assert();
}

/// A zip of `members` (name, contents), as bytes.
fn zip_of(members: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, body) in members {
        w.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// What `tmp/` holds besides game locks.
fn tmp_leftovers(e: &Env) -> Vec<String> {
    let mut v = names(&e.tmp);
    v.retain(|n| !n.ends_with(".lock"));
    v
}

/// Game 7 on ps2 as `Unpack`, named `name`, from `Game.zip` (file 9200).
fn unpack_game(server: &mut mockito::Server, name: &str, zip: Vec<u8>) -> (Env, mockito::Mock) {
    let files = vec![RF {
        id: 9200,
        name: "Game.zip",
        body: zip,
    }];
    mock_detail(server, &files);
    let m = mock_file(server, &files[0]);
    let mut e = setup_layout("ps2", name, Layout::Unpack, &files);
    // RomM's hash of a zip is its contents' hash: the one member's.
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(files[0].body.clone())).unwrap();
    if z.len() == 1 {
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut z.by_index(0).unwrap(), &mut body).unwrap();
        set_game_sha1(&mut e, &sha1_hex(&body));
    }
    (e, m)
}

/// Rewrites game 7's placeholder and row to carry `sha1`.
fn set_game_sha1(e: &mut Env, sha1: &str) {
    let mut ph = placeholder::read(&e.rom).unwrap().unwrap();
    ph.sha1 = Some(sha1.to_string());
    placeholder::write(&e.rom, &ph).unwrap();
    let mut row = e.state.by_rom_id(7).unwrap().unwrap();
    row.sha1 = Some(sha1.to_string());
    e.state.upsert(&row).unwrap();
}

#[test]
fn unpack_single_member_must_match_game_sha1() {
    let mut server = mockito::Server::new();
    let (mut e, _m) = unpack_game(&mut server, "Game.iso", zip_of(&[("Game.iso", b"real")]));
    set_game_sha1(&mut e, &sha1_hex(b"something else"));
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
    assert!(format!("{err:#}").contains("sha1 mismatch"), "{err:#}");
    assert!(blowcart::error::is_retryable(&err), "{err:#}");
    assert!(placeholder::read(&e.rom).unwrap().is_some());
    assert_eq!(tmp_leftovers(&e), Vec::<String>::new());
    assert_eq!(
        e.state.by_rom_id(7).unwrap().unwrap().status,
        Status::Remote
    );
}

#[test]
fn file_zip_is_checked_by_size_not_game_sha1() {
    let mut server = mockito::Server::new();
    let zip = zip_of(&[("Game.nes", b"contents")]);
    let files = vec![RF {
        id: 9200,
        name: "Game.zip",
        body: zip.clone(),
    }];
    let m = server
        .mock("GET", "/api/roms/7/content/Game.zip")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(&zip)
        .create();
    let mut e = setup_layout("nes", "Game.zip", Layout::File, &files);
    set_game_sha1(&mut e, &sha1_hex(b"contents"));
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)), "{r:?}");
    assert_eq!(fs::read(&e.rom).unwrap(), zip);
    m.assert();
}

#[test]
fn unpack_single_member() {
    let mut server = mockito::Server::new();
    let iso = [7u8; 5000];
    let (mut e, m) = unpack_game(&mut server, "Game.iso", zip_of(&[("Game.iso", &iso)]));
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(ref x) if x == &e.rom), "{r:?}");
    assert_eq!(fs::read(&e.rom).unwrap(), iso);
    assert_eq!(tmp_leftovers(&e), Vec::<String>::new());
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    assert_eq!(row.status, Status::Local);
    m.assert();
}

#[test]
fn unpack_multi_member() {
    let mut server = mockito::Server::new();
    let cue: &[u8] = b"FILE \"Game (Track 1).bin\" BINARY\nFILE \"Game (Track 2).bin\" BINARY\n";
    let zip = zip_of(&[
        ("Game.cue", cue),
        ("Game (Track 1).bin", &[1u8; 300]),
        ("Game (Track 2).bin", &[2u8; 400]),
    ]);
    let (mut e, m) = unpack_game(&mut server, "Game (USA).cue", zip);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    let Fetched::Ready(path) = r else {
        panic!("{r:?}")
    };
    assert_eq!(path, e.rom.join("Game (USA).cue"));
    assert!(e.rom.is_dir());
    assert_eq!(
        sorted_names(&e.rom),
        ["Game (Track 1).bin", "Game (Track 2).bin", "Game (USA).cue"]
    );
    assert_eq!(fs::read(&path).unwrap(), cue);
    assert_eq!(
        fs::read(e.rom.join("Game (Track 2).bin")).unwrap(),
        [2u8; 400]
    );
    assert_eq!(tmp_leftovers(&e), Vec::<String>::new());
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    assert_eq!(row.status, Status::Local);
    let mf = manifest::read(&e.state.manifest_path(7)).unwrap().unwrap();
    assert_eq!(mf.files.len(), 3);
    m.assert();
}

#[test]
fn unpack_multi_disc_writes_m3u() {
    let mut server = mockito::Server::new();
    let zip = zip_of(&[
        ("Game (Disc 2).cue", b"two"),
        ("Game (Disc 1).cue", b"one"),
        ("Game (Disc 1).bin", &[1u8; 30]),
        ("Game (Disc 2).bin", &[2u8; 40]),
    ]);
    let (mut e, _m) = unpack_game(&mut server, "Game.m3u", zip);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    let Fetched::Ready(path) = r else {
        panic!("{r:?}")
    };
    assert_eq!(path, e.rom.join("Game.m3u"));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "Game (Disc 1).cue\nGame (Disc 2).cue\n"
    );
    assert_eq!(names(&e.rom).len(), 5);
}

#[test]
fn unpack_unsafe_zip_fails_and_drops_it() {
    let mut server = mockito::Server::new();
    let zip = zip_of(&[("Game.iso", b"fine"), ("a/../../x", b"evil")]);
    let (mut e, _m) = unpack_game(&mut server, "Game.iso", zip);
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p);
    assert!(r.is_err(), "{r:?}");
    assert_eq!(tmp_leftovers(&e), Vec::<String>::new());
    assert!(placeholder::read(&e.rom).unwrap().is_some());
    assert_eq!(status(&e), Status::Remote);
}

// ---- eviction ----

const HEADROOM: u64 = 64 * 1024 * 1024;

/// A downloaded game 8/9 in the snes folder: 10 real bytes, a manifest.
fn add_local(e: &mut Env, id: u64, played: Option<i64>) -> PathBuf {
    let name = format!("L{id}.sfc");
    let path = e.paths.system_dir("snes").join(&name);
    fs::write(&path, b"0123456789").unwrap();
    e.state
        .upsert(&GameRow {
            rom_id: id,
            system: "snes".into(),
            rel_path: name,
            sha1: Some(format!("{id:040x}")),
            size: 10,
            status: Status::Local,
            pinned: false,
            last_played: played,
            layout: Layout::File,
            local_since: Some(1),
        })
        .unwrap();
    let m = e.state.manifest_path(id);
    fs::create_dir_all(m.parent().unwrap()).unwrap();
    fs::write(&m, "{}").unwrap();
    path
}

fn run_with_free(
    e: &mut Env,
    server: &mockito::Server,
    free: u64,
    min_free: u64,
    p: &mut Fake,
) -> anyhow::Result<Fetched> {
    let free = move |_: &Path| free;
    let env = FetchEnv {
        free_space: &free,
        ..FetchEnv::default()
    };
    fetch_with(
        &e.paths,
        &mut e.state,
        &client(server),
        &e.rom,
        min_free,
        p,
        &env,
    )
}

#[test]
fn launch_evicts_oldest() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let a = add_local(&mut e, 8, Some(5));
    let b = add_local(&mut e, 9, Some(1));
    let mut p = Fake::new();
    let free = HEADROOM + BODY.len() as u64 - 5;
    run_with_free(&mut e, &server, free, 0, &mut p).unwrap();
    assert_eq!(fs::read(&a).unwrap(), b"0123456789");
    assert!(placeholder::is_placeholder(&b));
    assert_eq!(placeholder::read(&b).unwrap().unwrap().rom_id, 9);
    let row = e.state.by_rom_id(9).unwrap().unwrap();
    assert_eq!((row.status, row.local_since), (Status::Remote, None));
    assert!(!e.state.manifest_path(9).exists());
    assert!(e.state.manifest_path(8).exists());
    assert!(
        p.stages
            .iter()
            .any(|s| s.starts_with("Freeing space: removing 1 game ")),
        "{:?}",
        p.stages
    );
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
}

#[test]
fn launch_shortfall_evicts_nothing() {
    let server = mockito::Server::new();
    let mut e = good();
    let mut p = Fake::new();
    let err = run_with_free(&mut e, &server, 5, 0, &mut p).unwrap_err();
    assert!(format!("{err:#}").contains("need"), "{err:#}");
    assert!(placeholder::is_placeholder(&e.rom));
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn launch_shortfall_keeps_candidates() {
    let server = mockito::Server::new();
    let mut e = good();
    let a = add_local(&mut e, 8, Some(5));
    let mut p = Fake::new();
    run_with_free(&mut e, &server, 0, 0, &mut p).unwrap_err();
    assert_eq!(fs::read(&a).unwrap(), b"0123456789");
    assert_eq!(e.state.by_rom_id(8).unwrap().unwrap().status, Status::Local);
}

#[test]
fn launch_below_floor_still_downloads() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let mut p = Fake::new();
    let free = HEADROOM + BODY.len() as u64 + 1;
    run_with_free(&mut e, &server, free, 20 << 30, &mut p).unwrap();
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
    assert!(!p.stages.iter().any(|s| s.starts_with("Freeing")));
}

/// A swap stopped after step 1 (the folder beside the placeholder): the next
/// fetch resumes from the staged files instead of downloading them again.
#[test]
fn dir_fetch_resumes_after_swap_stopped_at_step_1() {
    let mut server = mockito::Server::new();
    let files = two_discs();
    let detail = mock_detail(&mut server, &files).expect(2);
    let mocks: Vec<_> = files
        .iter()
        .map(|f| mock_file(&mut server, f).expect(1))
        .collect();
    let mut e = psx_game(&files);
    let mut p = Fake::new();
    fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();

    // Put the disk back as a crash after step 1 leaves it: the staged folder
    // (with its stamp, `<sha1 or -> <size>`) beside the placeholder.
    let size: u64 = files.iter().map(|f| f.body.len() as u64).sum();
    let new = e.paths.system_dir("psx").join("Game.m3u.blowcart-new");
    fs::rename(&e.rom, &new).unwrap();
    fs::write(new.join(".blowcart-stage"), format!("- {size}\n")).unwrap();
    let ph = Placeholder {
        rom_id: 7,
        sha1: None,
        size,
    };
    placeholder::write(&e.rom, &ph).unwrap();
    e.state.set_status(7, Status::Downloading).unwrap();
    fs::remove_file(e.state.manifest_path(7)).unwrap();

    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)), "{r:?}");
    for m in mocks {
        m.assert();
    }
    detail.assert();
    assert!(!new.exists());
    assert_eq!(
        sorted_names(&e.rom),
        [
            "Game (Disc 1).bin",
            "Game (Disc 1).cue",
            "Game (Disc 2).bin",
            "Game (Disc 2).cue",
            "Game.m3u"
        ]
    );
    assert_eq!(status(&e), Status::Local);
    let m = manifest::read(&e.state.manifest_path(7)).unwrap().unwrap();
    assert_eq!(m.files.len(), 5);
}

// ---- zips checked by their CRCs ----

/// A zip of `members` stored uncompressed, so each body is in it verbatim.
fn stored_zip_of(members: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, body) in members {
        w.start_file(*name, o).unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// `zip` with the first `from` replaced by `to`: same size, bad CRC.
fn garbled(zip: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let i = zip.windows(from.len()).position(|w| w == from).unwrap();
    let mut z = zip.to_vec();
    z[i..i + to.len()].copy_from_slice(to);
    z
}

const ISO: &[u8] = b"ISO-DATA-ISO-DATA-ISO-DATA";

#[test]
fn unpack_bad_crc_drops_zip_and_next_launch_succeeds() {
    let mut server = mockito::Server::new();
    let good = stored_zip_of(&[("Game.iso", ISO)]);
    let bad = garbled(&good, b"ISO-DATA", b"XSO-DATA");
    let (mut e, m) = unpack_game(&mut server, "Game.iso", good.clone());
    m.remove();
    let files = [RF {
        id: 9200,
        name: "Game.zip",
        body: bad,
    }];
    let bad_mock = mock_file(&mut server, &files[0]);
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
    assert!(format!("{err:#}").contains("Game.iso"), "{err:#}");
    assert_eq!(tmp_leftovers(&e), Vec::<String>::new());
    assert!(placeholder::read(&e.rom).unwrap().is_some());
    assert_eq!(status(&e), Status::Remote);

    bad_mock.remove();
    let files = [RF {
        id: 9200,
        name: "Game.zip",
        body: good,
    }];
    let good_mock = mock_file(&mut server, &files[0]);
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)), "{r:?}");
    assert_eq!(fs::read(&e.rom).unwrap(), ISO);
    good_mock.assert();
}

#[test]
fn file_zip_with_bad_crc_is_rejected() {
    let mut server = mockito::Server::new();
    let good = stored_zip_of(&[("Game.nes", b"NES-DATA-NES-DATA")]);
    let bad = garbled(&good, b"NES-DATA", b"XES-DATA");
    let files = vec![RF {
        id: 9200,
        name: "Game.zip",
        body: good,
    }];
    let m = server
        .mock("GET", "/api/roms/7/content/Game.zip")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(&bad)
        .expect(2)
        .create();
    let mut e = setup_layout("nes", "Game.zip", Layout::File, &files);
    set_game_sha1(&mut e, &sha1_hex(b"NES-DATA-NES-DATA"));
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
    assert!(format!("{err:#}").contains("corrupt"), "{err:#}");
    m.assert();
    assert_eq!(tmp_leftovers(&e), Vec::<String>::new());
    assert!(placeholder::read(&e.rom).unwrap().is_some());
    assert_eq!(status(&e), Status::Remote);
}

/// A two-file psx game whose second file is a zip RomM hashes by contents.
fn game_with_zip(
    server: &mut mockito::Server,
    zip: Vec<u8>,
    served: Vec<u8>,
) -> (Env, mockito::Mock) {
    let files = vec![
        rf(9001, "Game.cue", b"FILE \"Game.bin\" BINARY\n"),
        RF {
            id: 9002,
            name: "Extras.zip",
            body: zip,
        },
    ];
    let mut detail: serde_json::Value = serde_json::from_str(&detail_json(&files)).unwrap();
    detail["files"][1]["sha1_hash"] = sha1_hex(b"what is inside").into();
    server
        .mock("GET", "/api/roms/7")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(detail.to_string())
        .create();
    mock_file(server, &files[0]);
    let m = server
        .mock("GET", file_url(&files[1]).as_str())
        .with_status(200)
        .with_body(served)
        .create();
    (psx_game(&files), m)
}

#[test]
fn dir_fetch_checks_zip_by_crc_not_sha1() {
    let mut server = mockito::Server::new();
    let zip = stored_zip_of(&[("manual.pdf", b"PDF-DATA-PDF-DATA")]);
    let (mut e, m) = game_with_zip(&mut server, zip.clone(), zip.clone());
    let mut p = Fake::new();
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Ready(_)), "{r:?}");
    assert_eq!(fs::read(e.rom.join("Extras.zip")).unwrap(), zip);
    m.assert();
}

#[test]
fn dir_fetch_rejects_zip_with_bad_crc() {
    let mut server = mockito::Server::new();
    let zip = stored_zip_of(&[("manual.pdf", b"PDF-DATA-PDF-DATA")]);
    let bad = garbled(&zip, b"PDF-DATA", b"XDF-DATA");
    let (mut e, m) = game_with_zip(&mut server, zip, bad);
    let m = m.expect(2);
    let mut p = Fake::new();
    let err = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap_err();
    assert!(format!("{err:#}").contains("Extras.zip"), "{err:#}");
    m.assert();
    assert!(!e.paths.stage_dir(7).join("Extras.zip.part").exists());
    assert!(!e.paths.stage_dir(7).join("Extras.zip").exists());
    assert_eq!(status(&e), Status::Remote);
}

// ---- eviction keeps folders holding the user's files ----

/// A downloaded folder game `snes/F<id>.m3u/` (10 bytes) last played at
/// `played`, with a manifest of its files when `manifest`.
fn add_local_folder(e: &mut Env, id: u64, played: Option<i64>, manifest: bool) -> PathBuf {
    let name = format!("F{id}.m3u");
    let dir = e.paths.system_dir("snes").join(&name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(&name), "F.cue\n").unwrap();
    fs::write(dir.join("F.cue"), "cue").unwrap();
    e.state
        .upsert(&GameRow {
            rom_id: id,
            system: "snes".into(),
            rel_path: name,
            sha1: None,
            size: 10,
            status: Status::Local,
            pinned: false,
            last_played: played,
            layout: Layout::M3uDir,
            local_since: Some(1),
        })
        .unwrap();
    if manifest {
        let m = manifest::of_dir(&dir).unwrap();
        manifest::write(&e.state.manifest_path(id), &m).unwrap();
    }
    dir
}

/// Launches game 7 with room for it once one 10-byte game is evicted.
fn launch_needing_one_eviction(e: &mut Env) -> Fake {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut p = Fake::new();
    let free = HEADROOM + BODY.len() as u64 - 5;
    run_with_free(e, &server, free, 0, &mut p).unwrap();
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
    p
}

#[test]
fn launch_skips_folder_with_user_files() {
    let mut e = good();
    let folder = add_local_folder(&mut e, 8, Some(1), true);
    fs::write(folder.join("F.sbi"), "the user's").unwrap();
    let newer = add_local(&mut e, 9, Some(5));
    launch_needing_one_eviction(&mut e);
    assert_eq!(fs::read(folder.join("F.sbi")).unwrap(), b"the user's");
    assert_eq!(e.state.by_rom_id(8).unwrap().unwrap().status, Status::Local);
    assert!(placeholder::is_placeholder(&newer));
}

#[test]
fn launch_skips_folder_without_manifest() {
    let mut e = good();
    let folder = add_local_folder(&mut e, 8, Some(1), false);
    let newer = add_local(&mut e, 9, Some(5));
    launch_needing_one_eviction(&mut e);
    assert!(folder.join("F.cue").exists());
    assert_eq!(e.state.by_rom_id(8).unwrap().unwrap().status, Status::Local);
    assert!(placeholder::is_placeholder(&newer));
}

#[test]
fn launch_evicts_clean_folder() {
    let mut e = good();
    let folder = add_local_folder(&mut e, 8, Some(1), true);
    // The stage stamp is blowcart's own.
    fs::write(folder.join(".blowcart-stage"), "- 10\n").unwrap();
    let newer = add_local(&mut e, 9, Some(5));
    launch_needing_one_eviction(&mut e);
    assert!(placeholder::is_placeholder(&folder));
    assert_eq!(fs::read(&newer).unwrap(), b"0123456789");
}

// ---- eviction stays on the game's filesystem ----

/// A downloaded psx game `P<id>.bin` (10 bytes), last played at `played`.
fn add_local_psx(e: &mut Env, id: u64, played: Option<i64>) -> PathBuf {
    let name = format!("P{id}.bin");
    fs::create_dir_all(e.paths.system_dir("psx")).unwrap();
    let path = e.paths.system_dir("psx").join(&name);
    fs::write(&path, b"0123456789").unwrap();
    e.state
        .upsert(&GameRow {
            rom_id: id,
            system: "psx".into(),
            rel_path: name,
            sha1: None,
            size: 10,
            status: Status::Local,
            pinned: false,
            last_played: played,
            layout: Layout::File,
            local_since: Some(1),
        })
        .unwrap();
    path
}

/// psx on device 2 ("the SD card"), tmp on `tmp_dev`, the rest on 1.
fn devices(tmp_dev: u64) -> impl Fn(&Path) -> Option<u64> {
    move |p: &Path| {
        if p.ends_with("psx") {
            Some(2)
        } else if p.ends_with("tmp") {
            Some(tmp_dev)
        } else {
            Some(1)
        }
    }
}

#[test]
fn launch_evicts_only_on_the_games_filesystem() {
    let mut server = mockito::Server::new();
    mock_ok(&mut server, BODY);
    let mut e = good();
    let other_fs = add_local_psx(&mut e, 8, Some(1));
    let same_fs = add_local(&mut e, 9, Some(5));
    let free = HEADROOM + BODY.len() as u64 - 5;
    let free = move |_: &Path| free;
    let device = devices(1);
    let env = FetchEnv {
        free_space: &free,
        device: &device,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        0,
        &mut p,
        &env,
    )
    .unwrap();
    assert_eq!(fs::read(&other_fs).unwrap(), b"0123456789");
    assert!(placeholder::is_placeholder(&same_fs));
    assert_eq!(fs::read(&e.rom).unwrap(), BODY);
}

#[test]
fn launch_fails_when_tmp_on_another_filesystem_is_full() {
    let server = mockito::Server::new();
    let mut e = good();
    let local = add_local(&mut e, 9, Some(5));
    let tmp = e.tmp.clone();
    let free = move |p: &Path| if p == tmp { 5 } else { u64::MAX / 2 };
    let device = devices(3);
    let env = FetchEnv {
        free_space: &free,
        device: &device,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    let err = fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        0,
        &mut p,
        &env,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("tmp"), "{err:#}");
    assert!(placeholder::is_placeholder(&e.rom));
    assert_eq!(status(&e), Status::Remote);
    assert_eq!(fs::read(&local).unwrap(), b"0123456789");
}

// ---- a swap that fails after the folder is in place ----

#[test]
fn dir_fetch_step_5_failure_leaves_game_local() {
    let mut server = mockito::Server::new();
    let files = two_discs();
    mock_detail(&mut server, &files);
    for f in &files {
        mock_file(&mut server, f);
    }
    let mut e = psx_game(&files);
    let rom = e.rom.clone();
    let old = e.paths.system_dir("psx").join("Game.m3u.blowcart-old");
    // Step 4 (`.blowcart-new` to the game's name) works; then `-old` is no
    // longer a placeholder, so step 5 refuses to delete it.
    let rename = move |a: &Path, b: &Path| {
        fs::rename(a, b)?;
        if b == rom {
            fs::write(&old, b"not a placeholder any more")?;
        }
        Ok(())
    };
    let env = FetchEnv {
        swap_rename: &rename,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    let err = fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        0,
        &mut p,
        &env,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("not a placeholder"), "{err:#}");
    assert!(e.rom.join("Game (Disc 2).bin").exists());
    assert_eq!(status(&e), Status::Local);
    let m = manifest::read(&e.state.manifest_path(7)).unwrap().unwrap();
    assert_eq!(m.files.len(), 5);
    assert!(!e.rom.join(".blowcart-stage").exists());
    let old = e.paths.system_dir("psx").join("Game.m3u.blowcart-old");
    assert_eq!(fs::read(&old).unwrap(), b"not a placeholder any more");
}

#[test]
fn user_folder_during_download_stays_theirs() {
    let mut server = mockito::Server::new();
    let files = two_discs();
    mock_detail(&mut server, &files);
    for f in &files {
        mock_file(&mut server, f);
    }
    let mut e = psx_game(&files);
    let rom = e.rom.clone();
    // On the first rename (swap step 1) the user drops their own folder at
    // the game's path; step 2 sees the placeholder changed.
    let first = std::cell::Cell::new(true);
    let rename = |a: &Path, b: &Path| {
        fs::rename(a, b)?;
        if first.replace(false) {
            fs::remove_file(&rom)?;
            fs::create_dir(&rom)?;
            fs::write(rom.join("mine.txt"), b"mine")?;
        }
        Ok(())
    };
    let env = FetchEnv {
        swap_rename: &rename,
        ..FetchEnv::default()
    };
    let mut p = Fake::new();
    let err = fetch_with(
        &e.paths,
        &mut e.state,
        &client(&server),
        &e.rom,
        0,
        &mut p,
        &env,
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("changed while downloading"),
        "{err:#}"
    );
    assert_eq!(status(&e), Status::Remote);
    assert!(manifest::read(&e.state.manifest_path(7)).unwrap().is_none());
    assert_eq!(fs::read(e.rom.join("mine.txt")).unwrap(), b"mine");
}

#[test]
fn cancel_before_first_request_requests_nothing() {
    let mut server = mockito::Server::new();
    let files = two_discs();
    mock_detail(&mut server, &files);
    let file_mocks: Vec<_> = files
        .iter()
        .map(|f| mock_file(&mut server, f).expect(0))
        .collect();
    let mut e = psx_game(&files);
    let mut p = Fake::new();
    p.cancel = true; // the update before the first request cancels
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Cancelled), "{r:?}");
    assert_eq!(p.updates.len(), 1);
    for m in &file_mocks {
        m.assert();
    }
    assert_eq!(status(&e), Status::Remote);
}

#[test]
fn cancel_between_files_keeps_finished_file_and_skips_next_request() {
    let mut server = mockito::Server::new();
    let files = two_discs();
    mock_detail(&mut server, &files);
    let first = mock_file(&mut server, &files[0]).expect(1);
    let rest: Vec<_> = files[1..]
        .iter()
        .map(|f| mock_file(&mut server, f).expect(0))
        .collect();
    let mut e = psx_game(&files);
    let mut p = Fake::new();
    p.cancel_after_verify = true; // cancels before file 2's request
    let r = fetch(&e.paths, &mut e.state, &client(&server), &e.rom, 0, &mut p).unwrap();
    assert!(matches!(r, Fetched::Cancelled), "{r:?}");
    first.assert();
    for m in &rest {
        m.assert();
    }
    assert_eq!(status(&e), Status::Remote);
    let stage = e.tmp.join("7");
    assert!(stage.join("Game (Disc 1).cue").exists());
    assert!(!stage.join("Game (Disc 1).bin").exists());
}
