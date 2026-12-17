//! Who is calling, and which chats of the other app exist.
//!
//! Identity never comes from text an agent supplies:
//! - Claude: every Claude Code session starts its own MCP processes, which inherit
//!   `CLAUDE_CODE_SESSION_ID` and `CLAUDE_CODE_MESSAGING_SOCKET` from that session.
//!   After `/clear` (or switching conversation) the same Claude process serves a new conversation
//!   but its MCP processes keep the old variables. Claude's own per-process record,
//!   `~/.claude/sessions/<claude pid>.json`, names the conversation the process serves now; the
//!   bridge follows that record and never guesses from transcripts.
//! - Codex: one app server hosts every thread and shares one MCP process, so identity comes from the
//!   `_meta.threadId` the host attaches to each `tools/call`. No `threadId`, no service.
use crate::util::{clean_text, codex_home, home, project_root};
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    Claude,
    Codex,
}

impl Client {
    pub fn as_str(self) -> &'static str {
        match self {
            Client::Claude => "claude",
            Client::Codex => "codex",
        }
    }
    pub fn other(self) -> Client {
        match self {
            Client::Claude => Client::Codex,
            Client::Codex => Client::Claude,
        }
    }
    pub fn parse(s: &str) -> Result<Client> {
        match s {
            "claude" => Ok(Client::Claude),
            "codex" => Ok(Client::Codex),
            _ => bail!("unknown client {s:?} (claude|codex)"),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Client::Claude => "Claude",
            Client::Codex => "Codex",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Caller {
    pub client: Client,
    pub session: String,
    pub cwd: String,
    pub project: String,
    pub title: String,
    /// Claude only: the session's inbox socket.
    pub socket: Option<String>,
    /// Claude only: the Claude Code process that started this bridge process.
    pub host_pid: Option<u32>,
    /// Claude only: the conversation this process served before the host switched it (`/clear`).
    pub previous: Option<String>,
    /// Claude only: whether Claude's own session record confirms the conversation.
    pub host_check: HostCheck,
    /// Claude only: the record confirmed this process's conversation at least once. From then on an
    /// unreadable record means the bridge can't tell who is calling, so it withholds pair content.
    pub verified: bool,
}

impl Caller {
    /// True when this Claude process could confirm its conversation before but can't now.
    pub fn identity_lost(&self) -> bool {
        self.verified && self.host_check == HostCheck::Unknown
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCheck {
    /// Claude's record for this process names the same conversation.
    Same,
    /// Claude's record names another conversation: the chat was cleared or switched.
    Changed(String),
    /// No usable record (file missing, unreadable, or for another process or socket).
    Unknown,
}

/// The conversation Claude's own record says process `host_pid` serves, with its inbox socket.
fn claude_host_record(host_pid: u32) -> Option<(String, Option<String>)> {
    let path = home().join(format!(".claude/sessions/{host_pid}.json"));
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    if v.get("pid").and_then(Value::as_u64) != Some(host_pid as u64) {
        return None;
    }
    let session = v.get("sessionId").and_then(Value::as_str)?.to_string();
    let socket = v.get("messagingSocketPath").and_then(Value::as_str).map(str::to_string);
    Some((session, socket))
}

/// Compare a session with what Claude's record for `host_pid` says now. A record whose socket differs
/// from the one the session registered is ignored: it can't be this process's record.
pub fn claude_host_check(host_pid: u32, session: &str, socket: Option<&str>) -> HostCheck {
    match claude_host_record(host_pid) {
        Some((_, Some(rs))) if socket.is_some_and(|s| s != rs) => HostCheck::Unknown,
        Some((s, _)) if s == session => HostCheck::Same,
        Some((s, _)) => HostCheck::Changed(s),
        None => HostCheck::Unknown,
    }
}

/// For delivery, discovery and status: is a registered Claude session confirmed as the conversation
/// its process serves? Some(false) when Claude's record names another conversation, or when a record
/// that confirmed it before can't be read now. None for hosts that never wrote a usable record.
pub fn claude_session_current(conn: &Connection, session: &str) -> Option<bool> {
    let row = conn.query_row("SELECT host_pid, socket, host_verified FROM sessions WHERE client='claude' AND session=?1", params![session], |r| {
        Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?))
    });
    let (host, socket, verified) = match row {
        Ok(r) => r,
        Err(rusqlite::Error::QueryReturnedNoRows) => return None,
        // The database can't say: treat the chat as not confirmed.
        Err(_) => return Some(false),
    };
    match claude_host_check(host? as u32, session, socket.as_deref()) {
        HostCheck::Same => Some(true),
        HostCheck::Changed(_) => Some(false),
        HostCheck::Unknown if verified == 1 => Some(false),
        HostCheck::Unknown => None,
    }
}

/// Identity of the Claude session that started this process.
pub fn claude_self() -> Result<Caller> {
    let session = std::env::var("CLAUDE_CODE_SESSION_ID")
        .map_err(|_| anyhow!("CLAUDE_CODE_SESSION_ID is not set: this server must be started by a Claude Code session"))?;
    let socket = std::env::var("CLAUDE_CODE_MESSAGING_SOCKET").ok();
    let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
    let host_pid = std::os::unix::process::parent_id();
    let mut me = Caller {
        project: project_root(&cwd),
        title: claude_title(&session).unwrap_or_default(),
        client: Client::Claude,
        session,
        cwd,
        socket,
        host_pid: Some(host_pid),
        previous: None,
        host_check: HostCheck::Unknown,
        verified: false,
    };
    refresh_claude(&mut me);
    Ok(me)
}

/// Follow Claude's own record if the host switched this process to another conversation.
/// Returns true when the identity changed.
pub fn refresh_claude(me: &mut Caller) -> bool {
    let Some(host) = me.host_pid else { return false };
    let check = claude_host_check(host, &me.session, me.socket.as_deref());
    if let HostCheck::Changed(new) = &check {
        me.previous = Some(std::mem::replace(&mut me.session, new.clone()));
        me.title = claude_title(new).unwrap_or_default();
        me.host_check = HostCheck::Same;
        me.verified = true;
        return true;
    }
    if check == HostCheck::Same {
        me.verified = true;
    }
    me.host_check = check;
    false
}

/// A bridge process restarted by the same Claude process keeps what an earlier one learned: if the
/// record confirmed this conversation under this host before, an unreadable record now still means
/// the caller can't be told apart. A different host process starts unconfirmed.
pub fn restore_verified(conn: &Connection, me: &mut Caller) -> Result<()> {
    if me.verified {
        return Ok(());
    }
    let row: Option<(Option<i64>, i64)> = conn
        .query_row("SELECT host_pid, host_verified FROM sessions WHERE client='claude' AND session=?1", params![me.session], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((Some(host), 1)) = row
        && me.host_pid.map(i64::from) == Some(host)
    {
        me.verified = true;
    }
    Ok(())
}

/// Identity of the Codex thread behind one `tools/call`, from the host's `_meta`.
pub fn codex_caller(meta: Option<&Value>) -> Result<Caller> {
    let thread = meta
        .and_then(|m| m.get("threadId").or_else(|| m.get("thread_id")))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Codex did not attach a threadId to this call, so the caller can't be verified; refusing"))?
        .to_string();
    let t = codex_thread(&thread)?.ok_or_else(|| anyhow!("Codex thread {thread} not found in Codex's state database"))?;
    Ok(Caller {
        client: Client::Codex,
        project: project_root(&t.cwd),
        title: t.title,
        cwd: t.cwd,
        session: thread,
        socket: None,
        host_pid: None,
        previous: None,
        host_check: HostCheck::Unknown,
        verified: false,
    })
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub client: Client,
    pub session: String,
    pub title: String,
    pub cwd: String,
    pub project: String,
    pub updated: i64,
    pub reachable: bool,
    /// The full title, for matching a search; `title` is what is shown.
    pub search: String,
}

// ---------- Codex ----------

pub fn codex_state_db() -> Option<PathBuf> {
    let dir = codex_home();
    let mut best: Option<(u32, PathBuf)> = None;
    for e in std::fs::read_dir(&dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(n) = name.strip_prefix("state_").and_then(|r| r.strip_suffix(".sqlite")) {
            if let Ok(v) = n.parse::<u32>() {
                if best.as_ref().is_none_or(|(b, _)| v > *b) {
                    best = Some((v, e.path()));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

fn codex_db() -> Result<Connection> {
    let p = codex_state_db().ok_or_else(|| anyhow!("Codex state database not found in {}", codex_home().display()))?;
    let c = Connection::open_with_flags(&p, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    c.busy_timeout(std::time::Duration::from_secs(3))?;
    Ok(c)
}

pub struct CodexThread {
    pub cwd: String,
    pub title: String,
}

pub fn codex_thread(id: &str) -> Result<Option<CodexThread>> {
    let c = codex_db()?;
    Ok(c.query_row(
        "SELECT cwd, COALESCE(NULLIF(name,''), title) FROM threads WHERE id=?1 AND archived=0",
        params![id],
        |r| Ok(CodexThread { cwd: r.get(0)?, title: clean_text(&r.get::<_, String>(1)?, 120) }),
    )
    .optional()?)
}

/// Codex chats the user can see: not archived, not sub-agents or reviewers.
pub fn codex_candidates() -> Result<Vec<Candidate>> {
    let c = codex_db()?;
    let mut st = c.prepare(
        "SELECT id, cwd, COALESCE(NULLIF(name,''), title), updated_at FROM threads
         WHERE archived=0 AND source NOT LIKE '%subagent%' AND source NOT LIKE '{%'
         ORDER BY updated_at DESC LIMIT 300",
    )?;
    let rows = st.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, cwd, title, updated) = row?;
        out.push(Candidate { client: Client::Codex, project: project_root(&cwd), session: id, title: clean_text(&title, 120), search: title, cwd, updated, reachable: true });
    }
    Ok(out)
}

// ---------- Claude ----------

/// Title of a Claude Code session, from the `custom-title` / `ai-title` records of its transcript.
/// Only title records are parsed; message text is never read into the bridge.
fn claude_title_raw(session: &str) -> Option<String> {
    let projects = home().join(".claude/projects");
    let file = std::fs::read_dir(&projects)
        .ok()?
        .flatten()
        .map(|d| d.path().join(format!("{session}.jsonl")))
        .find(|p| p.exists())?;
    let mut f = std::fs::File::open(&file).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(2 * 1024 * 1024);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut title = None;
    for line in text.lines() {
        // Cheap prefilter on the record type, then parse; only title records are kept.
        if !(line.contains("custom-title") || line.contains("ai-title")) {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if !matches!(v.get("type").and_then(Value::as_str), Some("custom-title" | "ai-title")) {
                continue;
            }
            for k in ["customTitle", "aiTitle", "title"] {
                if let Some(t) = v.get(k).and_then(Value::as_str) {
                    title = Some(t.to_string());
                }
            }
        }
    }
    title
}

/// The title as the bridge shows it: one line, at most 120 characters.
pub fn claude_title(session: &str) -> Option<String> {
    claude_title_raw(session).map(|t| clean_text(&t, 120))
}

pub fn socket_alive(path: &str) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Claude sessions that have started the bridge (every session does, once installed).
pub fn claude_candidates(conn: &Connection) -> Result<Vec<Candidate>> {
    let mut st = conn.prepare(
        "SELECT session, cwd, project, title, socket, seen_at FROM sessions WHERE client='claude' ORDER BY seen_at DESC LIMIT 300",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (session, cwd, project, stored_title, socket, seen) = row?;
        let search = claude_title_raw(&session).unwrap_or(stored_title);
        let title = clean_text(&search, 120);
        // A live socket belongs to the Claude process; the conversation is reachable only while
        // Claude's record still names it (not after /clear, until it is resumed).
        let reachable = socket.as_deref().is_some_and(socket_alive) && claude_session_current(conn, &session) != Some(false);
        out.push(Candidate { client: Client::Claude, session, title, search, cwd, project, updated: seen, reachable });
    }
    Ok(out)
}

pub fn register(conn: &Connection, c: &Caller) -> Result<()> {
    conn.execute(
        "INSERT INTO sessions(client,session,project,cwd,title,socket,pid,seen_at,bridge_version,host_pid,host_verified) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(client,session) DO UPDATE SET project=?3, cwd=?4, title=CASE WHEN ?5<>'' THEN ?5 ELSE title END,
           socket=COALESCE(?6,socket), pid=?7, seen_at=?8, bridge_version=?9, host_pid=COALESCE(?10,host_pid),
           host_verified=CASE WHEN host_pid IS ?10 THEN MAX(host_verified,?11) ELSE ?11 END",
        params![
            c.client.as_str(),
            c.session,
            c.project,
            c.cwd,
            c.title,
            c.socket,
            std::process::id(),
            crate::util::now(),
            env!("CARGO_PKG_VERSION"),
            c.host_pid,
            c.verified as i64
        ],
    )?;
    Ok(())
}

pub fn claude_socket(conn: &Connection, session: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT socket FROM sessions WHERE client='claude' AND session=?1", params![session], |r| r.get(0))
        .optional()?
        .flatten())
}

/// Case-insensitive match of every query word against the title (and folder name).
pub fn matches(c: &Candidate, query: &str) -> bool {
    let hay = format!("{} {}", c.search, c.cwd.rsplit('/').next().unwrap_or("")).to_lowercase();
    query.split_whitespace().all(|w| hay.contains(&w.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude(host: u32, verified: bool) -> Caller {
        Caller {
            client: Client::Claude,
            session: "c-test".into(),
            cwd: "/x".into(),
            project: "/x".into(),
            title: String::new(),
            socket: None,
            host_pid: Some(host),
            previous: None,
            host_check: HostCheck::Unknown,
            verified,
        }
    }

    /// A confirmation belongs to the Claude process that made it: another host starts unconfirmed.
    #[test]
    fn verification_is_per_host() {
        let dir = std::env::temp_dir().join(format!("ab-verify-{}", std::process::id()));
        let conn = crate::db::open_at(&dir).unwrap();
        let flag = |c: &Connection| c.query_row("SELECT host_verified FROM sessions WHERE session='c-test'", [], |r| r.get::<_, i64>(0)).unwrap();
        register(&conn, &claude(100, true)).unwrap();
        assert_eq!(flag(&conn), 1);
        register(&conn, &claude(100, false)).unwrap();
        assert_eq!(flag(&conn), 1, "the same host keeps it");
        let mut same = claude(100, false);
        restore_verified(&conn, &mut same).unwrap();
        assert!(same.verified);
        let mut other = claude(200, false);
        restore_verified(&conn, &mut other).unwrap();
        assert!(!other.verified, "another host doesn't inherit it");
        register(&conn, &other).unwrap();
        assert_eq!(flag(&conn), 0, "and registering it resets the flag");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
