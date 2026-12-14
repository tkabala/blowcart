//! Switches RetroArch Cloud Sync (WebDAV to RomM) on and off by editing
//! `retroarch.cfg` as text. Only our keys change; every other byte stays.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::fsutil;

/// Where RetroArch should sync to.
pub struct CloudSync {
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, PartialEq)]
pub enum SyncState {
    On,
    Off,
    /// Cloud Sync is on but points somewhere else (the URL, or the driver
    /// name when it isn't WebDAV).
    Elsewhere(String),
}

const BACKUP_NAME: &str = "retroarch.cfg.pre-blowcart";

/// If `line` (without its ending) assigns `key`, returns the leading
/// whitespace and the value with its quotes removed.
fn parse_line<'a>(line: &'a str, key: &str) -> Option<(&'a str, &'a str)> {
    let body = line.trim_start();
    let indent = &line[..line.len() - body.len()];
    let rest = body.strip_prefix(key)?.trim_start_matches([' ', '\t']);
    let value = rest.strip_prefix('=')?.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value);
    Some((indent, value))
}

fn split_ending(line: &str) -> (&str, &str) {
    if let Some(l) = line.strip_suffix("\r\n") {
        (l, "\r\n")
    } else if let Some(l) = line.strip_suffix('\n') {
        (l, "\n")
    } else {
        (line, "")
    }
}

/// Sets each `(key, value)`. Every live line for a key gets the value; with
/// `append`, keys without a line are added at the end.
fn set_keys(cfg: &str, keys: &[(&str, &str)], append: bool) -> String {
    let crlf = cfg.contains("\r\n");
    let mut seen = vec![false; keys.len()];
    let mut out = String::with_capacity(cfg.len() + 256);
    for raw in cfg.split_inclusive('\n') {
        let (line, ending) = split_ending(raw);
        let hit = keys
            .iter()
            .enumerate()
            .find_map(|(i, (k, _))| parse_line(line, k).map(|(indent, _)| (i, indent)));
        match hit {
            Some((i, indent)) => {
                seen[i] = true;
                out.push_str(&format!(
                    "{indent}{} = \"{}\"{ending}",
                    keys[i].0, keys[i].1
                ));
            }
            None => out.push_str(raw),
        }
    }
    if append {
        let eol = if crlf { "\r\n" } else { "\n" };
        let missing: Vec<String> = keys
            .iter()
            .zip(&seen)
            .filter(|(_, s)| !**s)
            .map(|((k, v), _)| format!("{k} = \"{v}\""))
            .collect();
        if !missing.is_empty() {
            let had_final_newline = out.is_empty() || out.ends_with('\n');
            if !had_final_newline {
                out.push_str(eol);
            }
            out.push_str(&missing.join(eol));
            if had_final_newline {
                out.push_str(eol);
            }
        }
    }
    out
}

/// `cfg` with Cloud Sync switched on for `cs`. Values must hold no quotes or
/// newlines ([`enable`] checks that).
pub fn enabled_text(cfg: &str, cs: &CloudSync) -> String {
    set_keys(
        cfg,
        &[
            ("cloud_sync_enable", "true"),
            ("cloud_sync_driver", "webdav"),
            ("webdav_url", &cs.url),
            ("webdav_username", &cs.username),
            ("webdav_password", &cs.password),
            ("cloud_sync_sync_saves", "true"),
            ("cloud_sync_sync_configs", "false"),
            ("cloud_sync_sync_system", "false"),
            ("cloud_sync_sync_thumbs", "false"),
            ("cloud_sync_destructive", "false"),
        ],
        true,
    )
}

/// `cfg` with Cloud Sync off and the WebDAV login cleared. Keys that aren't
/// in the file stay absent.
pub fn disabled_text(cfg: &str) -> String {
    set_keys(
        cfg,
        &[
            ("cloud_sync_enable", "false"),
            ("webdav_url", ""),
            ("webdav_username", ""),
            ("webdav_password", ""),
        ],
        false,
    )
}

fn value_of<'a>(cfg: &'a str, key: &str) -> Option<&'a str> {
    cfg.lines()
        .filter_map(|l| parse_line(l, key))
        .next_back()
        .map(|(_, v)| v)
}

/// Whether Cloud Sync runs against `our_url`. On only when enabled, driver
/// is WebDAV and the URL matches.
pub fn sync_state(cfg: &str, our_url: &str) -> SyncState {
    if value_of(cfg, "cloud_sync_enable") != Some("true") {
        return SyncState::Off;
    }
    let driver = value_of(cfg, "cloud_sync_driver").unwrap_or("");
    let url = value_of(cfg, "webdav_url").unwrap_or("");
    if driver == "webdav" && url == our_url {
        SyncState::On
    } else if driver == "webdav" {
        SyncState::Elsewhere(url.to_string())
    } else {
        SyncState::Elsewhere(driver.to_string())
    }
}

/// The RetroArch config: the Flatpak one first, then the native one; the
/// first that exists.
pub fn config_path(home: &Path, xdg_config: &Path) -> Option<PathBuf> {
    [
        home.join(".var/app/org.libretro.RetroArch/config/retroarch/retroarch.cfg"),
        xdg_config.join("retroarch/retroarch.cfg"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn read_cfg(path: &Path) -> Result<String> {
    if !path.is_file() {
        bail!(
            "{} doesn't exist; start RetroArch once so it writes its config, then try again",
            path.display()
        );
    }
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

/// Copies the config to `retroarch.cfg.pre-blowcart` unless that exists.
fn backup_once(path: &Path) -> Result<()> {
    let backup = path.with_file_name(BACKUP_NAME);
    if !backup.exists() {
        std::fs::copy(path, &backup)
            .with_context(|| format!("backing up to {}", backup.display()))?;
    }
    Ok(())
}

fn write_if_changed(path: &Path, old: &str, new: String) -> Result<bool> {
    if new == old {
        return Ok(false);
    }
    backup_once(path)?;
    fsutil::write_atomic(path, new.as_bytes())?;
    Ok(true)
}

/// Switches Cloud Sync on. Returns whether the file changed.
pub fn enable(path: &Path, cs: &CloudSync) -> Result<bool> {
    for (name, v) in [
        ("URL", &cs.url),
        ("username", &cs.username),
        ("password", &cs.password),
    ] {
        if v.contains(['"', '\n', '\r']) {
            bail!("the WebDAV {name} has a quote or newline, which retroarch.cfg can't hold");
        }
    }
    let old = read_cfg(path)?;
    let new = enabled_text(&old, cs);
    write_if_changed(path, &old, new)
}

/// Switches Cloud Sync off and clears the login. Returns whether the file changed.
pub fn disable(path: &Path) -> Result<bool> {
    let old = read_cfg(path)?;
    let new = disabled_text(&old);
    write_if_changed(path, &old, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/retroarch.cfg");

    fn cs() -> CloudSync {
        CloudSync {
            url: "http://romm.lan/api/sync/retroarch/".into(),
            username: "tomek".into(),
            password: "s3cret".into(),
        }
    }

    const OURS: [&str; 10] = [
        "cloud_sync_enable",
        "cloud_sync_driver",
        "webdav_url",
        "webdav_username",
        "webdav_password",
        "cloud_sync_sync_saves",
        "cloud_sync_sync_configs",
        "cloud_sync_sync_system",
        "cloud_sync_sync_thumbs",
        "cloud_sync_destructive",
    ];

    fn is_ours(line: &str) -> bool {
        OURS.iter().any(|k| parse_line(line, k).is_some())
    }

    #[test]
    fn enable_sets_keys_keeps_rest() {
        let out = enabled_text(FIXTURE, &cs());
        let rest = |t: &str| -> Vec<String> {
            t.lines()
                .filter(|l| !is_ours(l))
                .map(String::from)
                .collect()
        };
        assert_eq!(rest(&out), rest(FIXTURE));
        for (k, v) in [
            ("cloud_sync_enable", "true"),
            ("cloud_sync_driver", "webdav"),
            ("webdav_url", "http://romm.lan/api/sync/retroarch/"),
            ("webdav_username", "tomek"),
            ("webdav_password", "s3cret"),
            ("cloud_sync_sync_saves", "true"),
            ("cloud_sync_sync_configs", "false"),
            ("cloud_sync_sync_system", "false"),
            ("cloud_sync_sync_thumbs", "false"),
            ("cloud_sync_destructive", "false"),
        ] {
            assert!(out.contains(&format!("\n{k} = \"{v}\"\n")), "{k}");
            assert_eq!(out.lines().filter(|l| l.starts_with(k)).count(), 1, "{k}");
        }
    }

    #[test]
    fn enable_twice_is_identity() {
        let once = enabled_text(FIXTURE, &cs());
        assert_eq!(enabled_text(&once, &cs()), once);
    }

    #[test]
    fn appends_missing_keys() {
        let out = enabled_text("video_driver = \"vulkan\"\n", &cs());
        assert!(out.starts_with("video_driver = \"vulkan\"\ncloud_sync_enable"));
        assert!(out.ends_with("cloud_sync_destructive = \"false\"\n"));
        for k in OURS {
            assert_eq!(out.matches(&format!("{k} = ")).count(), 1, "{k}");
        }
    }

    #[test]
    fn keeps_crlf_and_missing_final_newline() {
        let cfg = "a = \"1\"\r\ncloud_sync_enable = \"false\"\r\nb = \"2\"";
        let out = enabled_text(cfg, &cs());
        assert!(out.starts_with("a = \"1\"\r\ncloud_sync_enable = \"true\"\r\nb = \"2\"\r\n"));
        assert!(out.ends_with("cloud_sync_destructive = \"false\""));
        assert!(!out.contains("\"\n") && !out.ends_with('\n'));
        assert_eq!(enabled_text(&out, &cs()), out);

        // A last line that is ours keeps having no ending.
        let cfg = "a = \"1\"\ncloud_sync_enable = \"false\"";
        let out = enabled_text(cfg, &cs());
        assert!(out.starts_with("a = \"1\"\ncloud_sync_enable = \"true\"\ncloud_sync_driver"));
        assert!(!out.ends_with('\n'));
    }

    #[test]
    fn comment_lines_untouched() {
        let cfg = "# cloud_sync_url = \"x\"\n#webdav_url = \"y\"\nvideo_vsync = \"true\"\n";
        let out = enabled_text(cfg, &cs());
        assert!(out.starts_with(cfg));
        assert_eq!(out.matches("webdav_url = ").count(), 2); // comment + ours
        assert!(out.contains("\nwebdav_url = \"http"));
    }

    #[test]
    fn duplicate_key_lines_all_updated() {
        let cfg = "webdav_url = \"a\"\nx = \"1\"\n  webdav_url=\"b\"\n";
        let out = enabled_text(cfg, &cs());
        let url = "webdav_url = \"http://romm.lan/api/sync/retroarch/\"";
        assert!(out.starts_with(&format!("{url}\nx = \"1\"\n  {url}\n")));
        assert_eq!(out.matches("webdav_url").count(), 2);
    }

    #[test]
    fn key_prefix_is_not_a_match() {
        let cfg = "webdav_url_extra = \"keep\"\n";
        assert!(enabled_text(cfg, &cs()).starts_with(cfg));
    }

    #[test]
    fn disable_turns_off_and_clears() {
        let on = enabled_text(FIXTURE, &cs());
        let off = disabled_text(&on);
        assert!(off.contains("cloud_sync_enable = \"false\""));
        for k in ["webdav_url", "webdav_username", "webdav_password"] {
            assert!(off.contains(&format!("{k} = \"\"")), "{k}");
        }
        assert!(off.contains("cloud_sync_driver = \"webdav\""));
        assert!(off.contains("cloud_sync_sync_saves = \"true\""));
        assert_eq!(off.lines().count(), on.lines().count());
        // Nothing is appended when the keys are absent.
        assert_eq!(disabled_text("a = \"1\"\n"), "a = \"1\"\n");
    }

    #[test]
    fn sync_state_cases() {
        let url = "http://romm.lan/api/sync/retroarch/";
        assert_eq!(sync_state(FIXTURE, url), SyncState::Off);
        assert_eq!(
            sync_state(&enabled_text(FIXTURE, &cs()), url),
            SyncState::On
        );
        assert_eq!(
            sync_state(&enabled_text(FIXTURE, &cs()), "http://other/"),
            SyncState::Elsewhere(url.into())
        );
        let dropbox = "cloud_sync_enable = \"true\"\ncloud_sync_driver = \"dropbox\"\n";
        assert_eq!(
            sync_state(dropbox, url),
            SyncState::Elsewhere("dropbox".into())
        );
        assert_eq!(sync_state("", url), SyncState::Off);
    }

    #[test]
    fn enable_writes_backup_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retroarch.cfg");
        std::fs::write(&path, FIXTURE).unwrap();
        let backup = dir.path().join("retroarch.cfg.pre-blowcart");

        assert!(enable(&path, &cs()).unwrap());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), FIXTURE);
        assert!(disable(&path).unwrap());
        assert!(enable(&path, &cs()).unwrap());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), FIXTURE);

        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert!(!enable(&path, &cs()).unwrap());
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
    }

    #[test]
    fn enable_missing_file_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retroarch.cfg");
        let err = enable(&path, &cs()).unwrap_err().to_string();
        assert!(err.contains("start RetroArch once"), "{err}");
        assert!(!path.exists());
        assert!(disable(&path).is_err());
    }

    #[test]
    fn enable_rejects_quotes_and_newlines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retroarch.cfg");
        std::fs::write(&path, FIXTURE).unwrap();
        for bad in ["pa\"ss", "pa\nss", "pa\rss"] {
            let mut c = cs();
            c.password = bad.into();
            assert!(enable(&path, &c).is_err());
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), FIXTURE);
    }

    #[test]
    fn config_path_prefers_flatpak() {
        let home = tempfile::tempdir().unwrap();
        let xdg = home.path().join(".config");
        assert_eq!(config_path(home.path(), &xdg), None);
        let native = xdg.join("retroarch/retroarch.cfg");
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        std::fs::write(&native, "").unwrap();
        assert_eq!(config_path(home.path(), &xdg), Some(native));
        let flat = home
            .path()
            .join(".var/app/org.libretro.RetroArch/config/retroarch/retroarch.cfg");
        std::fs::create_dir_all(flat.parent().unwrap()).unwrap();
        std::fs::write(&flat, "").unwrap();
        assert_eq!(config_path(home.path(), &xdg), Some(flat));
    }
}
