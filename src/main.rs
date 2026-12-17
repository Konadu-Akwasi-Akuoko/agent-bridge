//! agent-bridge: connect a chosen Claude Code chat with a chosen Codex chat on this Mac.
mod db;
mod deliver;
mod identity;
mod mcp;
mod secrets;
mod tools;
mod util;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Parser)]
#[command(name = "agent-bridge", version, about = "Connect a chosen Claude Code chat with a chosen Codex chat on this Mac")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the MCP server (started by Claude Code or Codex, not by hand).
    Mcp {
        #[arg(long)]
        client: String,
    },
    /// Show every pair (no message content).
    Status,
    /// Emergency stop: block all delivery now (or only PAIR). Works with both apps frozen.
    Stop {
        /// Stop only this pair (default: every pair).
        pair: Option<String>,
        /// Remove the stop-everything flag so new pairs can be made again.
        #[arg(long)]
        clear: bool,
    },
    /// Check the installation and both apps' integration points (PASS, FAIL, NOT OBSERVED).
    Doctor {
        /// Also require both apps to have been seen in the last 24 hours.
        #[arg(long)]
        live: bool,
    },
    /// Copy this binary to ~/.local/bin and register it with Claude Code and Codex (user scope).
    Install,
    /// Remove the registrations and the installed binary.
    Uninstall {
        /// Also delete the bridge's private data folder.
        #[arg(long)]
        purge: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::Mcp { client } => identity::Client::parse(&client).and_then(mcp::serve),
        Cmd::Status => status(),
        Cmd::Stop { pair, clear } => stop(pair, clear),
        Cmd::Doctor { live } => doctor(live),
        Cmd::Install => install(),
        Cmd::Uninstall { purge } => uninstall(purge),
    };
    if let Err(e) = r {
        eprintln!("agent-bridge: {e:#}");
        std::process::exit(1);
    }
}

fn status() -> Result<()> {
    let conn = db::open()?;
    db::sweep(&conn)?;
    if db::stop_all_active() {
        println!("EMERGENCY STOP active: no delivery, no new pairs. Clear with `agent-bridge stop --clear`.");
    }
    let pairs = db::all_pairs(&conn, false)?;
    let recent: Vec<_> = pairs.iter().filter(|p| matches!(p.state.as_str(), "active" | "paused") || p.created_at > util::now() - 86400).collect();
    if recent.is_empty() {
        println!("No pairs in the last 24 hours.");
    }
    for p in recent {
        print!("{}", tools::describe_pair(&conn, p, None)?);
        println!("  Claude {} <-> Codex {}", side_session(p, "claude"), side_session(p, "codex"));
    }
    Ok(())
}

fn side_session(p: &db::Pair, client: &str) -> String {
    if p.a_client == client { p.a_session.clone() } else { p.b_session.clone() }
}

/// Write a stop flag. Creates it exclusively, never follows a symlink, and treats an existing
/// regular flag as already written (stopping twice is fine).
fn write_flag(path: &Path) -> Result<bool> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = path.parent().unwrap();
    match std::fs::symlink_metadata(dir) {
        Ok(m) if !m.is_dir() => bail!("{} is not a plain folder; refusing to write there", dir.display()),
        Ok(_) => {}
        Err(_) => std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?,
    }
    let opened = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc_o_nofollow())
        .open(path);
    match opened {
        Ok(mut f) => {
            f.write_all(util::now().to_string().as_bytes())?;
            f.sync_all()?;
            std::fs::File::open(dir)?.sync_all()?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let m = std::fs::symlink_metadata(path)?;
            if !m.file_type().is_file() {
                bail!("{} exists and is not a regular file; refusing to use it", path.display());
            }
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

/// O_NOFOLLOW on macOS (0x100); std has no portable constant and the bridge adds no libc crate.
fn libc_o_nofollow() -> i32 {
    0x0100
}

fn stop(pair: Option<String>, clear: bool) -> Result<()> {
    let dir = db::stop_dir();
    if let Some(p) = pair.as_deref()
        && !db::valid_pair_id(p)
    {
        bail!("{p:?} is not a pair id (they look like p-1a2b3c4d; `agent-bridge status` lists them). Nothing was changed. Run `agent-bridge stop` with no id to stop every pair.");
    }
    if clear && pair.is_some() {
        bail!("--clear lifts only the stop-everything flag; a stopped pair stays ended");
    }
    if clear {
        // Make every stopped pair durably revoked before lifting the flag.
        let conn = db::open()?;
        db::sweep(&conn)?;
        let all = dir.join("ALL");
        if all.exists() {
            std::fs::remove_file(&all)?;
        }
        println!("Stop flag cleared. Stopped pairs stay ended; new pairs can be made.");
        return Ok(());
    }
    let flag = dir.join(pair.as_deref().unwrap_or("ALL"));
    // 1. The flag file blocks every delivery and release at once, even if the database is locked.
    let fresh = write_flag(&flag).context("writing the stop flag")?;
    let what = pair.as_deref().map(|p| format!("pair {p}")).unwrap_or_else(|| "every pair".into());
    println!(
        "Stop flag {} for {what}: no bridge process delivers or releases anything for it from now on.",
        if fresh { "written" } else { "already in place" }
    );
    // 2. Record it in the database and purge queued content, if the database answers in time.
    match db::open().and_then(|c| db::sweep(&c).map(|_| c)) {
        Ok(conn) => {
            if let Some(p) = pair.as_deref() {
                let state: Option<String> = conn.query_row("SELECT state FROM pairs WHERE id=?1", [p], |r| r.get(0)).ok();
                match state.as_deref() {
                    Some(s) => println!("Confirmed: pair {p} is {s} in the database; its queued content is deleted."),
                    None => {
                        if fresh {
                            std::fs::remove_file(&flag)?;
                        }
                        bail!("no pair {p} is known, so nothing was stopped (flag removed). `agent-bridge status` lists the pairs.");
                    }
                }
            } else {
                let n: i64 = conn.query_row("SELECT COUNT(*) FROM pairs WHERE state IN ('active','paused')", [], |r| r.get(0))?;
                println!("Confirmed in the database: every pair is revoked and queued content deleted. Live pairs left: {n}.");
            }
        }
        Err(e) => println!(
            "Not confirmed: the database didn't answer ({e:#}). Delivery stays blocked by the flag; the revocation is recorded and queued content deleted by the next bridge process that runs."
        ),
    }
    println!("Already-read messages and changes made earlier can't be recalled.");
    Ok(())
}

fn run(cmd: &str, args: &[&str]) -> Result<(bool, String)> {
    let o = Command::new(cmd).args(args).output().with_context(|| format!("running {cmd}"))?;
    Ok((o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)).trim().to_string()))
}

fn installed_bin() -> PathBuf {
    util::home().join(".local/bin/agent-bridge")
}

/// The `claude` command used for registration. AGENT_BRIDGE_CLAUDE_BIN overrides it (tests).
fn claude_cli() -> String {
    std::env::var("AGENT_BRIDGE_CLAUDE_BIN").unwrap_or_else(|_| "claude".to_string())
}

/// The `codex` command used for registration: AGENT_BRIDGE_CODEX_BIN (tests), else `codex` on PATH,
/// else the one inside the ChatGPT app.
fn codex_cli() -> String {
    if let Ok(p) = std::env::var("AGENT_BRIDGE_CODEX_BIN") {
        return p;
    }
    if Command::new("codex").arg("--version").output().is_ok() { "codex".to_string() } else { deliver::codex_bin() }
}

fn codex_registered() -> bool {
    std::fs::read_to_string(util::codex_home().join("config.toml")).unwrap_or_default().contains("[mcp_servers.agent-bridge]")
}

#[derive(PartialEq)]
enum Check {
    Pass,
    Fail,
    NotObserved,
    Info,
}

struct Report {
    fails: usize,
}

impl Report {
    fn line(&mut self, c: Check, what: &str, detail: impl AsRef<str>) {
        let tag = match c {
            Check::Pass => "PASS",
            Check::Fail => {
                self.fails += 1;
                "FAIL"
            }
            Check::NotObserved => "NOT OBSERVED",
            Check::Info => "INFO",
        };
        println!("{tag:<12} {what}: {}", detail.as_ref());
    }
}

/// Seconds since an observation, for doctor.
fn ago(at: i64) -> String {
    format!("last seen {} ago", util::human_secs((util::now() - at).max(60)))
}

/// Check the installation (PASS / FAIL), and what the bridge has seen of both apps (PASS, or NOT
/// OBSERVED when nothing ran yet, which is not a failure). `--live` also requires both apps to have
/// been seen in the last 24 hours. Exits 1 on any FAIL.
fn doctor(live: bool) -> Result<()> {
    let mut r = Report { fails: 0 };
    let me = std::env::current_exe()?;
    r.line(Check::Info, "binary", format!("{} (agent-bridge {})", me.display(), env!("CARGO_PKG_VERSION")));
    let inst = installed_bin();
    match run(&inst.to_string_lossy(), &["--version"]) {
        Ok((true, v)) if v.ends_with(env!("CARGO_PKG_VERSION")) => r.line(Check::Pass, "installed copy", format!("{} ({v})", inst.display())),
        Ok((true, v)) => r.line(Check::Fail, "installed copy", format!("{} is {v}, this binary is {}; run `install` from the newer one", inst.display(), env!("CARGO_PKG_VERSION"))),
        _ => r.line(Check::Fail, "installed copy", format!("{} is missing or doesn't run; run `agent-bridge install`", inst.display())),
    }
    let conn = match db::open() {
        Ok(c) => {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(util::data_dir()).map(|m| m.permissions().mode() & 0o777).unwrap_or(0);
            if mode == 0o700 {
                r.line(Check::Pass, "data folder", util::data_dir().display().to_string());
            } else {
                r.line(Check::Fail, "data folder", format!("{} has mode {mode:o}, expected 700", util::data_dir().display()));
            }
            Some(c)
        }
        Err(e) => {
            r.line(Check::Fail, "data folder", format!("{e:#}"));
            None
        }
    };
    if let Some(conn) = &conn {
        db::sweep(conn)?;
        let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
        let pairs: i64 = conn.query_row("SELECT COUNT(*) FROM pairs WHERE state IN ('active','paused')", [], |r| r.get(0))?;
        r.line(Check::Info, "state", format!("known chats {sessions}, live pairs {pairs}, emergency stop {}", if db::stop_all_active() { "ACTIVE" } else { "off" }));
    }
    match run(&claude_cli(), &["mcp", "get", "agent-bridge"]) {
        Ok((true, _)) => r.line(Check::Pass, "Claude Code registration", "user scope"),
        Ok((false, _)) => r.line(Check::Fail, "Claude Code registration", "missing; run `agent-bridge install`"),
        Err(e) => r.line(Check::Fail, "Claude Code registration", format!("can't run {}: {e:#}", claude_cli())),
    }
    if codex_registered() {
        r.line(Check::Pass, "Codex registration", util::codex_home().join("config.toml").display().to_string());
    } else {
        r.line(Check::Fail, "Codex registration", "missing; run `agent-bridge install`");
    }
    let codex = deliver::codex_bin();
    match run(&codex, &["--version"]) {
        Ok((true, v)) => r.line(Check::Pass, "codex for delivery", format!("{codex} ({v})")),
        _ => r.line(Check::Fail, "codex for delivery", format!("{codex} doesn't run; install the ChatGPT app or put codex on PATH")),
    }
    let has_state_db = std::fs::read_dir(util::codex_home())
        .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("state_")))
        .unwrap_or(false);
    match identity::codex_candidates() {
        Ok(c) => r.line(Check::Pass, "Codex thread database", format!("{} chats visible", c.len())),
        Err(_) if !has_state_db => r.line(Check::NotObserved, "Codex thread database", "not created yet; open Codex once"),
        Err(e) => r.line(Check::Fail, "Codex thread database", format!("{e:#}")),
    }
    let observed = |r: &mut Report, what: &str, key: &str, hint: &str| {
        let at = conn.as_ref().and_then(|c| db::seen_at(c, key));
        match at {
            Some(t) if live && util::now() - t > 86400 => r.line(Check::Fail, what, format!("{}; --live wants one in the last 24 hours. {hint}", ago(t))),
            Some(t) => r.line(Check::Pass, what, ago(t)),
            None if live => r.line(Check::Fail, what, format!("never seen. {hint}")),
            None => r.line(Check::NotObserved, what, hint),
        }
    };
    observed(&mut r, "Codex threadId on calls", "codex_thread_id", "Ask a Codex chat to run the agent-bridge whoami tool.");
    observed(&mut r, "Claude Code sessions", "claude_session", "Start a Claude Code chat (new chats load the bridge).");
    let claude_seen = conn.as_ref().and_then(|c| db::seen_at(c, "claude_session")).is_some();
    let record_seen = conn.as_ref().and_then(|c| db::seen_at(c, "claude_record")).is_some();
    if claude_seen && !record_seen {
        r.line(Check::Fail, "Claude session record (/clear check)", "Claude chats were seen, but none had a usable ~/.claude/sessions record, so /clear can't be detected. Disconnect pairs before /clear.");
    } else {
        observed(&mut r, "Claude session record (/clear check)", "claude_record", "Start a Claude Code chat.");
    }
    let keys: Option<String> = conn
        .as_ref()
        .and_then(|c| c.query_row("SELECT detail FROM events WHERE kind='codex_meta_keys' ORDER BY at DESC LIMIT 1", [], |r| r.get(0)).ok());
    if let Some(k) = keys {
        r.line(Check::Info, "Codex call metadata keys", k);
    }
    match std::env::var("CLAUDE_CODE_MESSAGING_SOCKET") {
        Ok(sock) if identity::socket_alive(&sock) => r.line(Check::Pass, "this shell's Claude inbox", format!("{sock} reachable")),
        Ok(sock) => r.line(Check::Fail, "this shell's Claude inbox", format!("{sock} not reachable")),
        Err(_) => r.line(Check::NotObserved, "this shell's Claude inbox", "not run from a Claude Code session"),
    }
    if r.fails > 0 {
        bail!("{} check(s) failed", r.fails);
    }
    Ok(())
}

fn install() -> Result<()> {
    let src = std::env::current_exe()?;
    let dst = installed_bin();
    std::fs::create_dir_all(dst.parent().unwrap())?;
    if src != dst {
        let tmp = dst.with_extension("new");
        std::fs::copy(&src, &tmp)?;
        std::fs::rename(&tmp, &dst)?; // atomic: running MCP processes keep their old inode
    }
    let bin = dst.to_string_lossy().into_owned();
    println!("binary: {bin}");

    let (present, _) = run(&claude_cli(), &["mcp", "get", "agent-bridge"]).unwrap_or((false, String::new()));
    if present {
        println!("Claude Code: already registered (user scope)");
    } else {
        let (ok, out) = run(&claude_cli(), &["mcp", "add", "--scope", "user", "agent-bridge", "--", &bin, "mcp", "--client", "claude"])?;
        if !ok {
            bail!("claude mcp add failed: {out}");
        }
        println!("Claude Code: registered at user scope");
    }

    if codex_registered() {
        println!("Codex: already registered");
    } else {
        let (ok, out) = run(&codex_cli(), &["mcp", "add", "agent-bridge", "--", &bin, "mcp", "--client", "codex"])?;
        if !ok {
            bail!("codex mcp add failed: {out}");
        }
        println!("Codex: registered");
    }
    db::open()?;
    println!("Done. New chats in both apps load the bridge; chats already open need a restart (or a new chat).");
    println!("Emergency stop from Terminal: agent-bridge stop");
    Ok(())
}

fn uninstall(purge: bool) -> Result<()> {
    let (ok, out) = run(&claude_cli(), &["mcp", "remove", "--scope", "user", "agent-bridge"]).unwrap_or((false, "claude not found".into()));
    println!("Claude Code: {}", if ok { "registration removed".to_string() } else { format!("nothing removed ({})", out.lines().next().unwrap_or("")) });
    let (ok, out) = run(&codex_cli(), &["mcp", "remove", "agent-bridge"]).unwrap_or((false, "codex not found".into()));
    println!("Codex: {}", if ok { "registration removed".to_string() } else { format!("nothing removed ({})", out.lines().next().unwrap_or("")) });
    if installed_bin().exists() {
        std::fs::remove_file(installed_bin())?;
        println!("removed {}", installed_bin().display());
    }
    if purge {
        purge_data()
    } else {
        println!("kept {} (use --purge to delete it)", util::data_dir().display());
        Ok(())
    }
}

/// Whether a file is a bridge database: an SQLite file with the bridge's tables.
fn is_bridge_db(path: &Path) -> bool {
    rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('pairs','messages','sessions')", [], |r| r.get::<_, i64>(0)))
        .is_ok_and(|n| n == 3)
}

/// Delete the bridge's own files only: the database and its journal files, stop flags and the
/// marker. Other files stay, and so does the folder if anything else is in it. A folder that has
/// neither the marker nor a bridge database is not touched.
fn purge_data() -> Result<()> {
    let d = util::data_dir();
    let meta = match std::fs::symlink_metadata(&d) {
        Ok(m) => m,
        Err(_) => {
            println!("nothing to purge: {} doesn't exist", d.display());
            return Ok(());
        }
    };
    if !meta.is_dir() {
        bail!("{} is not a plain folder; nothing was deleted", d.display());
    }
    if !d.join(db::MARKER).is_file() && !is_bridge_db(&d.join("bridge.sqlite")) {
        // Already purged, or a folder the bridge never made: either way, nothing here is the bridge's.
        println!("{} has no agent-bridge marker or database, so it is not the bridge's; nothing was deleted", d.display());
        return Ok(());
    }
    let regular = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file());
    let mut removed = 0;
    for name in ["bridge.sqlite", "bridge.sqlite-wal", "bridge.sqlite-shm", "bridge.sqlite-journal"] {
        let p = d.join(name);
        if regular(&p) {
            std::fs::remove_file(&p)?;
            removed += 1;
        }
    }
    let stop = d.join("stop");
    if std::fs::symlink_metadata(&stop).is_ok_and(|m| m.is_dir()) {
        for e in std::fs::read_dir(&stop)?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if (name == "ALL" || db::valid_pair_id(&name)) && regular(&e.path()) {
                std::fs::remove_file(e.path())?;
                removed += 1;
            }
        }
        let _ = std::fs::remove_dir(&stop); // only if empty
    }
    if regular(&d.join(db::MARKER)) {
        std::fs::remove_file(d.join(db::MARKER))?;
        removed += 1;
    }
    match std::fs::remove_dir(&d) {
        Ok(()) => println!("deleted {} ({removed} bridge files)", d.display()),
        Err(_) => {
            let left: Vec<String> = std::fs::read_dir(&d)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            println!("deleted {removed} bridge files; kept {} because it holds other files: {}", d.display(), left.join(", "));
        }
    }
    Ok(())
}
