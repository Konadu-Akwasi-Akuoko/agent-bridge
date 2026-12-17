//! Waking the other chat with an opaque notice, and bounded retries while a message is unread.
//!
//! A notice never carries content: the recipient has to call `inbox`, which re-checks the pair,
//! the recipient's verified identity and the deadline before releasing anything.
use crate::db::{self, stop_flag, sweep};
use crate::identity::claude_socket;
use crate::util::now;
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Seconds to wait after a FAILED hand-off before trying again. After the last failure the message
/// is marked `undelivered`. A successful hand-off is never repeated on a timer: Claude's inbox socket
/// and Codex's queue both keep what they accept and start a turn once the chat is free, so a timed
/// re-send only adds an empty extra turn.
pub const BACKOFF: [i64; 5] = [5, 30, 120, 600, 600];

/// A new message rides on a wake that is still outstanding (handed off, inbox not called yet) for
/// this long, counted from that wake's actual hand-off: a message that joins it keeps the wake's
/// time, so steady traffic can't postpone the reminder. After that, new content sends a fresh wake.
pub const JOIN_SECS: i64 = 600;

/// Delay after attempt `i` (0-based). AGENT_BRIDGE_FAST_RETRY=1 makes every step 1 s (tests only).
fn backoff(i: usize) -> i64 {
    if std::env::var_os("AGENT_BRIDGE_FAST_RETRY").is_some() { 1 } else { BACKOFF[i] }
}

/// The wake-up text: fixed words, the sending app and the pair id only. Nothing from a chat title or
/// a message gets in, because Claude receives this as a user-role message.
pub fn notice_text(from_label: &str, pair_id: &str) -> String {
    format!(
        "[agent-bridge] New message from {from_label} in pair {pair_id}. Call the agent-bridge `inbox` tool to read it. \
         (This notice carries no content; the bridge checks the pairing before releasing the message.)"
    )
}

/// Run a command, giving up (and killing it) after `secs` seconds. Its error output goes to an
/// unnamed temporary file, not a pipe: a chatty command never blocks, and a process it leaves behind
/// holds nothing of the caller's. The first 4 KB are reported on failure.
pub fn run_bounded(cmd: &str, args: &[&str], secs: u64) -> Result<()> {
    use std::io::{Read, Seek};
    let path = std::env::temp_dir().join(format!("agent-bridge-{}-{}.err", std::process::id(), crate::util::hex_id("", 6)));
    let mut errf = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?
    };
    let _ = std::fs::remove_file(&path); // gone from the folder; freed when the last holder closes it
    let mut child = Command::new(cmd).args(args).stdout(std::process::Stdio::null()).stderr(errf.try_clone()?).spawn()?;
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(st) = child.try_wait()? {
            if st.success() {
                return Ok(());
            }
            let mut kept = Vec::new();
            errf.seek(std::io::SeekFrom::Start(0))?;
            let _ = (&mut errf).take(4096).read_to_end(&mut kept);
            bail!("{cmd} failed: {}", String::from_utf8_lossy(&kept).trim());
        }
        if std::time::Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{cmd} didn't finish within {secs} s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn codex_bin() -> String {
    if let Ok(p) = std::env::var("AGENT_BRIDGE_CODEX_BIN") {
        return p;
    }
    // The ChatGPT app's own codex matches the app's queue; Homebrew's may lag behind it.
    let app = "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex";
    if Path::new(app).exists() { app.to_string() } else { "codex".to_string() }
}

fn notify_claude(socket: &str, text: &str) -> Result<()> {
    let mut s = UnixStream::connect(socket).map_err(|e| anyhow!("Claude session not reachable ({e}); is that chat open?"))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let line = serde_json::json!({"type": "user", "message": {"role": "user", "content": text}}).to_string() + "\n";
    s.write_all(line.as_bytes())?;
    s.flush()?;
    Ok(())
}

fn notify_codex(thread: &str, text: &str) -> Result<()> {
    run_bounded(&codex_bin(), &["queue", "--thread", thread, "--message", text], 30)
}

/// Send one notice for a message. Checks stop, pause and expiry first.
pub fn notify(conn: &Connection, msg_id: &str) -> Result<()> {
    sweep(conn)?;
    type MsgRow = (String, String, String, String, String, bool, i64);
    let row: Option<MsgRow> = conn
        .query_row(
            "SELECT m.pair_id, m.to_client, m.to_session, m.from_client, m.state, m.asks_for_changes, m.rev FROM messages m WHERE m.id=?1",
            params![msg_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get::<_, i64>(5)? == 1, r.get(6)?)),
        )
        .optional()?;
    let Some((pair_id, to_client, to_session, from_client, state, changes, rev)) = row else { bail!("message gone") };
    if state != "queued" {
        bail!("message is {state}");
    }
    let pair = db::get_pair(conn, &pair_id)?.ok_or_else(|| anyhow!("pair gone"))?;
    if pair.state != "active" || stop_flag(&pair_id) || pair.deadline <= now() {
        bail!("pair is {}", if stop_flag(&pair_id) { "stopped" } else { &pair.state });
    }
    if changes && rev < pair.rev {
        bail!("message was withdrawn by a mode or lead change");
    }
    let text = notice_text(if from_client == "claude" { "Claude" } else { "Codex" }, &pair_id);
    if to_client == "claude" {
        let sock = claude_socket(conn, &to_session)?.ok_or_else(|| anyhow!("no inbox socket known for that Claude chat"))?;
        // The socket belongs to a Claude process, not a conversation: after `/clear` it would wake a
        // different conversation. Hand off only while Claude's record still names this one.
        if crate::identity::claude_session_current(conn, &to_session) == Some(false) {
            bail!("that Claude chat was cleared or switched to another conversation; it gets the notice if it is resumed");
        }
        notify_claude(&sock, &text)?;
    } else {
        notify_codex(&to_session, &text)?;
    }
    Ok(())
}

/// Background retrier owned by one bridge process. It sleeps on a condition variable and only wakes
/// for a scheduled attempt or a new message: no polling while nothing is pending.
#[derive(Clone)]
pub struct Retrier {
    inner: Arc<(Mutex<bool>, Condvar)>,
    owner: String,
}

impl Retrier {
    pub fn start() -> Retrier {
        let r = Retrier { inner: Arc::new((Mutex::new(false), Condvar::new())), owner: format!("pid{}", std::process::id()) };
        let me = r.clone();
        std::thread::spawn(move || me.run());
        r
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn kick(&self) {
        let (m, cv) = &*self.inner;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }

    fn run(&self) {
        let conn = match db::open() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("agent-bridge retrier: {e:#}");
                return;
            }
        };
        loop {
            let wait = self.pass(&conn).unwrap_or_else(|e| {
                eprintln!("agent-bridge retrier: {e:#}");
                Some(30)
            });
            let (m, cv) = &*self.inner;
            let mut kicked = m.lock().unwrap();
            if !*kicked {
                kicked = match wait {
                    Some(s) => cv.wait_timeout(kicked, Duration::from_secs(s.max(1) as u64)).unwrap().0,
                    None => cv.wait(kicked).unwrap(),
                };
            }
            *kicked = false;
        }
    }

    /// One pass: attempt every due message this process owns (or whose owner died, i.e. its lease
    /// ran out). Returns seconds until the next due attempt, or None when nothing is pending.
    fn pass(&self, conn: &Connection) -> Result<Option<i64>> {
        sweep(conn)?;
        let t = now();
        let due: Vec<(String, i64)> = {
            let mut st = conn.prepare(
                "SELECT m.id, m.attempts FROM messages m JOIN pairs p ON p.id=m.pair_id
                 WHERE m.state='queued' AND m.next_attempt_at<=?1
                   AND (m.lease_owner=?2 OR m.lease_until IS NULL OR m.lease_until<?1)
                   AND NOT (m.asks_for_changes=1 AND m.rev<p.rev)",
            )?;
            st.query_map(params![t, self.owner], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
        };
        for (id, attempts) in due {
            // Claim: only one process works on a message at a time. The time is taken now, not at
            // the start of the pass, so a lease that ran out meanwhile isn't taken over by mistake.
            let t = now();
            let claimed = conn.execute(
                "UPDATE messages SET lease_owner=?2, lease_until=?3 WHERE id=?1 AND state='queued' AND (lease_owner=?2 OR lease_until IS NULL OR lease_until<?4)",
                params![id, self.owner, t + 60, t],
            )?;
            if claimed == 0 {
                continue;
            }
            let pair_state: Option<String> = conn
                .query_row("SELECT p.state FROM pairs p JOIN messages m ON m.pair_id=p.id WHERE m.id=?1", params![id], |r| r.get(0))
                .optional()?;
            if pair_state.as_deref() == Some("paused") {
                // Paused: keep it queued, stop retrying; `resume` re-arms it.
                conn.execute(
                    "UPDATE messages SET next_attempt_at=NULL, lease_owner=NULL, lease_until=NULL WHERE id=?1 AND state='queued' AND lease_owner=?2
                       AND EXISTS (SELECT 1 FROM pairs p WHERE p.id=messages.pair_id AND p.state='paused')",
                    params![id, self.owner],
                )?;
                continue;
            }
            // One wake per chat and pair: if the recipient already has a wake outstanding for this
            // pair, this message joins it. Its `inbox` call returns every pending message at once.
            // A mode or role change never joins: the other agent may be working under the old
            // agreement, so each real change gets its own wake.
            let joined = conn.execute(
                "UPDATE messages SET state='notified', next_attempt_at=NULL, lease_owner=NULL, lease_until=NULL,
                   notified_at=(SELECT MAX(o.notified_at) FROM messages o WHERE o.pair_id=messages.pair_id
                     AND o.to_client=messages.to_client AND o.to_session=messages.to_session AND o.id<>messages.id
                     AND o.state='notified' AND o.body IS NOT NULL)
                 WHERE id=?1 AND state='queued' AND lease_owner=?3 AND NOT (kind='system' AND COALESCE(trigger,'')='agreement')
                   AND NOT (asks_for_changes=1 AND rev<(SELECT p.rev FROM pairs p WHERE p.id=messages.pair_id))
                   AND EXISTS (SELECT 1 FROM pairs p WHERE p.id=messages.pair_id AND p.state='active' AND p.deadline>?4) AND EXISTS (
                   SELECT 1 FROM messages o WHERE o.pair_id=messages.pair_id AND o.to_client=messages.to_client
                     AND o.to_session=messages.to_session AND o.id<>messages.id AND o.state='notified'
                     AND o.body IS NOT NULL AND o.notified_at>?2)",
                params![id, t - JOIN_SECS, self.owner, t],
            )?;
            if joined > 0 {
                continue;
            }
            if attempts as usize >= BACKOFF.len() {
                if conn.execute(
                    "UPDATE messages SET state='undelivered', next_attempt_at=NULL, lease_owner=NULL, lease_until=NULL WHERE id=?1 AND state='queued' AND lease_owner=?2",
                    params![id, self.owner],
                )? > 0
                {
                    db::event(conn, None, "undelivered", &id);
                }
                continue;
            }
            let result = notify(conn, &id);
            let next = t + backoff(attempts as usize);
            match result {
                Ok(()) => {
                    // Handed off: the app now holds the wake. No timed re-send.
                    conn.execute(
                        "UPDATE messages SET state='notified', attempts=attempts+1, notified_at=?2,
                         next_attempt_at=NULL, lease_owner=NULL, lease_until=NULL WHERE id=?1 AND state='queued' AND lease_owner=?3",
                        params![id, t, self.owner],
                    )?;
                }
                Err(e) => {
                    let msg = e.to_string();
                    if msg.starts_with("pair is") || msg.starts_with("message") {
                        conn.execute("UPDATE messages SET next_attempt_at=NULL, lease_owner=NULL, lease_until=NULL WHERE id=?1 AND lease_owner=?2", params![id, self.owner])?;
                    } else {
                        conn.execute(
                            "UPDATE messages SET attempts=attempts+1, next_attempt_at=?2, lease_until=?3 WHERE id=?1 AND state='queued' AND lease_owner=?4",
                            params![id, next, next + 60, self.owner],
                        )?;
                        db::event(conn, None, "notice_failed", &format!("{id}: {msg}"));
                    }
                }
            }
        }
        let next: Option<i64> = conn.query_row(
            "SELECT MIN(next_attempt_at) FROM messages WHERE state IN ('queued','notified') AND next_attempt_at IS NOT NULL AND lease_owner=?1",
            params![self.owner],
            |r| r.get(0),
        )?;
        Ok(next.map(|n| (n - now()).max(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn bounded_commands() {
        assert!(run_bounded("/bin/sh", &["-c", "exit 0"], 5).is_ok());
        // More error output than a pipe holds: read while it runs, kept short.
        let t = Instant::now();
        let e = run_bounded("/bin/sh", &["-c", "head -c 300000 /dev/zero | tr '\\0' x >&2; exit 3"], 5).unwrap_err().to_string();
        assert!(t.elapsed() < Duration::from_secs(4) && e.len() < 4200, "{} bytes in {:?}", e.len(), t.elapsed());
        // A process left behind holding the pipe doesn't hold up the caller past the deadline.
        let t = Instant::now();
        assert!(run_bounded("/bin/sh", &["-c", "sleep 20 >&2 & exit 1"], 2).is_err());
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
        // Nothing of the caller's stays open after such runs.
        let fds = || std::fs::read_dir("/dev/fd").unwrap().count();
        let before = fds();
        for _ in 0..10 {
            assert!(run_bounded("/bin/sh", &["-c", "sleep 20 >&2 & exit 1"], 2).is_err());
        }
        assert!(fds() <= before, "{} open before, {} after", before, fds());
        let t = Instant::now();
        assert!(run_bounded("/bin/sleep", &["20"], 1).unwrap_err().to_string().contains("within 1 s"));
        assert!(t.elapsed() < Duration::from_secs(3));
    }
}
