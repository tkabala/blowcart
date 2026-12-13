//! Extracts a zip the system can't read (spec §5.2), refusing any entry that
//! could write outside the target folder.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use zip::ZipArchive;
use zip::result::ZipError;

use crate::sync::safe_name;

/// A zip that will never extract, however often it is downloaded: an unsafe
/// entry or a broken archive.
#[derive(Debug)]
pub struct Unextractable(pub String);

impl fmt::Display for Unextractable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unextractable {}

/// `S_IFMT` and `S_IFLNK` of a unix mode.
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

/// Extracts `zip` into `into` (created if missing) and returns the relative
/// names of the files written, in archive order. Every entry is checked
/// before anything is written; on any failure `into` is removed.
pub fn extract(zip: &Path, into: &Path) -> Result<Vec<String>> {
    let result = extract_inner(zip, into);
    if result.is_err() {
        let _ = fs::remove_dir_all(into);
    }
    result
}

fn bad_archive(e: ZipError) -> anyhow::Error {
    match e {
        ZipError::Io(e) => anyhow::Error::new(e),
        e => anyhow::Error::new(Unextractable(format!("broken zip: {e}"))),
    }
}

/// The entry's path relative to the target, refused unless every component
/// is a safe file name.
fn checked_name(name: &str, is_dir: bool) -> Result<String, Unextractable> {
    let refuse = |why: &str| Unextractable(format!("zip entry {name:?} {why}: refusing to unpack"));
    if name.starts_with('/') {
        return Err(refuse("is an absolute path"));
    }
    let rel = if is_dir {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    if rel.split('/').any(|c| c == "..") {
        return Err(refuse("leaves the folder"));
    }
    if !rel.split('/').all(safe_name) {
        return Err(refuse("has an unsafe name"));
    }
    Ok(rel.to_string())
}

fn extract_inner(zip: &Path, into: &Path) -> Result<Vec<String>> {
    let file = File::open(zip).with_context(|| format!("opening {}", zip.display()))?;
    let mut archive = ZipArchive::new(file).map_err(bad_archive)?;

    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(bad_archive)?;
        let name = entry.name().map_err(bad_archive)?.into_owned();
        let link = entry.is_symlink() || entry.unix_mode().is_some_and(|m| m & S_IFMT == S_IFLNK);
        if link {
            return Err(Unextractable(format!(
                "zip entry {name:?} is a symlink: refusing to unpack"
            ))
            .into());
        }
        let is_dir = entry.is_dir();
        entries.push((checked_name(&name, is_dir)?, is_dir));
    }

    fs::create_dir_all(into).with_context(|| format!("creating {}", into.display()))?;
    let mut written = Vec::new();
    for (i, (rel, is_dir)) in entries.into_iter().enumerate() {
        let dest = into.join(&rel);
        if is_dir {
            fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut entry = archive.by_index(i).map_err(bad_archive)?;
        // `create_new`: a duplicate entry never overwrites another.
        let mut out = match OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                return Err(Unextractable(format!(
                    "zip entry {rel:?} is there twice: refusing to unpack"
                ))
                .into());
            }
            Err(e) => return Err(e).with_context(|| format!("creating {}", dest.display())),
        };
        match copy_entry(&mut entry, &mut out) {
            Ok(()) => {}
            // Downloading the same zip again won't help.
            Err(CopyError::Read(e)) if corrupt(&e) || e.kind() == ErrorKind::Unsupported => {
                return Err(
                    Unextractable(format!("zip entry {rel:?} can't be unpacked: {e}")).into(),
                );
            }
            Err(CopyError::Read(e) | CopyError::Write(e)) => {
                return Err(e).with_context(|| format!("unpacking {rel}"));
            }
        }
        out.sync_all()
            .with_context(|| format!("writing {}", dest.display()))?;
        written.push(rel);
    }
    Ok(written)
}

/// A read error from inside an entry that says its data is broken: a CRC
/// mismatch (`InvalidData`), a corrupt deflate stream (`InvalidInput`) or
/// data cut short. Downloading the same bytes again won't fix it.
fn corrupt(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::UnexpectedEof
    )
}

/// Why copying an entry's data stopped.
enum CopyError {
    /// Reading the entry (its data, or a compression method this build lacks).
    Read(io::Error),
    Write(io::Error),
}

/// Copies an entry's data to `out`.
fn copy_entry(entry: &mut impl Read, out: &mut impl Write) -> Result<(), CopyError> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match entry.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(CopyError::Read(e)),
        };
        out.write_all(&buf[..n]).map_err(CopyError::Write)?;
    }
}

/// A zip feature this build can't read, as opposed to a broken zip.
fn unsupported(e: &ZipError) -> bool {
    matches!(
        e,
        ZipError::UnsupportedArchive(_)
            | ZipError::CompressionMethodNotSupported(_)
            | ZipError::InvalidPassword
    )
}

/// Reads every entry of `zip` and checks its CRC, writing nothing (spec
/// §5: a zip RomM hashes by its contents is checked this way). Entries
/// this build can't read (another compression method, encryption) are
/// passed over: they are the emulator's business, not corruption.
pub fn check(zip: &Path) -> Result<()> {
    let file = File::open(zip).with_context(|| format!("opening {}", zip.display()))?;
    let mut archive = match ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) if unsupported(&e) => return Ok(()),
        Err(e) => bail!("broken zip: {e}"),
    };
    for i in 0..archive.len() {
        let mut entry = match archive.by_index(i) {
            Ok(e) => e,
            Err(e) if unsupported(&e) => continue,
            Err(e) => bail!("broken zip: {e}"),
        };
        if entry.is_dir() {
            continue;
        }
        match copy_entry(&mut entry, &mut io::sink()) {
            Ok(()) => {}
            Err(CopyError::Read(e)) if e.kind() == ErrorKind::Unsupported => {}
            Err(CopyError::Read(e) | CopyError::Write(e)) => {
                let name = entry.name().map(|n| n.into_owned()).unwrap_or_default();
                bail!("zip entry {name:?} is corrupt: {e}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    /// Builds `t/game.zip` with `build`, returns its path.
    fn make(t: &Path, build: impl FnOnce(&mut ZipWriter<File>)) -> std::path::PathBuf {
        let p = t.join("game.zip");
        let mut w = ZipWriter::new(File::create(&p).unwrap());
        build(&mut w);
        w.finish().unwrap();
        p
    }

    fn add(w: &mut ZipWriter<File>, name: &str, body: &[u8]) {
        w.start_file(name, SimpleFileOptions::default()).unwrap();
        w.write_all(body).unwrap();
    }

    fn refused(build: impl FnOnce(&mut ZipWriter<File>)) {
        let t = tempfile::tempdir().unwrap();
        let z = make(t.path(), build);
        let into = t.path().join("out");
        let e = extract(&z, &into).unwrap_err();
        assert!(e.downcast_ref::<Unextractable>().is_some(), "{e:#}");
        assert!(!into.exists());
        assert!(!t.path().join("x").exists());
    }

    #[test]
    fn refuses_absolute() {
        refused(|w| {
            add(w, "ok.bin", b"fine");
            add(w, "/tmp/x", b"evil");
        });
    }

    #[test]
    fn refuses_dotdot() {
        refused(|w| {
            add(w, "ok.bin", b"fine");
            add(w, "a/../../x", b"evil");
        });
    }

    #[test]
    fn refuses_symlink() {
        refused(|w| {
            add(w, "ok.bin", b"fine");
            w.add_symlink("x", "/etc/passwd", SimpleFileOptions::default())
                .unwrap();
        });
    }

    #[test]
    fn extracts_flat() {
        let t = tempfile::tempdir().unwrap();
        let z = make(t.path(), |w| {
            add(w, "Game.cue", b"FILE \"Game (Track 1).bin\" BINARY\n");
            add(w, "Game (Track 1).bin", &[1u8; 1000]);
            w.add_directory("extras/", SimpleFileOptions::default())
                .unwrap();
        });
        let into = t.path().join("out");
        let names = extract(&z, &into).unwrap();
        assert_eq!(names, ["Game.cue", "Game (Track 1).bin"]);
        assert_eq!(
            fs::read(into.join("Game (Track 1).bin")).unwrap(),
            [1u8; 1000]
        );
        assert!(into.join("extras").is_dir());
    }

    fn stored(w: &mut ZipWriter<File>, name: &str, body: &[u8]) {
        let o = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        w.start_file(name, o).unwrap();
        w.write_all(body).unwrap();
    }

    /// Replaces every `from` in the file with `to` (same length).
    fn patch(p: &Path, from: &[u8], to: &[u8]) {
        assert_eq!(from.len(), to.len());
        let mut b = fs::read(p).unwrap();
        let mut hits = 0;
        for i in 0..=b.len() - from.len() {
            if &b[i..i + from.len()] == from {
                b[i..i + from.len()].copy_from_slice(to);
                hits += 1;
            }
        }
        assert!(hits > 0);
        fs::write(p, b).unwrap();
    }

    fn assert_unextractable(z: &Path, into: &Path) {
        let e = extract(z, into).unwrap_err();
        assert!(e.downcast_ref::<Unextractable>().is_some(), "{e:#}");
        assert!(!into.exists());
    }

    #[test]
    fn bad_crc_is_unextractable_and_fails_check() {
        let t = tempfile::tempdir().unwrap();
        let z = make(t.path(), |w| stored(w, "Game.iso", b"GOOD-DATA-GOOD-DATA"));
        check(&z).unwrap();
        patch(&z, b"GOOD-DATA-GOOD", b"BAD!-DATA-GOOD");
        assert_unextractable(&z, &t.path().join("out"));
        assert!(check(&z).is_err());
    }

    #[test]
    fn corrupt_deflate_is_unextractable_and_fails_check() {
        let t = tempfile::tempdir().unwrap();
        let body: Vec<u8> = (0..20_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let z = make(t.path(), |w| add(w, "Game.iso", &body));
        check(&z).unwrap();
        // Garble the middle of the compressed data (the local header is 30
        // bytes plus the name; the central directory is at the end).
        let mut b = fs::read(&z).unwrap();
        let mid = b.len() / 2;
        for x in &mut b[mid..mid + 64] {
            *x = !*x;
        }
        fs::write(&z, b).unwrap();
        assert_unextractable(&z, &t.path().join("out"));
        assert!(check(&z).is_err());
    }

    /// Two entries that land on the same path (here a folder and a file;
    /// on exFAT also names differing only in case).
    #[test]
    fn colliding_entries_are_unextractable() {
        let t = tempfile::tempdir().unwrap();
        let z = make(t.path(), |w| {
            w.add_directory("a.bin/", SimpleFileOptions::default())
                .unwrap();
            stored(w, "a.bin", b"one");
        });
        assert_unextractable(&z, &t.path().join("out"));
    }

    #[test]
    fn check_passes_over_unsupported_methods() {
        let t = tempfile::tempdir().unwrap();
        let z = make(t.path(), |w| stored(w, "Game.iso", b"data"));
        // Method 0 (stored) to 12 (bzip2, not in this build), in the local
        // header (offset 8) and the central directory entry (offset 10).
        let mut b = fs::read(&z).unwrap();
        let find = |b: &[u8], sig: &[u8]| b.windows(4).position(|w| w == sig).unwrap();
        let local = find(&b, b"PK\x03\x04");
        let central = find(&b, b"PK\x01\x02");
        b[local + 8] = 12;
        b[central + 10] = 12;
        fs::write(&z, b).unwrap();
        check(&z).unwrap();
        // Unpacking it is another matter: it never will.
        assert_unextractable(&z, &t.path().join("out"));
    }
}
