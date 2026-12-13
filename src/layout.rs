//! Layout choice and m3u rules (pure): how a RomM game lands in ES-DE.

use std::cmp::Ordering;

use crate::esde::systems::Exts;
use crate::romm::{Rom, RomFile};
use crate::state::Layout;
use crate::sync::{SkipReason, safe_name};

/// A game's layout and its ES-DE name (the entry in the system folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub layout: Layout,
    pub name: String,
}

/// What launches a multi-member game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    File(String),
    M3u(Vec<String>),
}

pub(crate) fn lower_ext(name: &str) -> String {
    name.rfind('.')
        .map(|i| name[i..].to_ascii_lowercase())
        .unwrap_or_default()
}

/// The final extension with the dot, in its original case ("" if none).
fn ext_of(name: &str) -> &str {
    name.rfind('.').map(|i| &name[i..]).unwrap_or("")
}

fn lists(exts: &Exts, ext: &str) -> bool {
    exts.contains(&ext.to_ascii_lowercase())
}

/// Whether choosing a layout needs the game's file list: false when `choose`
/// decides without it (no extension list, a system without `.m3u`, ...).
pub fn needs_files(rom: &Rom, exts: Option<&Exts>) -> bool {
    if rom.has_multiple_files {
        return exts.is_some_and(|e| e.contains(".m3u"));
    }
    rom.has_nested_single_file
        || (lower_ext(&rom.fs_name) == ".zip" && exts.is_some_and(|e| !e.contains(".zip")))
}

pub fn choose(
    rom: &Rom,
    files: Option<&[RomFile]>,
    exts: Option<&Exts>,
) -> Result<Chosen, SkipReason> {
    let fs_name = rom.fs_name.as_str();
    let files = files.unwrap_or(&[]);
    let chosen = |layout, name: &str| {
        Ok(Chosen {
            layout,
            name: name.to_string(),
        })
    };

    if rom.has_multiple_files {
        let exts = exts.ok_or(SkipReason::UnknownSystem)?;
        if !exts.contains(".m3u") {
            return Err(SkipReason::NoM3u);
        }
        if !safe_name(fs_name) || files.iter().any(|f| !safe_name(&f.file_name)) {
            return Err(SkipReason::BadName);
        }
        let names: Vec<&str> = files.iter().map(|f| f.file_name.as_str()).collect();
        // One folder holds them all, and SD cards ignore case.
        let mut lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
        lower.sort();
        if lower.windows(2).any(|w| w[0] == w[1]) {
            return Err(SkipReason::DuplicateName);
        }
        let romm_m3u = names.iter().any(|n| lower_ext(n) == ".m3u");
        if !romm_m3u && m3u_lines(&names).is_none() {
            return Err(SkipReason::NoLaunchFile);
        }
        return chosen(Layout::M3uDir, &format!("{fs_name}.m3u"));
    }
    if rom.has_nested_single_file {
        let [file] = files else {
            return Err(SkipReason::NoLaunchFile);
        };
        if !safe_name(&file.file_name) {
            return Err(SkipReason::BadName);
        }
        return chosen(Layout::Nested, &file.file_name);
    }
    match lower_ext(fs_name).as_str() {
        ".zip" => {
            let exts = exts.ok_or(SkipReason::UnknownSystem)?;
            if exts.contains(".zip") {
                return file_layout(fs_name);
            }
            let members = files
                .first()
                .and_then(|f| f.archive_members.as_deref())
                .filter(|m| !m.is_empty())
                .ok_or(SkipReason::UnknownArchive)?;
            if members.iter().any(|m| !safe_name(&m.name)) {
                return Err(SkipReason::BadName);
            }
            let stem = &fs_name[..fs_name.len() - ".zip".len()];
            if let [only] = members {
                return if lists(exts, ext_of(&only.name)) {
                    chosen(Layout::Unpack, &only.name)
                } else {
                    Err(SkipReason::NoLaunchFile)
                };
            }
            let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
            match launch_entry(&names, &|e| exts.contains(e)) {
                Some(Launch::File(n)) if lists(exts, ext_of(&n)) => {
                    chosen(Layout::Unpack, &format!("{stem}{}", ext_of(&n)))
                }
                Some(Launch::File(_)) => Err(SkipReason::NoLaunchFile),
                Some(Launch::M3u(_)) if exts.contains(".m3u") => {
                    chosen(Layout::Unpack, &format!("{stem}.m3u"))
                }
                Some(Launch::M3u(_)) => Err(SkipReason::NoM3u),
                None => Err(SkipReason::NoLaunchFile),
            }
        }
        ".7z" | ".rar" => {
            let exts = exts.ok_or(SkipReason::UnknownSystem)?;
            if lists(exts, ext_of(fs_name)) {
                file_layout(fs_name)
            } else {
                Err(SkipReason::NeedsUnpack)
            }
        }
        _ => file_layout(fs_name),
    }
}

fn file_layout(name: &str) -> Result<Chosen, SkipReason> {
    if !safe_name(name) {
        return Err(SkipReason::BadName);
    }
    Ok(Chosen {
        layout: Layout::File,
        name: name.to_string(),
    })
}

/// What launches a set of member names: an `.m3u` member; else the first
/// non-empty disc tier (one name, or several behind a generated m3u); else
/// the only member `accepts` takes (`accepts` gets a lowercase `.ext`).
pub fn launch_entry(names: &[&str], accepts: &dyn Fn(&str) -> bool) -> Option<Launch> {
    if let Some(m) = names.iter().find(|n| lower_ext(n) == ".m3u") {
        return Some(Launch::File(m.to_string()));
    }
    if let Some(lines) = m3u_lines(names) {
        return Some(match <[String; 1]>::try_from(lines) {
            Ok([one]) => Launch::File(one),
            Err(lines) => Launch::M3u(lines),
        });
    }
    let mut ok = names.iter().filter(|n| accepts(&lower_ext(n)));
    match (ok.next(), ok.next()) {
        (Some(n), None) => Some(Launch::File(n.to_string())),
        _ => None,
    }
}

/// The disc files an m3u lists: every `.cue`; else every `.gdi`/`.ccd`; else
/// every disc image; sorted naturally. `None` when there are none.
pub fn m3u_lines(names: &[&str]) -> Option<Vec<String>> {
    const TIERS: [&[&str]; 3] = [
        &[".cue"],
        &[".gdi", ".ccd"],
        &[".chd", ".iso", ".rvz", ".cso", ".pbp", ".img"],
    ];
    TIERS.iter().find_map(|tier| {
        let mut v: Vec<String> = names
            .iter()
            .filter(|n| tier.contains(&lower_ext(n).as_str()))
            .map(|n| n.to_string())
            .collect();
        v.sort_by(|a, b| natural_cmp(a, b));
        (!v.is_empty()).then_some(v)
    })
}

/// One name per line, LF endings, trailing LF.
pub fn m3u_text(lines: &[String]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Digit runs compare as numbers, everything else byte-wise.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let ei = i + a[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            let ej = j + b[j..].iter().take_while(|c| c.is_ascii_digit()).count();
            let (da, db) = (trim_zeros(&a[i..ei]), trim_zeros(&b[j..ej]));
            let ord = da.len().cmp(&db.len()).then_with(|| da.cmp(db));
            if ord != Ordering::Equal {
                return ord;
            }
            (i, j) = (ei, ej);
        } else {
            if a[i] != b[j] {
                return a[i].cmp(&b[j]);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|c| **c == b'0').count();
    &d[n..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::romm::ArchiveMember;

    fn rom(fs_name: &str) -> Rom {
        Rom {
            id: 1,
            platform_id: 1,
            fs_name: fs_name.into(),
            name: None,
            summary: None,
            sha1_hash: None,
            fs_size_bytes: 1,
            has_multiple_files: false,
            has_nested_single_file: false,
            path_cover_large: None,
            metadatum: None,
        }
    }
    fn multi(fs_name: &str) -> Rom {
        Rom {
            has_multiple_files: true,
            ..rom(fs_name)
        }
    }
    fn file(name: &str) -> RomFile {
        RomFile {
            id: 1,
            file_name: name.into(),
            file_size_bytes: 1,
            sha1_hash: None,
            archive_members: None,
        }
    }
    fn files(names: &[&str]) -> Vec<RomFile> {
        names.iter().map(|n| file(n)).collect()
    }
    fn zip_file(members: &[&str]) -> Vec<RomFile> {
        vec![RomFile {
            archive_members: Some(
                members
                    .iter()
                    .map(|n| ArchiveMember {
                        name: n.to_string(),
                        size: 1,
                        sha1_hash: None,
                    })
                    .collect(),
            ),
            ..file("x.zip")
        }]
    }
    fn exts(list: &[&str]) -> Exts {
        list.iter().map(|s| s.to_string()).collect()
    }
    fn c(layout: Layout, name: &str) -> Result<Chosen, SkipReason> {
        Ok(Chosen {
            layout,
            name: name.into(),
        })
    }

    #[test]
    fn multi_unknown_system() {
        let f = files(&["a.cue"]);
        assert_eq!(
            choose(&multi("G"), Some(&f), None),
            Err(SkipReason::UnknownSystem)
        );
    }

    #[test]
    fn multi_no_m3u() {
        let f = files(&["a.cue"]);
        assert_eq!(
            choose(&multi("G"), Some(&f), Some(&exts(&[".cue"]))),
            Err(SkipReason::NoM3u)
        );
    }

    #[test]
    fn multi_bad_name() {
        let f = files(&["a.cue", "../x"]);
        assert_eq!(
            choose(&multi("G"), Some(&f), Some(&exts(&[".m3u"]))),
            Err(SkipReason::BadName)
        );
    }

    #[test]
    fn multi_duplicate_names() {
        // `Disc 1/Track 01.bin` and `Disc 2/Track 01.bin` in RomM.
        for names in [
            ["Game.cue", "Track 01.bin", "Track 01.bin"],
            ["Game.cue", "Track 01.bin", "TRACK 01.BIN"],
        ] {
            assert_eq!(
                choose(&multi("G"), Some(&files(&names)), Some(&exts(&[".m3u"]))),
                Err(SkipReason::DuplicateName)
            );
        }
    }

    #[test]
    fn multi_no_launch_file() {
        let f = files(&["a.bin"]);
        assert_eq!(
            choose(&multi("G"), Some(&f), Some(&exts(&[".m3u"]))),
            Err(SkipReason::NoLaunchFile)
        );
    }

    #[test]
    fn multi_m3u_dir() {
        let f = files(&["a.cue", "a.bin"]);
        assert_eq!(
            choose(&multi("G (USA)"), Some(&f), Some(&exts(&[".m3u"]))),
            c(Layout::M3uDir, "G (USA).m3u")
        );
        let f = files(&["list.M3U", "a.bin"]);
        assert_eq!(
            choose(&multi("G"), Some(&f), Some(&exts(&[".m3u"]))),
            c(Layout::M3uDir, "G.m3u")
        );
    }

    #[test]
    fn nested() {
        let mut r = rom("Folder");
        r.has_nested_single_file = true;
        let f = files(&["Game.sfc"]);
        assert_eq!(choose(&r, Some(&f), None), c(Layout::Nested, "Game.sfc"));
        let f = files(&["a/b"]);
        assert_eq!(choose(&r, Some(&f), None), Err(SkipReason::BadName));
    }

    #[test]
    fn zip_cases() {
        let z = rom("Game (USA).zip");
        let e = exts(&[".cue", ".m3u"]);
        assert_eq!(choose(&z, None, None), Err(SkipReason::UnknownSystem));
        assert_eq!(
            choose(&z, None, Some(&exts(&[".zip"]))),
            c(Layout::File, "Game (USA).zip")
        );
        assert_eq!(choose(&z, None, Some(&e)), Err(SkipReason::UnknownArchive));
        assert_eq!(
            choose(&z, Some(&zip_file(&[])), Some(&e)),
            Err(SkipReason::UnknownArchive)
        );
        assert_eq!(
            choose(&z, Some(&zip_file(&["a/b.cue"])), Some(&e)),
            Err(SkipReason::BadName)
        );
        assert_eq!(
            choose(&z, Some(&zip_file(&["G.cue"])), Some(&e)),
            c(Layout::Unpack, "G.cue")
        );
        assert_eq!(
            choose(&z, Some(&zip_file(&["G.bin"])), Some(&e)),
            Err(SkipReason::NoLaunchFile)
        );
        assert_eq!(
            choose(&z, Some(&zip_file(&["a.bin", "b.bin"])), Some(&e)),
            Err(SkipReason::NoLaunchFile)
        );
    }

    #[test]
    fn unpack_multi_member_name() {
        let z = rom("Game (USA).zip");
        let f = zip_file(&["Game.cue", "Game (Track 1).bin", "Game (Track 2).bin"]);
        assert_eq!(
            choose(&z, Some(&f), Some(&exts(&[".cue"]))),
            c(Layout::Unpack, "Game (USA).cue")
        );
    }

    #[test]
    fn multi_disc_zip_is_m3u() {
        let z = rom("Game.zip");
        let f = zip_file(&["d1.cue", "d1.bin", "d2.cue", "d2.bin"]);
        assert_eq!(
            choose(&z, Some(&f), Some(&exts(&[".cue", ".m3u"]))),
            c(Layout::Unpack, "Game.m3u")
        );
        assert_eq!(
            choose(&z, Some(&f), Some(&exts(&[".cue"]))),
            Err(SkipReason::NoM3u)
        );
    }

    #[test]
    fn archives_7z_rar() {
        let e = exts(&[".7z", ".cue"]);
        assert_eq!(
            choose(&rom("G.7z"), None, None),
            Err(SkipReason::UnknownSystem)
        );
        assert_eq!(
            choose(&rom("G.7z"), None, Some(&e)),
            c(Layout::File, "G.7z")
        );
        assert_eq!(
            choose(&rom("G.rar"), None, Some(&e)),
            Err(SkipReason::NeedsUnpack)
        );
    }

    #[test]
    fn plain_file() {
        assert_eq!(choose(&rom("G.sfc"), None, None), c(Layout::File, "G.sfc"));
        assert_eq!(
            choose(&rom("a\0b.sfc"), None, None),
            Err(SkipReason::BadName)
        );
    }

    #[test]
    fn needs_files_rules() {
        assert!(needs_files(&multi("G"), Some(&exts(&[".m3u"]))));
        assert!(needs_files(&rom("G.zip"), Some(&exts(&[".sfc"]))));
        assert!(!needs_files(&rom("G.zip"), Some(&exts(&[".zip"]))));
        assert!(!needs_files(&rom("G.sfc"), None));
        // The outcome can't depend on the files: no call.
        assert!(!needs_files(&multi("G"), None));
        assert!(!needs_files(&multi("G"), Some(&exts(&[".cue"]))));
        assert!(!needs_files(&rom("G.zip"), None));
        assert!(!needs_files(&rom("G.7z"), None));
        let mut n = rom("Folder");
        n.has_nested_single_file = true;
        assert!(needs_files(&n, None));
    }

    #[test]
    fn multi_member_launch_ext_must_be_listed() {
        let z = rom("G.zip");
        let f = zip_file(&["G.cue", "G.bin"]);
        assert_eq!(
            choose(&z, Some(&f), Some(&exts(&[".bin"]))),
            Err(SkipReason::NoLaunchFile)
        );
    }

    #[test]
    fn edge_cases() {
        let mut n = rom("Folder");
        n.has_nested_single_file = true;
        assert_eq!(choose(&n, Some(&[]), None), Err(SkipReason::NoLaunchFile));
        let two = files(&["a.sfc", "b.sfc"]);
        assert_eq!(choose(&n, Some(&two), None), Err(SkipReason::NoLaunchFile));
        let z = rom("Game.zip");
        let e = exts(&[".cue", ".m3u"]);
        assert_eq!(
            choose(&z, Some(&zip_file(&["G.CUE", "G.bin"])), Some(&e)),
            c(Layout::Unpack, "Game.CUE")
        );
        assert_eq!(
            choose(&z, Some(&zip_file(&["a.cue", "b.cue", "x.m3u"])), Some(&e)),
            c(Layout::Unpack, "Game.m3u")
        );
        assert_eq!(
            choose(&multi("G"), None, Some(&exts(&[".m3u"]))),
            Err(SkipReason::NoLaunchFile)
        );
        assert_eq!(natural_cmp("Disc 02", "Disc 10"), Ordering::Less);
    }

    #[test]
    fn natural_order() {
        let mut v = ["Game (Disc 10).cue", "Game (Disc 2).cue"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["Game (Disc 2).cue", "Game (Disc 10).cue"]);
    }

    #[test]
    fn cue_beats_bin() {
        assert_eq!(
            m3u_lines(&["b.bin", "a.cue", "a.bin"]),
            Some(vec!["a.cue".to_string()])
        );
    }

    #[test]
    fn gdi_when_no_cue() {
        assert_eq!(
            m3u_lines(&["a.gdi", "track01.raw"]),
            Some(vec!["a.gdi".to_string()])
        );
    }

    #[test]
    fn bare_discs() {
        assert_eq!(
            m3u_lines(&["b.chd", "a.chd"]),
            Some(vec!["a.chd".to_string(), "b.chd".to_string()])
        );
    }

    #[test]
    fn no_discs_is_none() {
        assert_eq!(m3u_lines(&["a.bin"]), None);
    }

    #[test]
    fn romm_m3u_wins() {
        assert_eq!(
            launch_entry(&["a.cue", "x.m3u", "b.cue"], &|_| true),
            Some(Launch::File("x.m3u".into()))
        );
    }

    #[test]
    fn launch_entry_tiers() {
        assert_eq!(
            launch_entry(&["a.cue", "a.bin"], &|_| true),
            Some(Launch::File("a.cue".into()))
        );
        assert_eq!(
            launch_entry(&["b.cue", "a.cue"], &|_| true),
            Some(Launch::M3u(vec!["a.cue".into(), "b.cue".into()]))
        );
        assert_eq!(
            launch_entry(&["a.bin", "g.sfc"], &|e| e == ".sfc"),
            Some(Launch::File("g.sfc".into()))
        );
        assert_eq!(launch_entry(&["a.bin", "g.sfc"], &|_| false), None);
    }

    #[test]
    fn m3u_text_lf() {
        assert_eq!(
            m3u_text(&["a.cue".into(), "b.cue".into()]),
            "a.cue\nb.cue\n"
        );
    }
}
