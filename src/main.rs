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
    /// Check the installation and both apps' integration points.
    Doctor,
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
        Cmd::Doctor => doctor(),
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

fn codex_cli() -> String {
    if Command::new("codex").arg("--version").output().is_ok() { "codex".to_string() } else { deliver::codex_bin() }
}

fn doctor() -> Result<()> {
    println!("binary: {}", std::env::current_exe()?.display());
    println!("installed copy: {} ({})", installed_bin().display(), if installed_bin().exists() { "present" } else { "missing" });
    println!("data: {}", util::data_dir().display());
    let conn = db::open()?;
    db::sweep(&conn)?;
    let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
    let live: i64 = conn.query_row("SELECT COUNT(*) FROM pairs WHERE state IN ('active','paused')", [], |r| r.get(0))?;
    println!("known chats: {sessions}, live pairs: {live}, emergency stop: {}", if db::stop_all_active() { "ACTIVE" } else { "off" });
    let codex = deliver::codex_bin();
    let v = run(&codex, &["--version"]).map(|r| r.1).unwrap_or_else(|e| format!("not runnable: {e}"));
    println!("codex for delivery: {codex} ({v})");
    match identity::codex_candidates() {
        Ok(c) => println!("Codex chats visible: {}", c.len()),
        Err(e) => println!("Codex chats: unavailable ({e:#})"),
    }
    let keys: Option<String> = conn
        .query_row("SELECT detail FROM events WHERE kind='codex_meta_keys' ORDER BY at DESC LIMIT 1", [], |r| r.get(0))
        .ok();
    println!("Codex call metadata keys last seen: {}", keys.unwrap_or_else(|| "(no Codex call yet)".into()));
    let (ok, _) = run("claude", &["mcp", "get", "agent-bridge"]).unwrap_or((false, String::new()));
    println!("Claude Code registration: {}", if ok { "present" } else { "missing" });
    let toml = std::fs::read_to_string(util::codex_home().join("config.toml")).unwrap_or_default();
    println!("Codex registration: {}", if toml.contains("[mcp_servers.agent-bridge]") { "present" } else { "missing" });
    if let Ok(sock) = std::env::var("CLAUDE_CODE_MESSAGING_SOCKET") {
        println!("this shell's Claude inbox: {sock} ({})", if identity::socket_alive(&sock) { "reachable" } else { "not reachable" });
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

    let (present, _) = run("claude", &["mcp", "get", "agent-bridge"]).unwrap_or((false, String::new()));
    if present {
        println!("Claude Code: already registered (user scope)");
    } else {
        let (ok, out) = run("claude", &["mcp", "add", "--scope", "user", "agent-bridge", "--", &bin, "mcp", "--client", "claude"])?;
        if !ok {
            bail!("claude mcp add failed: {out}");
        }
        println!("Claude Code: registered at user scope");
    }

    let toml = std::fs::read_to_string(util::codex_home().join("config.toml")).unwrap_or_default();
    if toml.contains("[mcp_servers.agent-bridge]") {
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
    let (ok, out) = run("claude", &["mcp", "remove", "--scope", "user", "agent-bridge"])?;
    println!("Claude Code: {}", if ok { "registration removed".to_string() } else { format!("nothing removed ({})", out.lines().next().unwrap_or("")) });
    let (ok, out) = run(&codex_cli(), &["mcp", "remove", "agent-bridge"])?;
    println!("Codex: {}", if ok { "registration removed".to_string() } else { format!("nothing removed ({})", out.lines().next().unwrap_or("")) });
    if installed_bin().exists() {
        std::fs::remove_file(installed_bin())?;
        println!("removed {}", installed_bin().display());
    }
    if purge {
        let d = util::data_dir();
        if d.exists() {
            std::fs::remove_dir_all(&d)?;
            println!("deleted {}", d.display());
        }
    } else {
        println!("kept {} (use --purge to delete it)", util::data_dir().display());
    }
    Ok(())
}
