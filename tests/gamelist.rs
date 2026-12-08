use std::fs;

use blowcart::esde::gamelist::{GameMeta, merge};
use blowcart::fsutil::write_atomic;

/// A parsed `<game>`: its children as (tag, unescaped text), in order.
type Game = Vec<(String, String)>;

/// A minimal independent reader for the merged output (top-level elements
/// before `<gameList>` are skipped).
fn games(xml: &str) -> Vec<Game> {
    use quick_xml::events::Event;
    let mut r = quick_xml::Reader::from_str(xml);
    let (mut out, mut cur, mut tag, mut text) =
        (Vec::new(), None::<Game>, None::<String>, String::new());
    loop {
        match r.read_event().unwrap() {
            Event::Start(e) => {
                let name = e.name().as_ref().to_string();
                if name == "game" {
                    cur = Some(Vec::new());
                } else if cur.is_some() {
                    tag = Some(name);
                    text.clear();
                }
            }
            Event::Text(t) => text.push_str(&t.xml10_content()),
            Event::GeneralRef(g) => {
                let ent = g.to_string();
                text.push_str(quick_xml::escape::resolve_predefined_entity(&ent).unwrap());
            }
            Event::End(e) => {
                let name = e.name().as_ref().to_string();
                if name == "game" {
                    out.push(cur.take().unwrap());
                } else if let (Some(g), Some(t)) = (cur.as_mut(), tag.take()) {
                    g.push((t, text.clone()));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

fn field<'a>(g: &'a Game, tag: &str) -> Option<&'a str> {
    g.iter().find(|(t, _)| t == tag).map(|(_, v)| v.as_str())
}

fn by_path<'a>(gs: &'a [Game], path: &str) -> &'a Game {
    gs.iter()
        .find(|g| field(g, "path") == Some(path))
        .unwrap_or_else(|| panic!("no game {path}"))
}

fn meta(name: &str) -> GameMeta {
    GameMeta {
        name: name.into(),
        desc: Some("From RomM".into()),
        release_date: Some("19950311T000000".into()),
        developer: Some("Square".into()),
        publisher: None,
        genre: Some("RPG".into()),
        players: None,
    }
}

const USER: &str = include_str!("fixtures/gamelist_user.xml");

#[test]
fn adds_to_empty() {
    let out = merge(None, &[("A & B.sfc".into(), meta("A & B <Pokémon>"))], &[]).unwrap();
    let gs = games(&out);
    assert_eq!(gs.len(), 1);
    assert_eq!(field(&gs[0], "path"), Some("./A & B.sfc"));
    assert_eq!(field(&gs[0], "name"), Some("A & B <Pokémon>"));
    assert_eq!(field(&gs[0], "genre"), Some("RPG"));
    assert!(
        out.starts_with("<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>"),
        "{out}"
    );
    assert!(out.ends_with("</gameList>\n"));
}

#[test]
fn preserves_user_entries_and_esde_fields() {
    let out = merge(
        Some(USER),
        &[("Chrono Trigger (USA).sfc".into(), meta("Chrono Trigger"))],
        &[],
    )
    .unwrap();

    // The user's entries come back byte-for-byte.
    let metroid = &USER[USER.find("\t<game>").unwrap()..USER.find("\t</game>").unwrap() + 8];
    assert!(out.contains(metroid), "{out}");
    let gs = games(&out);
    assert_eq!(gs.len(), 3);
    assert_eq!(
        field(
            by_path(&gs, "./Super Metroid (Japan, USA) (En,Ja).sfc"),
            "favorite"
        ),
        Some("true")
    );
    assert_eq!(
        field(by_path(&gs, "./Pokémon Puzzle League.sfc"), "customtag"),
        Some("x")
    );
    assert_eq!(
        field(by_path(&gs, "./Chrono Trigger (USA).sfc"), "name"),
        Some("Chrono Trigger")
    );
}

#[test]
fn keeps_other_top_level_elements() {
    let out = merge(Some(USER), &[], &[]).unwrap();
    assert!(out.contains("<alternativeEmulator>\n\t<label>Snes9x - Current</label>\n</alternativeEmulator>\n<gameList>"), "{out}");
    assert!(
        out.contains("\t<folder>\n\t\t<path>./Hacks</path>"),
        "{out}"
    );
}

#[test]
fn upsert_keeps_esde_fields() {
    let out = merge(
        Some(USER),
        &[(
            "Super Metroid (Japan, USA) (En,Ja).sfc".into(),
            meta("Super Metroid"),
        )],
        &[],
    )
    .unwrap();
    let gs = games(&out);
    assert_eq!(gs.len(), 2);
    let g = by_path(&gs, "./Super Metroid (Japan, USA) (En,Ja).sfc");
    assert_eq!(field(g, "desc"), Some("From RomM"));
    assert_eq!(field(g, "developer"), Some("Square"));
    assert_eq!(field(g, "playcount"), Some("12"));
    assert_eq!(field(g, "favorite"), Some("true"));
    assert_eq!(field(g, "rating"), Some("0.9"));
    // Child order is kept: rating stays between desc and releasedate.
    let tags: Vec<&str> = g.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(&tags[..4], ["path", "name", "desc", "rating"]);
}

#[test]
fn upsert_matches_escaped_path() {
    let xml = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./A &amp; B.sfc</path>\n\t\t<name>old</name>\n\t\t<playcount>3</playcount>\n\t</game>\n</gameList>\n";
    let out = merge(Some(xml), &[("A & B.sfc".into(), meta("new"))], &[]).unwrap();
    let gs = games(&out);
    assert_eq!(gs.len(), 1);
    assert_eq!(field(&gs[0], "name"), Some("new"));
    assert_eq!(field(&gs[0], "playcount"), Some("3"));
}

#[test]
fn removal() {
    let out = merge(Some(USER), &[], &["Pokémon Puzzle League.sfc".into()]).unwrap();
    let gs = games(&out);
    assert_eq!(gs.len(), 1);
    assert_eq!(field(&gs[0], "name"), Some("Super Metroid"));
}

#[test]
fn malformed_aborts() {
    assert!(merge(Some("<gameList><game>"), &[], &[]).is_err());
    assert!(merge(Some("<gameList><game></gameList>"), &[], &[]).is_err());
    assert!(merge(Some("not xml at all"), &[], &[]).is_err());
}

#[test]
fn atomic_write_leaves_no_temp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gamelist.xml");
    fs::write(&path, "old").unwrap();
    write_atomic(&path, b"<gameList/>\n").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "<gameList/>\n");
    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["gamelist.xml"]);
}

#[test]
fn keeps_prolog() {
    let src = "<?xml version=\"1.0\"?>\n<!DOCTYPE gameList>\n<!-- c -->\n<?pi x?>\n<gameList>\n</gameList>\n";
    let out = merge(Some(src), &[], &[]).unwrap();
    let pos = |needle: &str| {
        out.find(needle)
            .unwrap_or_else(|| panic!("missing {needle}"))
    };
    assert!(pos("<!DOCTYPE gameList>") < pos("<!-- c -->"));
    assert!(pos("<!-- c -->") < pos("<?pi x?>"));
    assert!(pos("<?pi x?>") < pos("<gameList>"));
    assert_eq!(out.matches("<?xml").count(), 1);
}

#[cfg(unix)]
#[test]
fn write_through_symlink() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("real")).unwrap();
    fs::create_dir_all(dir.path().join("sys")).unwrap();
    fs::write(dir.path().join("real/gamelist.xml"), "old").unwrap();
    let link = dir.path().join("sys/gamelist.xml");
    std::os::unix::fs::symlink("../real/gamelist.xml", &link).unwrap();
    write_atomic(&link, b"new").unwrap();
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("real/gamelist.xml")).unwrap(),
        "new"
    );
}
