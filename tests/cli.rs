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
fn dry_run_writes_nothing() {
    let e = env(Some(""));
    let before = tree(e.home.path());
    let o = cmd(&e).args(["sync", "--dry-run"]).output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("created: 3"), "{}", stdout(&o));
    assert_eq!(before, tree(e.home.path()));
}

#[test]
fn sync_creates_then_settles() {
    let e = env(Some(""));
    let o = cmd(&e).arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.contains("created: 3"), "{out}");
    assert!(out.contains("skipped (multi-file, M3): 1"), "{out}");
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
    let e = env(Some("[sync]\nplatforms = [\"snes\"]\n"));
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
