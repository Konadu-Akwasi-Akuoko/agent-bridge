//! The one private SQLite file every bridge process shares. No message bodies ever reach `events`.
use crate::util::{data_dir, now};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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
CREATE TABLE IF NOT EXISTS procs (pid INTEGER PRIMARY KEY, client TEXT NOT NULL, level INTEGER NOT NULL, version TEXT NOT NULL, started_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS seen (what TEXT PRIMARY KEY, at INTEGER NOT NULL);
"#;

/// Columns added after v0.3.0. Added in place, so a database from an older bridge keeps every pair,
/// message and stop; the column default never changes an existing pair's mode.
const COLUMNS: &[(&str, &str, &str)] = &[
    ("pairs", "lead", "TEXT"),
    ("pairs", "rev", "INTEGER NOT NULL DEFAULT 1"),
    ("pairs", "mode_set_at", "INTEGER"),
    ("pairs", "a_files", "TEXT"),
    ("pairs", "a_files_at", "INTEGER"),
    ("pairs", "b_files", "TEXT"),
    ("pairs", "b_files_at", "INTEGER"),
    ("messages", "asks_for_changes", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "rev", "INTEGER NOT NULL DEFAULT 0"),
    ("sessions", "bridge_version", "TEXT"),
    ("sessions", "host_pid", "INTEGER"),
    ("sessions", "host_verified", "INTEGER NOT NULL DEFAULT 0"),
    ("codes", "mode", "TEXT"),
    ("codes", "lead", "TEXT"),
];
pub const SCHEMA_VERSION: i64 = 4;

/// What this bridge process understands. 2: modes, revisions and file lists. Processes from before
/// it (v0.3.0 and older) never write a row in `procs`, so they count as level 1.
pub const PROTOCOL_LEVEL: i64 = 2;

pub fn db_path() -> PathBuf {
    data_dir().join("bridge.sqlite")
}

pub fn stop_dir() -> PathBuf {
    data_dir().join("stop")
}

/// A file that marks the data folder as the bridge's, so `uninstall --purge` never deletes from a
/// folder it didn't make. Its first line names the format.
pub const MARKER: &str = ".agent-bridge";
const MARKER_TEXT: &str = "agent-bridge-data 1\nThis folder belongs to agent-bridge. `agent-bridge uninstall --purge` deletes only its own files here.\n";

/// The first line of the markers v0.4.0 wrote, before the format line existed.
const LEGACY_MARKER_LINE: &str = "This folder belongs to agent-bridge. `agent-bridge uninstall --purge` deletes only its own files here.";

/// Whether a marker's text is one the bridge writes.
pub fn marker_text_ok(text: &str) -> bool {
    matches!(text.lines().next(), Some("agent-bridge-data 1") | Some(LEGACY_MARKER_LINE))
}

/// SQLite `application_id` of a bridge database ("ABRG").
pub const APP_ID: i64 = 0x4142_5247;

pub fn open() -> Result<Connection> {
    open_at(&data_dir())
}

fn my_uid() -> u32 {
    // SAFETY: getuid has no preconditions and can't fail.
    unsafe { libc::getuid() }
}

/// The marker in `dir`: Ok(true) when it is a regular file of this user with the right first line,
/// Ok(false) when there is none, and an error when something else sits under its name (a link, a
/// folder, another user's file, other content): that is never taken as the bridge's.
pub fn marker_valid(dir: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let path = dir.join(MARKER);
    let m = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    if !m.file_type().is_file() || m.uid() != my_uid() || m.len() > 4096 {
        bail!("{} isn't agent-bridge's marker (a link, a folder, or another user's file)", path.display());
    }
    let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    if !marker_text_ok(&text) {
        bail!("{} isn't agent-bridge's marker (unexpected content)", path.display());
    }
    Ok(true)
}

/// Write the marker in one step: written in full under a temporary name of its own (created
/// exclusively, so no other file is ever overwritten or removed), then linked into place.
fn write_marker(dir: &Path) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = dir.join(format!("{MARKER}.tmp-{}-{nanos:x}", std::process::id()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).with_context(|| format!("write {}", tmp.display()))?;
    let written = f.write_all(MARKER_TEXT.as_bytes()).and_then(|_| f.sync_all()).and_then(|_| std::fs::hard_link(&tmp, dir.join(MARKER)));
    let _ = std::fs::remove_file(&tmp); // the file this call created, and only it
    match written {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && marker_valid(dir)? => Ok(()),
        Err(e) => Err(e).with_context(|| format!("write {}", dir.join(MARKER).display())),
    }
}

/// Whether an open database is the bridge's: its application id, or for a database made before the
/// id was set (v0.4.0 and older), the bridge's own tables and columns.
pub fn is_bridge_conn(conn: &Connection) -> bool {
    let id: i64 = conn.query_row("PRAGMA application_id", [], |r| r.get(0)).unwrap_or(-1);
    if id == APP_ID {
        return true;
    }
    if id != 0 {
        return false;
    }
    let has = |table: &str, cols: &[&str]| {
        cols.iter().all(|c| {
            conn.query_row(&format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name=?1"), params![c], |r| r.get::<_, i64>(0))
                .is_ok_and(|n| n == 1)
        })
    };
    has("pairs", &["a_client", "a_session", "b_client", "b_session", "deadline"])
        && has("messages", &["to_client", "to_session", "body_len"])
        && has("sessions", &["client", "session", "socket"])
}

/// Whether a file is a bridge database, read without changing anything: the file must be a plain
/// file (never a followed link), and it is opened immutable, which creates no journal or WAL files.
/// Only when that finds nothing and the database's WAL files already exist is it read through them,
/// which then creates nothing either. (The folder's path is resolved first, because SQLite's
/// no-follow mode refuses a link anywhere in the path, such as /var -> /private/var.)
pub fn is_bridge_db(path: &Path) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { return false };
    let Ok(real) = std::fs::canonicalize(parent).map(|p| p.join(name)) else { return false };
    let plain = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file());
    if !plain(&real) {
        return false;
    }
    let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_URI;
    let uri = |extra: &str| {
        let mut u = String::from("file:");
        for b in real.as_os_str().as_encoded_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => u.push(*b as char),
                _ => u.push_str(&format!("%{b:02X}")),
            }
        }
        u + extra
    };
    let side = |ext: &str| real.with_file_name(format!("{}-{ext}", name.to_string_lossy()));
    let wal_has_data = std::fs::symlink_metadata(side("wal")).is_ok_and(|m| m.len() > 0);
    if !wal_has_data {
        return Connection::open_with_flags(uri("?immutable=1"), ro).is_ok_and(|c| is_bridge_conn(&c));
    }
    // Committed changes may still be in the WAL, where the main file alone would show an older
    // state: read through it (which needs its -shm file, so nothing is created), or refuse.
    plain(&side("wal")) && plain(&side("shm")) && Connection::open_with_flags(uri("?mode=ro"), ro).is_ok_and(|c| is_bridge_conn(&c))
}

/// A lock on an open folder (flock), held until it is dropped.
struct DirLock {
    _fd: std::os::fd::OwnedFd,
}

impl DirLock {
    fn exclusive(dir: &Path) -> Result<DirLock> {
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: valid C string; the result is checked before use.
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).with_context(|| format!("open {}", dir.display()));
        }
        let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        // SAFETY: an open descriptor. Waits for another process that is setting up the folder.
        if unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error()).with_context(|| format!("lock {}", dir.display()));
        }
        Ok(DirLock { _fd: fd })
    }
}

/// Make sure `dir` is the bridge's before anything in it changes: a folder it creates, an empty
/// folder, or one holding a bridge database from before markers. Anything else is refused untouched.
/// Processes that start at once take turns on a lock on the folder, so none sees another's
/// half-made marker.
pub fn claim_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
            }
            match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                // Made now, or by another bridge process a moment ago: either way, check it as it is.
                Ok(()) => claim_dir(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => claim_dir(dir),
                Err(e) => Err(e).with_context(|| format!("create {}", dir.display())),
            }
        }
        Err(e) => Err(e).with_context(|| format!("read {}", dir.display())),
        Ok(m) if m.file_type().is_symlink() => bail!("{} is a symbolic link; point AGENT_BRIDGE_HOME at the real folder", dir.display()),
        Ok(m) if !m.is_dir() => bail!("{} is not a folder", dir.display()),
        Ok(m) if m.uid() != my_uid() => bail!("{} belongs to another user", dir.display()),
        Ok(_) => {
            if marker_valid(dir)? {
                return Ok(());
            }
            let _lock = DirLock::exclusive(dir)?;
            if marker_valid(dir)? {
                return Ok(()); // another process finished it while this one waited
            }
            let empty = std::fs::read_dir(dir)?.next().is_none();
            if empty || is_bridge_db(&dir.join("bridge.sqlite")) {
                write_marker(dir)
            } else {
                bail!(
                    "{} isn't agent-bridge's data folder: it has other files, no .agent-bridge marker and no bridge database. Nothing in it was changed. Use a new or empty folder.",
                    dir.display()
                )
            }
        }
    }
}

/// Hold a shared lock on the data folder itself for the rest of this process. Purge takes it
/// exclusively, so it never runs beside a bridge process, and none starts while it runs. The lock is
/// on the folder, not a file in it, so purge never has to delete it. Waits up to 5 s while a purge
/// holds it.
fn hold_life_lock(dir: &Path) -> Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    static HELD: std::sync::Mutex<Vec<(PathBuf, OwnedFd)>> = std::sync::Mutex::new(Vec::new());
    let mut held = HELD.lock().unwrap();
    if held.iter().any(|(d, _)| d == dir) {
        return Ok(());
    }
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: valid C string; the result is checked before use.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("open {}", dir.display()));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let start = std::time::Instant::now();
    // SAFETY: an open descriptor.
    while unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        if start.elapsed() > Duration::from_secs(5) {
            bail!("agent-bridge uninstall --purge is deleting {} right now; start the chat again afterwards", dir.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // A purge that finished while this waited may have removed the folder's files: check again.
    if !marker_valid(dir)? {
        bail!("{} was purged while this process started; start the chat again", dir.display());
    }
    held.push((dir.to_path_buf(), fd));
    Ok(())
}

/// Run a setup step again while SQLite reports the database busy or locked, for up to 5 s.
fn busy_retry(mut f: impl FnMut() -> rusqlite::Result<()>) -> Result<()> {
    let start = std::time::Instant::now();
    loop {
        match f() {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) && start.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            r => return Ok(r?),
        }
    }
}

/// Open (creating if needed) the bridge database in `dir`.
pub fn open_at(dir: &Path) -> Result<Connection> {
    claim_dir(dir)?;
    // SQLite's no-follow mode refuses a link anywhere in the path, so the folder is resolved first;
    // a link in place of the database file itself is then refused.
    let path = std::fs::canonicalize(dir).with_context(|| format!("resolve {}", dir.display()))?.join("bridge.sqlite");
    // An existing database is identified before it is opened for writing: nothing about a database
    // that isn't the bridge's is changed. An existing empty file is a database never written to.
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        Ok(m) if !m.file_type().is_file() => bail!("{} must be a plain file, not a link or folder; nothing was changed", path.display()),
        Ok(m) if m.len() == 0 => {}
        Ok(_) if is_bridge_db(&path) => {}
        Ok(_) => bail!("{} is not an agent-bridge database; nothing was changed", path.display()),
    }
    hold_life_lock(dir)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&path, flags).with_context(|| format!("open {} (it must be a plain file, not a link)", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    // Checked again on the open connection, in case the file changed since.
    let tables: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table'", [], |r| r.get(0))?;
    let id: i64 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    if (tables > 0 || id != 0) && !is_bridge_conn(&conn) {
        bail!("{} is not an agent-bridge database; nothing was changed", path.display());
    }
    // A new database is stamped as the bridge's before anything else is written to it.
    if id == 0 {
        busy_retry(|| conn.pragma_update(None, "application_id", APP_ID))?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    // Switching to WAL can report "locked" at once, without the busy timeout, while another process
    // is setting up the same new database: retried for a few seconds.
    busy_retry(|| conn.pragma_update(None, "journal_mode", "WAL"))?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    for p in [path.clone(), path.with_extension("sqlite-wal"), path.with_extension("sqlite-shm")] {
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
    }
    migrate(&conn)?;
    Ok(conn)
}

/// Create or upgrade the schema inside one write transaction. Bridge processes that start at the same
/// moment queue on the lock (busy timeout), and each re-reads the schema after taking it, so a column
/// is added once and a half-upgraded database is never seen.
fn migrate(conn: &Connection) -> Result<()> {
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v >= SCHEMA_VERSION {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let r = (|| -> Result<()> {
        // Read again under the lock: another process may have upgraded it meanwhile, possibly to a
        // newer schema. Upgrades only add tables and columns, so a newer one is kept as it is.
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v >= SCHEMA_VERSION {
            return Ok(());
        }
        conn.execute_batch(SCHEMA)?;
        for (table, col, decl) in COLUMNS {
            let has: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name=?1"),
                params![col],
                |r| r.get(0),
            )?;
            if has == 0 {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"))?;
            }
        }
        conn.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION}"))?;
        Ok(())
    })();
    match r {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e.context("upgrading the bridge database"));
        }
    }
    Ok(())
}

/// Record this bridge process, so a peer can tell whether the process serving a chat is up to date.
/// `started_at` lets a later check tell this process from another one that reuses its pid.
pub fn register_proc(conn: &Connection, client: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO procs(pid,client,level,version,started_at) VALUES (?1,?2,?3,?4,?5)",
        params![std::process::id(), client, PROTOCOL_LEVEL, env!("CARGO_PKG_VERSION"), now()],
    )?;
    Ok(())
}

pub fn unregister_proc(conn: &Connection) {
    let _ = conn.execute("DELETE FROM procs WHERE pid=?1", params![std::process::id()]);
}

/// Running processes among `pids`, with their start time (seconds since the epoch) and command line.
/// None when `ps` can't be run or prints a line it can't parse: the caller then can't tell.
fn proc_info(pids: &[i64]) -> Option<Vec<(i64, i64, String)>> {
    if pids.is_empty() {
        return Some(Vec::new());
    }
    // This process is always asked for too: if `ps` doesn't list it, the listing can't be trusted.
    // A pid it doesn't list otherwise has exited.
    let me = std::process::id() as i64;
    let list = pids.iter().chain(std::iter::once(&me)).map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    let out = std::process::Command::new("/bin/ps").args(["-o", "pid=,etime=,command=", "-p", &list]).output().ok()?;
    let t = now();
    let rows: Vec<(i64, i64, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut it = l.split_whitespace();
            let pid: i64 = it.next()?.parse().ok()?;
            let age = parse_etime(it.next()?)?;
            Some((pid, t - age, it.collect::<Vec<_>>().join(" ")))
        })
        .collect::<Option<_>>()?;
    if !rows.iter().any(|r| r.0 == me) {
        return None;
    }
    Some(rows.into_iter().filter(|r| r.0 != me).collect())
}

/// Whether a command line is a bridge MCP server for `client` (`--client codex` or `--client=codex`).
fn serves_client(cmd: &str, client: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let joined = format!("--client={client}");
    cmd.contains("agent-bridge")
        && words.contains(&"mcp")
        && (words.contains(&joined.as_str()) || words.windows(2).any(|w| w[0] == "--client" && w[1] == client))
}

/// `ps` elapsed time, `[[dd-]hh:]mm:ss`, in seconds.
fn parse_etime(e: &str) -> Option<i64> {
    let (days, rest) = match e.split_once('-') {
        Some((d, r)) => (d.parse::<i64>().ok()?, r),
        None => (0, e),
    };
    let parts: Vec<i64> = rest.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let secs = match parts.as_slice() {
        [m, s] => m * 60 + s,
        [h, m, s] => h * 3600 + m * 60 + s,
        _ => return None,
    };
    Some(days * 86400 + secs)
}

/// Whether a running bridge process with this pid and start time registered as up to date. A pid
/// reused by another process doesn't match: its start time differs from the registered one.
fn proc_is_current(conn: &Connection, pid: i64, started: i64) -> Result<bool> {
    let row: Option<(i64, i64)> =
        conn.query_row("SELECT level, started_at FROM procs WHERE pid=?1", params![pid], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    Ok(matches!(row, Some((level, at)) if level >= PROTOCOL_LEVEL && (at - started).abs() <= 10))
}

/// Whether a chat may be served by a running bridge process that predates modes.
/// - Claude: each conversation has its own bridge process, recorded with the session.
/// - Codex: the app runs a few bridge processes for all its threads, and a thread can be served by
///   one that never called the bridge yet. So every running Codex bridge process that has this
///   database open must be up to date (`lsof`, scoped to this data folder).
///
/// When the processes can't be listed (`lsof` or `ps` fails, or prints something unexpected), the
/// answer is "old": a new pair then starts in discussion, the safe side.
pub fn endpoint_is_old(conn: &Connection, client: &str, session: &str) -> Result<bool> {
    let me = std::process::id() as i64;
    // The process the chat registered with, if any, is always checked.
    let mut pids: Vec<i64> = conn
        .query_row("SELECT pid FROM sessions WHERE client=?1 AND session=?2", params![client, session], |r| r.get::<_, Option<i64>>(0))
        .optional()?
        .flatten()
        .into_iter()
        .collect();
    if client == "codex" {
        let out = match std::process::Command::new("/usr/sbin/lsof").args(["-t", "--"]).arg(db_path()).output() {
            Ok(o) if o.status.success() => o,
            _ => return Ok(true),
        };
        let listed: Option<Vec<i64>> = String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).map(|l| l.trim().parse().ok()).collect();
        // This process holds the database, so a working listing always includes it.
        match listed {
            Some(l) if l.contains(&me) => pids.extend(l),
            _ => return Ok(true),
        }
    }
    pids.sort_unstable();
    pids.dedup();
    let Some(running) = proc_info(&pids.into_iter().filter(|p| *p != me).collect::<Vec<_>>()) else {
        return Ok(true);
    };
    for (pid, started, cmd) in running {
        if serves_client(&cmd, client) && !proc_is_current(conn, pid, started)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Record an event that belongs to a state change: inside the caller's transaction, so a failed
/// insert undoes the change.
pub fn event_tx(conn: &Connection, pair: Option<&str>, kind: &str, detail: &str) -> Result<()> {
    conn.execute("INSERT INTO events(at,pair_id,kind,detail) VALUES (?1,?2,?3,?4)", params![now(), pair, kind, detail])?;
    Ok(())
}

/// Processes other than this one that have the database file open (`lsof`). An error when `lsof`
/// can't tell.
pub fn db_holders(path: &Path) -> Result<Vec<i64>> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(Vec::new());
    }
    let out = std::process::Command::new("/usr/sbin/lsof").args(["-t", "--"]).arg(path).output().context("run lsof")?;
    let me = std::process::id() as i64;
    let pids: Vec<i64> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().parse().ok()).filter(|p| *p != me).collect();
    // lsof exits 1 with no output when nothing has the file open.
    if !out.status.success() && pids.is_empty() && !out.stderr.is_empty() {
        bail!("lsof failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(pids)
}

/// Note that something was observed now (for `doctor`): a Codex call carrying its threadId, a Claude
/// session start, a confirmed Claude session record. Best effort, one row per kind.
pub fn mark_seen(conn: &Connection, what: &str) {
    let _ = conn.execute("INSERT INTO seen(what,at) VALUES (?1,?2) ON CONFLICT(what) DO UPDATE SET at=?2", params![what, now()]);
}

pub fn seen_at(conn: &Connection, what: &str) -> Result<Option<i64>> {
    Ok(conn.query_row("SELECT at FROM seen WHERE what=?1", params![what], |r| r.get(0)).optional()?)
}

/// Best-effort diagnostic event: never fails the operation it describes.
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
        "UPDATE pairs SET a_progress=NULL, b_progress=NULL, a_files=NULL, b_files=NULL WHERE state IN ('expired','revoked','disconnected')
         AND (a_progress IS NOT NULL OR b_progress IS NOT NULL OR a_files IS NOT NULL OR b_files IS NOT NULL)",
        [],
    )?;
    tx.execute("DELETE FROM codes WHERE expires_at<=?1 OR used=1", params![t])?;
    tx.commit()?;
    Ok(())
}

/// Delete a just-ended pair's queued content, progress notes and file lists, in the caller's transaction.
pub fn purge_pair(conn: &Connection, pair: &str) -> Result<()> {
    conn.execute(
        "UPDATE messages SET body=NULL, state='purged', lease_owner=NULL, lease_until=NULL WHERE body IS NOT NULL AND pair_id=?1",
        params![pair],
    )?;
    conn.execute("UPDATE pairs SET a_progress=NULL, b_progress=NULL, a_files=NULL, b_files=NULL WHERE id=?1", params![pair])?;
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
    pub lead: Option<String>,
    pub rev: i64,
    pub a_files: Option<String>,
    pub a_files_at: Option<i64>,
    pub b_files: Option<String>,
    pub b_files_at: Option<i64>,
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
    pub fn client_of(&self, side: &str) -> &str {
        if side == "a" { &self.a_client } else { &self.b_client }
    }
    /// A side's file list and when it was set.
    pub fn files(&self, side: &str) -> (Vec<String>, Option<i64>) {
        let (f, at) = if side == "a" { (&self.a_files, self.a_files_at) } else { (&self.b_files, self.b_files_at) };
        (f.as_deref().and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default(), at)
    }
}

const PAIR_COLS: &str = "id,a_client,a_session,a_project,b_client,b_session,b_project,mode,state,created_at,deadline,a_progress,a_progress_at,b_progress,b_progress_at,lead,rev,a_files,a_files_at,b_files,b_files_at";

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
        lead: r.get(15)?,
        rev: r.get(16)?,
        a_files: r.get(17)?,
        a_files_at: r.get(18)?,
        b_files: r.get(19)?,
        b_files_at: r.get(20)?,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_listing() {
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        let mut gone = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        gone.wait().unwrap();
        let rows = proc_info(&[child.id() as i64, gone.id() as i64]).expect("ps works");
        assert_eq!(rows.len(), 1, "the exited pid is left out: {rows:?}");
        assert!(rows[0].2.contains("sleep") && (now() - rows[0].1) < 10);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn bridge_command_lines() {
        assert!(serves_client("/Users/x/.local/bin/agent-bridge mcp --client codex", "codex"));
        assert!(serves_client("/Users/x/.local/bin/agent-bridge mcp --client=codex", "codex"));
        assert!(serves_client("/Volumes/My Disk/agent-bridge mcp --client claude", "claude"));
        assert!(!serves_client("/Users/x/.local/bin/agent-bridge mcp --client claude", "codex"));
        assert!(!serves_client("/Users/x/.local/bin/agent-bridge status", "codex"));
        assert!(!serves_client("/usr/bin/vim agent-bridge-notes mcp --client codexx", "codex"));
    }

    #[test]
    fn elapsed_times() {
        assert_eq!(parse_etime("00:05"), Some(5));
        assert_eq!(parse_etime("12:34"), Some(754));
        assert_eq!(parse_etime("01:00:00"), Some(3600));
        assert_eq!(parse_etime("2-03:00:01"), Some(2 * 86400 + 3 * 3600 + 1));
        assert_eq!(parse_etime("bad"), None);
    }
}
