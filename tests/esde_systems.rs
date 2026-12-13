use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use blowcart::config::EsdeOverrides;
use blowcart::esde::systems::{builtin_xml, prefix_for, unwrap, wrap};

const EMUDECK: &str = include_str!("fixtures/esde/es_systems_emudeck.xml");
const BUILTIN: &str = include_str!("fixtures/esde/es_systems_builtin_linux.xml");
const P: &str = "/home/deck/.local/bin/blowcart launch %ROM% -- ";

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// (command texts) of the system called `name`, raw as in the file.
fn commands(xml: &str, name: &str) -> Vec<String> {
    let at = xml.find(&format!("<name>{name}</name>")).unwrap();
    let end = at + xml[at..].find("</system>").unwrap();
    let mut out = Vec::new();
    let mut rest = &xml[at..end];
    while let Some(i) = rest.find("<command") {
        rest = &rest[i..];
        let s = rest.find('>').unwrap() + 1;
        let e = rest.find("</command>").unwrap();
        out.push(rest[s..e].to_string());
        rest = &rest[e..];
    }
    out
}

#[test]
fn wraps_emudeck_entry_in_place() {
    let w = wrap(Some(EMUDECK), Some(BUILTIN), &names(&["n3ds"]), P).unwrap();
    assert_eq!(w.changed, ["n3ds"]);
    assert!(w.missing.is_empty());
    let before = commands(EMUDECK, "n3ds");
    let after = commands(&w.xml, "n3ds");
    assert_eq!(before.len(), 3);
    for (b, a) in before.iter().zip(&after) {
        assert_eq!(*a, format!("{P}{b}"));
    }
    assert_eq!(unwrap(&w.xml).unwrap(), EMUDECK);
}

#[test]
fn copies_builtin_system() {
    let w = wrap(Some(EMUDECK), Some(BUILTIN), &names(&["snes"]), P).unwrap();
    assert_eq!(w.changed, ["snes"]);
    assert!(w.xml.contains("<name>snes</name>"));
    assert!(
        w.xml
            .contains("<!-- added by blowcart: copy of ES-DE's built-in snes -->")
    );
    let orig = commands(BUILTIN, "snes");
    let new = commands(&w.xml, "snes");
    assert!(!orig.is_empty());
    assert_eq!(orig.len(), new.len());
    for (b, a) in orig.iter().zip(&new) {
        assert_eq!(*a, format!("{P}{b}"));
    }
    let tail = w.xml.trim_end();
    assert!(tail.ends_with("</system>\n</systemList>"));
}

#[test]
fn keeps_directives_and_non_rom_commands() {
    let w = wrap(None, Some(BUILTIN), &names(&["adam"]), P).unwrap();
    let orig = commands(BUILTIN, "adam");
    let new = commands(&w.xml, "adam");
    assert!(orig.iter().any(|c| c.contains("%STARTDIR%=~/.mame")));
    assert!(orig.iter().any(|c| !c.contains("%ROM%")));
    for (b, a) in orig.iter().zip(&new) {
        assert_eq!(*a, format!("{P}{b}"));
    }
}

#[test]
fn idempotent() {
    let sys = names(&["n3ds", "snes"]);
    let a = wrap(Some(EMUDECK), Some(BUILTIN), &sys, P).unwrap();
    let b = wrap(Some(&a.xml), Some(BUILTIN), &sys, P).unwrap();
    assert_eq!(a.xml, b.xml);
    assert!(b.changed.is_empty());
}

#[test]
fn stale_prefix_replaced() {
    let sys = names(&["n3ds", "snes"]);
    let old = "/old/blowcart launch %ROM% -- ";
    let a = wrap(Some(EMUDECK), Some(BUILTIN), &sys, old).unwrap();
    let b = wrap(Some(&a.xml), Some(BUILTIN), &sys, P).unwrap();
    assert_eq!(b.changed, ["n3ds", "snes"]);
    for s in ["n3ds", "snes"] {
        for c in commands(&b.xml, s) {
            assert!(c.starts_with(P));
            assert_eq!(c.matches("launch %ROM% --").count(), 1, "{c}");
        }
    }
    assert_eq!(unwrap(&b.xml).unwrap(), EMUDECK);
}

#[test]
fn unwrap_restores_original() {
    let w = wrap(Some(EMUDECK), Some(BUILTIN), &names(&["n3ds", "snes"]), P).unwrap();
    assert_ne!(w.xml, EMUDECK);
    assert_eq!(unwrap(&w.xml).unwrap(), EMUDECK);
}

#[test]
fn unknown_system_reported() {
    let w = wrap(Some(EMUDECK), Some(BUILTIN), &names(&["nosuch"]), P).unwrap();
    assert_eq!(w.missing, ["nosuch"]);
    assert!(w.changed.is_empty());
    assert_eq!(w.xml, EMUDECK);
}

#[test]
fn no_custom_file() {
    let w = wrap(None, Some(BUILTIN), &names(&["gb"]), P).unwrap();
    assert!(w.xml.starts_with("<?xml version=\"1.0\"?>\n<systemList>\n"));
    assert!(w.xml.trim_end().ends_with("</systemList>"));
    assert_eq!(w.xml.matches("<system>").count(), 1);
    assert!(w.xml.contains("<name>gb</name>"));
    assert_eq!(w.changed, ["gb"]);
}

#[test]
fn prefix_rejects_bad_paths() {
    assert!(prefix_for(Path::new("/a b/blowcart")).is_err());
    assert!(prefix_for(Path::new("/a/$HOME/blowcart")).is_err());
    assert!(prefix_for(Path::new("blowcart")).is_err());
    assert!(prefix_for(Path::new("bin/blowcart")).is_err());
    let e = prefix_for(Path::new("/a/blowcart-x86_64")).unwrap_err();
    assert!(e.to_string().contains("must be named blowcart"), "{e}");
    assert_eq!(
        prefix_for(Path::new("/home/deck/.local/bin/blowcart")).unwrap(),
        "/home/deck/.local/bin/blowcart launch %ROM% -- "
    );
    assert_eq!(
        prefix_for(Path::new("/a/blowcart")).unwrap(),
        "/a/blowcart launch %ROM% -- "
    );
}

#[test]
fn builtin_from_fake_appimage() {
    let home = tempfile::tempdir().unwrap();
    let apps = home.path().join("Applications");
    std::fs::create_dir_all(&apps).unwrap();
    let script = apps.join("ES-DE.AppImage");
    std::fs::write(
        &script,
        "#!/bin/sh\n[ \"$1\" = --appimage-extract ] || exit 1\nmkdir -p \"AppDir/$(dirname \"$2\")\"\nprintf '<systemList>fake</systemList>' > \"AppDir/$2\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let xml = builtin_xml(home.path(), &EsdeOverrides::default()).unwrap();
    assert_eq!(xml, "<systemList>fake</systemList>");
}

#[test]
fn empty_commands_left_alone() {
    let doc = "<systemList>\n<system><name>x</name>\n<command/>\n<command></command>\n<command>  </command>\n<command>emu %ROM%</command>\n</system>\n</systemList>\n";
    let w = wrap(Some(doc), None, &names(&["x"]), P).unwrap();
    assert_eq!(w.changed, ["x"]);
    assert!(
        w.xml
            .contains("<command/>\n<command></command>\n<command>  </command>\n")
    );
    assert_eq!(w.xml.matches(P).count(), 1);
    let again = wrap(Some(&w.xml), None, &names(&["x"]), P).unwrap();
    assert_eq!(again.xml, w.xml);
    assert!(again.changed.is_empty());
    assert_eq!(unwrap(&w.xml).unwrap(), doc);
    let only = "<systemList>\n<system><name>y</name><command/><command></command></system>\n</systemList>\n";
    let w = wrap(Some(only), None, &names(&["y"]), P).unwrap();
    assert_eq!(w.xml, only);
    assert!(w.changed.is_empty());
}

#[test]
fn ensure_needs_no_builtin_when_system_present() {
    use blowcart::esde::paths::EsdePaths;
    use blowcart::esde::systems::ensure;
    let home = tempfile::tempdir().unwrap();
    let esde = home.path().join("ES-DE");
    std::fs::create_dir_all(esde.join("custom_systems")).unwrap();
    std::fs::write(esde.join("custom_systems/es_systems.xml"), EMUDECK).unwrap();
    let paths = EsdePaths {
        esde_dir: esde.clone(),
        roms_dir: home.path().join("roms"),
        media_dir: home.path().join("media"),
    };
    let ov = EsdeOverrides {
        appimage: Some(home.path().join("missing.AppImage")),
        ..Default::default()
    };
    let w = ensure(
        &paths,
        home.path(),
        &ov,
        &names(&["n3ds"]),
        Path::new("/x/blowcart"),
    )
    .unwrap();
    assert_eq!(w.changed, ["n3ds"]);
    let text = std::fs::read_to_string(esde.join("custom_systems/es_systems.xml")).unwrap();
    assert!(text.contains("/x/blowcart launch %ROM% -- %EMULATOR_AZAHAR% %ROM%"));
    assert!(
        esde.join("custom_systems/es_systems.xml.blowcart.bak")
            .exists()
    );
    // A missing system with no ES-DE available is reported, not an error.
    let w = ensure(
        &paths,
        home.path(),
        &ov,
        &names(&["snes"]),
        Path::new("/x/blowcart"),
    )
    .unwrap();
    assert_eq!(w.missing, ["snes"]);
}

fn esde_home(custom: Option<&str>) -> (tempfile::TempDir, blowcart::esde::paths::EsdePaths) {
    let home = tempfile::tempdir().unwrap();
    let esde = home.path().join("ES-DE");
    if let Some(c) = custom {
        std::fs::create_dir_all(esde.join("custom_systems")).unwrap();
        std::fs::write(esde.join("custom_systems/es_systems.xml"), c).unwrap();
    }
    let paths = blowcart::esde::paths::EsdePaths {
        esde_dir: esde,
        roms_dir: home.path().join("roms"),
        media_dir: home.path().join("media"),
    };
    (home, paths)
}

/// An "AppImage" that extracts the built-in fixture.
fn fake_builtin(home: &Path) -> EsdeOverrides {
    let src = home.join("builtin.xml");
    std::fs::write(&src, BUILTIN).unwrap();
    let script = home.join("fake.AppImage");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n[ \"$1\" = --appimage-extract ] || exit 1\nmkdir -p \"AppDir/$(dirname \"$2\")\"\ncp '{}' \"AppDir/$2\"\n",
            src.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    EsdeOverrides {
        appimage: Some(script),
        ..Default::default()
    }
}

#[test]
fn parse_builtin_extensions() {
    use blowcart::esde::systems::parse_extensions;
    let m = parse_extensions(BUILTIN).unwrap();
    assert!(m["psx"].contains(".m3u") && m["psx"].contains(".zip"));
    assert!(m["gba"].contains(".zip") && !m["gba"].contains(".m3u"));
    assert!(m["ps2"].contains(".m3u") && !m["ps2"].contains(".zip"));
    assert!(m["psx"].iter().all(|e| *e == e.to_lowercase()));
}

#[test]
fn parse_extensions_unescapes_and_lowercases() {
    use blowcart::esde::systems::parse_extensions;
    let doc = "<systemList><system><name>a&amp;b</name><extension>.CUE .Bin\n  .m3u&#32;.ZIP</extension></system><system><name>nox</name></system></systemList>";
    let m = parse_extensions(doc).unwrap();
    let got: Vec<&str> = m["a&b"].iter().map(String::as_str).collect();
    assert_eq!(got, [".bin", ".cue", ".m3u", ".zip"]);
    assert!(m["nox"].is_empty());
    assert!(parse_extensions("<nope/>").is_err());
}

#[test]
fn extensions_custom_only_without_builtin() {
    use blowcart::esde::systems::extensions;
    let (home, paths) = esde_home(Some(EMUDECK));
    let ov = EsdeOverrides {
        appimage: Some(home.path().join("missing.AppImage")),
        ..Default::default()
    };
    let (m, err) = extensions(&paths, home.path(), &ov, &names(&["n3ds"]));
    assert!(m["n3ds"].contains(".zip") && !m["n3ds"].contains(".desktop"));
    assert!(err.is_none(), "built-in is not read when not needed");
    let (m, err) = extensions(&paths, home.path(), &ov, &names(&["n3ds", "psx"]));
    assert!(m.contains_key("n3ds") && !m.contains_key("psx"));
    assert!(err.is_some());
}

#[test]
fn extensions_fall_back_to_builtin() {
    use blowcart::esde::systems::extensions;
    let (home, paths) = esde_home(Some(EMUDECK));
    let ov = fake_builtin(home.path());
    let (m, err) = extensions(&paths, home.path(), &ov, &names(&["n3ds", "psx", "nosuch"]));
    assert!(err.is_none());
    assert!(!m["n3ds"].contains(".desktop"), "custom wins over built-in");
    assert!(m["psx"].contains(".m3u"));
    assert!(!m.contains_key("nosuch"));
    // No custom file at all: everything from the built-in.
    let (home, paths) = esde_home(None);
    let ov = fake_builtin(home.path());
    let (m, _) = extensions(&paths, home.path(), &ov, &names(&["ps2"]));
    assert!(m["ps2"].contains(".m3u"));
    // Unparseable custom file counts as empty.
    let (home, paths) = esde_home(Some("<<<"));
    let ov = fake_builtin(home.path());
    let (m, err) = extensions(&paths, home.path(), &ov, &names(&["gba"]));
    assert!(err.is_none() && m["gba"].contains(".zip"));
}
