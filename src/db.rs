//! The one private SQLite file every bridge process shares. No message bodies ever reach `events`.
use crate::util::{data_dir, now};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

pub const PAIR_HOURS: i64 = 6;
pub const CODE_SECS: i64 = 600;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
  client TEXT NOT NULL, session TEXT NOT NULL, project TEXT NOT NULL, cwd TEXT NOT NULL,
  title TEXT NOT NULL DEFAULT '', socket TEXT, pid INTEGER, seen_at INTEGER NOT NULL,
  PRIMARY KEY (client, session));
CREATE TABLE IF NOT EXISTS pairs (
  id TEXT PRIMARY KEY,
  a_client TEXT NOT NULL, a_session TEXT NOT NULL, a_project TEXT NOT NULL,
  b_client TEXT NOT NULL, b_session TEXT NOT NULL, b_project TEXT NOT NULL,
  mode TEXT NOT NULL, state TEXT NOT NULL, created_at INTEGER NOT NULL, deadline INTEGER NOT NULL,
  ended_at INTEGER, a_progress TEXT, a_progress_at INTEGER, b_progress TEXT, b_progress_at INTEGER);
CREATE TABLE IF NOT EXISTS codes (
  code TEXT PRIMARY KEY, client TEXT NOT NULL, session TEXT NOT NULL, project TEXT NOT NULL,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, used INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS discussions (
  id TEXT PRIMARY KEY, pair_id TEXT NOT NULL, opened_by TEXT NOT NULL, trigger TEXT NOT NULL,
  topic TEXT NOT NULL, state TEXT NOT NULL, created_at INTEGER NOT NULL, closed_at INTEGER);
CREATE TABLE IF NOT EXISTS messages (
  id TEXT PRIMARY KEY, pair_id TEXT NOT NULL, discussion_id TEXT,
  from_client TEXT NOT NULL, from_session TEXT NOT NULL, to_client TEXT NOT NULL, to_session TEXT NOT NULL,
  kind TEXT NOT NULL, trigger TEXT, reply_to TEXT, body TEXT, body_len INTEGER NOT NULL,
  state TEXT NOT NULL, created_at INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
  next_attempt_at INTEGER, lease_owner TEXT, lease_until INTEGER,
  notified_at INTEGER, received_at INTEGER, acked_at INTEGER);
CREATE INDEX IF NOT EXISTS messages_to ON messages(to_client, to_session, state);
CREATE INDEX IF NOT EXISTS messages_due ON messages(state, next_attempt_at);
CREATE TABLE IF NOT EXISTS events (at INTEGER NOT NULL, pair_id TEXT, kind TEXT NOT NULL, detail TEXT NOT NULL);
"#;

pub fn db_path() -> PathBuf {
    data_dir().join("bridge.sqlite")
}

pub fn stop_dir() -> PathBuf {
    data_dir().join("stop")
}

pub fn open() -> Result<Connection> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let path = db_path();
    let conn = Connection::open(&path).with_context(|| format!("open {}", path.display()))?;
    for p in [path.clone(), path.with_extension("sqlite-wal"), path.with_extension("sqlite-shm")] {
        if p.exists() {
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
    }
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

pub fn event(conn: &Connection, pair: Option<&str>, kind: &str, detail: &str) {
    let _ = conn.execute(
        "INSERT INTO events(at,pair_id,kind,detail) VALUES (?1,?2,?3,?4)",
        params![now(), pair, kind, detail],
    );
}

/// A pair id as the bridge makes it: `p-` and eight lowercase hex digits.
pub fn valid_pair_id(id: &str) -> bool {
    id.len() == 10 && id.starts_with("p-") && id[2..].bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Emergency-stop flags live as files next to the database, so a stop works even when the
/// database is locked by a suspended writer. `ALL` stops every pair; `<pair-id>` stops one.
pub fn stop_flag(pair: &str) -> bool {
    let d = stop_dir();
    // Only a well-formed id is ever joined to the stop folder.
    d.join("ALL").exists() || (valid_pair_id(pair) && d.join(pair).exists())
}

pub fn stop_all_active() -> bool {
    stop_dir().join("ALL").exists()
}

/// Enforce expiry and stops, then purge content that may no longer be released.
/// Runs at process start, before every tool call and before every delivery attempt.
pub fn sweep(conn: &Connection) -> Result<()> {
    let t = now();
    let tx = conn.unchecked_transaction()?;
    let expired = tx.execute(
        "UPDATE pairs SET state='expired', ended_at=?1 WHERE state IN ('active','paused') AND deadline<=?1",
        params![t],
    )?;
    if expired > 0 {
        tx.execute("INSERT INTO events(at,pair_id,kind,detail) VALUES (?1,NULL,'expired',?2)", params![t, expired.to_string()])?;
    }
    // File-based stops become durable database state as soon as the database is reachable.
    let live: Vec<String> = {
        let mut st = tx.prepare("SELECT id FROM pairs WHERE state IN ('active','paused')")?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    for id in live.iter().filter(|id| stop_flag(id)) {
        tx.execute("UPDATE pairs SET state='revoked', ended_at=?1 WHERE id=?2", params![t, id])?;
        tx.execute("INSERT INTO events(at,pair_id,kind,detail) VALUES (?1,?2,'revoked','stop flag')", params![t, id])?;
    }
    tx.execute(
        "UPDATE messages SET body=NULL, state='purged', lease_owner=NULL, lease_until=NULL
         WHERE body IS NOT NULL AND pair_id IN (SELECT id FROM pairs WHERE state IN ('expired','revoked','disconnected'))",
        [],
    )?;
    tx.execute(
        "UPDATE pairs SET a_progress=NULL, b_progress=NULL WHERE state IN ('expired','revoked','disconnected') AND (a_progress IS NOT NULL OR b_progress IS NOT NULL)",
        [],
    )?;
    tx.execute("DELETE FROM codes WHERE expires_at<=?1 OR used=1", params![t])?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Pair {
    pub id: String,
    pub a_client: String,
    pub a_session: String,
    pub a_project: String,
    pub b_client: String,
    pub b_session: String,
    pub b_project: String,
    pub mode: String,
    pub state: String,
    pub created_at: i64,
    pub deadline: i64,
    pub a_progress: Option<String>,
    pub a_progress_at: Option<i64>,
    pub b_progress: Option<String>,
    pub b_progress_at: Option<i64>,
}

impl Pair {
    /// Which side ("a" / "b") the given session is on, if it belongs to this pair.
    pub fn side(&self, client: &str, session: &str) -> Option<&'static str> {
        if self.a_client == client && self.a_session == session {
            Some("a")
        } else if self.b_client == client && self.b_session == session {
            Some("b")
        } else {
            None
        }
    }
    pub fn other(&self, side: &str) -> (&str, &str) {
        if side == "a" { (&self.b_client, &self.b_session) } else { (&self.a_client, &self.a_session) }
    }
}

const PAIR_COLS: &str = "id,a_client,a_session,a_project,b_client,b_session,b_project,mode,state,created_at,deadline,a_progress,a_progress_at,b_progress,b_progress_at";

fn row_pair(r: &rusqlite::Row) -> rusqlite::Result<Pair> {
    Ok(Pair {
        id: r.get(0)?,
        a_client: r.get(1)?,
        a_session: r.get(2)?,
        a_project: r.get(3)?,
        b_client: r.get(4)?,
        b_session: r.get(5)?,
        b_project: r.get(6)?,
        mode: r.get(7)?,
        state: r.get(8)?,
        created_at: r.get(9)?,
        deadline: r.get(10)?,
        a_progress: r.get(11)?,
        a_progress_at: r.get(12)?,
        b_progress: r.get(13)?,
        b_progress_at: r.get(14)?,
    })
}

pub fn get_pair(conn: &Connection, id: &str) -> Result<Option<Pair>> {
    Ok(conn
        .query_row(&format!("SELECT {PAIR_COLS} FROM pairs WHERE id=?1"), params![id], row_pair)
        .optional()?)
}

pub fn pairs_of(conn: &Connection, client: &str, session: &str, live_only: bool) -> Result<Vec<Pair>> {
    let filter = if live_only { "AND state IN ('active','paused')" } else { "" };
    let sql = format!(
        "SELECT {PAIR_COLS} FROM pairs WHERE ((a_client=?1 AND a_session=?2) OR (b_client=?1 AND b_session=?2)) {filter} ORDER BY created_at DESC LIMIT 50"
    );
    let mut st = conn.prepare(&sql)?;
    let v = st.query_map(params![client, session], row_pair)?.collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

pub fn all_pairs(conn: &Connection, live_only: bool) -> Result<Vec<Pair>> {
    let filter = if live_only { "WHERE state IN ('active','paused')" } else { "" };
    let mut st = conn.prepare(&format!("SELECT {PAIR_COLS} FROM pairs {filter} ORDER BY created_at DESC LIMIT 100"))?;
    let v = st.query_map([], row_pair)?.collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}
