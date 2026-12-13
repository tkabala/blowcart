//! Small filesystem helpers.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use sha1::{Digest, Sha1};

use crate::esde::paths::EsdePaths;

/// Writes `bytes` to `path` atomically (temp file beside it, then rename). If
/// `path` is a symlink, the file it points to is replaced and the link stays.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let target = if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        std::fs::canonicalize(path)
            .with_context(|| format!("resolving symlink {}", path.display()))?
    } else {
        path.to_path_buf()
    };
    let dir = target.parent().context("path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::Builder::new().prefix(".tmp").tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if let Ok(meta) = std::fs::metadata(&target) {
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    tmp.persist(&target)
        .with_context(|| format!("writing {}", target.display()))?;
    Ok(())
}

/// The filesystem `path` is on (its `st_dev`, following symlinks), or
/// `None` when it can't be read.
pub fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|m| m.dev())
}

/// The SHA-1 of a file's contents, as lowercase hex.
pub fn sha1_file(path: &Path) -> io::Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn lock_path(paths: &EsdePaths, rom_id: u64) -> std::path::PathBuf {
    paths.tmp_dir().join(format!("{rom_id}.lock"))
}

/// Takes the game's lock (`tmp/<id>.lock`), creating `tmp/` if needed. The
/// lock lasts as long as the returned file. `None` when another process (or
/// another handle in this one) holds it.
pub fn try_game_lock(paths: &EsdePaths, rom_id: u64) -> io::Result<Option<File>> {
    fs::create_dir_all(paths.tmp_dir())?;
    let lock = File::create(lock_path(paths, rom_id))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Whether someone holds the game's lock. False when there is no lock file.
/// It tests by taking a free lock for a moment, so a `try_game_lock` racing
/// with it can see the lock as held.
pub fn lock_held(paths: &EsdePaths, rom_id: u64) -> bool {
    File::open(lock_path(paths, rom_id))
        .is_ok_and(|f| matches!(f.try_lock(), Err(fs::TryLockError::WouldBlock)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn write_atomic_keeps_existing_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, "old").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic(&p, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }

    fn paths(root: &Path) -> EsdePaths {
        EsdePaths {
            esde_dir: root.join("ES-DE"),
            roms_dir: root.join("roms"),
            media_dir: root.join("media"),
        }
    }

    #[test]
    fn sha1_file_is_lowercase_hex() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, "abc").unwrap();
        assert_eq!(
            sha1_file(&p).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn game_lock_excludes_and_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        assert!(!lock_held(&paths, 7));
        let lock = try_game_lock(&paths, 7).unwrap().expect("free");
        assert!(dir.path().join("roms/.blowcart/tmp/7.lock").exists());
        assert_eq!(paths.stage_dir(7), dir.path().join("roms/.blowcart/tmp/7"));
        assert!(lock_held(&paths, 7));
        assert!(try_game_lock(&paths, 7).unwrap().is_none());
        assert!(!lock_held(&paths, 8));
        drop(lock);
        assert!(!lock_held(&paths, 7));
        assert!(try_game_lock(&paths, 7).unwrap().is_some());
    }
}
