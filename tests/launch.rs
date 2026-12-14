use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use blowcart::placeholder::{self, Placeholder};
use blowcart::state::{GameRow, Layout, State, Status};
use sha1::{Digest, Sha1};

const BODY: &[u8] = b"0123456789abcdefghij";

struct Env {
    home: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("Emulation/roms/snes")).unwrap();
        Env { home }
    }
    fn h(&self) -> &Path {
        self.home.path()
    }
    fn rom(&self) -> PathBuf {
        self.h().join("Emulation/roms/snes/My Game (USA).sfc")
    }
    fn state_path(&self) -> PathBuf {
        self.h().join("data/blowcart/state.db")
    }
    fn config(&self, url: &str) {
        self.config_with(url, "");
        self.device("dev-1");
    }
    fn device(&self, id: &str) {
        fs::write(self.h().join("cfg/blowcart/device_id"), format!("{id}\n")).unwrap();
    }
    fn config_with(&self, url: &str, rest: &str) {
        let dir = self.h().join("cfg/blowcart");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.toml"),
            format!("[romm]\nurl = \"{url}\"\n{rest}"),
        )
        .unwrap();
        fs::write(dir.join("token"), "t0k\n").unwrap();
    }
    fn row(&self, status: Status) {
        let mut st = State::open(&self.state_path()).unwrap();
        st.upsert(&GameRow {
            rom_id: 7,
            system: "snes".into(),
            rel_path: "My Game (USA).sfc".into(),
            sha1: Some(sha1_hex(BODY)),
            size: BODY.len() as u64,
            status,
            pinned: false,
            last_played: None,
            layout: Layout::File,
            local_since: None,
        })
        .unwrap();
    }
    fn placeholder(&self) {
        placeholder::write(
            &self.rom(),
            &Placeholder {
                rom_id: 7,
                sha1: Some(sha1_hex(BODY)),
                size: BODY.len() as u64,
            },
        )
        .unwrap();
        self.row(Status::Remote);
    }
    fn row_now(&self) -> GameRow {
        State::open(&self.state_path())
            .unwrap()
            .by_rom_id(7)
            .unwrap()
            .unwrap()
    }
    fn cmd(&self) -> Command {
        let mut c = Command::cargo_bin("blowcart").unwrap();
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.h())
            .env("XDG_CONFIG_HOME", self.h().join("cfg"))
            .env("XDG_DATA_HOME", self.h().join("data"))
            .env("BLOWCART_HEADLESS", "1");
        c
    }
}

fn sha1_hex(b: &[u8]) -> String {
    Sha1::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn mock_rom(server: &mut mockito::Server) -> mockito::Mock {
    server
        .mock(
            "GET",
            mockito::Matcher::Regex("^/api/roms/7/content/".into()),
        )
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(BODY)
        .create()
}

/// Runs `sh -c 'printf "%s|" "$@" > out; exit 3' x <args>` after `--`.
fn args_script(out: &Path) -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        format!("printf '%s|' \"$@\" > '{}'; exit 3", out.display()),
        "x".into(),
    ]
}

#[test]
fn real_file_runs_command_untouched() {
    let e = Env::new();
    let rom = e.rom();
    fs::write(&rom, b"real").unwrap();
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&rom)
        .arg("--")
        .args(args_script(&out))
        .arg(&rom)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", rom.display())
    );
}

#[test]
fn real_file_with_corrupt_state_still_runs() {
    let e = Env::new();
    fs::write(e.rom(), b"real").unwrap();
    fs::create_dir_all(e.state_path().parent().unwrap()).unwrap();
    fs::write(
        e.state_path(),
        b"this is not sqlite at all, just junk bytes....",
    )
    .unwrap();
    e.config("http://127.0.0.1:1");
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn placeholder_downloads_then_runs() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    let _m = mock_rom(&mut server);
    e.config(&server.url());
    e.placeholder();
    fs::write(e.h().join("expected"), BODY).unwrap();
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "cmp"])
        .arg(e.rom())
        .arg(e.h().join("expected"))
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let row = e.row_now();
    assert_eq!(row.status, Status::Local);
    assert!(row.last_played.is_some());
}

#[test]
fn placeholder_with_romm_down_fails_without_running() {
    let e = Env::new();
    e.config("http://127.0.0.1:1");
    e.placeholder();
    let before = fs::read(e.rom()).unwrap();
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .arg("--")
        .args(args_script(&out))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(!out.exists());
    assert_eq!(fs::read(e.rom()).unwrap(), before);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("can't reach RomM"), "{err}");
}

#[test]
fn local_game_records_last_played() {
    let e = Env::new();
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert!(e.row_now().last_played.is_some());
}

#[test]
fn local_game_through_symlinked_roms_dir_records_last_played() {
    let e = Env::new();
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let alias = e.h().join("sdcard-roms");
    symlink(e.h().join("Emulation/roms"), &alias).unwrap();
    let o = e
        .cmd()
        .arg("launch")
        .arg(alias.join("snes/My Game (USA).sfc"))
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert!(e.row_now().last_played.is_some());
}

#[test]
fn placeholder_through_symlinked_roms_dir_downloads() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    let _m = mock_rom(&mut server);
    e.config(&server.url());
    e.placeholder();
    let alias = e.h().join("sdcard-roms");
    symlink(e.h().join("Emulation/roms"), &alias).unwrap();
    let given = alias.join("snes/My Game (USA).sfc");
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&given)
        .arg("--")
        .args(args_script(&out))
        .arg(&given)
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", given.display())
    );
    assert_eq!(fs::read(e.rom()).unwrap(), BODY);
    assert_eq!(e.row_now().status, Status::Local);
}

#[test]
fn placeholder_elsewhere_is_not_a_blowcart_game() {
    let e = Env::new();
    e.config("http://127.0.0.1:1");
    e.placeholder();
    let other = e.h().join("other.sfc");
    fs::copy(e.rom(), &other).unwrap();
    let o = e
        .cmd()
        .arg("launch")
        .arg(&other)
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("not a blowcart game: run sync"), "{err}");
}

#[test]
fn signal_death_is_128_plus_signo() {
    let e = Env::new();
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "sh", "-c", "kill -9 $$"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(137));
}

#[test]
fn fetch_command_downloads_only() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    let _m = mock_rom(&mut server);
    e.config(&server.url());
    e.placeholder();
    let o = e.cmd().arg("fetch").arg(e.rom()).output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(fs::read(e.rom()).unwrap(), BODY);
    assert!(e.row_now().last_played.is_none());
}

#[test]
fn launch_without_command_is_usage_error() {
    let e = Env::new();
    let o = e.cmd().arg("launch").arg(e.rom()).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn help_lists_launch_and_fetch() {
    let e = Env::new();
    let o = e.cmd().arg("--help").output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("launch") && out.contains("fetch"), "{out}");
}

#[test]
fn awkward_file_name_reaches_command_byte_identical() {
    let e = Env::new();
    let rom = e
        .h()
        .join("Emulation/roms/snes/Pokémon & Friends #1 100% (Japan)?.sfc");
    fs::write(&rom, BODY).unwrap();
    let mut st = State::open(&e.state_path()).unwrap();
    st.upsert(&GameRow {
        rom_id: 7,
        system: "snes".into(),
        rel_path: "Pokémon & Friends #1 100% (Japan)?.sfc".into(),
        sha1: None,
        size: BODY.len() as u64,
        status: Status::Local,
        pinned: false,
        last_played: None,
        layout: Layout::File,
        local_since: None,
    })
    .unwrap();
    drop(st);
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&rom)
        .arg("--")
        .args(args_script(&out))
        .arg(&rom)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        fs::read(&out).unwrap(),
        format!("{}|", rom.display()).into_bytes()
    );
    assert!(e.row_now().last_played.is_some());
}

#[test]
fn fast_path_on_m2_database() {
    let e = Env::new();
    fs::write(e.rom(), BODY).unwrap();
    // A schema-1 database, as M2 left it.
    fs::create_dir_all(e.state_path().parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(e.state_path()).unwrap();
    conn.execute_batch(
        "CREATE TABLE games (rom_id INTEGER PRIMARY KEY, system TEXT NOT NULL, rel_path TEXT NOT NULL,
            sha1 TEXT, size INTEGER NOT NULL, status TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
            last_played INTEGER, UNIQUE(system, rel_path));
         INSERT INTO games (rom_id, system, rel_path, size, status) VALUES (7, 'snes', 'My Game (USA).sfc', 3, 'local');
         PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(conn);
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert!(e.row_now().last_played.is_some());
    let v: u32 = rusqlite::Connection::open(e.state_path())
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(v, blowcart::state::SCHEMA_VERSION);
}

#[test]
fn fast_path_not_blocked_by_writer() {
    let e = Env::new();
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let writer = rusqlite::Connection::open(e.state_path()).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let t = std::time::Instant::now();
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert!(t.elapsed() < std::time::Duration::from_secs(3));
    drop(writer);
}

// ---- folder games ----

fn psx_dir(e: &Env) -> PathBuf {
    let d = e.h().join("Emulation/roms/psx");
    fs::create_dir_all(&d).unwrap();
    d
}

fn folder_row(layout: Layout, status: Status, rel: &str) -> GameRow {
    GameRow {
        rom_id: 7,
        system: "psx".into(),
        rel_path: rel.into(),
        sha1: None,
        size: 7,
        status,
        pinned: false,
        last_played: None,
        layout,
        local_since: None,
    }
}

fn folder_placeholder(path: &Path) {
    placeholder::write(
        path,
        &Placeholder {
            rom_id: 7,
            sha1: None,
            size: 7,
        },
    )
    .unwrap();
}

/// Mocks the detail call and one file of game 7 (cue + bin as one file each).
fn mock_folder_game(server: &mut mockito::Server) -> Vec<mockito::Mock> {
    let files = [
        (9001u64, "Game.cue", &b"cue!"[..]),
        (9002, "Game.bin", b"bin"),
    ];
    let list: Vec<_> = files
        .iter()
        .map(|(id, name, body)| {
            serde_json::json!({
                "id": id, "file_name": name,
                "file_size_bytes": body.len(), "sha1_hash": sha1_hex(body),
            })
        })
        .collect();
    let mut mocks = vec![
        server
            .mock("GET", "/api/roms/7")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(serde_json::json!({ "id": 7, "files": list }).to_string())
            .create(),
    ];
    for (id, name, body) in files {
        mocks.push(
            server
                .mock(
                    "GET",
                    format!("/api/roms/{id}/files/content/{name}").as_str(),
                )
                .with_status(200)
                .with_body(body)
                .create(),
        );
    }
    mocks
}

#[test]
fn folder_placeholder_launch_gets_inner_path() {
    let e = Env::new();
    let psx = psx_dir(&e);
    let rom = psx.join("Game.m3u");
    folder_placeholder(&rom);
    State::open(&e.state_path())
        .unwrap()
        .upsert(&folder_row(Layout::M3uDir, Status::Remote, "Game.m3u"))
        .unwrap();
    let mut server = mockito::Server::new();
    let _m = mock_folder_game(&mut server);
    e.config(&server.url());
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&rom)
        .arg("--")
        .args(args_script(&out))
        .arg(&rom)
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", rom.join("Game.m3u").display())
    );
    let row = e.row_now();
    assert_eq!(row.status, Status::Local);
    assert!(row.last_played.is_some());
}

#[test]
fn downloaded_folder_fast_path() {
    let e = Env::new();
    let psx = psx_dir(&e);
    let rom = psx.join("Game.m3u");
    fs::create_dir_all(&rom).unwrap();
    fs::write(rom.join("Game.m3u"), "Game.cue\n").unwrap();
    State::open(&e.state_path())
        .unwrap()
        .upsert(&folder_row(Layout::M3uDir, Status::Local, "Game.m3u"))
        .unwrap();
    let mut server = mockito::Server::new();
    let m = server.mock("GET", mockito::Matcher::Any).expect(0).create();
    e.config(&server.url());
    let inner = rom.join("Game.m3u");
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&inner)
        .arg("--")
        .args(args_script(&out))
        .arg(&inner)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", inner.display())
    );
    assert!(e.row_now().last_played.is_some());
    m.assert();
}

#[test]
fn linked_folder_runs_untouched() {
    let e = Env::new();
    let psx = psx_dir(&e);
    let dir = psx.join("Crash.m3u");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("Crash.m3u"), "Crash.cue\n").unwrap();
    fs::write(dir.join("Crash.cue"), "x").unwrap();
    State::open(&e.state_path())
        .unwrap()
        .upsert(&folder_row(
            Layout::M3uDir,
            Status::LinkedLocal,
            "Crash.m3u",
        ))
        .unwrap();
    let inner = dir.join("Crash.m3u");
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&inner)
        .arg("--")
        .args(args_script(&out))
        .arg(&inner)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", inner.display())
    );
    assert!(e.row_now().last_played.is_some());
    assert_eq!(fs::read_to_string(&inner).unwrap(), "Crash.cue\n");
    assert!(dir.join("Crash.cue").exists());
    assert!(!dir.join("Crash.bin").exists());
}

#[test]
fn launch_recovers_interrupted_swap() {
    let e = Env::new();
    let psx = psx_dir(&e);
    let rom = psx.join("Game.m3u");
    folder_placeholder(&psx.join("Game.m3u.blowcart-old"));
    State::open(&e.state_path())
        .unwrap()
        .upsert(&folder_row(Layout::M3uDir, Status::Remote, "Game.m3u"))
        .unwrap();
    let mut server = mockito::Server::new();
    let _m = mock_folder_game(&mut server);
    e.config(&server.url());
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&rom)
        .arg("--")
        .args(args_script(&out))
        .arg(&rom)
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", rom.join("Game.m3u").display())
    );
    assert!(!psx.join("Game.m3u.blowcart-old").exists());
    assert_eq!(e.row_now().status, Status::Local);
}

/// A swap stopped after step 3 of a launch: the next launch (ES-DE passes the
/// placeholder's path) finishes it, settles the row by its manifest and runs
/// the inner file, without RomM.
#[test]
fn launch_after_finished_swap_runs_inner_file() {
    let e = Env::new();
    let psx = psx_dir(&e);
    let rom = psx.join("Game.m3u");
    let new = psx.join("Game.m3u.blowcart-new");
    fs::create_dir_all(&new).unwrap();
    fs::write(new.join("Game.m3u"), "Game.cue\n").unwrap();
    fs::write(new.join("Game.cue"), "cue!").unwrap();
    fs::write(new.join("Game.bin"), "bin").unwrap();
    let m = blowcart::manifest::of_dir(&new).unwrap();
    fs::write(new.join(".blowcart-stage"), "- 7\n").unwrap();
    folder_placeholder(&psx.join("Game.m3u.blowcart-old"));
    let mut st = State::open(&e.state_path()).unwrap();
    st.upsert(&folder_row(Layout::M3uDir, Status::Downloading, "Game.m3u"))
        .unwrap();
    blowcart::manifest::write(&st.manifest_path(7), &m).unwrap();
    drop(st);
    let mut server = mockito::Server::new();
    let none = server.mock("GET", mockito::Matcher::Any).expect(0).create();
    e.config(&server.url());
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&rom)
        .arg("--")
        .args(args_script(&out))
        .arg(&rom)
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", rom.join("Game.m3u").display())
    );
    assert!(!new.exists());
    assert!(!rom.join(".blowcart-stage").exists());
    let row = e.row_now();
    assert_eq!(row.status, Status::Local);
    assert!(row.last_played.is_some());
    none.assert();
}

/// A row stuck `downloading` whose folder has no manifest and RomM is down:
/// the launch warns and runs the game anyway.
#[test]
fn launch_settle_without_romm_still_runs() {
    let e = Env::new();
    let psx = psx_dir(&e);
    let rom = psx.join("Game.m3u");
    fs::create_dir_all(&rom).unwrap();
    fs::write(rom.join("Game.m3u"), "Game.cue\n").unwrap();
    State::open(&e.state_path())
        .unwrap()
        .upsert(&folder_row(Layout::M3uDir, Status::Downloading, "Game.m3u"))
        .unwrap();
    e.config("http://127.0.0.1:9");
    let inner = rom.join("Game.m3u");
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&inner)
        .arg("--")
        .args(args_script(&out))
        .arg(&inner)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("{}|", inner.display())
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("stays downloading"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(e.row_now().status, Status::Downloading);
}

/// A swap finished but the manifest never written, and RomM down: the row
/// can't be settled, yet the launch runs the inner file, keeps argv and the
/// exit code, and warns.
#[test]
fn launch_after_finished_swap_without_manifest_or_romm() {
    let e = Env::new();
    let psx = psx_dir(&e);
    let rom = psx.join("Game.m3u");
    let new = psx.join("Game.m3u.blowcart-new");
    fs::create_dir_all(&new).unwrap();
    fs::write(new.join("Game.m3u"), "Game.cue\n").unwrap();
    fs::write(new.join("Game.cue"), "cue!").unwrap();
    folder_placeholder(&psx.join("Game.m3u.blowcart-old"));
    State::open(&e.state_path())
        .unwrap()
        .upsert(&folder_row(Layout::M3uDir, Status::Downloading, "Game.m3u"))
        .unwrap();
    e.config("http://127.0.0.1:9");
    let out = e.h().join("out");
    let o = e
        .cmd()
        .arg("launch")
        .arg(&rom)
        .arg("--")
        .args(args_script(&out))
        .arg("-x")
        .arg(&rom)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(3), "{err}");
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        format!("-x|{}|", rom.join("Game.m3u").display())
    );
    assert!(err.contains("stays downloading"), "{err}");
    assert!(rom.is_dir());
    assert_eq!(e.row_now().status, Status::Downloading);
}

#[test]
fn headless_launch_prints_progress_lines() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    e.config(&server.url());
    e.placeholder();
    let _m = mock_rom(&mut server);
    let out = e.h().join("out");
    let o = e
        .cmd()
        .env("DISPLAY", ":99")
        .arg("launch")
        .arg(e.rom())
        .arg("--")
        .args(args_script(&out))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("downloading:"), "{err}");
    assert!(out.exists());
}

#[test]
fn doctor_has_no_zenity_check() {
    let e = Env::new();
    let server = mockito::Server::new();
    e.config(&server.url());
    let o = e.cmd().arg("doctor").output().unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(!all.contains("zenity"), "{all}");
}

fn queue(e: &Env) -> Vec<blowcart::state::PendingSession> {
    State::open(&e.state_path())
        .unwrap()
        .pending_sessions()
        .unwrap()
}

const SESSION_REPLY: &str = r#"{"results":[{"index":0,"status":"created","id":1,"detail":null}],"created_count":1,"skipped_count":0}"#;

#[test]
fn downloaded_game_reports_session() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    let m = server
        .mock("POST", "/api/play-sessions")
        .match_body(mockito::Matcher::PartialJsonString(
            r#"{"device_id":"dev-1","sessions":[{"rom_id":7}]}"#.into(),
        ))
        .with_body(include_str!("fixtures/romm/play_sessions.json"))
        .expect(1)
        .create();
    e.config_with(&server.url(), "[play]\nmin_session_secs = 0\n");
    e.device("dev-1");
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    // A session needs some length even with a zero minimum.
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "sleep", "0.05"])
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    m.assert();
    assert!(queue(&e).is_empty());
}

#[test]
fn first_launch_registers_device_once() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    let reg = server
        .mock("POST", "/api/devices")
        .with_body(r#"{"device_id":"dev-new","name":"x"}"#)
        .expect(1)
        .create();
    let m = server
        .mock("POST", "/api/play-sessions")
        .match_body(mockito::Matcher::PartialJsonString(
            r#"{"device_id":"dev-new"}"#.into(),
        ))
        .with_body(SESSION_REPLY)
        .expect(1)
        .create();
    e.config_with(&server.url(), "[play]\nmin_session_secs = 0\n");
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "sleep", "0.05"])
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    reg.assert();
    m.assert();
    let id = fs::read_to_string(e.h().join("cfg/blowcart/device_id")).unwrap();
    assert_eq!(id.trim(), "dev-new");
    let cfg = fs::read_to_string(e.h().join("cfg/blowcart/config.toml")).unwrap();
    assert!(!cfg.contains("dev-new"), "{cfg}");
}

#[test]
fn session_queued_when_romm_down() {
    let e = Env::new();
    e.config_with("http://127.0.0.1:1", "[play]\nmin_session_secs = 0\n");
    e.device("dev-1");
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let t = std::time::Instant::now();
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "sh", "-c", "sleep 0.05; exit 3"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert!(t.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(queue(&e).len(), 1);
    assert!(String::from_utf8_lossy(&o.stderr).contains("warning"));
}

#[test]
fn users_own_rom_not_recorded() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    let m = server.mock("POST", "/api/play-sessions").expect(0).create();
    e.config_with(&server.url(), "[play]\nmin_session_secs = 0\n");
    e.device("dev-1");
    fs::write(e.rom(), b"real").unwrap();
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    m.assert();
    assert!(!e.state_path().exists() || queue(&e).is_empty());
}

#[test]
fn session_queued_even_without_token() {
    let e = Env::new();
    e.config_with("http://127.0.0.1:1", "[play]\nmin_session_secs = 0\n");
    fs::remove_file(e.h().join("cfg/blowcart/token")).unwrap();
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "sh", "-c", "sleep 0.05; exit 4"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(4));
    assert_eq!(queue(&e).len(), 1);
    assert!(String::from_utf8_lossy(&o.stderr).contains("warning"));
}

#[test]
fn hanging_server_does_not_hold_up_exit() {
    let e = Env::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    // Accept and never answer; keep the sockets open.
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in listener.incoming().flatten() {
            held.push(s);
        }
    });
    e.config_with(&url, "[play]\nmin_session_secs = 0\n");
    e.device("dev-1");
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let t = std::time::Instant::now();
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "sh", "-c", "sleep 0.05; exit 3"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert!(t.elapsed() < std::time::Duration::from_secs(7));
    assert_eq!(queue(&e).len(), 1);
}

#[test]
fn unknown_device_id_registers_again_and_retries() {
    let e = Env::new();
    let mut server = mockito::Server::new();
    let first = server
        .mock("POST", "/api/play-sessions")
        .match_body(mockito::Matcher::PartialJsonString(
            r#"{"device_id":"dev-old"}"#.into(),
        ))
        .with_status(404)
        .expect(1)
        .create();
    let reg = server
        .mock("POST", "/api/devices")
        .with_body(r#"{"device_id":"dev-new","name":"x"}"#)
        .expect(1)
        .create();
    let second = server
        .mock("POST", "/api/play-sessions")
        .match_body(mockito::Matcher::PartialJsonString(
            r#"{"device_id":"dev-new"}"#.into(),
        ))
        .with_body(SESSION_REPLY)
        .expect(1)
        .create();
    e.config_with(&server.url(), "[play]\nmin_session_secs = 0\n");
    e.device("dev-old");
    fs::write(e.rom(), BODY).unwrap();
    e.row(Status::Local);
    let o = e
        .cmd()
        .arg("launch")
        .arg(e.rom())
        .args(["--", "sleep", "0.05"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    first.assert();
    reg.assert();
    second.assert();
    assert!(queue(&e).is_empty());
    let id = fs::read_to_string(e.h().join("cfg/blowcart/device_id")).unwrap();
    assert_eq!(id.trim(), "dev-new");
}
