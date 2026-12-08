//! RomM platform slug (`fs_slug`) → ES-DE system name (spec §4.2).

use std::collections::BTreeMap;

/// Systems EmuDeck sets up. Keys are RomM `fs_slug`s, which for a recognised
/// platform equal its universal slug (`UniversalPlatformSlug` in RomM's
/// `backend/utils/platform_slugs.py`; not IGDB slugs). Values are ES-DE system
/// `<name>`s from `resources/systems/linux/es_systems.xml`. Add rows only after
/// checking both names against their sources.
const BUILTIN: &[(&str, &str)] = &[
    ("psx", "psx"),
    ("ps2", "ps2"),
    ("ps3", "ps3"),
    ("psp", "psp"),
    ("nes", "nes"),
    ("snes", "snes"),
    ("n64", "n64"),
    ("gb", "gb"),
    ("gbc", "gbc"),
    ("gba", "gba"),
    ("nds", "nds"),
    ("3ds", "n3ds"),
    ("ngc", "gc"),
    ("wii", "wii"),
    ("genesis", "genesis"),
    ("sms", "mastersystem"),
    ("gamegear", "gamegear"),
    ("saturn", "saturn"),
    ("dc", "dreamcast"),
    ("segacd", "segacd"),
    ("sega32", "sega32x"),
    ("arcade", "arcade"),
    ("neogeoaes", "neogeo"),
    ("tg16", "pcengine"),
    ("atari2600", "atari2600"),
    ("switch", "switch"),
];

/// An override wins, then the built-in table, then `None` (unmapped).
pub fn esde_system(fs_slug: &str, overrides: &BTreeMap<String, String>) -> Option<String> {
    if let Some(system) = overrides.get(fs_slug) {
        return Some(system.clone());
    }
    BUILTIN
        .iter()
        .find(|(slug, _)| *slug == fs_slug)
        .map(|(_, system)| system.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin() {
        let empty = BTreeMap::new();
        assert_eq!(esde_system("psx", &empty).as_deref(), Some("psx"));
        assert_eq!(esde_system("ps3", &empty).as_deref(), Some("ps3"));
        assert_eq!(esde_system("ngc", &empty).as_deref(), Some("gc"));
        assert_eq!(esde_system("3ds", &empty).as_deref(), Some("n3ds"));
        assert_eq!(esde_system("genesis", &empty).as_deref(), Some("genesis"));
        assert_eq!(esde_system("tg16", &empty).as_deref(), Some("pcengine"));
        assert_eq!(BUILTIN.len(), 26);
    }

    /// RomM 5.x slugs come from its UniversalPlatformSlug enum
    /// (backend/utils/platform_slugs.py), not IGDB: these never appear.
    #[test]
    fn igdb_slugs_are_not_keys() {
        let empty = BTreeMap::new();
        for igdb in ["ps", "genesis-slash-megadrive", "turbografx16--1"] {
            assert_eq!(esde_system(igdb, &empty), None, "{igdb}");
        }
    }

    #[test]
    fn override_wins() {
        let ov = BTreeMap::from([("psx".to_string(), "psx-custom".to_string())]);
        assert_eq!(esde_system("psx", &ov).as_deref(), Some("psx-custom"));
    }

    #[test]
    fn unknown() {
        assert_eq!(esde_system("vectrex-xyz", &BTreeMap::new()), None);
    }
}
