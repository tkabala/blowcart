//! The `blowcart` command line: `login`, `sync`, `status`, `doctor`, `launch`,
//! `fetch`, `cache`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use crate::APP;
use crate::cache;
use crate::config::{self, BaseUrl, Config, EsdeOverrides, RommConfig, SyncConfig, gib};
use crate::esde::{mapping, paths, running, systems};
use crate::play;
use crate::romm::{Platform, Romm};
use crate::state::{GameRow, State, Status};
use crate::sync::{self, Action, RealFs, SkipReason, Summary};

/// Exit code when ES-DE is running and the sync was put off (EX_TEMPFAIL).
pub const EXIT_DEFERRED: i32 = 75;

#[derive(Parser)]
#[command(
    name = "blowcart",
    version,
    about = "Your whole RomM library in ES-DE: games download when you launch them."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pair with a RomM server using a pairing code from its web UI.
    Login {
        /// The RomM address, e.g. http://192.168.1.10:8080
        #[arg(long)]
        url: String,
        /// The pairing code shown by RomM.
        #[arg(long)]
        code: String,
    },
    /// Put every game from RomM into ES-DE as a placeholder.
    Sync {
        /// Show what would change without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Remove games even when it looks like RomM lost most of the library.
        #[arg(long)]
        allow_mass_removal: bool,
    },
    /// Show the games we manage, by status, and the platforms we can't map.
    Status,
    /// Check the setup and repair what can be repaired.
    Doctor,
    /// Run a game: download it first if it is still a placeholder.
    Launch {
        /// The ROM file ES-DE is starting.
        rom: PathBuf,
        /// The emulator command, after `--`.
        #[arg(last = true, required = true)]
        cmd: Vec<OsString>,
    },
    /// Switch RetroArch Cloud Sync to RomM on or off.
    Retroarch {
        #[command(subcommand)]
        action: RetroarchCmd,
    },
    /// Download games without launching them.
    Fetch {
        /// The ROM files to download.
        #[arg(required = true)]
        roms: Vec<PathBuf>,
    },
    /// List downloaded games, oldest first; or pin, unpin, evict, trim.
    Cache {
        #[command(subcommand)]
        action: Option<CacheCmd>,
    },
}

#[derive(Subcommand)]
enum RetroarchCmd {
    /// Sync RetroArch saves with RomM (WebDAV). Needs your RomM login.
    Enable {
        /// Your RomM username (RomM's WebDAV takes a username and password, not the token).
        #[arg(long)]
        username: String,
        /// Read the password from one line of stdin instead of asking.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Switch Cloud Sync off and clear the stored login.
    Disable,
}

#[derive(Subcommand)]
enum CacheCmd {
    /// Never evict this game.
    Pin {
        /// A RomM id or the game's path.
        game: String,
    },
    /// Let this game be evicted again.
    Unpin {
        /// A RomM id or the game's path.
        game: String,
    },
    /// Turn a downloaded game back into a placeholder now.
    Evict {
        /// A RomM id or the game's path.
        game: String,
    },
    /// Evict the least recently played games until `cache.min_free` is free.
    Trim,
}

pub fn run() -> i32 {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Login { url, code } => login(&url, &code).map(|()| 0),
        Command::Sync {
            dry_run,
            allow_mass_removal,
        } => sync_cmd(dry_run, allow_mass_removal),
        Command::Status => status().map(|()| 0),
        Command::Doctor => doctor_cmd(),
        Command::Launch { rom, cmd } => Ok(crate::launch::run(&rom, &cmd)),
        Command::Fetch { roms } => Ok(crate::launch::fetch_many(&roms)),
        Command::Cache { action } => cache_cmd(action),
        Command::Retroarch { action } => retroarch_cmd(action).map(|()| 0),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    }
}

pub(crate) fn config_path() -> PathBuf {
    config::config_dir().join("config.toml")
}

pub(crate) fn state_path() -> PathBuf {
    config::data_dir().join("state.db")
}

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// `$XDG_CONFIG_HOME`, else `$HOME/.config`.
pub(crate) fn xdg_config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(".config"),
    }
}

/// The RetroArch config, or the Flatpak path when there is none, so that
/// `retroarch::enable` fails with its "start RetroArch once" error.
pub(crate) fn retroarch_cfg() -> (PathBuf, bool) {
    let home = home();
    match crate::retroarch::config_path(&home, &xdg_config_home()) {
        Some(p) => (p, true),
        None => (
            home.join(".var/app/org.libretro.RetroArch/config/retroarch/retroarch.cfg"),
            false,
        ),
    }
}

/// The WebDAV address of RomM's RetroArch sync.
pub(crate) fn retroarch_url(romm: &BaseUrl) -> String {
    romm.join("/api/sync/retroarch/")
}

fn load_config() -> Result<Config> {
    let path = config_path();
    if !path.exists() {
        bail!("no config at {}: run '{APP} login' first", path.display());
    }
    config::load(&path)
}

fn retroarch_cmd(action: RetroarchCmd) -> Result<()> {
    use crate::retroarch::{self, CloudSync};
    let (path, _) = retroarch_cfg();
    if running::retroarch_running() {
        bail!("quit RetroArch first: it rewrites retroarch.cfg when it exits");
    }
    match action {
        RetroarchCmd::Enable {
            username,
            password_stdin,
        } => {
            let url = retroarch_url(&load_config()?.romm.url);
            let password = if password_stdin {
                let mut line = String::new();
                std::io::stdin()
                    .read_line(&mut line)
                    .context("reading the password from stdin")?;
                line.trim_end_matches(['\n', '\r']).to_string()
            } else {
                rpassword::prompt_password(format!("RomM password for {username}: "))
                    .context("reading the password")?
            };
            if password.is_empty() {
                bail!("the password is empty");
            }
            let cs = CloudSync {
                url,
                username,
                password,
            };
            retroarch::enable(&path, &cs)?;
            println!("RetroArch Cloud Sync: on ({})", cs.url);
            println!(
                "note: the password is stored in plain text in {}",
                path.display()
            );
        }
        RetroarchCmd::Disable => {
            retroarch::disable(&path)?;
            println!("RetroArch Cloud Sync: off");
        }
    }
    Ok(())
}

fn login(url: &str, code: &str) -> Result<()> {
    let base = BaseUrl::parse(url).context("--url")?;
    let token = Romm::new(base.clone(), None)?.exchange_pair_code(code)?;
    let path = config_path();
    // Only a missing config starts fresh: one we can't read or parse holds
    // the user's settings, so stop rather than overwrite it.
    let cfg = match path.exists() {
        true => {
            let mut cfg = config::load(&path)?;
            cfg.romm.url = base;
            cfg
        }
        false => Config {
            romm: RommConfig {
                url: base,
                device_id: None,
            },
            esde: EsdeOverrides::default(),
            sync: SyncConfig::default(),
            platform_map: BTreeMap::new(),
            cache: Default::default(),
            play: Default::default(),
        },
    };
    config::write_token(&config::config_dir(), &token)?;
    config::save(&path, &cfg)?;
    println!(
        "paired with {}; config saved to {}",
        cfg.romm.url,
        path.display()
    );
    Ok(())
}

/// The saved config and a RomM client with the saved token.
pub(crate) fn connect() -> Result<(Config, Romm)> {
    let path = config_path();
    if !path.exists() {
        bail!("no config at {}: run '{APP} login' first", path.display());
    }
    let cfg = config::load(&path)?;
    let token = config::read_token(&config::config_dir())
        .with_context(|| format!("no token: run '{APP} login' first"))?;
    let romm = Romm::new(cfg.romm.url.clone(), Some(token))?;
    Ok((cfg, romm))
}

/// Platforms split into (mapped to an ES-DE system, unmapped), keeping only
/// those in the allow-list when there is one.
fn map_platforms(
    cfg: &Config,
    platforms: Vec<Platform>,
) -> (Vec<(Platform, String)>, Vec<Platform>) {
    let mut mapped = Vec::new();
    let mut unmapped = Vec::new();
    for p in platforms {
        if !cfg.sync.platforms.is_empty() && !cfg.sync.platforms.contains(&p.fs_slug) {
            continue;
        }
        match mapping::esde_system(&p.fs_slug, &cfg.platform_map) {
            Some(system) => mapped.push((p, system)),
            None => unmapped.push(p),
        }
    }
    (mapped, unmapped)
}

/// Whether ES-DE runs. Debug builds let tests fake it with `BLOWCART_TEST_ESDE_RUNNING=1`.
fn esde_is_running() -> bool {
    #[cfg(debug_assertions)]
    if std::env::var_os("BLOWCART_TEST_ESDE_RUNNING").is_some() {
        return true;
    }
    running::esde_running()
}

/// Free space at `path`. Debug builds let tests fake it with
/// `BLOWCART_TEST_FREE_SPACE=<bytes>`.
fn free_space(path: &std::path::Path) -> u64 {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("BLOWCART_TEST_FREE_SPACE")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return n;
    }
    fs4::available_space(path).unwrap_or(u64::MAX)
}

fn sync_cmd(dry_run: bool, allow_mass_removal: bool) -> Result<i32> {
    let code = sync_library(dry_run, allow_mass_removal);
    // Sending play sessions doesn't touch ES-DE, so it runs even when the
    // library sync was deferred. A failure here is only a warning.
    if !dry_run && let Err(e) = send_sessions() {
        eprintln!("warning: play sessions not sent: {e:#}");
    }
    code
}

/// Sends the queued play sessions to RomM and says how many went.
fn send_sessions() -> Result<()> {
    let (mut cfg, romm) = connect()?;
    let mut state = State::open(&state_path())?;
    if state.pending_sessions()?.is_empty() {
        return Ok(());
    }
    let device = play::device_id(&mut cfg, &config_path(), &romm)?;
    let r = play::send_pending(&mut state, &romm, Some(&device))?;
    println!("play sessions sent: {}, rejected: {}", r.sent, r.failed);
    Ok(())
}

fn sync_library(dry_run: bool, allow_mass_removal: bool) -> Result<i32> {
    let (cfg, romm) = connect()?;
    let esde_up = !dry_run && esde_is_running();
    if esde_up {
        println!("deferred: ES-DE is running");
        // custom_systems is only read at ES-DE's startup, so repairing the
        // wrapper now is safe; it takes effect after a restart.
        if let Ok(paths) = paths::discover(&home(), &cfg.esde) {
            let (_, changed) = install_wrapper(&cfg, &paths, false);
            if changed {
                println!("launch wrapper: restart ES-DE to use it");
            }
        }
        return Ok(EXIT_DEFERRED);
    }
    let paths = paths::discover(&home(), &cfg.esde)?;
    let (mapped, unmapped) = map_platforms(&cfg, romm.platforms()?);

    let mut roms = Vec::new();
    for (platform, system) in &mapped {
        for rom in romm.roms(platform.id)? {
            roms.push((rom, system.clone()));
        }
    }
    let mut systems: Vec<String> = mapped.iter().map(|(_, s)| s.clone()).collect();
    systems.sort();
    systems.dedup();
    let (exts, builtin_error) = systems::extensions(&paths, &home(), &cfg.esde, &systems);

    let mut state = if dry_run {
        None
    } else {
        Some(State::open(&state_path())?)
    };
    if let Some(state) = &mut state {
        let mut r = crate::recover::sweep(&paths, state);
        r.extend(crate::recover::stale_downloads(&paths, state, &mut |id| {
            romm.rom_files(id)
        }));
        for f in &r.fixed {
            println!("fixed: {f}");
        }
        for w in &r.warnings {
            eprintln!("warning: {w}");
        }
    }
    let rows = match &state {
        Some(state) => state.all()?,
        None if state_path().exists() => State::open(&state_path())?.all()?,
        None => Vec::new(),
    };
    let remote = sync::resolve(roms, &rows, &exts, &mut |id| romm.rom_files(id))?;
    let actions = sync::plan(&remote, &rows, &RealFs { paths: &paths });
    let guard = sync::removal_guard(&actions, &rows).filter(|_| !allow_mass_removal);

    let mut summary = match &mut state {
        None => {
            println!("dry run, nothing written");
            if let Some(why) = guard {
                println!("a real sync would stop here: {why}");
            }
            count(&actions)
        }
        Some(state) => {
            if let Some(why) = guard {
                eprintln!(
                    "error: {why}, which looks like RomM returned an incomplete library; \
                     nothing was changed. If those games really are gone (or you narrowed \
                     sync.platforms), run '{APP} sync --allow-mass-removal'."
                );
                install_wrapper(&cfg, &paths, false);
                return Ok(1);
            }
            sync::apply(&actions, &paths, state, &romm)?
        }
    };
    if summary.skipped.contains_key(&SkipReason::UnknownSystem)
        && let Some(e) = builtin_error
    {
        summary
            .warnings
            .push(format!("can't read ES-DE's systems file: {e}"));
    }

    print_summary(&summary);
    let (wrapper_ok, _) = install_wrapper(&cfg, &paths, dry_run);
    for p in &unmapped {
        println!(
            "unmapped platform: {} ({}), {} games",
            p.name, p.fs_slug, p.rom_count
        );
    }
    for w in &summary.warnings {
        eprintln!("warning: {w}");
    }
    if !summary.failed_systems.is_empty() {
        eprintln!(
            "error: not synced: {} (see the warnings above); the next sync retries",
            summary.failed_systems.join(", ")
        );
        return Ok(1);
    }
    Ok(if wrapper_ok { 0 } else { 1 })
}

/// Puts the launch wrapper on every system we have games for (or, in a dry
/// run, says what would change). Never fails the sync: a problem is printed
/// as a warning and reported as `false`. Returns `(ok, something changed)`.
fn install_wrapper(cfg: &Config, paths: &paths::EsdePaths, dry_run: bool) -> (bool, bool) {
    let rows = match state_path().exists() {
        true => State::open(&state_path()).and_then(|s| s.all()),
        false => Ok(Vec::new()),
    };
    let mut names: Vec<String> = match rows {
        Ok(rows) => rows.into_iter().map(|r| r.system).collect(),
        Err(e) => {
            eprintln!("warning: launch wrapper not installed: {e:#}; games will not download");
            return (false, false);
        }
    };
    names.sort();
    names.dedup();
    if names.is_empty() {
        return (true, false);
    }
    let result = std::env::current_exe()
        .map_err(anyhow::Error::from)
        .and_then(|exe| {
            if dry_run {
                systems::preview(paths, &home(), &cfg.esde, &names, &exe)
            } else {
                systems::ensure(paths, &home(), &cfg.esde, &names, &exe)
            }
        });
    match result {
        Err(e) => {
            eprintln!("warning: launch wrapper not installed: {e:#}; games will not download");
            (false, false)
        }
        Ok(w) => {
            let changed = !w.changed.is_empty();
            let verb = if dry_run {
                "would be added to"
            } else {
                "added to"
            };
            for system in &w.changed {
                println!("launch wrapper: {verb} {system}");
            }
            if w.missing.is_empty() {
                return (true, changed);
            }
            let why = w.builtin_error.unwrap_or_else(|| {
                format!("no ES-DE system definition for {}", w.missing.join(", "))
            });
            eprintln!(
                "warning: launch wrapper not installed for {}: {why}; games will not download",
                w.missing.join(", ")
            );
            (false, changed)
        }
    }
}

fn doctor_cmd() -> Result<i32> {
    let exe = std::env::current_exe().context("finding the blowcart executable")?;
    let mut failed = false;
    for c in crate::doctor::run(&exe) {
        println!("{}: {}", c.level.as_str(), c.text);
        failed |= c.level == crate::doctor::Level::Fail;
    }
    Ok(i32::from(failed))
}

/// What `apply` would report for `actions`.
fn count(actions: &[Action]) -> Summary {
    let mut s = Summary::default();
    for a in actions {
        match a {
            Action::CreatePlaceholder { .. } => s.created += 1,
            Action::LinkLocal { .. } => s.linked += 1,
            Action::UpdateMeta { .. } | Action::Relink { .. } => {
                if a.changes_known_game() {
                    s.updated += 1
                }
            }
            Action::Vacate { .. } => {}
            Action::RemoveManaged { .. } => s.removed += 1,
            Action::MarkOrphaned { .. } => s.orphaned += 1,
            Action::Skip { reason, .. } => {
                *s.skipped.entry(*reason).or_default() += 1;
                s.warnings.extend(sync::skip_warning(a));
            }
        }
    }
    s
}

fn print_summary(s: &Summary) {
    println!(
        "created: {}, linked: {}, updated: {}, removed: {}, orphaned: {}",
        s.created, s.linked, s.updated, s.removed, s.orphaned
    );
    for (reason, n) in &s.skipped {
        let why = match reason {
            SkipReason::NoM3u => "multi-file, system has no .m3u",
            SkipReason::UnknownArchive => "zip without a member list",
            SkipReason::NeedsUnpack => "7z/rar, not unpacked",
            SkipReason::NoLaunchFile => "no file to launch",
            SkipReason::UnknownSystem => "system's extension list unreadable",
            SkipReason::NameCollision => "name collision",
            SkipReason::BadName => "bad file name",
            SkipReason::DuplicateName => "two files with the same name",
        };
        println!("skipped ({why}): {n}");
    }
}

fn status() -> Result<()> {
    let mut counts: BTreeMap<Status, usize> = BTreeMap::new();
    if state_path().exists() {
        for row in State::open(&state_path())?.all()? {
            *counts.entry(row.status).or_default() += 1;
        }
    }
    for status in [
        Status::Remote,
        Status::Downloading,
        Status::Local,
        Status::LinkedLocal,
        Status::Orphaned,
    ] {
        println!(
            "{}: {}",
            status.as_str(),
            counts.get(&status).copied().unwrap_or(0)
        );
    }
    let waiting = match state_path().exists() {
        true => State::open(&state_path())?.pending_sessions()?,
        false => Vec::new(),
    };
    println!("play sessions waiting: {}", waiting.len());
    for s in &waiting {
        if let Some(e) = &s.last_error {
            println!("  {}: {e}", s.rom_id);
        }
    }
    match connect().and_then(|(cfg, romm)| Ok(map_platforms(&cfg, romm.platforms()?).1)) {
        Ok(unmapped) => {
            for p in unmapped {
                println!(
                    "unmapped platform: {} ({}), {} games",
                    p.name, p.fs_slug, p.rom_count
                );
            }
        }
        Err(e) => eprintln!("warning: can't list platforms: {e:#}"),
    }
    Ok(())
}

/// `sys/rel_path`, as the user sees the game under the ROM directory.
fn shown(row: &GameRow) -> String {
    format!("{}/{}", row.system, row.rel_path)
}

fn cache_cmd(action: Option<CacheCmd>) -> Result<i32> {
    let path = config_path();
    let cfg = match path.exists() {
        true => Some(config::load(&path)?),
        false => None,
    };
    let ov = cfg.as_ref().map(|c| c.esde.clone()).unwrap_or_default();
    let min_free = cfg.map(|c| c.cache.min_free).unwrap_or_default().bytes;
    let paths = paths::discover(&home(), &ov)?;
    let mut state = State::open(&state_path())?;
    match action {
        None => {
            println!(
                "free: {} (min_free {})",
                gib(free_space(&paths.roms_dir)),
                gib(min_free)
            );
            for row in cache::listing(&state.all()?) {
                let played = row.last_played.map_or("never".into(), cache::utc_date);
                let flag = match (row.pinned, row.status) {
                    (true, _) => "pinned",
                    (false, Status::Orphaned) => "orphaned",
                    _ => "",
                };
                println!(
                    "{:>10}  {played:<10}  {flag:<8}  {}",
                    gib(row.size),
                    shown(row)
                );
            }
            Ok(0)
        }
        Some(CacheCmd::Pin { game }) => set_pinned(&paths, &mut state, &game, true),
        Some(CacheCmd::Unpin { game }) => set_pinned(&paths, &mut state, &game, false),
        Some(CacheCmd::Evict { game }) => {
            let row = cache::resolve(&state, &paths, &game)?;
            match row.status {
                Status::Local => cache::evict_local(&paths, &mut state, &row)?,
                Status::Orphaned if esde_is_running() => {
                    println!("deferred: ES-DE is running");
                    return Ok(EXIT_DEFERRED);
                }
                Status::Orphaned => cache::evict_orphaned(&paths, &mut state, &row)?,
                _ => bail!("{}: not downloaded by blowcart", shown(&row)),
            }
            println!("{}: evicted", shown(&row));
            Ok(0)
        }
        Some(CacheCmd::Trim) => trim(&paths, &mut state, min_free),
    }
}

fn set_pinned(
    paths: &paths::EsdePaths,
    state: &mut State,
    game: &str,
    pinned: bool,
) -> Result<i32> {
    let row = cache::resolve(state, paths, game)?;
    state.set_pinned(row.rom_id, pinned)?;
    let what = if pinned { "pinned" } else { "unpinned" };
    println!("{}: {what}", shown(&row));
    Ok(0)
}

/// `cache trim`: evicts toward `min_free`, on each filesystem the system
/// folders are on. Orphaned games wait while ES-DE runs; a floor out of
/// reach is a warning, not a failure.
fn trim(paths: &paths::EsdePaths, state: &mut State, min_free: u64) -> Result<i32> {
    let mut rows: Vec<GameRow> = state
        .all()?
        .into_iter()
        .filter(|r| matches!(r.status, Status::Local | Status::Orphaned) && !r.pinned)
        .filter(|r| !crate::fsutil::lock_held(paths, r.rom_id))
        .collect();
    // A folder holding the user's files (or without a manifest) stays.
    rows.retain(|r| match cache::eviction_blocker(paths, state, r) {
        Some(why) => {
            println!("{}: kept: {why}", shown(r));
            false
        }
        None => true,
    });
    let fs_of = |system: &str| crate::fsutil::device_of(&paths.system_dir(system));
    let free_of = |system: &str| free_space(&paths.system_dir(system));
    let groups = cache::trim_plan_by_fs(&rows, min_free, &fs_of, &free_of);
    if groups.is_empty() {
        let free = free_space(&paths.roms_dir);
        if free < min_free {
            eprintln!(
                "warning: {} free, short of min_free {}, and nothing to evict",
                gib(free),
                gib(min_free)
            );
        }
    }
    let mut esde_up = None;
    let mut failed = false;
    for group in groups {
        let mut freed = 0u64;
        let victims = group
            .ids
            .iter()
            .filter_map(|id| rows.iter().find(|r| r.rom_id == *id));
        for row in victims {
            let result = match row.status {
                Status::Orphaned if *esde_up.get_or_insert_with(esde_is_running) => {
                    println!("{}: deferred: ES-DE is running", shown(row));
                    continue;
                }
                Status::Orphaned => cache::evict_orphaned(paths, state, row),
                _ => cache::evict_local(paths, state, row),
            };
            match result {
                Ok(()) => {
                    freed = freed.saturating_add(row.size);
                    println!("{}: evicted", shown(row));
                }
                Err(e) => {
                    eprintln!("error: {}: {e:#}", shown(row));
                    failed = true;
                }
            }
        }
        let free = group.free.saturating_add(freed);
        if free < min_free {
            eprintln!(
                "warning: {} free on {} after trimming, short of min_free {}",
                gib(free),
                paths.system_dir(&group.system).display(),
                gib(min_free)
            );
        }
    }
    Ok(i32::from(failed))
}
