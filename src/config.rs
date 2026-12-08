//! `~/.config/<APP>/config.toml` and the token file next to it.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::APP;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub romm: RommConfig,
    #[serde(default)]
    pub esde: EsdeOverrides,
    #[serde(default)]
    pub sync: SyncConfig,
    /// RomM `fs_slug` → ES-DE system name, overriding the built-in table.
    #[serde(default)]
    pub platform_map: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RommConfig {
    pub url: BaseUrl,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EsdeOverrides {
    pub esde_dir: Option<PathBuf>,
    pub roms_dir: Option<PathBuf>,
    /// ES-DE AppImage to read the built-in systems file from.
    #[serde(default)]
    pub appimage: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncConfig {
    /// RomM `fs_slug`s to sync. Empty means every mapped platform.
    #[serde(default)]
    pub platforms: Vec<String>,
}

/// An http(s) server address, kept without a trailing slash so API paths can be appended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseUrl(String);

impl BaseUrl {
    pub fn parse(s: &str) -> Result<BaseUrl> {
        let url = url::Url::parse(s.trim())?;
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
            anyhow::bail!("expected an http(s) URL");
        }
        Ok(BaseUrl(url.as_str().trim_end_matches('/').to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `base` + `path`, where `path` starts with `/`.
    pub fn join(&self, path: &str) -> String {
        format!("{}{}", self.0, path)
    }
}

impl fmt::Display for BaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for BaseUrl {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BaseUrl {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        BaseUrl::parse(&s).map_err(|e| serde::de::Error::custom(format!("romm.url: {e}")))
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(fallback),
    }
    .join(APP)
}

pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}

pub fn load(path: &Path) -> Result<Config> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

pub fn save(path: &Path, cfg: &Config) -> Result<()> {
    let dir = path.parent().context("config path has no parent")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(toml::to_string_pretty(cfg)?.as_bytes())?;
    tmp.persist(path)?;
    Ok(())
}

pub fn read_token(dir: &Path) -> Result<String> {
    let path = dir.join("token");
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text.trim().to_string())
}

pub fn write_token(dir: &Path, token: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join("token");
    let tmp = dir.join(".token.tmp");
    // `mode` applies only on create, so never reuse a leftover temp file.
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(token.trim().as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    fs::rename(&tmp, &path)?;
    Ok(())
}
