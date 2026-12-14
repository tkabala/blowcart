//! The launch wrapper in ES-DE's `custom_systems/es_systems.xml`.
//!
//! Every `<command>` of a managed system gets `<exe> launch %ROM% -- ` in front
//! of its original text, so ES-DE runs the game through us. The file is
//! scanned, not rebuilt: untouched text is copied byte for byte and only the
//! start of `<command>` texts changes. The original text stays escaped as it
//! was; the prefix needs no escaping.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use quick_xml::escape::unescape;
use quick_xml::events::Event;

use crate::APP;
use crate::config::EsdeOverrides;
use crate::esde::paths::EsdePaths;

const LAUNCH: &str = " launch %ROM% -- ";
const BUILTIN_IN_APPIMAGE: &str = "usr/share/es-de/resources/systems/linux/es_systems.xml";
const BUILTIN_NATIVE: &str = "/usr/share/es-de/resources/systems/linux/es_systems.xml";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub xml: String,
    /// Systems whose commands changed (or that were added).
    pub changed: Vec<String>,
    /// Requested systems found neither in the custom file nor in ES-DE's.
    pub missing: Vec<String>,
    /// Why ES-DE's own file couldn't be read, when a system was missing and it was needed.
    pub builtin_error: Option<String>,
}

/// The text put in front of each command for the executable `exe`.
pub fn prefix_for(exe: &Path) -> Result<String> {
    let s = exe.to_str().context("executable path is not UTF-8")?;
    if !exe.is_absolute() {
        bail!("the executable path {s:?} is not absolute");
    }
    let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if name != APP {
        bail!("the binary must be named {APP} (found {name}); rename it");
    }
    // ES-DE runs commands through `sh -c`, so keep to characters it leaves alone.
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._+-".contains(c))
    {
        bail!(
            "can't put {s:?} in front of ES-DE commands: it has spaces or special characters; install {APP} somewhere else"
        );
    }
    Ok(format!("{s}{LAUNCH}"))
}

fn marker(system: &str) -> String {
    format!("<!-- added by {APP}: copy of ES-DE's built-in {system} -->")
}

struct Edit {
    range: Range<usize>,
    text: String,
}

/// Length of our prefix at the start of `text` (after leading whitespace),
/// as `(start, end)` offsets into `text`.
fn ours(text: &str) -> Option<(usize, usize)> {
    let start = text.len() - text.trim_start().len();
    let rest = &text[start..];
    let tok = rest.split_whitespace().next()?;
    let name = Path::new(tok).file_name()?.to_str()?;
    if name != APP || !rest[tok.len()..].starts_with(LAUNCH) {
        return None;
    }
    Some((start, start + tok.len() + LAUNCH.len()))
}

fn system_name(doc: &str, children: &[Node]) -> Result<Option<String>> {
    let Some(n) = children.iter().find(|c| c.name.as_deref() == Some("name")) else {
        return Ok(None);
    };
    Ok(Some(
        unescape(doc[n.inner.clone()].trim())
            .context("bad <name>")?
            .into_owned(),
    ))
}

/// Edits that put `prefix` on every command of the `<system>` at `sys`
/// (offsets into `doc`). Returns whether anything changes.
fn wrap_edits(doc: &str, sys: &Node, prefix: &str, edits: &mut Vec<Edit>) -> Result<bool> {
    let inner = &doc[sys.inner.clone()];
    let mut changed = false;
    for c in nodes(inner)?
        .iter()
        .filter(|c| c.name.as_deref() == Some("command"))
    {
        let abs = c.inner.start + sys.inner.start..c.inner.end + sys.inner.start;
        let text = &doc[abs.clone()];
        // `<command/>` and `<command></command>` have nothing to run: leave them.
        if doc[c.raw.clone()].ends_with("/>") || text.trim().is_empty() {
            continue;
        }
        match ours(text) {
            Some((s, e)) if text[s..e] == *prefix => {}
            Some((s, e)) => {
                edits.push(Edit {
                    range: abs.start + s..abs.start + e,
                    text: prefix.to_string(),
                });
                changed = true;
            }
            None => {
                edits.push(Edit {
                    range: abs.start..abs.start,
                    text: prefix.to_string(),
                });
                changed = true;
            }
        }
    }
    Ok(changed)
}

fn apply(doc: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| e.range.start);
    let mut out = String::with_capacity(doc.len());
    let mut at = 0;
    for e in edits {
        out.push_str(&doc[at..e.range.start]);
        out.push_str(&e.text);
        at = e.range.end;
    }
    out.push_str(&doc[at..]);
    out
}

/// The `<systemList>` node of `doc` and its children.
fn system_list(doc: &str) -> Result<(Node, Vec<Node>)> {
    let mut top = nodes(doc).context("es_systems.xml does not parse")?;
    let Some(i) = top
        .iter()
        .position(|n| n.name.as_deref() == Some("systemList"))
    else {
        bail!("es_systems.xml has no <systemList>");
    };
    let list = top.swap_remove(i);
    let kids = nodes(&doc[list.inner.clone()])?
        .into_iter()
        .map(|k| k.shifted(list.inner.start))
        .collect();
    Ok((list, kids))
}

/// Puts the launch prefix on every command of `systems`. A system missing from
/// `custom` is copied from `builtin` (if given) and added at the end.
pub fn wrap(
    custom: Option<&str>,
    builtin: Option<&str>,
    systems: &[String],
    prefix: &str,
) -> Result<Wrapped> {
    let doc = custom.unwrap_or("<?xml version=\"1.0\"?>\n<systemList>\n</systemList>\n");
    let (list, kids) = system_list(doc)?;
    let mut by_name: Vec<(String, &Node)> = Vec::new();
    for k in kids.iter().filter(|k| k.name.as_deref() == Some("system")) {
        let children = nodes(&doc[k.inner.clone()])?;
        if let Some(n) = system_name(&doc[k.inner.clone()], &children)? {
            by_name.push((n, k));
        }
    }

    let mut edits = Vec::new();
    let mut changed = Vec::new();
    let mut missing = Vec::new();
    let mut added = String::new();
    let mut built: Option<(Node, Vec<Node>)> = None;
    for sys in systems {
        if changed.contains(sys) || missing.contains(sys) {
            continue;
        }
        let found: Vec<&Node> = by_name
            .iter()
            .filter(|(n, _)| n == sys)
            .map(|(_, k)| *k)
            .collect();
        if !found.is_empty() {
            let mut any = false;
            for k in found {
                any |= wrap_edits(doc, k, prefix, &mut edits)?;
            }
            if any {
                changed.push(sys.clone());
            }
            continue;
        }
        let Some(builtin) = builtin else {
            missing.push(sys.clone());
            continue;
        };
        if built.is_none() {
            built = Some(system_list(builtin).context("ES-DE's built-in systems file")?);
        }
        let (_, bkids) = built.as_ref().context("builtin")?;
        let mut copy = None;
        for k in bkids.iter().filter(|k| k.name.as_deref() == Some("system")) {
            let inner = &builtin[k.inner.clone()];
            if system_name(inner, &nodes(inner)?)?.as_deref() == Some(sys) {
                copy = Some(k);
                break;
            }
        }
        let Some(k) = copy else {
            missing.push(sys.clone());
            continue;
        };
        let raw = &builtin[k.raw.clone()];
        let start_tag = &builtin[k.raw.start..k.inner.start];
        let with_marker = format!(
            "{start_tag}\n        {}{}",
            marker(sys),
            &raw[start_tag.len()..]
        );
        let parsed = nodes(&with_marker)?;
        let node = parsed.first().context("empty system")?;
        let mut sub = Vec::new();
        wrap_edits(&with_marker, node, prefix, &mut sub)?;
        added.push_str("    ");
        added.push_str(&apply(&with_marker, sub));
        added.push('\n');
        changed.push(sys.clone());
    }
    if !added.is_empty() {
        let at = list.inner.end;
        let lead = if doc[..at].ends_with('\n') { "" } else { "\n" };
        edits.push(Edit {
            range: at..at,
            text: format!("{lead}{added}"),
        });
    }
    // Report in request order.
    changed.sort_by_key(|c| systems.iter().position(|s| s == c));
    Ok(Wrapped {
        xml: apply(doc, edits),
        changed,
        missing,
        builtin_error: None,
    })
}

/// Removes our prefix from every command and drops the systems we copied in.
pub fn unwrap(custom: &str) -> Result<String> {
    let (_, kids) = system_list(custom)?;
    let mut edits = Vec::new();
    for k in kids.iter().filter(|k| k.name.as_deref() == Some("system")) {
        let raw = &custom[k.raw.clone()];
        if raw.contains(&format!("<!-- added by {APP}: copy of ES-DE's built-in ")) {
            let before = &custom[..k.raw.start];
            let indent = before.len() - before.trim_end_matches([' ', '\t']).len();
            let end = k.raw.end + usize::from(custom[k.raw.end..].starts_with('\n'));
            edits.push(Edit {
                range: k.raw.start - indent..end,
                text: String::new(),
            });
            continue;
        }
        for c in nodes(&custom[k.inner.clone()])?
            .iter()
            .filter(|c| c.name.as_deref() == Some("command"))
        {
            let abs = c.inner.start + k.inner.start..c.inner.end + k.inner.start;
            if let Some((s, e)) = ours(&custom[abs.clone()]) {
                edits.push(Edit {
                    range: abs.start + s..abs.start + e,
                    text: String::new(),
                });
            }
        }
    }
    Ok(apply(custom, edits))
}

/// ES-DE's own `es_systems.xml`, from the configured or newest AppImage, or
/// from a native install.
pub fn builtin_xml(home: &Path, ov: &EsdeOverrides) -> Result<String> {
    if let Some(app) = &ov.appimage {
        return from_appimage(app);
    }
    if let Some(app) = newest_appimage(&home.join("Applications")) {
        return from_appimage(&app);
    }
    if let Ok(text) = std::fs::read_to_string(BUILTIN_NATIVE) {
        return Ok(text);
    }
    bail!("can't find ES-DE: set esde.appimage in config.toml")
}

fn newest_appimage(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.starts_with("es-de") && n.ends_with(".appimage")
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()
        .map(|(_, p)| p)
}

fn from_appimage(app: &Path) -> Result<String> {
    let tmp = tempfile::tempdir()?;
    let mut child = Command::new(app)
        .arg("--appimage-extract")
        .arg(BUILTIN_IN_APPIMAGE)
        .current_dir(tmp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("running {}", app.display()))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{} --appimage-extract timed out", app.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        bail!("{} --appimage-extract failed: {status}", app.display());
    }
    let file = find_file(tmp.path())
        .with_context(|| format!("{} did not extract es_systems.xml", app.display()))?;
    Ok(std::fs::read_to_string(file)?)
}

fn find_file(dir: &Path) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.filter_map(Result::ok) {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == "es_systems.xml") {
            return Some(p);
        }
    }
    None
}

/// Lowercase extensions with the dot, as in ES-DE's `<extension>`.
pub type Exts = BTreeSet<String>;

/// Each system's `<name>` and its `<extension>` text, split on whitespace and
/// lowercased. A system without `<extension>` gets an empty set.
pub fn parse_extensions(xml: &str) -> Result<HashMap<String, Exts>> {
    let (_, kids) = system_list(xml)?;
    let mut out = HashMap::new();
    for k in kids.iter().filter(|k| k.name.as_deref() == Some("system")) {
        let inner = &xml[k.inner.clone()];
        let children = nodes(inner)?;
        let Some(name) = system_name(inner, &children)? else {
            continue;
        };
        let mut exts = Exts::new();
        for c in children
            .iter()
            .filter(|c| c.name.as_deref() == Some("extension"))
        {
            let text = unescape(&inner[c.inner.clone()]).context("bad <extension>")?;
            exts.extend(text.split_whitespace().map(str::to_lowercase));
        }
        out.entry(name).or_insert_with(Exts::new).extend(exts);
    }
    Ok(out)
}

/// The `<fullname>` of the system named `system`, if `xml` has a non-empty one.
pub fn fullname(xml: &str, system: &str) -> Option<String> {
    let (_, kids) = system_list(xml).ok()?;
    for k in kids.iter().filter(|k| k.name.as_deref() == Some("system")) {
        let inner = &xml[k.inner.clone()];
        let children = nodes(inner).ok()?;
        if system_name(inner, &children).ok()?.as_deref() != Some(system) {
            continue;
        }
        let full = children
            .iter()
            .find(|c| c.name.as_deref() == Some("fullname"))?;
        let text = unescape(inner[full.inner.clone()].trim()).ok()?;
        return (!text.is_empty()).then(|| text.into_owned());
    }
    None
}

/// Extension lists of `systems`: from the custom file, and from ES-DE's own
/// file for requested systems the custom file lacks. Systems found nowhere are
/// absent. The error is why ES-DE's file couldn't be used when it was needed.
pub fn extensions(
    paths: &EsdePaths,
    home: &Path,
    ov: &EsdeOverrides,
    systems: &[String],
) -> (HashMap<String, Exts>, Option<String>) {
    let file = paths.esde_dir.join("custom_systems/es_systems.xml");
    let mut found: HashMap<String, Exts> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| parse_extensions(&t).ok())
        .unwrap_or_default();
    found.retain(|k, _| systems.contains(k));
    if systems.iter().all(|s| found.contains_key(s)) {
        return (found, None);
    }
    let builtin = builtin_xml(home, ov).and_then(|t| parse_extensions(&t));
    match builtin {
        Ok(b) => {
            for (k, v) in b {
                if systems.contains(&k) {
                    found.entry(k).or_insert(v);
                }
            }
            (found, None)
        }
        Err(e) => (found, Some(format!("{e:#}"))),
    }
}

/// Reads and wraps the custom systems file without writing anything. Returns
/// the file's path, its current text and the result.
fn compute(
    paths: &EsdePaths,
    home: &Path,
    ov: &EsdeOverrides,
    systems: &[String],
    exe: &Path,
) -> Result<(PathBuf, Option<String>, Wrapped)> {
    let prefix = prefix_for(exe)?;
    let file = paths.esde_dir.join("custom_systems/es_systems.xml");
    let custom = match std::fs::read_to_string(&file) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    // Read ES-DE's own file only if a system has to be copied from it.
    let mut w = wrap(custom.as_deref(), None, systems, &prefix)?;
    if !w.missing.is_empty() {
        match builtin_xml(home, ov) {
            Ok(builtin) => w = wrap(custom.as_deref(), Some(&builtin), systems, &prefix)?,
            Err(e) => w.builtin_error = Some(format!("{e:#}")),
        }
    }
    Ok((file, custom, w))
}

/// What `ensure` would do, without writing.
pub fn preview(
    paths: &EsdePaths,
    home: &Path,
    ov: &EsdeOverrides,
    systems: &[String],
    exe: &Path,
) -> Result<Wrapped> {
    compute(paths, home, ov, systems, exe).map(|(_, _, w)| w)
}

/// Reads, wraps, backs up once and writes the custom systems file.
pub fn ensure(
    paths: &EsdePaths,
    home: &Path,
    ov: &EsdeOverrides,
    systems: &[String],
    exe: &Path,
) -> Result<Wrapped> {
    let (file, custom, w) = compute(paths, home, ov, systems, exe)?;
    if custom.as_deref() != Some(w.xml.as_str()) {
        if let Some(orig) = &custom {
            let bak = file.with_file_name(format!("es_systems.xml.{APP}.bak"));
            if !bak.exists() {
                crate::fsutil::write_atomic(&bak, orig.as_bytes())?;
            }
        }
        crate::fsutil::write_atomic(&file, w.xml.as_bytes())?;
    }
    Ok(w)
}

/// One top-level node of a fragment (see `gamelist::nodes`).
#[derive(Debug)]
struct Node {
    name: Option<String>,
    raw: Range<usize>,
    inner: Range<usize>,
}

impl Node {
    fn shifted(self, by: usize) -> Node {
        Node {
            name: self.name,
            raw: self.raw.start + by..self.raw.end + by,
            inner: self.inner.start + by..self.inner.end + by,
        }
    }
}

fn nodes(xml: &str) -> Result<Vec<Node>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut open: Option<(String, usize, usize)> = None;
    loop {
        let before = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        let after = reader.buffer_position() as usize;
        match event {
            Event::Start(e) => {
                if depth == 0 {
                    open = Some((e.name().as_ref().to_string(), before, after));
                }
                depth += 1;
            }
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    let (name, start, inner_start) = open.take().context("unbalanced")?;
                    out.push(Node {
                        name: Some(name),
                        raw: start..after,
                        inner: inner_start..before,
                    });
                }
            }
            Event::Empty(e) if depth == 0 => out.push(Node {
                name: Some(e.name().as_ref().to_string()),
                raw: before..after,
                inner: after..after,
            }),
            Event::Comment(_) | Event::DocType(_) | Event::PI(_) | Event::Decl(_) if depth == 0 => {
                out.push(Node {
                    name: None,
                    raw: before..after,
                    inner: after..after,
                })
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 {
        bail!("unclosed element");
    }
    Ok(out)
}
