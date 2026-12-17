//! agent-bridge: connect a chosen Claude Code chat with a chosen Codex chat on this Mac.
mod db;
mod deliver;
mod identity;
mod mcp;
mod purge;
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
    // The data folder must be the bridge's (made now if it doesn't exist yet) before a flag goes in;
    // this takes no database lock, so it works while the database is busy.
    db::claim_dir(&util::data_dir())?;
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
    let (ok, out, err) = run_split(cmd, args)?;
    Ok((ok, format!("{out}\n{err}").trim().to_string()))
}

/// Run a command; its success, standard output and error output, kept apart.
fn run_split(cmd: &str, args: &[&str]) -> Result<(bool, String, String)> {
    let o = Command::new(cmd).args(args).output().with_context(|| format!("running {cmd}"))?;
    Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string(), String::from_utf8_lossy(&o.stderr).trim().to_string()))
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

/// What an app has registered under the name agent-bridge.
#[derive(Debug, PartialEq)]
enum Reg {
    Absent,
    /// This installation: user scope (Claude), enabled (Codex), the installed binary, the right arguments.
    Ours,
    /// Something else under that name, described.
    Other(String),
}

/// Claude Code's user-scope registration, from `claude mcp get agent-bridge`.
fn claude_reg(bin: &str) -> Result<Reg> {
    let (ok, out) = run(&claude_cli(), &["mcp", "get", "agent-bridge"])?;
    if !ok {
        if out.contains("No MCP server") {
            return Ok(Reg::Absent);
        }
        bail!("`claude mcp get agent-bridge` failed: {}", out.lines().next().unwrap_or(""));
    }
    let field = |k: &str| out.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string())).unwrap_or_default();
    let (scope, cmd, args) = (field("Scope:"), field("Command:"), field("Args:"));
    if scope.starts_with("User") && cmd == bin && args == "mcp --client claude" {
        Ok(Reg::Ours)
    } else {
        Ok(Reg::Other(format!("scope {scope:?}, command {cmd:?}, args {args:?}")))
    }
}

/// Codex's registration, from `codex mcp get agent-bridge --json`.
fn codex_reg(bin: &str) -> Result<Reg> {
    // Only standard output is JSON; warnings on standard error are kept out of it.
    let (ok, out, err) = run_split(&codex_cli(), &["mcp", "get", "agent-bridge", "--json"])?;
    if !ok {
        if out.contains("No MCP server") || err.contains("No MCP server") {
            return Ok(Reg::Absent);
        }
        bail!("`codex mcp get agent-bridge` failed: {}", err.lines().chain(out.lines()).next().unwrap_or(""));
    }
    let v: serde_json::Value = serde_json::from_str(&out).with_context(|| format!("`codex mcp get --json` printed something unexpected: {}", out.lines().next().unwrap_or("")))?;
    let t = &v["transport"];
    let args: Vec<&str> = t["args"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    if v["enabled"].as_bool() == Some(true) && t["command"].as_str() == Some(bin) && args == ["mcp", "--client", "codex"] {
        Ok(Reg::Ours)
    } else {
        Ok(Reg::Other(format!("enabled {}, command {}, args {:?}", v["enabled"], t["command"], args)))
    }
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

    fn reg(&mut self, what: &str, r: Result<Reg>, remove: &str) {
        match r {
            Ok(Reg::Ours) => self.line(Check::Pass, what, "registered, pointing at the installed binary"),
            Ok(Reg::Absent) => self.line(Check::Fail, what, "missing; run `agent-bridge install`"),
            Ok(Reg::Other(d)) => self.line(Check::Fail, what, format!("registered differently ({d}); run `{remove}`, then `agent-bridge install`")),
            Err(e) => self.line(Check::Fail, what, format!("{e:#}")),
        }
    }
}

fn ago(at: i64) -> String {
    format!("last seen {} ago", util::human_secs((util::now() - at).max(60)))
}

/// Check the installation (PASS / FAIL), and what the bridge has seen of both apps (PASS, or NOT
/// OBSERVED when nothing ran yet, which is not a failure). `--live` also requires both apps to have
/// been seen in the last 24 hours. Exits 1 on any FAIL.
fn doctor(live: bool) -> Result<()> {
    let mut r = Report { fails: 0 };
    let version = concat!("agent-bridge ", env!("CARGO_PKG_VERSION"));
    let me = std::env::current_exe()?;
    r.line(Check::Info, "binary", format!("{} ({version})", me.display()));
    let inst = installed_bin();
    let bin = inst.to_string_lossy().into_owned();
    match run(&bin, &["--version"]) {
        Ok((true, v)) if v == version => r.line(Check::Pass, "installed copy", format!("{bin} ({v})")),
        Ok((true, v)) => r.line(Check::Fail, "installed copy", format!("{bin} is {v:?}, this binary is {version}; run `install` from the newer one")),
        _ => r.line(Check::Fail, "installed copy", format!("{bin} is missing or doesn't run; run `agent-bridge install`")),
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
        let state = db::sweep(conn).and_then(|_| {
            let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
            let pairs: i64 = conn.query_row("SELECT COUNT(*) FROM pairs WHERE state IN ('active','paused')", [], |r| r.get(0))?;
            Ok(format!("known chats {sessions}, live pairs {pairs}, emergency stop {}", if db::stop_all_active() { "ACTIVE" } else { "off" }))
        });
        match state {
            Ok(s) => r.line(Check::Info, "state", s),
            Err(e) => r.line(Check::Fail, "database", format!("{e:#}")),
        }
    }
    r.reg("Claude Code registration", claude_reg(&bin), "claude mcp remove agent-bridge");
    r.reg("Codex registration", codex_reg(&bin), "codex mcp remove agent-bridge");
    let codex = deliver::codex_bin();
    match run(&codex, &["--version"]) {
        Ok((true, v)) => r.line(Check::Pass, "codex for delivery", format!("{codex} ({v})")),
        _ => r.line(Check::Fail, "codex for delivery", format!("{codex} doesn't run; install the ChatGPT app or put codex on PATH")),
    }
    match (identity::codex_state_db(), identity::codex_candidates()) {
        (None, _) => r.line(Check::NotObserved, "Codex thread database", "not created yet; open Codex once"),
        (Some(_), Ok(c)) => r.line(Check::Pass, "Codex thread database", format!("{} chats visible", c.len())),
        (Some(p), Err(e)) => r.line(Check::Fail, "Codex thread database", format!("{}: {e:#}", p.display())),
    }
    let seen = |key: &str| -> Result<Option<i64>> {
        match &conn {
            Some(c) => db::seen_at(c, key),
            None => Ok(None),
        }
    };
    let observed = |r: &mut Report, what: &str, key: &str, hint: &str| match seen(key) {
        Err(e) => r.line(Check::Fail, what, format!("can't read the database: {e:#}")),
        Ok(Some(t)) if live && util::now() - t > 86400 => r.line(Check::Fail, what, format!("{}; --live wants one in the last 24 hours. {hint}", ago(t))),
        Ok(Some(t)) => r.line(Check::Pass, what, ago(t)),
        Ok(None) if live => r.line(Check::Fail, what, format!("never seen. {hint}")),
        Ok(None) => r.line(Check::NotObserved, what, hint),
    };
    observed(&mut r, "Codex calls with a threadId", "codex_thread_id", "Ask a Codex chat to run the agent-bridge whoami tool.");
    observed(&mut r, "Claude Code chats", "claude_session", "Start a Claude Code chat (new chats load the bridge) and ask it to run whoami.");
    let claude_seen = matches!(seen("claude_session"), Ok(Some(_)));
    let record_seen = matches!(seen("claude_record"), Ok(Some(_)));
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

    match claude_reg(&bin)? {
        Reg::Ours => println!("Claude Code: already registered (user scope)"),
        Reg::Other(d) => bail!("Claude Code already has an agent-bridge registration that isn't this one ({d}). Remove it with `claude mcp remove agent-bridge`, then run install again."),
        Reg::Absent => {
            let (ok, out) = run(&claude_cli(), &["mcp", "add", "--scope", "user", "agent-bridge", "--", &bin, "mcp", "--client", "claude"])?;
            if !ok {
                bail!("claude mcp add failed: {out}");
            }
            if claude_reg(&bin)? != Reg::Ours {
                bail!("claude mcp add reported success, but the registration doesn't match; check `claude mcp get agent-bridge`");
            }
            println!("Claude Code: registered at user scope");
        }
    }
    match codex_reg(&bin)? {
        Reg::Ours => println!("Codex: already registered"),
        Reg::Other(d) => bail!("Codex already has an agent-bridge registration that isn't this one ({d}). Remove it with `codex mcp remove agent-bridge`, then run install again."),
        Reg::Absent => {
            let (ok, out) = run(&codex_cli(), &["mcp", "add", "agent-bridge", "--", &bin, "mcp", "--client", "codex"])?;
            if !ok {
                bail!("codex mcp add failed: {out}");
            }
            if codex_reg(&bin)? != Reg::Ours {
                bail!("codex mcp add reported success, but the registration doesn't match; check `codex mcp get agent-bridge`");
            }
            println!("Codex: registered");
        }
    }
    db::open()?;
    println!("Done. New chats in both apps load the bridge; chats already open need a restart (or a new chat).");
    println!("Emergency stop from Terminal: agent-bridge stop");
    Ok(())
}

/// Remove what install added. Every step runs; any step that couldn't be confirmed makes the command
/// fail at the end, so a partial removal is never reported as done.
fn uninstall(purge: bool) -> Result<()> {
    let bin = installed_bin().to_string_lossy().into_owned();
    let mut problems: Vec<String> = Vec::new();
    let mut unregister = |app: &str, reg: &dyn Fn() -> Result<Reg>, remove: &dyn Fn() -> Result<(bool, String)>| match reg() {
        Ok(Reg::Absent) => println!("{app}: not registered (nothing removed)"),
        Ok(Reg::Other(d)) => {
            println!("{app}: an agent-bridge registration that isn't this installation was left alone ({d})");
            problems.push(format!("{app} still has a different agent-bridge registration"));
        }
        Ok(Reg::Ours) => match remove() {
            Ok((true, _)) if matches!(reg(), Ok(Reg::Absent)) => println!("{app}: registration removed"),
            Ok((_, out)) => problems.push(format!("{app}: removing the registration failed: {}", out.lines().next().unwrap_or(""))),
            Err(e) => problems.push(format!("{app}: {e:#}")),
        },
        Err(e) => problems.push(format!("{app}: couldn't check the registration: {e:#}")),
    };
    unregister("Claude Code", &|| claude_reg(&bin), &|| run(&claude_cli(), &["mcp", "remove", "--scope", "user", "agent-bridge"]));
    unregister("Codex", &|| codex_reg(&bin), &|| run(&codex_cli(), &["mcp", "remove", "agent-bridge"]));
    match std::fs::remove_file(installed_bin()) {
        Ok(()) => println!("removed {bin}"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => problems.push(format!("couldn't remove {bin}: {e}")),
    }
    if purge {
        if let Err(e) = purge::purge(&util::data_dir()) {
            problems.push(format!("purge: {e:#}"));
        }
    } else {
        println!("kept {} (use --purge to delete it)", util::data_dir().display());
    }
    if !problems.is_empty() {
        bail!("uninstall is incomplete:\n- {}", problems.join("\n- "));
    }
    Ok(())
}
