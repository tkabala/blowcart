//! Needs the local RomM from `dev/romm`. Run:
//! `set -a; . dev/romm/.env.test; set +a; cargo test --test live_romm -- --ignored`

use std::collections::{BTreeSet, HashMap};
use std::fs;

use blowcart::config::BaseUrl;
use blowcart::esde::paths::EsdePaths;
use blowcart::esde::systems::Exts;
use blowcart::fetch::{Fetched, fetch};
use blowcart::progress::Progress;
use blowcart::romm::{Download, Flow, Romm};
use blowcart::state::{GameRow, Layout, State, Status};
use blowcart::sync::{RealFs, apply, plan, resolve};
use sha1::{Digest, Sha1};

fn env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} is not set; source dev/romm/.env.test first"))
}

#[test]
#[ignore]
fn live_download_and_resume() {
    let romm = Romm::new(
        BaseUrl::parse(&env("BLOWCART_TEST_ROMM_URL")).unwrap(),
        Some(env("BLOWCART_TEST_ROMM_TOKEN")),
    )
    .unwrap();
    let want = env("BLOWCART_TEST_PSX_SHA1");

    let psx = romm
        .platforms()
        .unwrap()
        .into_iter()
        .find(|p| p.fs_slug == "psx")
        .expect("no psx platform on the test server");
    let rom = romm
        .roms(psx.id)
        .unwrap()
        .into_iter()
        .find(|r| r.fs_name == "Big Disc (Europe).chd")
        .expect("no Big Disc on the test server");

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join(&rom.fs_name);
    let first = romm
        .download(rom.id, &rom.fs_name, &dest, &mut |done, _| {
            if done < 1 << 20 {
                // Loopback is fast; slow the reader so the transfer is still
                // in flight when we cancel.
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            if done >= 1 << 20 {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        })
        .unwrap();
    assert_eq!(first, Download::Cancelled);
    let partial = std::fs::metadata(&dest).unwrap().len();
    assert!(
        partial >= 1 << 20 && partial < rom.fs_size_bytes,
        "{partial}"
    );

    let second = romm
        .download(rom.id, &rom.fs_name, &dest, &mut |_, _| Flow::Continue)
        .unwrap();
    assert_eq!(second, Download::Complete);
    let bytes = std::fs::read(&dest).unwrap();
    assert_eq!(bytes.len() as u64, rom.fs_size_bytes);
    let got: String = Sha1::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(got, want);
}

struct Quiet;

impl Progress for Quiet {
    fn stage(&mut self, _: &str) {}
    fn update(&mut self, _: u64, _: Option<u64>) -> Flow {
        Flow::Continue
    }
    fn error(&mut self, _: &str) {}
}

struct Live {
    _dir: tempfile::TempDir,
    paths: EsdePaths,
    state: State,
    romm: Romm,
}

fn live() -> Live {
    let dir = tempfile::tempdir().unwrap();
    let paths = EsdePaths {
        esde_dir: dir.path().join("ES-DE"),
        roms_dir: dir.path().join("roms"),
        media_dir: dir.path().join("media"),
    };
    let state = State::open(&dir.path().join("state.db")).unwrap();
    let romm = Romm::new(
        BaseUrl::parse(&env("BLOWCART_TEST_ROMM_URL")).unwrap(),
        Some(env("BLOWCART_TEST_ROMM_TOKEN")),
    )
    .unwrap();
    Live {
        _dir: dir,
        paths,
        state,
        romm,
    }
}

/// Syncs RomM's platforms into ES-DE systems, as `blowcart sync` does. Each
/// entry is (RomM `fs_slug`, system, the system's extension list).
fn sync_systems(l: &mut Live, maps: &[(&str, &str, &[&str])]) {
    let platforms = l.romm.platforms().unwrap();
    let mut roms = Vec::new();
    let mut exts = HashMap::new();
    for (slug, system, list) in maps {
        let platform = platforms
            .iter()
            .find(|p| p.fs_slug == *slug)
            .unwrap_or_else(|| panic!("no {slug} platform on the test server"));
        for rom in l.romm.roms(platform.id).unwrap() {
            roms.push((rom, system.to_string()));
        }
        let list: Exts = list.iter().map(|e| e.to_string()).collect::<BTreeSet<_>>();
        exts.insert(system.to_string(), list);
    }
    let rows = l.state.all().unwrap();
    let remote = resolve(roms, &rows, &exts, &mut |id| l.romm.rom_files(id)).unwrap();
    let actions = plan(&remote, &rows, &RealFs { paths: &l.paths });
    apply(&actions, &l.paths, &mut l.state, &l.romm).unwrap();
}

fn row_named(l: &Live, system: &str, rel_path: &str) -> GameRow {
    l.state
        .by_path(system, rel_path)
        .unwrap()
        .unwrap_or_else(|| panic!("no row for {system}/{rel_path}"))
}

fn fetch_row(l: &mut Live, row: &GameRow) -> std::path::PathBuf {
    let path = l.paths.system_dir(&row.system).join(&row.rel_path);
    match fetch(&l.paths, &mut l.state, &l.romm, &path, 0, &mut Quiet).unwrap() {
        Fetched::Ready(p) => p,
        Fetched::Cancelled => panic!("fetch was cancelled"),
    }
}

const PSX_EXTS: &[&str] = &[".cue", ".chd", ".m3u"];
const PS2_EXTS: &[&str] = &[".iso", ".chd"];

#[test]
#[ignore]
fn live_sync_layouts() {
    let mut l = live();
    sync_systems(
        &mut l,
        &[("psx", "psx", PSX_EXTS), ("ps2", "ps2", PS2_EXTS)],
    );

    let disc = row_named(&l, "psx", "Two Discs (USA).m3u");
    assert_eq!(disc.layout, Layout::M3uDir);
    assert_eq!(disc.status, Status::Remote);
    let zip = row_named(&l, "ps2", "Zipped (USA).iso");
    assert_eq!(zip.layout, Layout::Unpack);
    assert_eq!(
        row_named(&l, "psx", "Big Disc (Europe).chd").layout,
        Layout::File
    );
}

#[test]
#[ignore]
fn live_fetch_multi_disc() {
    let mut l = live();
    sync_systems(&mut l, &[("psx", "psx", PSX_EXTS)]);
    let row = row_named(&l, "psx", "Two Discs (USA).m3u");

    let launch = fetch_row(&mut l, &row);
    let folder = l.paths.system_dir("psx").join("Two Discs (USA).m3u");
    assert!(folder.is_dir());
    assert_eq!(launch, folder.join("Two Discs (USA).m3u"));
    assert_eq!(
        fs::read_to_string(&launch).unwrap(),
        "Two Discs (USA) (Disc 1).cue\nTwo Discs (USA) (Disc 2).cue\n"
    );
    for n in [1, 2] {
        let cue = folder.join(format!("Two Discs (USA) (Disc {n}).cue"));
        let text = fs::read_to_string(cue).unwrap();
        assert!(text.contains(&format!("FILE \"Two Discs (USA) (Disc {n}).bin\"")));
        let bin = folder.join(format!("Two Discs (USA) (Disc {n}).bin"));
        assert_eq!(fs::metadata(bin).unwrap().len(), 16 * 1024);
    }
    assert_eq!(
        l.state.by_rom_id(row.rom_id).unwrap().unwrap().status,
        Status::Local
    );
}

#[test]
#[ignore]
fn live_fetch_unpack() {
    let mut l = live();
    sync_systems(&mut l, &[("ps2", "ps2", PS2_EXTS)]);
    let row = row_named(&l, "ps2", "Zipped (USA).iso");

    let launch = fetch_row(&mut l, &row);
    assert_eq!(launch, l.paths.system_dir("ps2").join("Zipped (USA).iso"));
    assert_eq!(fs::metadata(&launch).unwrap().len(), 256 * 1024);
    assert!(!l.paths.system_dir("ps2").join("Zipped (USA).zip").exists());
    assert_eq!(
        l.state.by_rom_id(row.rom_id).unwrap().unwrap().status,
        Status::Local
    );
}
