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
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub play: PlayConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayConfig {
    /// Sessions shorter than this many seconds aren't reported.
    #[serde(default = "default_min_session_secs")]
    pub min_session_secs: u64,
}

fn default_min_session_secs() -> u64 {
    10
}

impl Default for PlayConfig {
    fn default() -> Self {
        PlayConfig {
            min_session_secs: default_min_session_secs(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CacheConfig {
    /// Free space on the game's system folder that launch evicts toward.
    #[serde(default)]
    pub min_free: ByteSize,
}

/// A size written like `20 GiB`; keeps its original text so saving doesn't rewrite it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteSize {
    pub bytes: u64,
    text: String,
}

impl ByteSize {
    pub fn parse(s: &str) -> Result<ByteSize> {
        let text = s.trim();
        let split = text
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(text.len());
        let (num, unit) = text.split_at(split);
        let unit = unit.strip_prefix(' ').unwrap_or(unit);
        let (int, frac) = match num.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (num, None),
        };
        let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
        if !digits(int) || frac.is_some_and(|f| !digits(f)) {
            anyhow::bail!("expected a size like \"20 GiB\", got {s:?}");
        }
        let mult: u64 = match unit {
            "GiB" => 1 << 30,
            "MiB" => 1 << 20,
            "GB" => 1_000_000_000,
            "MB" => 1_000_000,
            _ => anyhow::bail!("unknown unit in {s:?}; use GiB, MiB, GB or MB"),
        };
        let value: f64 = num.parse()?;
        Ok(ByteSize {
            bytes: (value * mult as f64) as u64,
            text: text.to_string(),
        })
    }
}

impl Default for ByteSize {
    fn default() -> Self {
        ByteSize::parse("20 GiB").expect("valid default")
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Serialize for ByteSize {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for ByteSize {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        ByteSize::parse(&s).map_err(|e| serde::de::Error::custom(format!("cache.min_free: {e}")))
    }
}

/// `1.5 GiB` style text for messages.
pub fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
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

/// This machine's id at RomM, if one was stored (it lives in its own file,
/// not in config.toml, so saving the id never rewrites the user's config).
pub fn read_device_id(dir: &Path) -> Result<Option<String>> {
    let path = dir.join("device_id");
    match fs::read_to_string(&path) {
        Ok(t) => Ok(Some(t.trim().to_string()).filter(|s| !s.is_empty())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn write_device_id(dir: &Path, id: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(id.trim().as_bytes())?;
    tmp.write_all(b"\n")?;
    tmp.persist(dir.join("device_id"))?;
    Ok(())
}

/// Forgets the stored device id (a missing file is fine).
pub fn clear_device_id(dir: &Path) -> Result<()> {
    match fs::remove_file(dir.join("device_id")) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
