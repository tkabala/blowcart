//! Where ES-DE keeps its files and where the ROMs are.
//!
//! Paths are never canonicalized: a ROMs dir that is a symlink to the SD card
//! stays as given, so stored paths don't change when the mount point does.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use quick_xml::events::Event;

use crate::config::EsdeOverrides;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsdePaths {
    pub esde_dir: PathBuf,
    pub roms_dir: PathBuf,
    pub media_dir: PathBuf,
}

impl EsdePaths {
    pub fn system_dir(&self, system: &str) -> PathBuf {
        self.roms_dir.join(system)
    }

    /// blowcart's staging area: `<roms_dir>/.blowcart/tmp`.
    pub fn tmp_dir(&self) -> PathBuf {
        self.roms_dir.join(format!(".{}", crate::APP)).join("tmp")
    }

    /// Where a folder game is staged: `tmp/<id>`.
    pub fn stage_dir(&self, rom_id: u64) -> PathBuf {
        self.tmp_dir().join(rom_id.to_string())
    }

    pub fn gamelist(&self, system: &str) -> PathBuf {
        self.esde_dir
            .join("gamelists")
            .join(system)
            .join("gamelist.xml")
    }

    pub fn cover(&self, system: &str, rom_stem: &str, ext: &str) -> PathBuf {
        self.media_dir
            .join(system)
            .join("covers")
            .join(format!("{rom_stem}.{ext}"))
    }
}

pub fn discover(home: &Path, ov: &EsdeOverrides) -> Result<EsdePaths> {
    let esde_dir = ov.esde_dir.clone().unwrap_or_else(|| home.join("ES-DE"));
    let settings_path = esde_dir.join("settings/es_settings.xml");
    let settings = match fs::read_to_string(&settings_path) {
        Ok(text) => Settings::parse(&text)
            .with_context(|| format!("parsing {}", settings_path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", settings_path.display())),
    };

    let roms_dir = if let Some(dir) = &ov.roms_dir {
        dir.clone()
    } else if let Some(dir) = settings
        .rom_directory
        .as_deref()
        .and_then(|v| expand(v, home))
    {
        dir
    } else if home.join("Emulation/roms").exists() {
        home.join("Emulation/roms")
    } else {
        home.join("ROMs")
    };

    let media_dir = settings
        .media_directory
        .as_deref()
        .and_then(|v| expand(v, home))
        .unwrap_or_else(|| esde_dir.join("downloaded_media"));

    Ok(EsdePaths {
        esde_dir,
        roms_dir,
        media_dir,
    })
}

/// Expands a leading `~`. Returns `None` for an empty value, and for one using
/// `%ESPATH%` (the ES-DE binary's directory, which we can't know from here).
fn expand(value: &str, home: &Path) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() || value.contains("%ESPATH%") {
        return None;
    }
    if value == "~" {
        Some(home.to_path_buf())
    } else if let Some(rest) = value.strip_prefix("~/") {
        Some(home.join(rest))
    } else {
        Some(PathBuf::from(value))
    }
}

#[derive(Debug, Default)]
struct Settings {
    rom_directory: Option<String>,
    media_directory: Option<String>,
}

impl Settings {
    /// ES-DE settings are top-level `<string name=… value=…/>` elements with
    /// no root element; the streaming reader doesn't need one.
    fn parse(text: &str) -> Result<Settings> {
        let mut reader = quick_xml::Reader::from_str(text);
        let mut out = Settings::default();
        loop {
            match reader.read_event()? {
                Event::Empty(e) | Event::Start(e) if e.name().as_ref() == "string" => {
                    let (mut name, mut value) = (None, None);
                    for attr in e.attributes() {
                        let attr = attr?;
                        let v = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                            .into_owned();
                        match attr.key.as_ref() {
                            "name" => name = Some(v),
                            "value" => value = Some(v),
                            _ => {}
                        }
                    }
                    match name.as_deref() {
                        Some("ROMDirectory") => out.rom_directory = value,
                        Some("MediaDirectory") => out.media_directory = value,
                        _ => {}
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(out)
    }
}
