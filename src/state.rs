//! The SQLite state database: the single source of truth for which local file
//! belongs to which RomM game.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Status {
    /// A placeholder; the game is not downloaded.
    Remote,
    Downloading,
    /// Downloaded by us.
    Local,
    /// The user's own file with the same name; never touched.
    LinkedLocal,
    /// Downloaded, but gone from RomM.
    Orphaned,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Remote => "remote",
            Status::Downloading => "downloading",
            Status::Local => "local",
            Status::LinkedLocal => "linked-local",
            Status::Orphaned => "orphaned",
        }
    }

    pub fn parse(s: &str) -> Result<Status> {
        Ok(match s {
            "remote" => Status::Remote,
            "downloading" => Status::Downloading,
            "local" => Status::Local,
            "linked-local" => Status::LinkedLocal,
            "orphaned" => Status::Orphaned,
            other => bail!("unknown status {other:?}"),
        })
    }
}

/// How a game is laid out on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    /// One file in the system folder.
    #[default]
    File,
    /// One file in a subfolder of the system folder.
    Nested,
    /// A zip, unpacked on download.
    Unpack,
    /// A `Name.m3u/` folder holding several files.
    M3uDir,
}

impl Layout {
    pub fn as_str(self) -> &'static str {
        match self {
            Layout::File => "file",
            Layout::Nested => "nested",
            Layout::Unpack => "unpack",
            Layout::M3uDir => "m3u-dir",
        }
    }

    pub fn parse(s: &str) -> Result<Layout> {
        Ok(match s {
            "file" => Layout::File,
            "nested" => Layout::Nested,
            "unpack" => Layout::Unpack,
            "m3u-dir" => Layout::M3uDir,
            other => bail!("unknown layout {other:?}"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameRow {
    pub rom_id: u64,
    pub system: String,
    /// Relative to the system directory, e.g. `Chrono Trigger (USA).sfc`.
    pub rel_path: String,
    pub sha1: Option<String>,
    pub size: u64,
    pub status: Status,
    pub pinned: bool,
    pub last_played: Option<i64>,
    pub layout: Layout,
    /// Unix seconds of the download; orders never-played games for eviction.
    pub local_since: Option<i64>,
}

/// A finished play session waiting to be sent to RomM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSession {
    pub id: i64,
    pub rom_id: u64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub last_error: Option<String>,
}

pub struct State {
    conn: Connection,
    dir: PathBuf,
}

/// Schema migrations, DDL only. Entry `i` takes the database from
/// `user_version == i` to `i + 1`. Never edit an entry once released.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS games (
         rom_id INTEGER PRIMARY KEY,
         system TEXT NOT NULL,
         rel_path TEXT NOT NULL,
         sha1 TEXT,
         size INTEGER NOT NULL,
         status TEXT NOT NULL,
         pinned INTEGER NOT NULL DEFAULT 0,
         last_played INTEGER,
         UNIQUE(system, rel_path)
     )",
    "ALTER TABLE games ADD COLUMN layout TEXT NOT NULL DEFAULT 'file';
     ALTER TABLE games ADD COLUMN local_since INTEGER;",
    "CREATE TABLE play_sessions (
         id INTEGER PRIMARY KEY AUTOINCREMENT,
         rom_id INTEGER NOT NULL,
         start_ms INTEGER NOT NULL,
         end_ms INTEGER NOT NULL,
         last_error TEXT
     )",
];

pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// Applies the migrations a database hasn't seen yet, in one transaction.
fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    let current: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let target = migrations.len() as u32;
    if current > target {
        bail!(
            "the state database is from a newer version of {} (schema {current}, this build knows {target})",
            crate::APP
        );
    }
    if current == target {
        return Ok(());
    }
    let tx = conn.transaction()?;
    for sql in &migrations[current as usize..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", target)?;
    tx.commit()?;
    Ok(())
}

const COLUMNS: &str =
    "rom_id, system, rel_path, sha1, size, status, pinned, last_played, layout, local_since";

impl State {
    pub fn open(path: &Path) -> Result<State> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut conn =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        migrate(&mut conn, MIGRATIONS)?;
        Ok(State {
            conn,
            dir: path.parent().unwrap_or(Path::new("")).to_path_buf(),
        })
    }

    /// Opens an existing database read-only: no migrations, no waiting on a
    /// writer. Errors when the file is missing or not at the current schema.
    pub fn open_readonly(path: &Path) -> Result<State> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(Duration::ZERO)?;
        let v: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if v != SCHEMA_VERSION {
            bail!("state schema is {v}, expected {SCHEMA_VERSION}");
        }
        Ok(State {
            conn,
            dir: path.parent().unwrap_or(Path::new("")).to_path_buf(),
        })
    }

    /// Caps how long a write waits for another writer.
    pub fn set_busy_timeout(&self, d: Duration) -> Result<()> {
        self.conn.busy_timeout(d)?;
        Ok(())
    }

    /// `<db dir>/manifests/<rom_id>.json`
    pub fn manifest_path(&self, rom_id: u64) -> PathBuf {
        self.dir.join("manifests").join(format!("{rom_id}.json"))
    }

    pub fn set_local(&mut self, rom_id: u64, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET status = 'local', local_since = ?2 WHERE rom_id = ?1",
            params![rom_id as i64, now],
        )?;
        Ok(())
    }

    pub fn set_remote(&mut self, rom_id: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET status = 'remote', local_since = NULL WHERE rom_id = ?1",
            params![rom_id as i64],
        )?;
        Ok(())
    }

    pub fn set_pinned(&mut self, rom_id: u64, pinned: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET pinned = ?2 WHERE rom_id = ?1",
            params![rom_id as i64, pinned],
        )?;
        Ok(())
    }

    pub fn upsert(&mut self, row: &GameRow) -> Result<()> {
        upsert_on(&self.conn, row)
    }

    /// Upserts every row in one transaction: all of them or none.
    pub fn upsert_all(&mut self, rows: &[GameRow]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for row in rows {
            upsert_on(&tx, row)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes the `gone` rows, then upserts `rows`, in one transaction: all
    /// of it or none.
    pub fn replace_all(&mut self, gone: &[u64], rows: &[GameRow]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for id in gone {
            tx.execute("DELETE FROM games WHERE rom_id = ?1", params![*id as i64])?;
        }
        for row in rows {
            upsert_on(&tx, row)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn by_rom_id(&self, id: u64) -> Result<Option<GameRow>> {
        let sql = format!("SELECT {COLUMNS} FROM games WHERE rom_id = ?1");
        self.conn
            .query_row(&sql, params![id as i64], from_row)
            .optional()?
            .transpose()
    }

    pub fn by_path(&self, system: &str, rel_path: &str) -> Result<Option<GameRow>> {
        let sql = format!("SELECT {COLUMNS} FROM games WHERE system = ?1 AND rel_path = ?2");
        self.conn
            .query_row(&sql, params![system, rel_path], from_row)
            .optional()?
            .transpose()
    }

    pub fn all(&self) -> Result<Vec<GameRow>> {
        let sql = format!("SELECT {COLUMNS} FROM games ORDER BY system, rel_path");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], from_row)?;
        rows.map(|r| r?).collect()
    }

    pub fn remove(&mut self, rom_id: u64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM games WHERE rom_id = ?1",
            params![rom_id as i64],
        )?;
        Ok(())
    }

    pub fn set_status(&mut self, rom_id: u64, status: Status) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET status = ?2 WHERE rom_id = ?1",
            params![rom_id as i64, status.as_str()],
        )?;
        Ok(())
    }

    pub fn set_last_played(&mut self, rom_id: u64, unix_secs: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET last_played = ?2 WHERE rom_id = ?1",
            params![rom_id as i64, unix_secs],
        )?;
        Ok(())
    }

    pub fn set_rom_id(&mut self, old: u64, new: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET rom_id = ?2 WHERE rom_id = ?1",
            params![old as i64, new as i64],
        )?;
        Ok(())
    }

    /// Queues a finished play session. It has no foreign key to `games`: a
    /// session outlives the game's row.
    pub fn queue_session(&mut self, rom_id: u64, start_ms: i64, end_ms: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO play_sessions (rom_id, start_ms, end_ms) VALUES (?1, ?2, ?3)",
            params![rom_id as i64, start_ms, end_ms],
        )?;
        Ok(())
    }

    /// Queued sessions, oldest first.
    pub fn pending_sessions(&self) -> Result<Vec<PendingSession>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, rom_id, start_ms, end_ms, last_error FROM play_sessions ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PendingSession {
                id: r.get(0)?,
                rom_id: r.get::<_, i64>(1)? as u64,
                start_ms: r.get(2)?,
                end_ms: r.get(3)?,
                last_error: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Deletes a session RomM has accepted.
    pub fn session_sent(&mut self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM play_sessions WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Keeps a session queued and records why sending it failed.
    pub fn session_failed(&mut self, id: i64, error: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE play_sessions SET last_error = ?2 WHERE id = ?1",
            params![id, error],
        )?;
        Ok(())
    }
}

fn upsert_on(conn: &Connection, row: &GameRow) -> Result<()> {
    conn.execute(
        "INSERT INTO games (rom_id, system, rel_path, sha1, size, status, pinned, last_played, layout, local_since)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(rom_id) DO UPDATE SET
             system = excluded.system, rel_path = excluded.rel_path, sha1 = excluded.sha1,
             size = excluded.size, status = excluded.status, pinned = excluded.pinned,
             last_played = excluded.last_played, layout = excluded.layout,
             local_since = excluded.local_since",
        params![
            row.rom_id as i64,
            row.system,
            row.rel_path,
            row.sha1,
            row.size as i64,
            row.status.as_str(),
            row.pinned,
            row.last_played,
            row.layout.as_str(),
            row.local_since,
        ],
    )
    .with_context(|| {
        format!(
            "saving rom {} ({}/{})",
            row.rom_id, row.system, row.rel_path
        )
    })?;
    Ok(())
}

/// Maps one row. The outer `Result` is SQLite's; the inner one is ours (a bad status).
fn from_row(r: &Row<'_>) -> rusqlite::Result<Result<GameRow>> {
    let status: String = r.get(5)?;
    let row = GameRow {
        rom_id: r.get::<_, i64>(0)? as u64,
        system: r.get(1)?,
        rel_path: r.get(2)?,
        sha1: r.get(3)?,
        size: r.get::<_, i64>(4)? as u64,
        status: Status::Remote,
        pinned: r.get(6)?,
        last_played: r.get(7)?,
        layout: Layout::File,
        local_since: r.get(9)?,
    };
    let layout: String = r.get(8)?;
    Ok(Status::parse(&status).and_then(|status| {
        Ok(GameRow {
            status,
            layout: Layout::parse(&layout)?,
            ..row
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u64, rel: &str) -> GameRow {
        GameRow {
            rom_id: id,
            system: "snes".into(),
            rel_path: rel.into(),
            sha1: Some("aa".into()),
            size: 10,
            status: Status::Remote,
            pinned: false,
            last_played: None,
            layout: Layout::File,
            local_since: None,
        }
    }

    #[test]
    fn upsert_then_get() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert(&row(1, "A.sfc")).unwrap();
        let updated = GameRow {
            status: Status::LinkedLocal,
            pinned: true,
            last_played: Some(5),
            ..row(1, "A.sfc")
        };
        st.upsert(&updated).unwrap();

        assert_eq!(st.by_rom_id(1).unwrap(), Some(updated.clone()));
        assert_eq!(st.by_path("snes", "A.sfc").unwrap(), Some(updated));
        assert_eq!(st.by_rom_id(2).unwrap(), None);
        assert_eq!(st.all().unwrap().len(), 1);
    }

    #[test]
    fn unique_path_per_system() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert(&row(1, "A.sfc")).unwrap();
        assert!(st.upsert(&row(2, "A.sfc")).is_err());
        assert_eq!(st.by_path("snes", "A.sfc").unwrap().unwrap().rom_id, 1);
    }

    #[test]
    fn reopen_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/state.db");
        {
            let mut st = State::open(&path).unwrap();
            st.upsert(&row(1, "A.sfc")).unwrap();
        }
        let st = State::open(&path).unwrap();
        assert_eq!(st.by_rom_id(1).unwrap(), Some(row(1, "A.sfc")));
    }

    #[test]
    fn set_rom_id_relinks() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert(&row(1, "A.sfc")).unwrap();
        st.set_rom_id(1, 9).unwrap();
        assert_eq!(st.by_rom_id(1).unwrap(), None);
        assert_eq!(st.by_rom_id(9).unwrap().unwrap().rel_path, "A.sfc");
    }

    #[test]
    fn remove_deletes_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert(&row(1, "A.sfc")).unwrap();
        st.remove(1).unwrap();
        assert!(st.all().unwrap().is_empty());
    }

    #[test]
    fn upsert_all_is_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert(&row(1, "A.sfc")).unwrap();
        // Row 3 collides with row 1's path, so row 2 must not be saved either.
        assert!(st.upsert_all(&[row(2, "B.sfc"), row(3, "A.sfc")]).is_err());
        assert_eq!(st.by_rom_id(2).unwrap(), None);
    }

    #[test]
    fn replace_all_is_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert_all(&[row(1, "A.sfc"), row(2, "B.sfc")]).unwrap();
        // Row 3 clashes with row 2's path: nothing may change, not even the removal.
        assert!(st.replace_all(&[1], &[row(3, "B.sfc")]).is_err());
        assert!(st.by_rom_id(1).unwrap().is_some());
        st.replace_all(&[1], &[row(3, "C.sfc")]).unwrap();
        assert!(st.by_rom_id(1).unwrap().is_none());
        assert!(st.by_rom_id(3).unwrap().is_some());
    }

    fn m1_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch("PRAGMA user_version = 1").unwrap();
        conn.execute(
            "INSERT INTO games (rom_id, system, rel_path, sha1, size, status) VALUES (1, 'snes', 'A.sfc', 'aa', 10, 'remote')",
            [],
        )
        .unwrap();
    }

    fn version(path: &Path) -> u32 {
        Connection::open(path)
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn opens_m1_database_as_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        m1_db(&path);
        let st = State::open(&path).unwrap();
        assert_eq!(st.by_rom_id(1).unwrap(), Some(row(1, "A.sfc")));
        drop(st);
        assert_eq!(version(&path), SCHEMA_VERSION);
    }

    #[test]
    fn refuses_newer_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version = 99")
            .unwrap();
        let err = State::open(&path).err().unwrap();
        assert!(
            err.to_string().contains("newer version of blowcart"),
            "{err}"
        );
    }

    #[test]
    fn migrations_run_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        m1_db(&path);
        let mut conn = Connection::open(&path).unwrap();
        let ms = [MIGRATIONS[0], "ALTER TABLE games ADD COLUMN x INTEGER"];
        migrate(&mut conn, &ms).unwrap();
        migrate(&mut conn, &ms).unwrap();
        let v: u32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
        conn.execute("UPDATE games SET x = 5", []).unwrap();
    }

    #[test]
    fn set_status_and_last_played() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert(&row(1, "A.sfc")).unwrap();
        st.set_status(1, Status::Local).unwrap();
        assert_eq!(
            st.by_rom_id(1).unwrap(),
            Some(GameRow {
                status: Status::Local,
                ..row(1, "A.sfc")
            })
        );
        st.set_last_played(1, 42).unwrap();
        assert_eq!(
            st.by_rom_id(1).unwrap(),
            Some(GameRow {
                status: Status::Local,
                last_played: Some(42),
                ..row(1, "A.sfc")
            })
        );
    }

    #[test]
    fn opens_m2_database_as_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        m1_db(&path);
        let st = State::open(&path).unwrap();
        let r = st.by_rom_id(1).unwrap().unwrap();
        assert_eq!(r.layout, Layout::File);
        assert_eq!(r.local_since, None);
        drop(st);
        assert_eq!(version(&path), SCHEMA_VERSION);
    }

    #[test]
    fn queue_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.queue_session(7, 1_000, 61_000).unwrap();
        st.queue_session(8, 2_000, 92_000).unwrap();
        let p = st.pending_sessions().unwrap();
        assert_eq!(p.len(), 2);
        assert!(p[0].id < p[1].id);
        assert_eq!(
            (p[0].rom_id, p[0].start_ms, p[0].end_ms, &p[0].last_error),
            (7, 1_000, 61_000, &None)
        );
        assert_eq!(
            (p[1].rom_id, p[1].start_ms, p[1].end_ms),
            (8, 2_000, 92_000)
        );
        assert_eq!(p[1].last_error, None);
    }

    #[test]
    fn sent_removes_failed_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.queue_session(1, 0, 10_000).unwrap();
        st.queue_session(2, 0, 20_000).unwrap();
        let p = st.pending_sessions().unwrap();
        let (a, b) = (p[0].id, p[1].id);
        st.session_sent(a).unwrap();
        st.session_failed(b, "rom not found").unwrap();
        let p = st.pending_sessions().unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].id, b);
        assert_eq!(p[0].last_error.as_deref(), Some("rom not found"));
    }

    #[test]
    fn migrates_m4_db_to_v3() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        m1_db(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[1]).unwrap();
            conn.execute_batch("PRAGMA user_version = 2").unwrap();
        }
        assert_eq!(version(&path), 2);
        let mut st = State::open(&path).unwrap();
        assert_eq!(SCHEMA_VERSION, 3);
        assert_eq!(st.by_rom_id(1).unwrap(), Some(row(1, "A.sfc")));
        st.queue_session(1, 0, 1).unwrap();
        drop(st);
        assert_eq!(version(&path), 3);
    }

    #[test]
    fn open_readonly_refuses_old_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        m1_db(&path);
        assert!(State::open_readonly(&path).is_err());
        assert_eq!(version(&path), 1);
        assert!(State::open_readonly(&dir.path().join("none.db")).is_err());
    }

    #[test]
    fn open_readonly_reads_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        State::open(&path)
            .unwrap()
            .upsert(&row(1, "A.sfc"))
            .unwrap();
        let mut ro = State::open_readonly(&path).unwrap();
        assert_eq!(ro.by_rom_id(1).unwrap(), Some(row(1, "A.sfc")));
        assert!(ro.set_last_played(1, 1).is_err());
    }

    #[test]
    fn set_local_then_remote() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        st.upsert(&row(1, "A.sfc")).unwrap();
        st.set_local(1, 42).unwrap();
        let r = st.by_rom_id(1).unwrap().unwrap();
        assert_eq!((r.status, r.local_since), (Status::Local, Some(42)));
        st.set_remote(1).unwrap();
        let r = st.by_rom_id(1).unwrap().unwrap();
        assert_eq!((r.status, r.local_since), (Status::Remote, None));
        st.set_pinned(1, true).unwrap();
        assert!(st.by_rom_id(1).unwrap().unwrap().pinned);
        assert_eq!(
            st.manifest_path(5),
            dir.path().join("manifests").join("5.json")
        );
    }

    #[test]
    fn layout_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State::open(&dir.path().join("state.db")).unwrap();
        for (i, l) in [Layout::File, Layout::Nested, Layout::Unpack, Layout::M3uDir]
            .into_iter()
            .enumerate()
        {
            let r = GameRow {
                layout: l,
                ..row(i as u64 + 1, &format!("{i}.sfc"))
            };
            st.upsert(&r).unwrap();
            assert_eq!(st.by_rom_id(r.rom_id).unwrap(), Some(r));
            assert_eq!(Layout::parse(l.as_str()).unwrap(), l);
        }
        assert!(Layout::parse("x").is_err());
    }
}
