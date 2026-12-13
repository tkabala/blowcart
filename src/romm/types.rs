//! RomM 5.4.1 response shapes (from `tests/fixtures/romm/openapi-5.4.1.json`).
//! Only the fields we use; serde ignores the rest.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Platform {
    pub id: u64,
    pub fs_slug: String,
    pub name: String,
    #[serde(default)]
    pub rom_count: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Rom {
    pub id: u64,
    pub platform_id: u64,
    pub fs_name: String,
    pub name: Option<String>,
    pub summary: Option<String>,
    pub sha1_hash: Option<String>,
    pub fs_size_bytes: u64,
    /// A folder of several files (multi-disc, etc.).
    #[serde(default)]
    pub has_multiple_files: bool,
    /// A folder holding a single file: `fs_name` is the folder, not the file.
    #[serde(default)]
    pub has_nested_single_file: bool,
    /// Relative to `/assets/romm/resources/`, may carry a `?ts=` query.
    pub path_cover_large: Option<String>,
    pub metadatum: Option<RomMetadatum>,
}

/// One file of a game (`RomFileSchema`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct RomFile {
    pub id: u64,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub sha1_hash: Option<String>,
    /// Members of a zip, when RomM has listed them.
    #[serde(default)]
    pub archive_members: Option<Vec<ArchiveMember>>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ArchiveMember {
    pub name: String,
    pub size: u64,
    pub sha1_hash: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct RomMetadatum {
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub developers: Vec<String>,
    #[serde(default)]
    pub publishers: Vec<String>,
    pub player_count: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub first_release_date: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Page<T> {
    pub items: Vec<T>,
    pub total: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TokenExchange {
    pub raw_token: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RomDetail {
    #[serde(default)]
    pub files: Vec<RomFile>,
}
