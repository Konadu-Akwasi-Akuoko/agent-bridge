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
use std::path::PathBuf;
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

fn write_flag(path: &PathBuf) -> Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let mut f = std::fs::File::create(path)?;
    f.write_all(util::now().to_string().as_bytes())?;
    f.sync_all()?;
    std::fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn stop(pair: Option<String>, clear: bool) -> Result<()> {
    let dir = db::stop_dir();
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
    write_flag(&flag).context("writing the stop flag")?;
    let what = pair.as_deref().map(|p| format!("pair {p}")).unwrap_or_else(|| "every pair".into());
    println!("Stopped {what}: delivery is blocked now (flag {}).", flag.display());
    // 2. Record it in the database and purge queued content, if the database answers in time.
    match db::open().and_then(|c| db::sweep(&c).map(|_| c)) {
        Ok(conn) => {
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM pairs WHERE state IN ('active','paused')", [], |r| r.get(0))?;
            println!("Recorded in the database and queued content deleted. Live pairs left: {n}.");
        }
        Err(e) => println!(
            "The database didn't answer ({e:#}); delivery stays blocked by the flag, and queued content is deleted by the next bridge process that runs."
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
