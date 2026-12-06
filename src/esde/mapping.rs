//! RomM platform slug (`fs_slug`) → ES-DE system name (spec §4.2).

use std::collections::BTreeMap;

/// Systems EmuDeck sets up. Keys are RomM `fs_slug`s, values are ES-DE system
/// `<name>`s from `resources/systems/linux/es_systems.xml`. Add rows only after
/// checking both names against their sources.
const BUILTIN: &[(&str, &str)] = &[
    ("ps", "psx"),
    ("ps2", "ps2"),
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
    ("genesis-slash-megadrive", "megadrive"),
    ("sms", "mastersystem"),
    ("gamegear", "gamegear"),
    ("saturn", "saturn"),
    ("dc", "dreamcast"),
    ("segacd", "segacd"),
    ("sega32", "sega32x"),
    ("arcade", "arcade"),
    ("neogeoaes", "neogeo"),
    ("turbografx16--1", "pcengine"),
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
        assert_eq!(esde_system("ps", &empty).as_deref(), Some("psx"));
        assert_eq!(esde_system("ngc", &empty).as_deref(), Some("gc"));
        assert_eq!(esde_system("3ds", &empty).as_deref(), Some("n3ds"));
        assert_eq!(
            esde_system("genesis-slash-megadrive", &empty).as_deref(),
            Some("megadrive")
        );
        assert_eq!(
            esde_system("turbografx16--1", &empty).as_deref(),
            Some("pcengine")
        );
        assert_eq!(BUILTIN.len(), 25);
    }

    #[test]
    fn override_wins() {
        let ov = BTreeMap::from([("ps".to_string(), "psx-custom".to_string())]);
        assert_eq!(esde_system("ps", &ov).as_deref(), Some("psx-custom"));
    }

    #[test]
    fn unknown() {
        assert_eq!(esde_system("vectrex-xyz", &BTreeMap::new()), None);
    }
}
