//! Manifests: the files of an installed folder game, with sizes and SHA-1s,
//! kept in `<data dir>/manifests/<id>.json`.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::fsutil;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub files: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Relative to the game folder, `/`-separated.
    pub path: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha1: String,
}

/// Writes `m` to `path` atomically, creating its folder.
pub fn write(path: &Path, m: &Manifest) -> Result<()> {
    let json = serde_json::to_vec_pretty(m)?;
    fsutil::write_atomic(path, &json)
}

/// Reads a manifest; `None` when there is none.
pub fn read(path: &Path) -> Result<Option<Manifest>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let m =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(m))
}

/// Every regular file under `dir`, recursively, sorted by path.
pub fn of_dir(dir: &Path) -> Result<Manifest> {
    let mut files = Vec::new();
    walk(dir, "", &mut files)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Manifest { files })
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> Result<()> {
    let entries = fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("{} is not a UTF-8 name", path.display()))?;
        let rel = format!("{prefix}{name}");
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&path, &format!("{rel}/"), out)?;
        } else if kind.is_file() {
            let size = entry.metadata()?.len();
            let sha1 =
                fsutil::sha1_file(&path).with_context(|| format!("hashing {}", path.display()))?;
            out.push(Entry {
                path: rel,
                size,
                sha1,
            });
        }
    }
    Ok(())
}

/// Every file `m` lists is in `dir` with its size and SHA-1.
pub fn verify(dir: &Path, m: &Manifest) -> Result<()> {
    for e in &m.files {
        let path = dir.join(&e.path);
        let len = fs::metadata(&path)
            .with_context(|| format!("{} is missing", path.display()))?
            .len();
        if len != e.size {
            bail!("{}: size {len}, expected {}", path.display(), e.size);
        }
        let got =
            fsutil::sha1_file(&path).with_context(|| format!("hashing {}", path.display()))?;
        if !got.eq_ignore_ascii_case(&e.sha1) {
            bail!("{}: sha1 {got}, expected {}", path.display(), e.sha1);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn manifest_roundtrip_and_verify() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("Game.m3u");
        fs::create_dir_all(game.join("disc 2")).unwrap();
        fs::write(game.join("Game.m3u"), "a.cue\n").unwrap();
        fs::write(game.join("disc 2/b.bin"), "abc").unwrap();
        fs::write(game.join("a.cue"), "").unwrap();

        let m = of_dir(&game).unwrap();
        let paths: Vec<_> = m.files.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["Game.m3u", "a.cue", "disc 2/b.bin"]);
        let b = &m.files[2];
        assert_eq!(b.size, 3);
        assert_eq!(b.sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
        verify(&game, &m).unwrap();

        let file = root.path().join("manifests/7.json");
        assert_eq!(read(&file).unwrap(), None);
        write(&file, &m).unwrap();
        assert_eq!(read(&file).unwrap(), Some(m.clone()));

        fs::write(game.join("disc 2/b.bin"), "abd").unwrap();
        let err = verify(&game, &m).unwrap_err().to_string();
        assert!(err.contains("disc 2/b.bin"), "{err}");

        fs::remove_file(game.join("a.cue")).unwrap();
        let err = verify(&game, &m).unwrap_err().to_string();
        assert!(err.contains("a.cue"), "{err}");
    }
}
