//! Is ES-DE (or RetroArch) running? Writing `gamelist.xml` or `retroarch.cfg`
//! while they run can lose data.

use std::fs;

/// Scans `/proc` for an `es-de` process, or an AppImage whose path contains `ES-DE`.
pub fn esde_running() -> bool {
    process_running(is_esde)
}

/// Scans `/proc` for a `retroarch` process (the Flatpak runs `retroarch`).
pub fn retroarch_running() -> bool {
    process_running(is_retroarch)
}

/// Whether any process's `(comm, argv0)` satisfies `pred`.
fn process_running(pred: fn(&str, &str) -> bool) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|e| {
        let pid = e.file_name();
        if !pid.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let comm = fs::read_to_string(e.path().join("comm")).unwrap_or_default();
        let cmdline = fs::read(e.path().join("cmdline")).unwrap_or_default();
        let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
        pred(comm.trim(), &String::from_utf8_lossy(argv0))
    })
}

fn is_esde(comm: &str, argv0: &str) -> bool {
    let exe = argv0.rsplit('/').next().unwrap_or(argv0);
    comm == "es-de"
        || exe == "es-de"
        || (argv0.contains("ES-DE") && argv0.to_ascii_lowercase().ends_with(".appimage"))
}

fn is_retroarch(comm: &str, argv0: &str) -> bool {
    let exe = argv0.rsplit('/').next().unwrap_or(argv0);
    comm == "retroarch" || exe == "retroarch" || exe.ends_with("RetroArch")
}

#[cfg(test)]
mod tests {
    use super::{is_esde, is_retroarch};

    #[test]
    fn recognises_esde() {
        assert!(is_esde("es-de", ""));
        assert!(is_esde(
            "AppRun",
            "/home/deck/Applications/ES-DE_x64.AppImage"
        ));
        assert!(is_esde("whatever", "/usr/bin/es-de"));
        assert!(!is_esde("bash", "/bin/bash"));
        assert!(!is_esde("vim", "vim"));
    }

    #[test]
    fn recognises_retroarch() {
        assert!(is_retroarch("retroarch", ""));
        assert!(is_retroarch("x", "/app/bin/retroarch"));
        assert!(is_retroarch("AppRun", "/home/deck/Applications/RetroArch"));
        assert!(!is_retroarch("bash", "/bin/bash"));
        assert!(!is_retroarch("vim", "vim retroarch.cfg"));
    }
}
