//! What the window shows about the game: its title, system name and cover.

use std::path::PathBuf;

use crate::esde::paths::EsdePaths;
use crate::esde::systems;
use crate::state::GameRow;
use crate::sync::apply::stem;

/// Cover extensions, in the order they are looked for.
const COVER_EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameInfo {
    pub title: String,
    pub system: String,
    pub cover: Option<PathBuf>,
}

/// `title` is the ROM's file name without extension; `system` the system's
/// `<fullname>` from the custom `es_systems.xml` (else its short name);
/// `cover` the first cover file that exists.
pub fn game_info(paths: &EsdePaths, row: &GameRow) -> GameInfo {
    let rel = row.rel_path.as_str();
    let file = rel.rsplit('/').next().unwrap_or(rel);
    let cover = COVER_EXTS
        .iter()
        .map(|ext| paths.cover(&row.system, stem(rel), ext))
        .find(|p| p.is_file());
    let custom = paths.esde_dir.join("custom_systems/es_systems.xml");
    let system = std::fs::read_to_string(custom)
        .ok()
        .and_then(|xml| systems::fullname(&xml, &row.system))
        .unwrap_or_else(|| row.system.clone());
    GameInfo {
        title: stem(file).to_string(),
        system,
        cover,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Layout, Status};
    use std::fs;

    fn paths(dir: &std::path::Path) -> EsdePaths {
        EsdePaths {
            esde_dir: dir.join("ES-DE"),
            roms_dir: dir.join("roms"),
            media_dir: dir.join("media"),
        }
    }

    fn row(system: &str, rel: &str) -> GameRow {
        GameRow {
            rom_id: 1,
            system: system.into(),
            rel_path: rel.into(),
            sha1: None,
            size: 10,
            status: Status::Remote,
            pinned: false,
            last_played: None,
            layout: Layout::File,
            local_since: None,
        }
    }

    #[test]
    fn game_info_finds_jpg_cover() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let cover = p.cover("psx", "Crash (USA)", "jpg");
        fs::create_dir_all(cover.parent().unwrap()).unwrap();
        fs::write(&cover, b"x").unwrap();
        let info = game_info(&p, &row("psx", "Crash (USA).chd"));
        assert_eq!(info.title, "Crash (USA)");
        assert_eq!(info.cover, Some(cover));
    }

    #[test]
    fn game_info_without_cover() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let info = game_info(&p, &row("psx", "Crash (USA).chd"));
        assert_eq!(info.cover, None);
    }

    #[test]
    fn fullname_from_custom_systems() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let file = p.esde_dir.join("custom_systems/es_systems.xml");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            "<?xml version=\"1.0\"?>\n<systemList>\n  <system>\n    <name>snes</name>\n    \
             <fullname>Nintendo SNES</fullname>\n  </system>\n  <system>\n    \
             <name>psx</name>\n    <fullname>Sony PlayStation</fullname>\n    \
             <command>%EMULATOR% %ROM%</command>\n  </system>\n</systemList>\n",
        )
        .unwrap();
        let info = game_info(&p, &row("psx", "Crash (USA).chd"));
        assert_eq!(info.system, "Sony PlayStation");
    }

    #[test]
    fn fullname_falls_back_to_short_name() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let info = game_info(&p, &row("psx", "Crash (USA).chd"));
        assert_eq!(info.system, "psx");
        let file = p.esde_dir.join("custom_systems/es_systems.xml");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            "<systemList><system><name>snes</name><fullname>SNES</fullname></system></systemList>",
        )
        .unwrap();
        let info = game_info(&p, &row("psx", "Crash (USA).chd"));
        assert_eq!(info.system, "psx");
    }
}
