use std::fs;
use std::path::Path;

use blowcart::config::EsdeOverrides;
use blowcart::esde::paths::discover;

fn settings(home: &Path, body: &str) {
    let dir = home.join("ES-DE/settings");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("es_settings.xml"), body).unwrap();
}

#[test]
fn emudeck_layout() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("Emulation/roms")).unwrap();

    let p = discover(home.path(), &EsdeOverrides::default()).unwrap();

    assert_eq!(p.esde_dir, home.path().join("ES-DE"));
    assert_eq!(p.roms_dir, home.path().join("Emulation/roms"));
}

#[test]
fn falls_back_to_esde_default_roms() {
    let home = tempfile::tempdir().unwrap();
    let p = discover(home.path(), &EsdeOverrides::default()).unwrap();
    assert_eq!(p.roms_dir, home.path().join("ROMs"));
}

#[test]
fn setting_wins() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("Emulation/roms")).unwrap();
    settings(home.path(), include_str!("fixtures/es_settings.xml"));

    let p = discover(home.path(), &EsdeOverrides::default()).unwrap();

    assert_eq!(p.roms_dir, home.path().join("Games/roms"));
}

#[test]
fn override_wins_over_setting() {
    let home = tempfile::tempdir().unwrap();
    settings(home.path(), include_str!("fixtures/es_settings.xml"));
    let ov = EsdeOverrides {
        esde_dir: None,
        roms_dir: Some("/mnt/roms".into()),
        ..Default::default()
    };

    let p = discover(home.path(), &ov).unwrap();

    assert_eq!(p.roms_dir, Path::new("/mnt/roms"));
}

#[test]
fn symlinked_roms_not_canonicalized() {
    let home = tempfile::tempdir().unwrap();
    let sd = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join("Emulation")).unwrap();
    std::os::unix::fs::symlink(sd.path(), home.path().join("Emulation/roms")).unwrap();

    let p = discover(home.path(), &EsdeOverrides::default()).unwrap();

    assert_eq!(p.roms_dir, home.path().join("Emulation/roms"));
    assert_eq!(
        p.system_dir("snes"),
        home.path().join("Emulation/roms/snes")
    );
}

#[test]
fn default_media_dir() {
    let home = tempfile::tempdir().unwrap();
    settings(home.path(), include_str!("fixtures/es_settings.xml"));

    let p = discover(home.path(), &EsdeOverrides::default()).unwrap();

    assert_eq!(p.media_dir, home.path().join("ES-DE/downloaded_media"));
    assert_eq!(
        p.cover("snes", "Chrono Trigger (USA)", "png"),
        home.path()
            .join("ES-DE/downloaded_media/snes/covers/Chrono Trigger (USA).png")
    );
    assert_eq!(
        p.gamelist("snes"),
        home.path().join("ES-DE/gamelists/snes/gamelist.xml")
    );
}

#[test]
fn media_dir_setting() {
    let home = tempfile::tempdir().unwrap();
    settings(
        home.path(),
        "<?xml version=\"1.0\"?>\n<string name=\"MediaDirectory\" value=\"~/Media\" />\n",
    );
    let p = discover(home.path(), &EsdeOverrides::default()).unwrap();
    assert_eq!(p.media_dir, home.path().join("Media"));
}
