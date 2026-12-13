//! Placeholder files (spec §4.1): a tiny text file standing in for a game that
//! has not been downloaded yet, under the game's real file name.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

/// The first line of every placeholder.
pub const MAGIC: &str = "ES-ROMM-SYNC-PLACEHOLDER v1";
/// Detection reads at most this many bytes.
const SNIFF_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub rom_id: u64,
    pub sha1: Option<String>,
    pub size: u64,
}

/// Writes `p` at `path` through a temp file and rename. Refuses with
/// `AlreadyExists` if a real (non-placeholder) file or a folder is there.
pub fn write(path: &Path, p: &Placeholder) -> io::Result<()> {
    let taken = |what: &str| {
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is {what}, not a placeholder", path.display()),
        ))
    };
    match read(path) {
        Ok(Some(_)) => {}
        Ok(None) => return taken("a real file"),
        Err(e) if e.kind() == io::ErrorKind::IsADirectory => return taken("a folder"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut text = format!("{MAGIC}\nrom_id={}\n", p.rom_id);
    if let Some(sha1) = &p.sha1 {
        text.push_str(&format!("sha1={sha1}\n"));
    }
    text.push_str(&format!("size={}\n", p.size));

    let dir = path.parent().unwrap_or(Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".placeholder")
        .tempfile_in(dir)?;
    tmp.write_all(text.as_bytes())?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Reads a placeholder. `Ok(None)` means `path` is a real file.
pub fn read(path: &Path) -> io::Result<Option<Placeholder>> {
    let mut f = fs::File::open(path)?;
    let mut head = Vec::with_capacity(SNIFF_LEN);
    (&mut f).take(SNIFF_LEN as u64).read_to_end(&mut head)?;
    if !head.starts_with(format!("{MAGIC}\n").as_bytes()) {
        return Ok(None);
    }
    // A placeholder is tiny; cap the read so a corrupt file can't be huge.
    let mut rest = Vec::new();
    f.take(4096).read_to_end(&mut rest)?;
    head.extend_from_slice(&rest);
    let text = String::from_utf8(head).map_err(|_| invalid(path, "not UTF-8"))?;

    let (mut rom_id, mut sha1, mut size) = (None, None, None);
    for line in text.lines().skip(1) {
        match line.split_once('=') {
            Some(("rom_id", v)) => rom_id = v.parse().ok(),
            Some(("sha1", v)) => sha1 = Some(v.to_string()),
            Some(("size", v)) => size = v.parse().ok(),
            _ => {}
        }
    }
    match (rom_id, size) {
        (Some(rom_id), Some(size)) => Ok(Some(Placeholder { rom_id, sha1, size })),
        _ => Err(invalid(path, "missing rom_id or size")),
    }
}

pub fn is_placeholder(path: &Path) -> bool {
    matches!(read(path), Ok(Some(_)))
}

fn invalid(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("bad placeholder {}: {why}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Placeholder {
        Placeholder {
            rom_id: 1234,
            sha1: Some("abc123".into()),
            size: 4_194_304,
        }
    }

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Chrono Trigger (USA).sfc");
        write(&path, &sample()).unwrap();
        assert_eq!(read(&path).unwrap(), Some(sample()));
        assert!(is_placeholder(&path));

        let no_sha = Placeholder {
            sha1: None,
            ..sample()
        };
        write(&path, &no_sha).unwrap();
        assert_eq!(read(&path).unwrap(), Some(no_sha));
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "ES-ROMM-SYNC-PLACEHOLDER v1\nrom_id=1234\nsize=4194304\n"
        );
    }

    #[test]
    fn real_rom_is_not_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.sfc");
        fs::write(&path, vec![0xFFu8; 4 * 1024 * 1024]).unwrap();
        assert_eq!(read(&path).unwrap(), None);
        assert!(!is_placeholder(&path));
    }

    #[test]
    fn binary_file_starting_with_similar_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.sfc");
        fs::write(&path, "ES-ROMM-SYNC-PLACEHOLDER v2\nrom_id=1\nsize=1\n").unwrap();
        assert_eq!(read(&path).unwrap(), None);
    }

    #[test]
    fn refuses_to_overwrite_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.sfc");
        fs::write(&path, b"real rom bytes").unwrap();
        let err = write(&path, &sample()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"real rom bytes");
    }

    #[test]
    fn overwrites_existing_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.sfc");
        write(&path, &sample()).unwrap();
        let newer = Placeholder {
            rom_id: 99,
            ..sample()
        };
        write(&path, &newer).unwrap();
        assert_eq!(read(&path).unwrap(), Some(newer));
    }
}
