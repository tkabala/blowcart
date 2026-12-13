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

#[test]
fn byte_sizes() {
    for (s, n) in [
        ("20 GiB", 20u64 << 30),
        ("512MiB", 512 << 20),
        ("1.5 GB", 1_500_000_000),
        ("300 MB", 300_000_000),
    ] {
        assert_eq!(config::ByteSize::parse(s).unwrap().bytes, n, "{s}");
    }
    for s in ["20", "20 gb", "-1 GiB", "GiB", "1.2.3 GiB", ""] {
        assert!(
            config::ByteSize::parse(s).is_err(),
            "{s:?} should be rejected"
        );
    }
}

#[test]
fn cache_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[romm]\nurl = \"https://r.example/\"\n").unwrap();
    let cfg = config::load(&path).unwrap();
    assert_eq!(cfg.cache.min_free.bytes, 20 << 30);
    config::save(&path, &cfg).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains("20 GiB"));
}

#[test]
fn cache_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[romm]\nurl = \"https://r.example/\"\n[cache]\nmin_free = \"1.5 GB\"\n",
    )
    .unwrap();
    let cfg = config::load(&path).unwrap();
    assert_eq!(cfg.cache.min_free.bytes, 1_500_000_000);
    config::save(&path, &cfg).unwrap();
    let again = config::load(&path).unwrap();
    assert_eq!(again.cache.min_free.to_string(), "1.5 GB");
    assert!(std::fs::read_to_string(&path).unwrap().contains("1.5 GB"));
}

#[test]
fn gib_format() {
    assert_eq!(config::gib(3 << 29), "1.5 GiB");
}
