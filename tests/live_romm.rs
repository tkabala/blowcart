//! Needs the local RomM from `dev/romm`. Run:
//! `set -a; . dev/romm/.env.test; set +a; cargo test --test live_romm -- --ignored`

use blowcart::config::BaseUrl;
use blowcart::romm::{Download, Flow, Romm};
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
        .next()
        .expect("no psx rom on the test server");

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
