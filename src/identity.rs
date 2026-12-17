//! Who is calling, and which chats of the other app exist.
//!
//! Identity never comes from text an agent supplies:
//! - Claude: every Claude Code session starts its own MCP processes, which inherit
//!   `CLAUDE_CODE_SESSION_ID` and `CLAUDE_CODE_MESSAGING_SOCKET` from that session.
//! - Codex: one app server hosts every thread and shares one MCP process, so identity comes from the
//!   `_meta.threadId` the host attaches to each `tools/call`. No `threadId`, no service.
use crate::util::{codex_home, home, project_root};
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
}

/// Identity of the Claude session that started this process.
pub fn claude_self() -> Result<Caller> {
    let session = std::env::var("CLAUDE_CODE_SESSION_ID")
        .map_err(|_| anyhow!("CLAUDE_CODE_SESSION_ID is not set: this server must be started by a Claude Code session"))?;
    let socket = std::env::var("CLAUDE_CODE_MESSAGING_SOCKET").ok();
    let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
    Ok(Caller {
        project: project_root(&cwd),
        title: claude_title(&session).unwrap_or_default(),
        client: Client::Claude,
        session,
        cwd,
        socket,
    })
}

/// Identity of the Codex thread behind one `tools/call`, from the host's `_meta`.
pub fn codex_caller(meta: Option<&Value>) -> Result<Caller> {
    let thread = meta
        .and_then(|m| m.get("threadId").or_else(|| m.get("thread_id")))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Codex did not attach a threadId to this call, so the caller can't be verified; refusing"))?
        .to_string();
    let t = codex_thread(&thread)?.ok_or_else(|| anyhow!("Codex thread {thread} not found in Codex's state database"))?;
    Ok(Caller { client: Client::Codex, project: project_root(&t.cwd), title: t.title, cwd: t.cwd, session: thread, socket: None })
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
}

// ---------- Codex ----------

fn codex_state_db() -> Option<PathBuf> {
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
        |r| Ok(CodexThread { cwd: r.get(0)?, title: r.get(1)? }),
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
        out.push(Candidate { client: Client::Codex, project: project_root(&cwd), session: id, title, cwd, updated, reachable: true });
    }
    Ok(out)
}

// ---------- Claude ----------

/// Title of a Claude Code session, from the `custom-title` / `ai-title` records of its transcript.
/// Only title records are parsed; message text is never read into the bridge.
pub fn claude_title(session: &str) -> Option<String> {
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
        let title = claude_title(&session).unwrap_or(stored_title);
        let reachable = socket.as_deref().is_some_and(socket_alive);
        out.push(Candidate { client: Client::Claude, session, title, cwd, project, updated: seen, reachable });
    }
    Ok(out)
}

pub fn register(conn: &Connection, c: &Caller) -> Result<()> {
    conn.execute(
        "INSERT INTO sessions(client,session,project,cwd,title,socket,pid,seen_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(client,session) DO UPDATE SET project=?3, cwd=?4, title=CASE WHEN ?5<>'' THEN ?5 ELSE title END,
           socket=COALESCE(?6,socket), pid=?7, seen_at=?8",
        params![c.client.as_str(), c.session, c.project, c.cwd, c.title, c.socket, std::process::id(), crate::util::now()],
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
    let hay = format!("{} {}", c.title, c.cwd.rsplit('/').next().unwrap_or("")).to_lowercase();
    query.split_whitespace().all(|w| hay.contains(&w.to_lowercase()))
}
