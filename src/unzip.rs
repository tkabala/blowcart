//! Extracts a zip the system can't read (spec §5.2), refusing any entry that
//! could write outside the target folder.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

use anyhow::{Context, Result};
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
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .with_context(|| format!("creating {}", dest.display()))?;
        io::copy(&mut entry, &mut out).with_context(|| format!("unpacking {rel}"))?;
        out.sync_all()
            .with_context(|| format!("writing {}", dest.display()))?;
        written.push(rel);
    }
    Ok(written)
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
}
