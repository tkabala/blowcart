//! The SQLite state database: the single source of truth for which local file
//! belongs to which RomM game.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};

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
}

pub struct State {
    conn: Connection,
}

/// Schema migrations, DDL only. Entry `i` takes the database from
/// `user_version == i` to `i + 1`. Never edit an entry once released.
const MIGRATIONS: &[&str] = &["CREATE TABLE IF NOT EXISTS games (
         rom_id INTEGER PRIMARY KEY,
         system TEXT NOT NULL,
         rel_path TEXT NOT NULL,
         sha1 TEXT,
         size INTEGER NOT NULL,
         status TEXT NOT NULL,
         pinned INTEGER NOT NULL DEFAULT 0,
         last_played INTEGER,
         UNIQUE(system, rel_path)
     )"];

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

const COLUMNS: &str = "rom_id, system, rel_path, sha1, size, status, pinned, last_played";

impl State {
    pub fn open(path: &Path) -> Result<State> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut conn =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        migrate(&mut conn, MIGRATIONS)?;
        Ok(State { conn })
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
}

fn upsert_on(conn: &Connection, row: &GameRow) -> Result<()> {
    conn.execute(
        "INSERT INTO games (rom_id, system, rel_path, sha1, size, status, pinned, last_played)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(rom_id) DO UPDATE SET
             system = excluded.system, rel_path = excluded.rel_path, sha1 = excluded.sha1,
             size = excluded.size, status = excluded.status, pinned = excluded.pinned,
             last_played = excluded.last_played",
        params![
            row.rom_id as i64,
            row.system,
            row.rel_path,
            row.sha1,
            row.size as i64,
            row.status.as_str(),
            row.pinned,
            row.last_played,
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
    };
    Ok(Status::parse(&status).map(|status| GameRow { status, ..row }))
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
    fn opens_m1_database() {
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
}
