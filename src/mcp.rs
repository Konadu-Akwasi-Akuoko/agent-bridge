//! Minimal MCP server over stdio (newline-delimited JSON-RPC 2.0): initialize, ping, tools/list,
//! tools/call. Written by hand instead of with `rmcp` so each call's `_meta` (Codex's threadId) is
//! read directly and the binary stays small with no async runtime.
use crate::db;
use crate::deliver::Retrier;
use crate::identity::{self, Client};
use crate::tools::{self, Ctx, INSTRUCTIONS};
use anyhow::Result;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

const LATEST_PROTOCOL: &str = "2025-06-18";

pub fn serve(client: Client) -> Result<()> {
    let conn = db::open()?;
    db::sweep(&conn)?;
    db::register_proc(&conn, client.as_str())?;
    let retrier = Retrier::start();
    // A Claude MCP process belongs to exactly one session: register it now so the Codex side can
    // find it, and wake this chat once if messages are waiting for it from before a restart.
    let mut claude_me = if client == Client::Claude {
        let mut me = identity::claude_self()?;
        // Before registering, which records this host for the session.
        identity::restore_verified(&conn, &mut me)?;
        identity::register(&conn, &me)?;
        db::mark_seen(&conn, "claude_session");
        // Only a record read now counts, not a confirmation restored from an earlier process.
        if me.host_check == identity::HostCheck::Same {
            db::mark_seen(&conn, "claude_record");
        }
        rearm_pending_for(&conn, &me.session, retrier.owner())?;
        retrier.kick();
        Some(me)
    } else {
        None
    };
    let mut logged_meta = false;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                write_msg(&mut out, &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}))?;
                continue;
            }
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let Some(id) = id else { continue }; // notifications need no answer
        let reply = match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(LATEST_PROTOCOL);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "agent-bridge", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(tools::tool_list()),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let meta = params.get("_meta");
                if client == Client::Codex && !logged_meta {
                    // Diagnostics only: which identity keys the host sends (never values or content).
                    let keys: Vec<String> = meta.and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default();
                    db::event(&conn, None, "codex_meta_keys", &keys.join(","));
                    logged_meta = true;
                }
                let caller = match client {
                    Client::Claude => {
                        let me = claude_me.as_mut().expect("claude identity");
                        if identity::refresh_claude(me) {
                            // The chat was cleared or switched: this process now serves another
                            // conversation. The earlier one's pairs stay with it, out of reach here.
                            db::event(&conn, None, "claude_session_changed", "host record names another conversation");
                            identity::register(&conn, me)?;
                            rearm_pending_for(&conn, &me.session, retrier.owner())?;
                            retrier.kick();
                        }
                        db::mark_seen(&conn, "claude_session");
                        if me.host_check == identity::HostCheck::Same {
                            db::mark_seen(&conn, "claude_record");
                        }
                        if me.identity_lost() && name != "whoami" {
                            Err(anyhow::anyhow!(
                                "Claude's session record for this chat can't be read right now, so the bridge can't confirm which conversation is calling. Pair content and controls are withheld until it can. Try again in a moment; if this persists, restart the chat."
                            ))
                        } else {
                            Ok(me.clone())
                        }
                    }
                    Client::Codex => {
                        let c = identity::codex_caller(meta);
                        // Seen only when the thread id resolved to a real Codex thread.
                        if c.is_ok() {
                            db::mark_seen(&conn, "codex_thread_id");
                        }
                        c
                    }
                };
                let result = caller.and_then(|me| tools::call(&Ctx { conn: &conn, retrier: &retrier, me: &me }, name, &args));
                Ok(match result {
                    Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
                    Err(e) => json!({"content": [{"type": "text", "text": format!("{e:#}")}], "isError": true}),
                })
            }
            "resources/list" => Ok(json!({"resources": []})),
            "prompts/list" => Ok(json!({"prompts": []})),
            _ => Err(json!({"code": -32601, "message": format!("method not found: {method}")})),
        };
        let resp = match reply {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
        };
        write_msg(&mut out, &resp)?;
    }
    db::unregister_proc(&conn);
    Ok(())
}

fn write_msg(out: &mut impl Write, v: &Value) -> Result<()> {
    out.write_all(v.to_string().as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

/// After a Claude session (re)starts, take over and re-send notices for messages waiting for it.
fn rearm_pending_for(conn: &rusqlite::Connection, session: &str, owner: &str) -> Result<()> {
    let t = crate::util::now();
    // Messages whose wake was handed off are already in the chat's own queue; only failed ones
    // (queued or undelivered) get a fresh wake, and they share one.
    conn.execute(
        "UPDATE messages SET state='queued', attempts=0, next_attempt_at=?2, lease_owner=?3, lease_until=?4
         WHERE to_client='claude' AND to_session=?1 AND state IN ('queued','undelivered') AND body IS NOT NULL
           AND pair_id IN (SELECT id FROM pairs WHERE state='active')",
        rusqlite::params![session, t + 3, owner, t + 63],
    )?;
    Ok(())
}
