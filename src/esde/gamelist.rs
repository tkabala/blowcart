//! Merging our entries into ES-DE's `gamelist.xml`.
//!
//! The file is scanned, not rebuilt: every top-level node and every `<game>`
//! we don't touch is copied back as the exact text it was read from. Only the
//! entries we upsert are rewritten, and in those only our metadata fields
//! change; ES-DE's own fields (`favorite`, `playcount`, …) and unknown tags
//! keep their text and order.

use std::io::Write;
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result, bail};
use quick_xml::escape::{partial_escape, unescape};
use quick_xml::events::Event;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameMeta {
    pub name: String,
    pub desc: Option<String>,
    /// `YYYYMMDDT000000`
    pub release_date: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    pub genre: Option<String>,
    pub players: Option<String>,
}

impl GameMeta {
    /// Our fields as (tag, value), in the order ES-DE writes them.
    fn fields(&self) -> [(&'static str, Option<&str>); 7] {
        [
            ("name", Some(self.name.as_str())),
            ("desc", self.desc.as_deref()),
            ("releasedate", self.release_date.as_deref()),
            ("developer", self.developer.as_deref()),
            ("publisher", self.publisher.as_deref()),
            ("genre", self.genre.as_deref()),
            ("players", self.players.as_deref()),
        ]
    }
}

/// Merges `upserts` (keyed by path relative to the system dir) into `existing`
/// and drops `removals`. Fails, without producing output, if `existing` does
/// not parse.
pub fn merge(
    existing: Option<&str>,
    upserts: &[(String, GameMeta)],
    removals: &[String],
) -> Result<String> {
    let doc = existing.unwrap_or("");
    let top = nodes(doc).context("gamelist.xml does not parse")?;
    let mut lists = top.iter().filter(|n| n.name.as_deref() == Some("gameList"));
    let list = lists.next();
    if lists.next().is_some() {
        bail!("gamelist.xml has more than one <gameList>");
    }
    if list.is_none() && top.iter().any(|n| n.name.is_some()) {
        bail!("gamelist.xml has no <gameList>");
    }

    let mut out = String::from("<?xml version=\"1.0\"?>\n");
    for n in top.iter().filter(|n| n.name.as_deref() != Some("gameList")) {
        out.push_str(&doc[n.raw.clone()]);
        out.push('\n');
    }
    out.push_str("<gameList>\n");

    let mut seen = vec![false; upserts.len()];
    if let Some(list) = list {
        let inner = &doc[list.inner.clone()];
        for item in nodes(inner)? {
            let raw = &inner[item.raw.clone()];
            if item.name.as_deref() != Some("game") {
                push_item(&mut out, raw);
                continue;
            }
            let game_inner = &inner[item.inner.clone()];
            let children = nodes(game_inner)?;
            let Some(rel) = game_path(game_inner, &children)? else {
                push_item(&mut out, raw);
                continue;
            };
            if removals.contains(&rel) {
                continue;
            }
            match upserts.iter().position(|(p, _)| *p == rel) {
                Some(i) => {
                    seen[i] = true;
                    let start_tag = &inner[item.raw.start..item.inner.start];
                    out.push_str(&rewrite(start_tag, game_inner, &children, &upserts[i].1));
                }
                None => push_item(&mut out, raw),
            }
        }
    }
    for ((rel, meta), _) in upserts.iter().zip(&seen).filter(|(_, s)| !**s) {
        out.push_str(&new_game(rel, meta));
    }
    out.push_str("</gameList>\n");
    Ok(out)
}

pub fn write_atomic(path: &Path, xml: &str) -> Result<()> {
    let dir = path.parent().context("gamelist path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".gamelist")
        .tempfile_in(dir)?;
    tmp.write_all(xml.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn push_item(out: &mut String, raw: &str) {
    out.push('\t');
    out.push_str(raw);
    out.push('\n');
}

fn element(tag: &str, value: &str) -> String {
    format!("<{tag}>{}</{tag}>", partial_escape(value))
}

fn new_game(rel: &str, meta: &GameMeta) -> String {
    let mut s = format!("\t<game>\n\t\t{}\n", element("path", &format!("./{rel}")));
    for (tag, value) in meta.fields() {
        if let Some(v) = value {
            s.push_str(&format!("\t\t{}\n", element(tag, v)));
        }
    }
    s.push_str("\t</game>\n");
    s
}

/// Rewrites one existing `<game>`: our fields are replaced in place (or
/// appended if missing); every other child is copied as is. A field we have no
/// value for keeps whatever is there.
fn rewrite(start_tag: &str, inner: &str, children: &[Node], meta: &GameMeta) -> String {
    let fields = meta.fields();
    let mut done = [false; 7];
    let mut s = format!("\t{start_tag}\n");
    for child in children {
        let pos = child
            .name
            .as_deref()
            .and_then(|n| fields.iter().position(|(tag, _)| *tag == n));
        let line = match pos {
            Some(i) if !done[i] && fields[i].1.is_some() => {
                done[i] = true;
                element(fields[i].0, fields[i].1.unwrap_or_default())
            }
            // A duplicate of a field we already wrote: drop it.
            Some(i) if done[i] => continue,
            _ => inner[child.raw.clone()].to_string(),
        };
        s.push_str(&format!("\t\t{line}\n"));
    }
    for (i, (tag, value)) in fields.iter().enumerate() {
        if let (false, Some(v)) = (done[i], value) {
            s.push_str(&format!("\t\t{}\n", element(tag, v)));
        }
    }
    s.push_str("\t</game>\n");
    s
}

/// The `<path>` of a game, unescaped and without the leading `./`.
fn game_path(inner: &str, children: &[Node]) -> Result<Option<String>> {
    let Some(p) = children.iter().find(|c| c.name.as_deref() == Some("path")) else {
        return Ok(None);
    };
    let text = unescape(inner[p.inner.clone()].trim()).context("bad <path>")?;
    Ok(text.strip_prefix("./").map(str::to_string))
}

/// One top-level node of a fragment: an element (with its name) or a comment.
#[derive(Debug)]
struct Node {
    name: Option<String>,
    /// The whole node.
    raw: Range<usize>,
    /// Between the start and end tags (empty for `<x/>` and comments).
    inner: Range<usize>,
}

/// Splits an XML fragment into its top-level nodes, checking it is well formed.
/// Text between top-level nodes must be whitespace.
fn nodes(xml: &str) -> Result<Vec<Node>> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut open: Option<(String, usize, usize)> = None; // name, raw start, inner start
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
            Event::Comment(_) if depth == 0 => out.push(Node {
                name: None,
                raw: before..after,
                inner: after..after,
            }),
            Event::Text(t) if depth == 0 && !t.trim().is_empty() => {
                bail!("unexpected text at byte {before}")
            }
            Event::GeneralRef(_) | Event::CData(_) if depth == 0 => {
                bail!("unexpected text at byte {before}")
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
