use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use blowcart::config;

#[test]
fn loads_minimal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[romm]\nurl = \"https://r.example/\"\n").unwrap();

    let cfg = config::load(&path).unwrap();

    assert_eq!(cfg.romm.url.as_str(), "https://r.example");
    assert!(cfg.esde.esde_dir.is_none());
    assert!(cfg.esde.roms_dir.is_none());
    assert!(cfg.sync.platforms.is_empty());
    assert!(cfg.platform_map.is_empty());
}

#[test]
fn rejects_bad_url() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[romm]\nurl = \"not a url\"\n").unwrap();

    let err = config::load(&path).unwrap_err();

    assert!(format!("{err:#}").contains("romm.url"), "got: {err:#}");
}

#[test]
fn save_then_load_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "[romm]\nurl = \"http://192.168.1.2:8081\"\n[platform_map]\npsx = \"psx-custom\"\n",
    )
    .unwrap();
    let cfg = config::load(&path).unwrap();

    config::save(&path, &cfg).unwrap();
    let again = config::load(&path).unwrap();

    assert_eq!(again.romm.url.as_str(), "http://192.168.1.2:8081");
    assert_eq!(
        again.platform_map.get("psx").map(String::as_str),
        Some("psx-custom")
    );
}

#[test]
fn token_file_is_0600() {
    let dir = tempfile::tempdir().unwrap();

    config::write_token(dir.path(), "secret-token\n").unwrap();

    let meta = std::fs::metadata(dir.path().join("token")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(config::read_token(dir.path()).unwrap(), "secret-token");
}

#[test]
fn xdg_overrides() {
    // The only test in this binary that touches the environment.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", "/x");
        std::env::set_var("XDG_DATA_HOME", "/y");
    }
    assert_eq!(config::config_dir(), PathBuf::from("/x/blowcart"));
    assert_eq!(config::data_dir(), PathBuf::from("/y/blowcart"));
}
