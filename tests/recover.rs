use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use blowcart::config::BaseUrl;
use blowcart::esde::paths::EsdePaths;
use blowcart::fsutil;
use blowcart::manifest;
use blowcart::placeholder::{self, Placeholder};
use blowcart::recover::{self, Report};
use blowcart::romm::{RomFile, Romm};
use blowcart::state::{GameRow, Layout, State, Status};
use sha1::{Digest, Sha1};

const BODY: &[u8] = b"0123456789abcdefghij";

struct Env {
    _dir: tempfile::TempDir,
    paths: EsdePaths,
    state: State,
    tmp: PathBuf,
}

fn sha1_hex(b: &[u8]) -> String {
    Sha1::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let paths = EsdePaths {
        esde_dir: dir.path().join("ES-DE"),
        roms_dir: dir.path().join("roms"),
        media_dir: dir.path().join("media"),
    };
    fs::create_dir_all(paths.system_dir("snes")).unwrap();
    fs::create_dir_all(paths.system_dir("psx")).unwrap();
    let tmp = paths.tmp_dir();
    fs::create_dir_all(&tmp).unwrap();
    let state = State::open(&dir.path().join("data/state.db")).unwrap();
    Env {
        _dir: dir,
        paths,
        state,
        tmp,
    }
}

fn row(id: u64, system: &str, rel: &str, layout: Layout, status: Status) -> GameRow {
    GameRow {
        rom_id: id,
        system: system.into(),
        rel_path: rel.into(),
        sha1: Some(sha1_hex(BODY)),
        size: BODY.len() as u64,
        status,
        pinned: false,
        last_played: None,
        layout,
        local_since: None,
    }
}

fn ph(id: u64) -> Placeholder {
    Placeholder {
        rom_id: id,
        sha1: Some(sha1_hex(BODY)),
        size: BODY.len() as u64,
    }
}

fn status(e: &Env, id: u64) -> Status {
    e.state.by_rom_id(id).unwrap().unwrap().status
}

fn no_romm(_: u64) -> Result<Vec<RomFile>> {
    panic!("RomM must not be asked")
}

/// A complete folder game `psx/Game.m3u/` (row 7, `m3u-dir`).
fn folder_game(e: &mut Env, status: Status) -> PathBuf {
    let dest = e.paths.system_dir("psx").join("Game.m3u");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("Game.m3u"), "Game.cue\n").unwrap();
    fs::write(dest.join("Game.cue"), "cue!").unwrap();
    fs::write(dest.join("Game.bin"), "bin").unwrap();
    e.state
        .upsert(&row(7, "psx", "Game.m3u", Layout::M3uDir, status))
        .unwrap();
    dest
}

#[test]
fn sweep_keeps_resumable_part() {
    let mut e = env();
    e.state
        .upsert(&row(7, "snes", "A.sfc", Layout::File, Status::Remote))
        .unwrap();
    e.state
        .upsert(&row(9, "psx", "B.m3u", Layout::M3uDir, Status::Downloading))
        .unwrap();
    fs::write(e.tmp.join("7.part"), b"0123").unwrap();
    fs::create_dir_all(e.tmp.join("9")).unwrap();
    fs::write(e.tmp.join("9/B.bin.part"), b"01").unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert!(e.tmp.join("7.part").exists());
    assert!(e.tmp.join("9/B.bin.part").exists());
    assert!(r.fixed.is_empty(), "{r:?}");
}

#[test]
fn sweep_deletes_part_of_gone_game() {
    let mut e = env();
    e.state
        .upsert(&row(9, "snes", "C.sfc", Layout::File, Status::Local))
        .unwrap();
    fs::write(e.tmp.join("8.part"), b"0123").unwrap();
    fs::create_dir_all(e.tmp.join("8")).unwrap();
    fs::write(e.tmp.join("8/x.bin"), b"01").unwrap();
    fs::write(e.tmp.join("9.part"), b"0123").unwrap();
    fs::write(e.tmp.join("notes.txt"), b"not ours").unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert!(!e.tmp.join("8.part").exists());
    assert!(!e.tmp.join("8").exists());
    assert!(!e.tmp.join("9.part").exists());
    assert!(e.tmp.join("notes.txt").exists());
    assert_eq!(r.fixed.len(), 3, "{r:?}");
}

#[test]
fn sweep_respects_held_lock() {
    let e = env();
    fs::write(e.tmp.join("8.part"), b"0123").unwrap();
    fs::create_dir_all(e.tmp.join("8")).unwrap();
    let _lock = fsutil::try_game_lock(&e.paths, 8).unwrap().unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert!(e.tmp.join("8.part").exists());
    assert!(e.tmp.join("8").exists());
    assert!(r.fixed.is_empty(), "{r:?}");
}

#[test]
fn sweep_deletes_stray_beside_part() {
    let mut e = env();
    e.state
        .upsert(&row(7, "psx", "Game.bin", Layout::File, Status::Remote))
        .unwrap();
    let stray = e.paths.system_dir("psx").join(".Game.bin.blowcart-part");
    let user = e.paths.system_dir("psx").join(".hidden");
    fs::write(&user, b"user's").unwrap();

    // A copy may be running while any game's lock is held.
    fs::write(&stray, b"half").unwrap();
    let lock = fsutil::try_game_lock(&e.paths, 12).unwrap().unwrap();
    recover::sweep(&e.paths, &e.state);
    assert!(stray.exists());
    drop(lock);

    let r = recover::sweep(&e.paths, &e.state);
    assert!(!stray.exists());
    assert!(user.exists());
    assert_eq!(r.fixed.len(), 1, "{r:?}");
}

#[test]
fn sweep_recovers_swap() {
    let mut e = env();
    let staged = folder_game(&mut e, Status::Downloading);
    let dest = staged.clone();
    let new = e.paths.system_dir("psx").join("Game.m3u.blowcart-new");
    let old = e.paths.system_dir("psx").join("Game.m3u.blowcart-old");
    fs::rename(&staged, &new).unwrap();
    placeholder::write(&old, &ph(7)).unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert!(dest.is_dir());
    assert_eq!(fs::read(dest.join("Game.bin")).unwrap(), b"bin");
    assert!(!new.exists());
    assert!(!old.exists());
    assert_eq!(r.fixed.len(), 1, "{r:?}");
}

#[test]
fn sweep_unstages_new_beside_placeholder() {
    let mut e = env();
    let dest = folder_game(&mut e, Status::Remote);
    let new = e.paths.system_dir("psx").join("Game.m3u.blowcart-new");
    fs::rename(&dest, &new).unwrap();
    fs::write(new.join(".blowcart-stage"), "stamp").unwrap();
    placeholder::write(&dest, &ph(7)).unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert!(!new.exists());
    assert!(placeholder::is_placeholder(&dest));
    let stage = e.paths.stage_dir(7);
    assert_eq!(fs::read(stage.join("Game.bin")).unwrap(), b"bin");
    assert_eq!(
        fs::read_to_string(stage.join(".blowcart-stage")).unwrap(),
        "stamp"
    );
    assert_eq!(r.fixed.len(), 1, "{r:?}");
}

#[test]
fn sweep_leaves_linked_game_alone() {
    let mut e = env();
    let dest = folder_game(&mut e, Status::LinkedLocal);
    let old = e.paths.system_dir("psx").join("Game.m3u.blowcart-old");
    placeholder::write(&old, &ph(7)).unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert!(dest.join("Game.bin").exists());
    assert!(old.exists());
    assert!(r.fixed.is_empty(), "{r:?}");
}

fn file_game(e: &mut Env, bytes: &[u8]) -> PathBuf {
    let dest = e.paths.system_dir("snes").join("A.sfc");
    fs::write(&dest, bytes).unwrap();
    e.state
        .upsert(&row(7, "snes", "A.sfc", Layout::File, Status::Downloading))
        .unwrap();
    dest
}

#[test]
fn settle_file_needs_sha1() {
    let mut e = env();
    file_game(&mut e, b"abcdefghij0123456789");
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    assert!(recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).is_err());
    assert_eq!(status(&e, 7), Status::Downloading);
    let r: Report = recover::stale_downloads(&e.paths, &mut e.state, &mut no_romm);
    assert!(r.fixed.is_empty(), "{r:?}");
    assert_eq!(r.warnings.len(), 1, "{r:?}");
    assert!(r.warnings[0].contains("snes/A.sfc"), "{r:?}");
    assert_eq!(status(&e, 7), Status::Downloading);
}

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

/// `snes/A.zip` holding `bytes`, a `downloading` row whose SHA-1 is RomM's
/// hash of what is inside, as RomM gives it.
fn zip_game(e: &mut Env, bytes: &[u8], size: usize) -> GameRow {
    let dest = e.paths.system_dir("snes").join("A.zip");
    fs::write(&dest, bytes).unwrap();
    let mut r = row(7, "snes", "A.zip", Layout::File, Status::Downloading);
    r.sha1 = Some(sha1_hex(b"the contents"));
    r.size = size as u64;
    e.state.upsert(&r).unwrap();
    r
}

#[test]
fn settle_zip_is_checked_by_size_not_sha1() {
    let mut e = env();
    // RomM's SHA-1 of a zip covers its contents, so it never matches the zip.
    let zip = stored_zip_of(&[("A.sfc", b"SFC-DATA-SFC-DATA")]);
    let r = zip_game(&mut e, &zip, zip.len());
    let got = recover::settle(&e.paths, &mut e.state, &r, &mut no_romm).unwrap();
    assert_eq!(got, Some(Status::Local));
}

#[test]
fn settle_zip_with_bad_crc_stays_downloading() {
    let mut e = env();
    let zip = stored_zip_of(&[("A.sfc", b"SFC-DATA-SFC-DATA")]);
    let bad = garbled(&zip, b"SFC-DATA", b"XFC-DATA");
    let r = zip_game(&mut e, &bad, bad.len());
    let err = recover::settle(&e.paths, &mut e.state, &r, &mut no_romm).unwrap_err();
    assert!(format!("{err:#}").contains("corrupt"), "{err:#}");
    assert_eq!(status(&e, 7), Status::Downloading);
}

/// `folder_game` plus `Extras.zip` holding `zip`; RomM lists the three
/// files, the zip with the SHA-1 of what is inside it and `zip_size`.
fn settle_folder_with_zip(zip: &[u8], zip_size: usize) -> (Env, Result<Option<Status>>) {
    let mut e = env();
    let dest = folder_game(&mut e, Status::Downloading);
    fs::write(dest.join("Extras.zip"), zip).unwrap();
    let mut server = mockito::Server::new();
    let list = serde_json::json!([
        {"id": 9001, "file_name": "Game.cue", "file_size_bytes": 4, "sha1_hash": sha1_hex(b"cue!")},
        {"id": 9002, "file_name": "Game.bin", "file_size_bytes": 3, "sha1_hash": sha1_hex(b"bin")},
        {"id": 9003, "file_name": "Extras.zip", "file_size_bytes": zip_size,
         "sha1_hash": sha1_hex(b"what is inside")},
    ]);
    server
        .mock("GET", "/api/roms/7")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(serde_json::json!({ "id": 7, "files": list }).to_string())
        .create();
    let romm = Romm::new(BaseUrl::parse(&server.url()).unwrap(), Some("t".into())).unwrap();
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut |id| romm.rom_files(id));
    (e, got)
}

#[test]
fn settle_folder_checks_zip_by_crc_not_sha1() {
    let zip = stored_zip_of(&[("manual.pdf", b"PDF-DATA-PDF-DATA")]);
    let (e, got) = settle_folder_with_zip(&zip, zip.len());
    assert_eq!(got.unwrap(), Some(Status::Local));
    assert_eq!(status(&e, 7), Status::Local);
}

#[test]
fn settle_folder_rejects_zip_with_bad_crc() {
    let zip = stored_zip_of(&[("manual.pdf", b"PDF-DATA-PDF-DATA")]);
    let bad = garbled(&zip, b"PDF-DATA", b"XDF-DATA");
    let (e, got) = settle_folder_with_zip(&bad, bad.len());
    let err = got.unwrap_err();
    assert!(format!("{err:#}").contains("Extras.zip"), "{err:#}");
    assert_eq!(status(&e, 7), Status::Downloading);
    assert!(!e.state.manifest_path(7).exists());
}

#[test]
fn settle_file_ok() {
    let mut e = env();
    file_game(&mut e, BODY);
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).unwrap();
    assert_eq!(got, Some(Status::Local));
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    assert_eq!(row.status, Status::Local);
    assert!(row.local_since.is_some());
}

#[test]
fn settle_respects_held_lock() {
    let mut e = env();
    file_game(&mut e, BODY);
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let _lock = fsutil::try_game_lock(&e.paths, 7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).unwrap();
    assert_eq!(got, None);
    assert_eq!(status(&e, 7), Status::Downloading);
}

#[test]
fn settle_folder_by_manifest() {
    let mut e = env();
    let dest = folder_game(&mut e, Status::Downloading);
    let m = manifest::of_dir(&dest).unwrap();
    manifest::write(&e.state.manifest_path(7), &m).unwrap();
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).unwrap();
    assert_eq!(got, Some(Status::Local));

    // A file that no longer matches its manifest is not local.
    e.state.set_status(7, Status::Downloading).unwrap();
    fs::write(dest.join("Game.bin"), "BIN").unwrap();
    assert!(recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).is_err());
    assert_eq!(status(&e, 7), Status::Downloading);
}

#[test]
fn settle_folder_by_romm() {
    let mut e = env();
    let dest = folder_game(&mut e, Status::Downloading);
    let mut server = mockito::Server::new();
    let list: Vec<_> = [(9001, "Game.cue", &b"cue!"[..]), (9002, "Game.bin", b"bin")]
        .iter()
        .map(|(id, name, body)| {
            serde_json::json!({
                "id": id, "file_name": name,
                "file_size_bytes": body.len(), "sha1_hash": sha1_hex(body),
            })
        })
        .collect();
    let m = server
        .mock("GET", "/api/roms/7")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(serde_json::json!({ "id": 7, "files": list }).to_string())
        .create();
    let romm = Romm::new(BaseUrl::parse(&server.url()).unwrap(), Some("t".into())).unwrap();
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut |id| romm.rom_files(id)).unwrap();
    assert_eq!(got, Some(Status::Local));
    m.assert();
    let written = manifest::read(&e.state.manifest_path(7)).unwrap().unwrap();
    assert_eq!(written, manifest::of_dir(&dest).unwrap());
    assert_eq!(written.files.len(), 3);
}

#[test]
fn settle_placeholder_is_remote() {
    let mut e = env();
    let dest = e.paths.system_dir("snes").join("A.sfc");
    placeholder::write(&dest, &ph(7)).unwrap();
    e.state
        .upsert(&row(7, "snes", "A.sfc", Layout::File, Status::Downloading))
        .unwrap();
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).unwrap();
    assert_eq!(got, Some(Status::Remote));
    assert_eq!(status(&e, 7), Status::Remote);
}

#[test]
fn settle_after_old_only() {
    let mut e = env();
    e.state
        .upsert(&row(
            7,
            "psx",
            "Game.m3u",
            Layout::M3uDir,
            Status::Downloading,
        ))
        .unwrap();
    let dest = e.paths.system_dir("psx").join("Game.m3u");
    let old = e.paths.system_dir("psx").join("Game.m3u.blowcart-old");
    placeholder::write(&old, &ph(7)).unwrap();
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).unwrap();
    assert_eq!(got, Some(Status::Remote));
    assert!(placeholder::is_placeholder(&dest));
    assert!(!old.exists());
}

#[test]
fn settle_never_touches_linked() {
    let mut e = env();
    let dest = folder_game(&mut e, Status::LinkedLocal);
    let row = e.state.by_rom_id(7).unwrap().unwrap();
    let got = recover::settle(&e.paths, &mut e.state, &row, &mut no_romm).unwrap();
    assert_eq!(got, None);
    assert_eq!(status(&e, 7), Status::LinkedLocal);
    assert!(dest.join("Game.bin").exists());
}

/// A crash (or failure) at swap step 5 leaves the placeholder `-old` beside
/// the installed folder of a game that is already `local`.
#[test]
fn sweep_deletes_old_placeholder_beside_local_folder() {
    let mut e = env();
    let dest = folder_game(&mut e, Status::Local);
    let old = e.paths.system_dir("psx").join("Game.m3u.blowcart-old");
    placeholder::write(&old, &ph(7)).unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert!(!old.exists());
    assert_eq!(fs::read(dest.join("Game.bin")).unwrap(), b"bin");
    assert_eq!(status(&e, 7), Status::Local);
    assert_eq!(r.fixed.len(), 1, "{r:?}");
}

#[test]
fn sweep_keeps_real_file_named_old_beside_local_folder() {
    let mut e = env();
    folder_game(&mut e, Status::Local);
    let old = e.paths.system_dir("psx").join("Game.m3u.blowcart-old");
    fs::write(&old, b"mine").unwrap();
    let r = recover::sweep(&e.paths, &e.state);
    assert_eq!(fs::read(&old).unwrap(), b"mine");
    assert!(r.fixed.is_empty(), "{r:?}");
}
