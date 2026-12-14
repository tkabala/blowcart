//! Swaps a staged game folder in for its placeholder (spec §5.1 step 4) and
//! repairs a swap that was interrupted.
//!
//! The swap is three renames inside the system folder: staged folder to
//! `<name>.blowcart-new`, placeholder to `<name>.blowcart-old`, `-new` to
//! `<name>`; then `-old` is deleted. At every point `recover` can tell from
//! what is on disk whether to finish or undo it.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::placeholder::{self, Placeholder};

/// Test seam.
pub struct SwapEnv<'a> {
    /// Every rename of the swap (staged folder to `.blowcart-new` and back,
    /// placeholder to `.blowcart-old`, `.blowcart-new` to the game's name).
    /// The default is `fs::rename`.
    pub rename: &'a dyn Fn(&Path, &Path) -> io::Result<()>,
}

impl Default for SwapEnv<'static> {
    fn default() -> Self {
        SwapEnv {
            rename: &|a, b| fs::rename(a, b),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovered {
    /// No swap was under way.
    Nothing,
    /// The placeholder is back at `dest`.
    RolledBack,
    /// The folder is at `dest`.
    Finished,
    /// A `.blowcart-new` beside the placeholder was deleted.
    Discarded,
    /// A `.blowcart-new` beside the placeholder went back to the stage
    /// folder, so the next download resumes from it.
    Unstaged,
}

/// Marks what game version a stage folder holds (`tmp/<id>/.blowcart-stage`).
/// It travels with the folder through the swap and is deleted once the
/// folder is in place.
pub const STAGE_STAMP: &str = ".blowcart-stage";

/// Deletes the stage stamp from an installed folder, if it is there.
pub fn remove_stamp(dest: &Path) -> Result<()> {
    let stamp = dest.join(STAGE_STAMP);
    match fs::symlink_metadata(&stamp) {
        Ok(m) if m.is_file() => {
            fs::remove_file(&stamp).with_context(|| format!("deleting {}", stamp.display()))
        }
        _ => Ok(()),
    }
}

/// `<dest>.blowcart-new`, beside `dest`.
pub fn new_path(dest: &Path) -> PathBuf {
    suffixed(dest, "new")
}

/// `<dest>.blowcart-old`, beside `dest`.
pub fn old_path(dest: &Path) -> PathBuf {
    suffixed(dest, "old")
}

fn suffixed(dest: &Path, which: &str) -> PathBuf {
    let mut name = OsString::from(dest.file_name().unwrap_or_default());
    name.push(format!(".{}-{which}", crate::APP));
    dest.with_file_name(name)
}

/// `dest` is still the placeholder `ph`.
fn still_ours(dest: &Path, ph: &Placeholder) -> bool {
    matches!(placeholder::read(dest), Ok(Some(p)) if p == *ph)
}

/// `install_dir` failed after step 4: the folder is in place at `dest`, only
/// the placeholder's `.blowcart-old` is left. Found with `downcast_ref` on
/// the error `install_dir` returns.
#[derive(Debug)]
pub struct FailedAfterSwap(pub anyhow::Error);

impl std::fmt::Display for FailedAfterSwap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for FailedAfterSwap {}

/// Replaces the placeholder `ph` at `dest` with the folder `staged`. The
/// caller holds the game's lock and records state and manifest afterwards.
/// If the placeholder is not `ph` (before the swap or once the folder is
/// beside it), nothing changes at `dest` and the files stay in `staged`.
pub fn install_dir(staged: &Path, dest: &Path, ph: &Placeholder, env: &SwapEnv) -> Result<()> {
    let changed = || anyhow::anyhow!("{} changed while downloading", dest.display());
    if !still_ours(dest, ph) {
        return Err(changed());
    }
    let new = new_path(dest);
    let old = old_path(dest);
    for p in [&new, &old] {
        if fs::symlink_metadata(p).is_ok() {
            bail!("{} is in the way: run doctor", p.display());
        }
    }

    // 1. The staged folder becomes `.blowcart-new`.
    move_dir(staged, &new, env)?;
    // 2. The placeholder must still be ours.
    if !still_ours(dest, ph) {
        move_dir(&new, staged, env)
            .with_context(|| format!("moving {} back to {}", new.display(), staged.display()))?;
        return Err(changed());
    }
    // 3. The placeholder steps aside.
    (env.rename)(dest, &old)
        .with_context(|| format!("renaming {} to {}", dest.display(), old.display()))?;
    // 4. The folder takes its place.
    if let Err(e) = (env.rename)(&new, dest) {
        let _ = (env.rename)(&old, dest);
        return Err(e).with_context(|| format!("renaming {} to {}", new.display(), dest.display()));
    }
    // 5. The placeholder goes (only a placeholder: never a real file).
    let step5 = || -> Result<()> {
        if !placeholder::is_placeholder(&old) {
            bail!(
                "{} is not a placeholder: check it and delete it",
                old.display()
            );
        }
        fs::remove_file(&old).with_context(|| format!("deleting {}", old.display()))
    };
    step5().map_err(|e| anyhow::Error::new(FailedAfterSwap(e)))
}

/// Renames `from` to `to`; across filesystems, copies (every file synced)
/// and then removes `from`. A failed copy removes what it made of `to`; a
/// `to` that already exists is an error and is left alone.
fn move_dir(from: &Path, to: &Path, env: &SwapEnv) -> Result<()> {
    match (env.rename)(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            fs::create_dir(to).with_context(|| format!("creating {}", to.display()))?;
            if let Err(e) = copy_into(from, to) {
                let _ = fs::remove_dir_all(to);
                return Err(e)
                    .with_context(|| format!("copying {} to {}", from.display(), to.display()));
            }
            fs::remove_dir_all(from).with_context(|| format!("deleting {}", from.display()))
        }
        Err(e) => {
            Err(e).with_context(|| format!("renaming {} to {}", from.display(), to.display()))
        }
    }
}

/// Copies the contents of `from` into the existing folder `to`.
fn copy_into(from: &Path, to: &Path) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            fs::create_dir(&dst)?;
            copy_into(&src, &dst)?;
        } else if kind.is_file() {
            fs::copy(&src, &dst)?;
            File::open(&dst)?.sync_all()?;
        } else {
            return Err(io::Error::other(format!(
                "{} is not a file or folder",
                src.display()
            )));
        }
    }
    Ok(())
}

/// Finishes or undoes a swap at `dest` that was interrupted (spec §5.1). A
/// `.blowcart-new` beside the placeholder goes back to `stage` (the game's
/// `tmp/<id>/`) when there is nothing there, and is deleted otherwise. Never
/// deletes anything but a `.blowcart-old` placeholder or such a
/// `.blowcart-new`; any other mix is an error naming the path. Call it
/// holding the game's lock (`fsutil::try_game_lock`): a swap in progress
/// looks just like an interrupted one.
pub fn recover(dest: &Path, stage: &Path) -> Result<Recovered> {
    let new = new_path(dest);
    let old = old_path(dest);
    let exists = |p: &Path| fs::symlink_metadata(p).is_ok();
    let old_is_ours = || placeholder::is_placeholder(&old);
    let unexpected = |p: &Path| {
        anyhow::anyhow!(
            "{} was left by an unfinished swap: check it and delete it",
            p.display()
        )
    };

    match (exists(&new), exists(&old), exists(dest)) {
        (false, false, _) => Ok(Recovered::Nothing),
        // Stopped before step 4: put the placeholder back.
        (false, true, false) => {
            fs::rename(&old, dest)
                .with_context(|| format!("renaming {} to {}", old.display(), dest.display()))?;
            Ok(Recovered::RolledBack)
        }
        // Stopped before step 5: the folder is in place.
        (false, true, true) if old_is_ours() => {
            fs::remove_file(&old).with_context(|| format!("deleting {}", old.display()))?;
            if dest.is_dir() {
                remove_stamp(dest)?;
            }
            Ok(Recovered::Finished)
        }
        // Stopped before step 4: finish it.
        (true, true, false) if new.is_dir() && old_is_ours() => {
            fs::rename(&new, dest)
                .with_context(|| format!("renaming {} to {}", new.display(), dest.display()))?;
            fs::remove_file(&old).with_context(|| format!("deleting {}", old.display()))?;
            remove_stamp(dest)?;
            Ok(Recovered::Finished)
        }
        // Stopped before step 3: the placeholder still stands. The staged
        // files are kept for the next download when nothing is staged.
        (true, false, true) if placeholder::is_placeholder(dest) => {
            if new.is_dir() && !exists(stage) {
                if let Some(parent) = stage.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }
                move_dir(&new, stage, &SwapEnv::default()).with_context(|| {
                    format!("moving {} back to {}", new.display(), stage.display())
                })?;
                return Ok(Recovered::Unstaged);
            }
            fs::remove_dir_all(&new).with_context(|| format!("deleting {}", new.display()))?;
            Ok(Recovered::Discarded)
        }
        (true, _, _) => Err(unexpected(&new)),
        (false, _, _) => Err(unexpected(&old)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placeholder;
    use std::cell::Cell;

    fn ph(size: u64) -> Placeholder {
        Placeholder {
            rom_id: 7,
            sha1: Some("abc".into()),
            size,
        }
    }

    /// A system dir with a placeholder at `Game.m3u` and a staged folder.
    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path().join("psx");
        fs::create_dir_all(&sys).unwrap();
        let dest = sys.join("Game.m3u");
        placeholder::write(&dest, &ph(100)).unwrap();
        let staged = root.path().join("tmp/7");
        fs::create_dir_all(staged.join("sub")).unwrap();
        fs::write(staged.join("Game.m3u"), "a.cue\n").unwrap();
        fs::write(staged.join("a.cue"), "cue").unwrap();
        fs::write(staged.join("sub/b.bin"), "bin").unwrap();
        (root, staged, dest)
    }

    fn assert_installed(staged: &Path, dest: &Path) {
        assert!(dest.is_dir());
        assert_eq!(
            fs::read_to_string(dest.join("Game.m3u")).unwrap(),
            "a.cue\n"
        );
        assert_eq!(fs::read_to_string(dest.join("a.cue")).unwrap(), "cue");
        assert_eq!(fs::read_to_string(dest.join("sub/b.bin")).unwrap(), "bin");
        assert!(!new_path(dest).exists());
        assert!(!old_path(dest).exists());
        assert!(!staged.exists());
    }

    #[test]
    fn swap_paths() {
        let dest = Path::new("/r/psx/Game (USA).m3u");
        assert_eq!(
            new_path(dest),
            Path::new("/r/psx/Game (USA).m3u.blowcart-new")
        );
        assert_eq!(
            old_path(dest),
            Path::new("/r/psx/Game (USA).m3u.blowcart-old")
        );
    }

    #[test]
    fn install_dir_swaps() {
        let (_root, staged, dest) = setup();
        install_dir(&staged, &dest, &ph(100), &SwapEnv::default()).unwrap();
        assert_installed(&staged, &dest);
    }

    #[test]
    fn install_dir_refuses_changed_placeholder() {
        let (_root, staged, dest) = setup();
        placeholder::write(&dest, &ph(200)).unwrap();
        assert!(install_dir(&staged, &dest, &ph(100), &SwapEnv::default()).is_err());
        assert_eq!(fs::read_to_string(staged.join("a.cue")).unwrap(), "cue");
        assert_eq!(fs::read_to_string(staged.join("sub/b.bin")).unwrap(), "bin");
        assert_eq!(placeholder::read(&dest).unwrap(), Some(ph(200)));
        assert!(!new_path(&dest).exists());
        assert!(!old_path(&dest).exists());
    }

    #[test]
    fn install_dir_refuses_placeholder_changed_after_staging() {
        let (_root, staged, dest) = setup();
        let calls = Cell::new(0);
        let rename = |a: &Path, b: &Path| {
            calls.set(calls.get() + 1);
            fs::rename(a, b)?;
            if calls.get() == 1 {
                // Sync rewrites the placeholder between steps 1 and 2.
                placeholder::write(&dest, &ph(200)).unwrap();
            }
            Ok(())
        };
        let env = SwapEnv { rename: &rename };
        assert!(install_dir(&staged, &dest, &ph(100), &env).is_err());
        assert_eq!(fs::read_to_string(staged.join("sub/b.bin")).unwrap(), "bin");
        assert_eq!(placeholder::read(&dest).unwrap(), Some(ph(200)));
        assert!(!new_path(&dest).exists());
        assert!(!old_path(&dest).exists());
    }

    #[test]
    fn install_dir_across_devices() {
        let (_root, staged, dest) = setup();
        let calls = Cell::new(0);
        let rename = |a: &Path, b: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                return Err(io::Error::from(io::ErrorKind::CrossesDevices));
            }
            fs::rename(a, b)
        };
        let env = SwapEnv { rename: &rename };
        install_dir(&staged, &dest, &ph(100), &env).unwrap();
        assert_installed(&staged, &dest);
    }

    #[test]
    fn cross_device_move_leaves_existing_target() {
        let (root, staged, _dest) = setup();
        let target = root.path().join("there");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("mine"), "user data").unwrap();
        let rename = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        let env = SwapEnv { rename: &rename };
        assert!(move_dir(&staged, &target, &env).is_err());
        assert_eq!(
            fs::read_to_string(target.join("mine")).unwrap(),
            "user data"
        );
        assert_eq!(fs::read_to_string(staged.join("a.cue")).unwrap(), "cue");
    }

    #[test]
    fn install_dir_keeps_real_old() {
        // Something replaces `-old` with a real file between steps 3 and 5.
        let (_root, staged, dest) = setup();
        let old = old_path(&dest);
        let rename = |a: &Path, b: &Path| {
            fs::rename(a, b)?;
            if b == old {
                fs::write(&old, "real").unwrap();
            }
            Ok(())
        };
        let env = SwapEnv { rename: &rename };
        let err = install_dir(&staged, &dest, &ph(100), &env)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Game.m3u.blowcart-old"), "{err}");
        assert_eq!(fs::read_to_string(&old).unwrap(), "real");
    }

    #[test]
    fn step5_failure_is_typed() {
        let (_root, staged, dest) = setup();
        let old = old_path(&dest);
        let rename = |a: &Path, b: &Path| {
            fs::rename(a, b)?;
            if b == old {
                fs::write(&old, "real").unwrap();
            }
            Ok(())
        };
        let env = SwapEnv { rename: &rename };
        let err = install_dir(&staged, &dest, &ph(100), &env).unwrap_err();
        assert!(err.downcast_ref::<FailedAfterSwap>().is_some(), "{err:#}");
        assert!(err.to_string().contains("not a placeholder"), "{err}");
    }

    #[test]
    fn early_failure_is_untyped() {
        let (_root, staged, dest) = setup();
        let err = install_dir(&staged, &dest, &ph(999), &SwapEnv::default()).unwrap_err();
        assert!(err.downcast_ref::<FailedAfterSwap>().is_none(), "{err:#}");
    }

    fn stage_of(dest: &Path) -> PathBuf {
        dest.parent().unwrap().parent().unwrap().join("tmp/7")
    }

    #[test]
    fn recover_only_old() {
        let (_root, _staged, dest) = setup();
        fs::rename(&dest, old_path(&dest)).unwrap();
        assert_eq!(
            recover(&dest, &stage_of(&dest)).unwrap(),
            Recovered::RolledBack
        );
        assert_eq!(placeholder::read(&dest).unwrap(), Some(ph(100)));
        assert!(!old_path(&dest).exists());
    }

    #[test]
    fn recover_old_after_new_moved_in() {
        // Crash between steps 4 and 5: the folder is in place.
        let (_root, staged, dest) = setup();
        fs::rename(&dest, old_path(&dest)).unwrap();
        fs::rename(&staged, &dest).unwrap();
        assert_eq!(
            recover(&dest, &stage_of(&dest)).unwrap(),
            Recovered::Finished
        );
        assert_installed(&staged, &dest);
    }

    #[test]
    fn recover_new_and_old() {
        let (_root, staged, dest) = setup();
        fs::rename(&staged, new_path(&dest)).unwrap();
        fs::rename(&dest, old_path(&dest)).unwrap();
        assert_eq!(
            recover(&dest, &stage_of(&dest)).unwrap(),
            Recovered::Finished
        );
        assert_installed(&staged, &dest);
    }

    #[test]
    fn recover_new_with_placeholder_unstages() {
        let (_root, staged, dest) = setup();
        fs::rename(&staged, new_path(&dest)).unwrap();
        assert_eq!(staged, stage_of(&dest));
        assert_eq!(recover(&dest, &staged).unwrap(), Recovered::Unstaged);
        assert!(!new_path(&dest).exists());
        assert_eq!(fs::read_to_string(staged.join("sub/b.bin")).unwrap(), "bin");
        assert_eq!(placeholder::read(&dest).unwrap(), Some(ph(100)));
    }

    #[test]
    fn recover_new_with_placeholder_and_stage_discards() {
        let (_root, staged, dest) = setup();
        fs::rename(&staged, new_path(&dest)).unwrap();
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("x.part"), "newer").unwrap();
        assert_eq!(recover(&dest, &staged).unwrap(), Recovered::Discarded);
        assert!(!new_path(&dest).exists());
        assert_eq!(fs::read_to_string(staged.join("x.part")).unwrap(), "newer");
        assert_eq!(placeholder::read(&dest).unwrap(), Some(ph(100)));
    }

    #[test]
    fn recover_finished_drops_stamp() {
        let (_root, staged, dest) = setup();
        fs::write(staged.join(STAGE_STAMP), "x 1\n").unwrap();
        fs::rename(&staged, new_path(&dest)).unwrap();
        fs::rename(&dest, old_path(&dest)).unwrap();
        assert_eq!(recover(&dest, &staged).unwrap(), Recovered::Finished);
        assert_installed(&staged, &dest);
        assert!(!dest.join(STAGE_STAMP).exists());
    }

    #[test]
    fn recover_new_with_real_folder_errs() {
        let (_root, staged, dest) = setup();
        fs::rename(&staged, new_path(&dest)).unwrap();
        fs::remove_file(&dest).unwrap();
        fs::create_dir(&dest).unwrap();
        let err = recover(&dest, &stage_of(&dest)).unwrap_err().to_string();
        assert!(err.contains("Game.m3u.blowcart-new"), "{err}");
        assert!(new_path(&dest).join("a.cue").exists());
    }

    #[test]
    fn recover_nothing() {
        let (_root, _staged, dest) = setup();
        assert_eq!(
            recover(&dest, &stage_of(&dest)).unwrap(),
            Recovered::Nothing
        );
        assert_eq!(placeholder::read(&dest).unwrap(), Some(ph(100)));
    }
}
