use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use mockito::Matcher;

struct Env {
    home: tempfile::TempDir,
    server: mockito::ServerGuard,
}

const EMPTY_PAGE: &str = r#"{"items": [], "total": 0, "limit": 500, "offset": 0, "char_index": {}, "rom_id_index": [], "filter_values": {}}"#;

/// A home with EmuDeck's layout, a mock RomM with the Task 7 fixtures (PS has
/// one game, SNES three), and optionally a saved config.
fn env(config: Option<&str>) -> Env {
    env_with(config, EMPTY_PAGE)
}

/// `env`, with `platform3` as the page RomM serves for platform 3.
fn env_with(config: Option<&str>, platform3: &str) -> Env {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("Emulation/roms")).unwrap();
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/api/platforms")
        .with_body(include_str!("fixtures/romm/platforms.json"))
        .create();
    let ps_page = include_str!("fixtures/romm/roms_page2.json")
        .replace("\"id\": 103", "\"id\": 201")
        .replace("\"platform_id\": 2", "\"platform_id\": 1")
        .replace(
            "\"has_multiple_files\": true",
            "\"has_multiple_files\": false",
        )
        .replace("\"Multi Game (USA)\"", "\"Crash (USA).chd\"")
        .replace("\"total\": 3", "\"total\": 1")
        .replace("\"offset\": 2", "\"offset\": 0");
    server
        .mock("GET", "/api/roms")
        .match_query(Matcher::UrlEncoded("platform_ids".into(), "1".into()))
        .with_body(ps_page)
        .create();
    server
        .mock("GET", "/api/roms")
        .match_query(Matcher::UrlEncoded("platform_ids".into(), "3".into()))
        .with_body(platform3)
        .create();
    for (offset, body) in [
        ("0", include_str!("fixtures/romm/roms_page1.json")),
        ("2", include_str!("fixtures/romm/roms_page2.json")),
    ] {
        server
            .mock("GET", "/api/roms")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("platform_ids".into(), "2".into()),
                Matcher::UrlEncoded("offset".into(), offset.into()),
            ]))
            .with_body(body)
            .create();
    }
    server
        .mock("GET", Matcher::Regex("^/assets/".into()))
        .with_body("PNG")
        .create();
    if let Some(extra) = config {
        let dir = home.path().join("cfg/blowcart");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.toml"),
            format!("[romm]\nurl = \"{}\"\n{extra}", server.url()),
        )
        .unwrap();
        fs::write(dir.join("token"), "t0k\n").unwrap();
    }
    Env { home, server }
}

fn cmd(e: &Env) -> Command {
    let mut c = Command::cargo_bin("blowcart").unwrap();
    let h = e.home.path();
    c.env_clear()
        .env("HOME", h)
        .env("XDG_CONFIG_HOME", h.join("cfg"))
        .env("XDG_DATA_HOME", h.join("data"));
    c
}

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let key = p.strip_prefix(base).unwrap().display().to_string();
            if p.is_dir() {
                out.insert(format!("{key}/"), Vec::new());
                walk(base, &p, out);
            } else {
                out.insert(key, fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn stdout(o: &std::process::Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &std::process::Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn help_lists_commands() {
    let e = env(None);
    let o = cmd(&e).arg("--help").output().unwrap();
    assert!(o.status.success());
    let out = stdout(&o);
    for c in ["login", "sync", "status"] {
        assert!(out.contains(c), "{out}");
    }
}

#[test]
fn sync_without_config_says_login_first() {
    let e = env(None);
    let o = cmd(&e).arg("sync").output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr(&o).contains("run 'blowcart login'"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn login_saves_config_and_token() {
    let mut e = env(None);
    e.server
        .mock("POST", "/api/client-tokens/exchange")
        .with_body(include_str!("fixtures/romm/exchange.json"))
        .create();
    let url = format!("{}/", e.server.url());
    let o = cmd(&e)
        .args(["login", "--url", &url, "--code", "ABCD"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let dir = e.home.path().join("cfg/blowcart");
    let cfg = fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(
        cfg.contains(&format!("url = \"{}\"", e.server.url())),
        "{cfg}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("token")).unwrap().trim(),
        "rmm_fake_token_0123456789"
    );
}

#[test]
fn login_forgets_the_device_id() {
    let mut e = env(None);
    e.server
        .mock("POST", "/api/client-tokens/exchange")
        .with_body(include_str!("fixtures/romm/exchange.json"))
        .create();
    let dir = e.home.path().join("cfg/blowcart");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("device_id"), "dev-1\n").unwrap();
    let url = format!("{}/", e.server.url());
    let o = cmd(&e)
        .args(["login", "--url", &url, "--code", "ABCD"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(!dir.join("device_id").exists());
}

#[test]
fn dry_run_writes_nothing() {
    let mut e = env(Some(""));
    let detail = e
        .server
        .mock("GET", Matcher::Regex(r"^/api/roms/\d+$".into()))
        .expect(0)
        .create();
    let before = tree(e.home.path());
    let o = cmd(&e).args(["sync", "--dry-run"]).output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("created: 3"), "{}", stdout(&o));
    // No ES-DE: the multi-file game's system has no extension list.
    assert!(
        stdout(&o).contains("skipped (system's extension list unreadable): 1"),
        "{}",
        stdout(&o)
    );
    assert_eq!(
        stderr(&o)
            .matches("can't read ES-DE's systems file")
            .count(),
        1,
        "{}",
        stderr(&o)
    );
    assert_eq!(before, tree(e.home.path()));
    detail.assert();
}

#[test]
fn sync_creates_then_settles() {
    let e = env_esde("");
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.contains("created: 3"), "{out}");
    assert!(
        out.contains("skipped (multi-file, system has no .m3u): 1"),
        "{out}"
    );
    assert!(
        out.contains("unmapped platform: Vectrex (vectrex-xyz)"),
        "{out}"
    );
    assert!(
        e.home
            .path()
            .join("Emulation/roms/psx/Crash (USA).chd")
            .exists()
    );

    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(stdout(&o).contains("created: 0"), "{}", stdout(&o));

    let o = cmd(&e).args(["sync", "--dry-run"]).output().unwrap();
    assert!(
        stdout(&o).contains("created: 0, linked: 0, updated: 0"),
        "{}",
        stdout(&o)
    );

    let o = cmd(&e).arg("status").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("remote: 3"), "{}", stdout(&o));
}

#[test]
fn allow_list_filters_platforms() {
    let e = env_esde("[sync]\nplatforms = [\"snes\"]\n");
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("created: 2"), "{}", stdout(&o));
    assert!(!e.home.path().join("Emulation/roms/psx").exists());
}

#[test]
fn login_keeps_a_config_it_cannot_parse() {
    let mut e = env(None);
    e.server
        .mock("POST", "/api/client-tokens/exchange")
        .with_body(include_str!("fixtures/romm/exchange.json"))
        .create();
    let dir = e.home.path().join("cfg/blowcart");
    fs::create_dir_all(&dir).unwrap();
    let broken = "[romm]\nurl = \"http://x\"\n[platform_map]\npsx = \"psx-custom\"\noops =\n";
    fs::write(dir.join("config.toml"), broken).unwrap();
    let url = e.server.url();
    let o = cmd(&e)
        .args(["login", "--url", &url, "--code", "ABCD"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", stdout(&o));
    assert!(stderr(&o).contains("config.toml"), "{}", stderr(&o));
    assert_eq!(fs::read_to_string(dir.join("config.toml")).unwrap(), broken);
}

#[test]
fn dry_run_prints_skip_warnings() {
    // Platform 3 (vectrex-xyz) maps onto snes and serves a game named like one
    // of snes's.
    let twin = include_str!("fixtures/romm/roms_page1.json")
        .replace("\"id\": 101", "\"id\": 301")
        .replace("\"id\": 102", "\"id\": 302");
    let e = env_with(Some("[platform_map]\nvectrex-xyz = \"snes\"\n"), &twin);
    let o = cmd(&e).args(["sync", "--dry-run"]).output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let err = stderr(&o);
    assert!(err.contains("warning:"), "{err}");
    assert!(err.contains("name collision"), "{err}");
}

/// A fake ES-DE AppImage whose built-in systems file is the real fixture.
fn fake_esde(e: &Env) -> String {
    use std::os::unix::fs::PermissionsExt;
    let app = e.home.path().join("ES-DE.AppImage");
    let fixture = format!(
        "{}/tests/fixtures/esde/es_systems_builtin_linux.xml",
        env!("CARGO_MANIFEST_DIR")
    );
    fs::write(
        &app,
        format!(
            "#!/bin/sh\n[ \"$1\" = --appimage-extract ] || exit 1\nmkdir -p \"AppDir/$(dirname \"$2\")\"\ncp '{fixture}' \"AppDir/$2\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
    format!("[esde]\nappimage = \"{}\"\n", app.display())
}

/// `env` with a config that points at the fake ES-DE, plus `extra` config.
fn env_esde(extra: &str) -> Env {
    env_esde_with(extra, EMPTY_PAGE)
}

/// `env_esde`, with `platform3` as the page RomM serves for platform 3.
fn env_esde_with(extra: &str, platform3: &str) -> Env {
    let e = env_with(None, platform3);
    let esde = fake_esde(&e);
    let dir = e.home.path().join("cfg/blowcart");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.toml"),
        format!("[romm]\nurl = \"{}\"\n{esde}{extra}", e.server.url()),
    )
    .unwrap();
    fs::write(dir.join("token"), "t0k\n").unwrap();
    e
}

#[test]
fn skip_lines_printed() {
    // Platform 3 maps onto gba (no .m3u) and serves one multi-file game.
    let page = include_str!("fixtures/romm/roms_page2.json")
        .replace("\"id\": 103", "\"id\": 303")
        .replace("\"platform_id\": 2", "\"platform_id\": 3")
        .replace("\"total\": 3", "\"total\": 1")
        .replace("\"offset\": 2", "\"offset\": 0");
    let mut e = env_esde_with(
        "[sync]\nplatforms = [\"vectrex-xyz\"]\n[platform_map]\nvectrex-xyz = \"gba\"\n",
        &page,
    );
    // gba has no .m3u: the outcome can't depend on the files.
    let detail = e
        .server
        .mock("GET", Matcher::Regex(r"^/api/roms/\d+$".into()))
        .expect(0)
        .create();
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(
        out.contains("skipped (multi-file, system has no .m3u): 1"),
        "{out}"
    );
    assert!(out.contains("created: 0"), "{out}");
    detail.assert();
}

fn custom_file(e: &Env) -> std::path::PathBuf {
    e.home.path().join("ES-DE/custom_systems/es_systems.xml")
}

fn synced() -> Env {
    let e = env_esde("");
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    e
}

#[test]
fn sync_installs_wrapper() {
    let e = synced();
    let xml = fs::read_to_string(custom_file(&e)).unwrap();
    for s in ["snes", "psx"] {
        assert!(xml.contains(&format!("<name>{s}</name>")), "{xml}");
    }
    assert_eq!(xml.matches("<system>").count(), 2, "{xml}");
    assert!(xml.contains(" launch %ROM% -- "), "{xml}");
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success());
    assert!(!stdout(&o).contains("launch wrapper"), "{}", stdout(&o));
}

#[test]
fn sync_reports_wrapper_added() {
    let e = env_esde("");
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(
        stdout(&o).contains("launch wrapper: added to snes"),
        "{}",
        stdout(&o)
    );
}

#[test]
fn sync_without_esde_warns_and_exits_1() {
    let e = env(Some(""));
    let o = cmd(&e).arg("sync").output().unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("launch wrapper not installed"),
        "{}",
        stderr(&o)
    );
    assert!(stderr(&o).contains("can't find ES-DE"), "{}", stderr(&o));
    assert!(
        e.home
            .path()
            .join("Emulation/roms/psx/Crash (USA).chd")
            .exists()
    );
}

#[test]
fn doctor_repairs_wrapper() {
    let e = synced();
    fs::write(
        custom_file(&e),
        include_str!("fixtures/esde/es_systems_emudeck.xml"),
    )
    .unwrap();
    let o = cmd(&e).arg("doctor").output().unwrap();
    assert!(o.status.success(), "{}{}", stdout(&o), stderr(&o));
    assert!(
        stdout(&o).contains("fixed: launch wrapper re-added to snes"),
        "{}",
        stdout(&o)
    );
    let o = cmd(&e).arg("doctor").output().unwrap();
    assert!(!stdout(&o).contains("fixed:"), "{}", stdout(&o));
}

fn state_of(e: &Env) -> blowcart::state::State {
    blowcart::state::State::open(&e.home.path().join("data/blowcart/state.db")).unwrap()
}

#[test]
fn doctor_resets_stale_downloading() {
    let e = synced();
    let mut st = state_of(&e);
    let row = st
        .all()
        .unwrap()
        .into_iter()
        .find(|r| r.system == "psx")
        .unwrap();
    st.set_status(row.rom_id, blowcart::state::Status::Downloading)
        .unwrap();
    let o = cmd(&e).arg("doctor").output().unwrap();
    assert!(stdout(&o).contains("fixed:"), "{}", stdout(&o));
    assert_eq!(
        state_of(&e).by_rom_id(row.rom_id).unwrap().unwrap().status,
        blowcart::state::Status::Remote
    );
}

#[test]
fn sync_settles_stale_downloading_and_sweeps() {
    let e = synced();
    let mut st = state_of(&e);
    let row = st
        .all()
        .unwrap()
        .into_iter()
        .find(|r| r.system == "psx")
        .unwrap();
    st.set_status(row.rom_id, blowcart::state::Status::Downloading)
        .unwrap();
    let tmp = e.home.path().join("Emulation/roms/.blowcart/tmp");
    fs::create_dir_all(&tmp).unwrap();
    fs::write(tmp.join("999999.part"), b"gone").unwrap();
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stdout(&o).contains("was stuck downloading; now remote"),
        "{}",
        stdout(&o)
    );
    assert!(!tmp.join("999999.part").exists());
    assert_eq!(
        state_of(&e).by_rom_id(row.rom_id).unwrap().unwrap().status,
        blowcart::state::Status::Remote
    );
}

#[test]
fn doctor_reports_part_files() {
    let e = synced();
    let id = state_of(&e).all().unwrap()[0].rom_id;
    let tmp = e.home.path().join("Emulation/roms/.blowcart/tmp");
    fs::create_dir_all(tmp.join(id.to_string())).unwrap();
    fs::write(tmp.join(format!("{id}.part")), vec![0u8; 6 * 1024 * 1024]).unwrap();
    fs::write(tmp.join(format!("{id}/a.bin")), vec![0u8; 2 * 1024 * 1024]).unwrap();
    // No game 999999: swept.
    fs::write(tmp.join("999999.part"), b"gone").unwrap();
    let o = cmd(&e).arg("doctor").output().unwrap();
    assert!(
        stdout(&o).contains(&format!(
            "warn: 2 unfinished downloads (8.0 MB) in {}",
            tmp.display()
        )),
        "{}",
        stdout(&o)
    );
    assert!(stdout(&o).contains("fixed: deleted "), "{}", stdout(&o));
    assert!(!tmp.join("999999.part").exists());
}

#[test]
fn doctor_fails_without_config() {
    let e = env(None);
    let o = cmd(&e).arg("doctor").output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("fail: no config"), "{}", stdout(&o));
}

#[test]
fn deferred_sync_still_repairs_wrapper() {
    let e = synced();
    fs::write(
        custom_file(&e),
        include_str!("fixtures/esde/es_systems_emudeck.xml"),
    )
    .unwrap();
    let o = cmd(&e)
        .env("BLOWCART_TEST_ESDE_RUNNING", "1")
        .arg("sync")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(75), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.contains("deferred: ES-DE is running"), "{out}");
    assert!(
        out.contains("launch wrapper: restart ES-DE to use it"),
        "{out}"
    );
    let xml = fs::read_to_string(custom_file(&e)).unwrap();
    assert!(xml.contains(" launch %ROM% -- "), "{xml}");
}

// ---- blowcart cache ----

const GIB: u64 = 1 << 30;

/// A home with a config, and these games in state. Local and orphaned games
/// get a real file (or folder for `m3u-dir`), remote ones a placeholder.
fn cache_env(games: &[blowcart::state::GameRow]) -> Env {
    use blowcart::placeholder::{self, Placeholder};
    use blowcart::state::{Layout, Status};
    let e = env(Some(""));
    let roms = e.home.path().join("Emulation/roms");
    let mut st = state_of(&e);
    for g in games {
        let path = roms.join(&g.system).join(&g.rel_path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        match (g.status, g.layout) {
            (Status::Remote, _) => placeholder::write(
                &path,
                &Placeholder {
                    rom_id: g.rom_id,
                    sha1: g.sha1.clone(),
                    size: g.size,
                },
            )
            .unwrap(),
            (_, Layout::M3uDir) => {
                fs::create_dir_all(&path).unwrap();
                fs::write(path.join(&g.rel_path), "Game (Disc 1).chd\n").unwrap();
                fs::write(path.join("Game (Disc 1).chd"), "disc").unwrap();
                let m = blowcart::manifest::of_dir(&path).unwrap();
                blowcart::manifest::write(&st.manifest_path(g.rom_id), &m).unwrap();
            }
            _ => fs::write(&path, "real").unwrap(),
        }
        st.upsert(g).unwrap();
    }
    e
}

fn game(id: u64, rel: &str, status: blowcart::state::Status) -> blowcart::state::GameRow {
    let (system, rel) = rel.split_once('/').unwrap();
    blowcart::state::GameRow {
        rom_id: id,
        system: system.into(),
        rel_path: rel.into(),
        sha1: None,
        size: GIB,
        status,
        pinned: false,
        last_played: None,
        layout: blowcart::state::Layout::File,
        local_since: None,
    }
}

fn gamelist_path(e: &Env, system: &str) -> std::path::PathBuf {
    e.home
        .path()
        .join(format!("ES-DE/gamelists/{system}/gamelist.xml"))
}

fn write_gamelist(e: &Env, system: &str, xml: &str) {
    let p = gamelist_path(e, system);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, xml).unwrap();
}

#[test]
fn cache_lists_in_eviction_order() {
    use blowcart::state::{Layout, Status};
    // 2026-12-01 and 2026-11-02, UTC noon.
    let (dec1, nov2) = (1_796_083_200 + 43_200, 1_793_577_600 + 43_200);
    let mut ff7 = game(1, "psx/Final Fantasy VII (USA).m3u", Status::Local);
    ff7.size = 4_402_341_478; // 4.1 GiB
    ff7.pinned = true;
    ff7.last_played = Some(dec1);
    ff7.layout = Layout::M3uDir;
    let mut some = game(2, "gba/Some Game.gba", Status::Local);
    some.size = 751_619_276; // 0.7 GiB
    some.local_since = Some(dec1 + 86_400);
    let mut gone = game(3, "snes/Gone.sfc", Status::Orphaned);
    gone.last_played = Some(nov2);
    let e = cache_env(&[
        gone,
        some,
        ff7,
        game(4, "snes/Remote.sfc", Status::Remote),
        game(5, "snes/Mine.sfc", Status::LinkedLocal),
    ]);
    let o = cmd(&e)
        .arg("cache")
        .env("BLOWCART_TEST_FREE_SPACE", (31 * GIB + GIB / 5).to_string())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(
        stdout(&o),
        "free: 31.2 GiB (min_free 20.0 GiB)\n\
         \x20  4.1 GiB  2026-12-01  pinned    psx/Final Fantasy VII (USA).m3u\n\
         \x20  0.7 GiB  never                 gba/Some Game.gba\n\
         \x20  1.0 GiB  2026-11-02  orphaned  snes/Gone.sfc\n"
    );
}

#[test]
fn pin_by_path_and_unpin_by_id() {
    use blowcart::state::Status;
    let e = cache_env(&[game(7, "snes/Pin Me.sfc", Status::Local)]);
    let rom = e.home.path().join("Emulation/roms/snes/Pin Me.sfc");
    let o = cmd(&e).args(["cache", "pin"]).arg(&rom).output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(state_of(&e).by_rom_id(7).unwrap().unwrap().pinned);
    let o = cmd(&e).args(["cache", "unpin", "7"]).output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(!state_of(&e).by_rom_id(7).unwrap().unwrap().pinned);

    let o = cmd(&e)
        .args(["cache", "pin", "/nope.sfc"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr(&o).contains("no blowcart game at /nope.sfc"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn evict_local_by_inner_path() {
    use blowcart::placeholder;
    use blowcart::state::{Layout, Status};
    let mut g = game(9, "psx/Game.m3u", Status::Local);
    g.layout = Layout::M3uDir;
    g.sha1 = Some("ab".repeat(20));
    let e = cache_env(&[g]);
    let list = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Game.m3u</path>\n\t\t<favorite>true</favorite>\n\t</game>\n</gameList>\n";
    write_gamelist(&e, "psx", list);
    let dir = e.home.path().join("Emulation/roms/psx/Game.m3u");
    let o = cmd(&e)
        .args(["cache", "evict"])
        .arg(dir.join("Game.m3u"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let ph = placeholder::read(&dir).unwrap().expect("placeholder back");
    assert_eq!(ph.rom_id, 9);
    assert_eq!(fs::read_to_string(gamelist_path(&e, "psx")).unwrap(), list);
    assert_eq!(
        state_of(&e).by_rom_id(9).unwrap().unwrap().status,
        Status::Remote
    );
}

#[test]
fn evict_linked_refused() {
    use blowcart::state::Status;
    let e = cache_env(&[game(5, "snes/Mine.sfc", Status::LinkedLocal)]);
    let o = cmd(&e).args(["cache", "evict", "5"]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr(&o).contains("not downloaded by blowcart"),
        "{}",
        stderr(&o)
    );
    assert_eq!(
        fs::read(e.home.path().join("Emulation/roms/snes/Mine.sfc")).unwrap(),
        b"real"
    );
}

const GONE_LIST: &str = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Gone.sfc</path>\n\t</game>\n\t<game>\n\t\t<path>./Kept.sfc</path>\n\t</game>\n</gameList>\n";

#[test]
fn evict_orphaned_removes_entry() {
    use blowcart::state::Status;
    let e = cache_env(&[game(3, "snes/Gone.sfc", Status::Orphaned)]);
    write_gamelist(&e, "snes", GONE_LIST);
    let o = cmd(&e).args(["cache", "evict", "3"]).output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(!e.home.path().join("Emulation/roms/snes/Gone.sfc").exists());
    let list = fs::read_to_string(gamelist_path(&e, "snes")).unwrap();
    assert!(!list.contains("Gone.sfc"), "{list}");
    assert!(list.contains("./Kept.sfc"), "{list}");
    assert!(state_of(&e).by_rom_id(3).unwrap().is_none());
}

#[test]
fn evict_orphaned_keeps_file_when_gamelist_is_bad() {
    use blowcart::state::Status;
    let e = cache_env(&[game(3, "snes/Gone.sfc", Status::Orphaned)]);
    write_gamelist(&e, "snes", "<gameList><game>");
    let o = cmd(&e).args(["cache", "evict", "3"]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(e.home.path().join("Emulation/roms/snes/Gone.sfc").exists());
    assert!(state_of(&e).by_rom_id(3).unwrap().is_some());
}

#[test]
fn evict_orphaned_defers_while_esde_runs() {
    use blowcart::state::Status;
    let e = cache_env(&[game(3, "snes/Gone.sfc", Status::Orphaned)]);
    write_gamelist(&e, "snes", GONE_LIST);
    let o = cmd(&e)
        .args(["cache", "evict", "3"])
        .env("BLOWCART_TEST_ESDE_RUNNING", "1")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(75));
    assert!(
        stdout(&o).contains("deferred: ES-DE is running"),
        "{}",
        stdout(&o)
    );
    assert_eq!(
        fs::read(e.home.path().join("Emulation/roms/snes/Gone.sfc")).unwrap(),
        b"real"
    );
    assert_eq!(
        fs::read_to_string(gamelist_path(&e, "snes")).unwrap(),
        GONE_LIST
    );
    assert!(state_of(&e).by_rom_id(3).unwrap().is_some());
}

#[test]
fn trim_reports_shortfall() {
    use blowcart::state::Status;
    let mut old = game(1, "snes/Old.sfc", Status::Local);
    old.last_played = Some(1);
    let mut gone = game(3, "snes/Gone.sfc", Status::Orphaned);
    gone.last_played = Some(2);
    let e = cache_env(&[old, gone]);
    write_gamelist(&e, "snes", GONE_LIST);
    // 1 GiB free, floor 20 GiB: both games go and it's still short.
    let o = cmd(&e)
        .args(["cache", "trim"])
        .env("BLOWCART_TEST_FREE_SPACE", GIB.to_string())
        .env("BLOWCART_TEST_ESDE_RUNNING", "1")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stdout(&o).contains("snes/Gone.sfc: deferred: ES-DE is running"),
        "{}",
        stdout(&o)
    );
    assert!(stderr(&o).contains("warning: "), "{}", stderr(&o));
    assert!(stderr(&o).contains("2.0 GiB free"), "{}", stderr(&o));
    let st = state_of(&e);
    assert_eq!(st.by_rom_id(1).unwrap().unwrap().status, Status::Remote);
    assert_eq!(st.by_rom_id(3).unwrap().unwrap().status, Status::Orphaned);
    assert_eq!(
        fs::read_to_string(gamelist_path(&e, "snes")).unwrap(),
        GONE_LIST
    );
}

/// A downloaded folder game `psx/Game.m3u/` (game 9) that also holds a
/// file of the user's, or has no manifest.
fn folder_env(user_file: bool, manifest: bool) -> (Env, std::path::PathBuf) {
    use blowcart::state::{Layout, Status};
    let mut g = game(9, "psx/Game.m3u", Status::Local);
    g.layout = Layout::M3uDir;
    g.last_played = Some(1);
    let e = cache_env(&[g]);
    let dir = e.home.path().join("Emulation/roms/psx/Game.m3u");
    if user_file {
        fs::write(dir.join("Game (Disc 1).sbi"), "mine").unwrap();
    }
    if !manifest {
        fs::remove_file(state_of(&e).manifest_path(9)).unwrap();
    }
    (e, dir)
}

#[test]
fn evict_refuses_folder_with_user_files() {
    use blowcart::state::Status;
    let (e, dir) = folder_env(true, true);
    let o = cmd(&e).args(["cache", "evict", "9"]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("Game (Disc 1).sbi"), "{}", stderr(&o));
    assert_eq!(fs::read(dir.join("Game (Disc 1).sbi")).unwrap(), b"mine");
    assert!(dir.join("Game (Disc 1).chd").exists());
    assert_eq!(
        state_of(&e).by_rom_id(9).unwrap().unwrap().status,
        Status::Local
    );
}

#[test]
fn evict_refuses_folder_without_manifest() {
    use blowcart::state::Status;
    let (e, dir) = folder_env(false, false);
    let o = cmd(&e).args(["cache", "evict", "9"]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("manifest"), "{}", stderr(&o));
    assert!(dir.join("Game (Disc 1).chd").exists());
    assert_eq!(
        state_of(&e).by_rom_id(9).unwrap().unwrap().status,
        Status::Local
    );
}

#[test]
fn trim_skips_folder_with_user_files() {
    let (e, dir) = folder_env(true, true);
    let o = cmd(&e)
        .args(["cache", "trim"])
        .env("BLOWCART_TEST_FREE_SPACE", GIB.to_string())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stdout(&o).contains("psx/Game.m3u: kept: ") && stdout(&o).contains("Game (Disc 1).sbi"),
        "{}",
        stdout(&o)
    );
    assert!(dir.join("Game (Disc 1).chd").exists());
    assert!(dir.join("Game (Disc 1).sbi").exists());
}

#[test]
fn status_shows_waiting_sessions() {
    let e = env(Some(""));
    let mut st = state_of(&e);
    st.queue_session(7, 0, 60_000).unwrap();
    st.queue_session(8, 0, 60_000).unwrap();
    let bad = st.pending_sessions().unwrap()[1].id;
    st.session_failed(bad, "rom not found").unwrap();
    let o = cmd(&e).arg("status").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.contains("play sessions waiting: 2"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.contains("rom not found") && l.contains('8')),
        "{out}"
    );
}

#[test]
fn sync_sends_queue() {
    let mut e = synced();
    let m = e
        .server
        .mock("POST", "/api/play-sessions")
        .with_body(r#"{"results":[{"index":0,"status":"created","id":1,"detail":null}],"created_count":1,"skipped_count":0}"#)
        .expect(1)
        .create();
    fs::write(e.home.path().join("cfg/blowcart/device_id"), "dev-1\n").unwrap();
    state_of(&e).queue_session(7, 0, 60_000).unwrap();
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    m.assert();
    assert!(state_of(&e).pending_sessions().unwrap().is_empty());
}

fn ra_cfg(e: &Env) -> std::path::PathBuf {
    let dir = e
        .home
        .path()
        .join(".var/app/org.libretro.RetroArch/config/retroarch");
    fs::create_dir_all(&dir).unwrap();
    dir.join("retroarch.cfg")
}

fn enable_ra(e: &Env) -> std::process::Output {
    cmd(e)
        .args([
            "retroarch",
            "enable",
            "--username",
            "tomek",
            "--password-stdin",
        ])
        .write_stdin("secret\n")
        .output()
        .unwrap()
}

#[test]
fn retroarch_enable_writes_config() {
    let e = env(Some(""));
    let cfg = ra_cfg(&e);
    fs::write(&cfg, "video_fullscreen = \"true\"\n").unwrap();
    let o = enable_ra(&e);
    assert!(o.status.success(), "{}{}", stdout(&o), stderr(&o));
    assert!(
        stdout(&o).contains("RetroArch Cloud Sync: on"),
        "{}",
        stdout(&o)
    );
    let text = fs::read_to_string(&cfg).unwrap();
    assert!(
        text.contains(&format!(
            "webdav_url = \"{}/api/sync/retroarch/\"",
            e.server.url()
        )),
        "{text}"
    );
    assert!(text.contains("webdav_username = \"tomek\""), "{text}");
    assert!(text.contains("webdav_password = \"secret\""), "{text}");
    assert!(text.contains("video_fullscreen = \"true\""), "{text}");
    assert!(cfg.with_file_name("retroarch.cfg.pre-blowcart").exists());
}

#[test]
fn retroarch_disable_turns_off() {
    let e = env(Some(""));
    let cfg = ra_cfg(&e);
    fs::write(&cfg, "video_fullscreen = \"true\"\n").unwrap();
    assert!(enable_ra(&e).status.success());
    let o = cmd(&e).args(["retroarch", "disable"]).output().unwrap();
    assert!(o.status.success(), "{}{}", stdout(&o), stderr(&o));
    assert!(
        stdout(&o).contains("RetroArch Cloud Sync: off"),
        "{}",
        stdout(&o)
    );
    let text = fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("cloud_sync_enable = \"false\""), "{text}");
    assert!(!text.contains("secret"), "{text}");
}

#[test]
fn retroarch_enable_without_config_fails() {
    let e = env(Some(""));
    let o = enable_ra(&e);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("start RetroArch once"),
        "{}",
        stderr(&o)
    );
    assert!(!e.home.path().join(".var").exists());
}

#[test]
fn doctor_reports_retroarch_state() {
    let e = synced();
    let cfg = ra_cfg(&e);
    fs::write(&cfg, "video_fullscreen = \"true\"\n").unwrap();
    let o = cmd(&e).arg("doctor").output().unwrap();
    assert!(
        stdout(&o).contains("ok: RetroArch Cloud Sync is off\n"),
        "{}",
        stdout(&o)
    );
    // Cloud Sync is experimental (README): doctor must not push users to it.
    assert!(!stdout(&o).contains("retroarch enable"), "{}", stdout(&o));
    assert!(enable_ra(&e).status.success());
    let o = cmd(&e).arg("doctor").output().unwrap();
    assert!(
        stdout(&o).contains("ok: RetroArch Cloud Sync to RomM is on"),
        "{}",
        stdout(&o)
    );
}
