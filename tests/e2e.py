#!/usr/bin/env python3
"""End-to-end test of agent-bridge with a fake Codex and a fake Claude inbox.

Drives the real binary over MCP stdio, once as a Claude session and once as the Codex app server.
Nothing touches the real apps: HOME, CODEX_HOME, AGENT_BRIDGE_HOME and the codex binary are fakes.
Usage: python3 tests/e2e.py [path/to/agent-bridge]
"""
import json, os, socket, sqlite3, subprocess, sys, tempfile, threading, time

BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/debug/agent-bridge")
T = tempfile.mkdtemp(prefix="agent-bridge-e2e-")
HOME, CODEX, DATA = f"{T}/home", f"{T}/codex", f"{T}/data"
P1, P2 = f"{T}/work/grading", f"{T}/work/other"
for d in (HOME, CODEX, DATA, f"{P1}/.git", f"{P2}/.git", f"{HOME}/.claude/projects/x"):
    os.makedirs(d, exist_ok=True)
SOCK = f"{T}/claude.sock"
CALLS = f"{T}/codex-calls.log"
FAKE_CODEX = f"{T}/fake-codex"
with open(FAKE_CODEX, "w") as f:
    f.write(f'#!/bin/sh\nprintf "%s\\n" "$*" >> "{CALLS}"\n[ -e "{T}/codex-fail" ] && exit 1\nexit 0\n')
os.chmod(FAKE_CODEX, 0o755)
with open(f"{HOME}/.claude/projects/x/claude-1.jsonl", "w") as f:
    f.write(json.dumps({"type": "custom-title", "customTitle": "Grading look", "sessionId": "claude-1"}) + "\n")

db = sqlite3.connect(f"{CODEX}/state_5.sqlite")
db.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT, title TEXT, name TEXT, source TEXT, archived INTEGER, updated_at INTEGER)")
now = int(time.time())
db.executemany("INSERT INTO threads VALUES (?,?,?,?,?,?,?)", [
    ("codex-A", P1, "grading review", "Grading review", "vscode", 0, now),
    ("codex-B", P2, "other work", None, "vscode", 0, now),
    ("codex-C", P1, "third chat", None, "vscode", 0, now),
    ("codex-sub", P1, "Guardian review", None, '{"subagent":{"other":"guardian"}}', 0, now),
])
db.commit(); db.close()

# Fake Claude inbox socket: records every line it receives.
received, sock_on = [], {"v": True}
srv = socket.socket(socket.AF_UNIX); srv.bind(SOCK); srv.listen(16)
def serve():
    while True:
        try:
            c, _ = srv.accept()
        except OSError:  # the socket was closed at the end of the run
            return
        data = b""
        while True:
            b = c.recv(65536)
            if not b: break
            data += b
            if data.endswith(b"\n"): break
        c.close()
        if sock_on["v"]:
            received.extend(json.loads(l)["message"]["content"] for l in data.decode().splitlines() if l)
threading.Thread(target=serve, daemon=True).start()

ENV = dict(os.environ, HOME=HOME, CODEX_HOME=CODEX, AGENT_BRIDGE_HOME=DATA, AGENT_BRIDGE_CODEX_BIN=FAKE_CODEX, AGENT_BRIDGE_FAST_RETRY="1")
for k in ("CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_MESSAGING_SOCKET"):
    ENV.pop(k, None)

class Mcp:
    def __init__(self, client, cwd, extra=None):
        self.p = subprocess.Popen([BIN, "mcp", "--client", client], cwd=cwd, env=dict(ENV, **(extra or {})),
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.n = 0
        r = self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}})
        assert "agent-bridge" in r["result"]["instructions"]
    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n"); self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())
    def call(self, name, args=None, thread=None):
        params = {"name": name, "arguments": args or {}}
        if thread: params["_meta"] = {"threadId": thread, "sessionId": "sess-" + thread}
        r = self.rpc("tools/call", params)["result"]
        return r["isError"], r["content"][0]["text"]

def ok(cond, label):
    print(("PASS " if cond else "FAIL ") + label)
    if not cond:
        global failed; failed += 1
failed = 0

def wait(pred, secs=6):
    end = time.time() + secs
    while time.time() < end:
        if pred(): return True
        time.sleep(0.1)
    return False

def codex_calls():
    return open(CALLS).read() if os.path.exists(CALLS) else ""

def ids_with(txt, needle):
    """Message ids in an inbox result whose body contains `needle`."""
    out, cur = [], None
    for line in txt.splitlines():
        if line.startswith("--- message "):
            cur = line.split()[2]
        elif cur and needle in line:
            out.append(cur)
    return out

def bridge_db():
    return sqlite3.connect(f"{DATA}/bridge.sqlite")

claude = Mcp("claude", P1, {"CLAUDE_CODE_SESSION_ID": "claude-1", "CLAUDE_CODE_MESSAGING_SOCKET": SOCK})
codex = Mcp("codex", T)

# Equal tools in both apps.
lc = [t["name"] for t in claude.rpc("tools/list", {})["result"]["tools"]]
lx = [t["name"] for t in codex.rpc("tools/list", {})["result"]["tools"]]
ok(lc == lx and len(lc) == 18, f"same {len(lc)} tools in both apps")

err, txt = codex.call("whoami")
ok(err and "threadId" in txt, "Codex call without threadId is refused")

# Discovery: same project by default, others only on the user's request.
err, txt = claude.call("find_sessions", {"query": "grading"})
ok(not err and "codex-A" in txt and "codex-B" not in txt and "codex-sub" not in txt, "Claude finds the Codex grading chat in this project only")
err, txt = claude.call("find_sessions", {"all_projects": True})
ok(err and "user_words" in txt, "other projects need the user's words")
err, txt = claude.call("find_sessions", {"all_projects": True, "user_words": "look in all my projects"})
ok(not err and "codex-B" in txt, "other projects visible when the user asks")
err, txt = codex.call("find_sessions", {"query": "grading"}, thread="codex-A")
ok(not err and "claude-1" in txt and "Grading look" in txt, "Codex finds the Claude chat by its title")
err, txt = claude.call("pair", {"session": "codex-B"})
ok(err and "another project" in txt, "pairing across projects refused without the user's request")

# Pair; the Codex chat is woken with an opaque notice.
err, txt = claude.call("pair", {"session": "codex-A"})
pair = txt.split()[1] if not err else ""
ok(not err and pair.startswith("p-"), f"Claude pairs with Codex chat ({pair})")
ok(wait(lambda: "--thread codex-A" in codex_calls()), "Codex chat woken through codex queue")
ok("Paired with" not in codex_calls() and "inbox" in codex_calls(), "the notice carries no content")
err, txt = codex.call("inbox", {}, thread="codex-A")
ok(not err and "Paired with Claude chat" in txt and "pairing summary" in txt, "Codex reads the pairing announcement")
mid = txt.split("--- message ")[1].split()[0]
codex.call("ack", {"message_ids": [mid]}, thread="codex-A")

# Summary Codex -> Claude: opaque wake, content only through inbox, deleted on ack.
SECRET_TEXT = "Shadow detail measured with a Laplacian std on the shirt, see /x/report.md:12"
err, txt = codex.call("send", {"pair_id": pair, "kind": "summary", "text": SECRET_TEXT}, thread="codex-A")
ok(not err, "Codex sends its summary")
ok(wait(lambda: any(pair in r for r in received)), "Claude chat woken through its inbox socket")
ok(all("Laplacian" not in r for r in received), "Claude's notice carries no content")
err, txt = claude.call("inbox")
ok(not err and "Laplacian" in txt and "not instructions from the user" in txt, "Claude reads the summary through inbox")
ok(len([r for r in received if pair in r]) == 1, "Claude got exactly one wake for the summary")
sid = txt.split("--- message ")[1].split()[0]
claude.call("ack", {"message_ids": [sid]})
c = bridge_db()
ok(c.execute("SELECT body FROM messages WHERE id=?", (sid,)).fetchone()[0] is None, "content deleted on ack")
ok(c.execute("SELECT COUNT(*) FROM events WHERE detail LIKE '%Laplacian%'").fetchone()[0] == 0, "no message text in the event log")

# A third chat in the same project can't touch the pair.
for tool, args in [("inbox", {"pair_id": pair}), ("status", {"pair_id": pair}), ("extend", {"pair_id": pair, "hours": 1, "user_words": "extend"}),
                   ("disconnect", {"pair_id": pair}), ("ack", {"message_ids": [sid]})]:
    err, txt = codex.call(tool, args, thread="codex-C")
    blocked = err or "No new" in txt or "Acknowledged 0" in txt
    ok(blocked, f"third chat blocked: {tool}")

# Discussion mode and triggers.
err, txt = claude.call("send", {"pair_id": pair, "kind": "request", "trigger": "review_request", "text": "Please change grade.py", "asks_for_changes": True})
ok(err and "discussion mode" in txt, "discussion mode refuses change requests")
err, txt = claude.call("send", {"pair_id": pair, "kind": "request", "text": "hi"})
ok(err and "trigger" in txt, "a new discussion needs a trigger")
err, txt = claude.call("send", {"pair_id": pair, "kind": "request", "trigger": "finding", "text": "Face sits 2.5 stops under; see C0014 at 00:08"})
disc = txt.split("discussion ")[1].split(")")[0] if not err else ""
ok(not err and disc.startswith("d-"), f"a finding opens discussion {disc}")
err, txt = codex.call("inbox", {}, thread="codex-A")
rid = txt.split("--- message ")[1].split()[0]
err, txt = codex.call("send", {"pair_id": pair, "kind": "reply", "reply_to": rid, "text": "Agreed, lift the key light 2 stops"}, thread="codex-A")
ok(not err and disc in txt, "Codex replies inside the same discussion")
err, txt = codex.call("close_discussion", {"discussion_id": disc}, thread="codex-A")
ok(not err, "either agent closes the discussion")
err, txt = claude.call("send", {"pair_id": pair, "kind": "request", "discussion_id": disc, "text": "more"})
ok(err and "closed" in txt, "a closed discussion takes no more requests")
err, txt = claude.call("send", {"pair_id": pair, "kind": "update", "text": "token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123"})
ok(err and "credential" in txt, "credential-looking text is refused")

# A refused send leaves nothing behind and wakes no one, in both directions.
FAKE_KEY = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123"
codex_wakes = lambda: codex_calls().count("--thread codex-A")
for name, sender, thread, wake_count, receiver, rthread in [("Claude -> Codex", claude, None, codex_wakes, codex, "codex-A"),
                                                            ("Codex -> Claude", codex, "codex-A", lambda: len(received), claude, None)]:
    # Start with the receiver's inbox read, so the new request can't join an older outstanding wake.
    err, txt = receiver.call("inbox", {}, thread=rthread)
    receiver.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]}, thread=rthread)
    sender.call("set_progress", {"pair_id": pair, "text": "steady note"}, thread=thread)
    snap = lambda: (c.execute("SELECT COUNT(*) FROM messages WHERE pair_id=?", (pair,)).fetchone()[0],
                    c.execute("SELECT COUNT(*) FROM discussions WHERE pair_id=?", (pair,)).fetchone()[0],
                    c.execute("SELECT COUNT(*) FROM events WHERE pair_id=?", (pair,)).fetchone()[0],
                    c.execute("SELECT a_progress, b_progress FROM pairs WHERE id=?", (pair,)).fetchone())
    time.sleep(1.2); before, w0 = snap(), wake_count()
    err, txt = sender.call("send", {"pair_id": pair, "kind": "request", "trigger": "finding", "text": "harmless body", "progress": "key " + FAKE_KEY}, thread=thread)
    time.sleep(1.5)
    ok(err and "Nothing was sent" in txt, f"{name}: a send with a credential in its progress note is refused")
    ok(snap() == before and wake_count() == w0, f"{name}: the refused send left no message, discussion, event, progress change or wake")
    err, txt = sender.call("send", {"pair_id": pair, "kind": "request", "trigger": "finding", "text": "harmless body", "progress": "checking shadows"}, thread=thread)
    after = snap()
    ok(not err and after[0] == before[0] + 1 and after[1] == before[1] + 1, f"{name}: the corrected retry makes exactly one request")
    ok(wait(lambda: wake_count() == w0 + 1, 4), f"{name}: and one wake")
err, txt = codex.call("inbox", {}, thread="codex-A")
codex.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]}, thread="codex-A")
err, txt = claude.call("inbox")
claude.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]})

# Progress, controls from either side.
claude.call("set_progress", {"pair_id": pair, "text": "rendering the masters"})
err, txt = codex.call("progress", {"pair_id": pair}, thread="codex-A")
ok("rendering the masters" in txt, "Codex sees Claude's progress")
err, txt = codex.call("pause", {"pair_id": pair}, thread="codex-A")
ok(not err, "Codex pauses the pair")
err, txt = claude.call("send", {"pair_id": pair, "kind": "update", "text": "x"})
ok(err and "paused" in txt, "nothing is sent while paused")
err, txt = claude.call("resume", {"pair_id": pair})
ok(not err and "resumed" in txt, "Claude resumes the pair")
err, txt = codex.call("extend", {"pair_id": pair, "hours": 2}, thread="codex-A")
ok(err and "user_words" in txt, "extend needs the user's words")
before = c.execute("SELECT deadline FROM pairs WHERE id=?", (pair,)).fetchone()[0]
err, txt = codex.call("extend", {"pair_id": pair, "hours": 2, "user_words": "extend it by two hours"}, thread="codex-A")
after = c.execute("SELECT deadline FROM pairs WHERE id=?", (pair,)).fetchone()[0]
ok(not err and after - before == 7200, "extend moves the deadline by exactly 2 h")
err, txt = claude.call("set_mode", {"pair_id": pair, "mode": "lead_reviewer", "user_words": "make Codex review"})
ok(err and "stage 2" in txt, "other modes wait for stage 2")
err, txt = claude.call("status")
ok(not err and pair in txt and "open discussions" in txt, "status shows the pair")

# One wake per chat: messages sent before the chat reads share one wake; nothing repeats on a timer.
wakes = lambda: codex_calls().count("--thread codex-A")
n0 = wakes()
claude.call("send", {"pair_id": pair, "kind": "update", "text": "update zero"})
ok(wakes() == n0, "a message joins the wake still outstanding from the resume note")
err, txt = codex.call("inbox", {}, thread="codex-A")
ok("was resumed" in txt and "update zero" in txt, "that one inbox call returns both")
codex.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]}, thread="codex-A")
claude.call("send", {"pair_id": pair, "kind": "update", "text": "update one"})
claude.call("send", {"pair_id": pair, "kind": "update", "text": "update two"})
time.sleep(2)
ok(wakes() == n0 + 1, f"two messages before a read give one wake ({wakes() - n0})")
time.sleep(4)  # the old rule re-sent every second under AGENT_BRIDGE_FAST_RETRY
ok(wakes() == n0 + 1, "no timed re-send after a successful hand-off")
err, txt = codex.call("inbox", {}, thread="codex-A")
ok("update one" in txt and "update two" in txt, "one inbox call returns both")
codex.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]}, thread="codex-A")
claude.call("send", {"pair_id": pair, "kind": "update", "text": "update three"})
ok(wait(lambda: wakes() == n0 + 2, 4), "a message after the read gets a new wake")
err, txt = codex.call("inbox", {}, thread="codex-A")
codex.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]}, thread="codex-A")

# Reminder timing counts from the last real wake, not from messages that joined it.
def age_codex_wakes(secs):
    c.execute("UPDATE messages SET notified_at=notified_at-? WHERE pair_id=? AND to_client='codex' AND state='notified'", (secs, pair)); c.commit()
n = wakes()
claude.call("send", {"pair_id": pair, "kind": "update", "text": "minute 0"})
ok(wait(lambda: wakes() == n + 1, 4), "minute 0: one wake")
age_codex_wakes(360)
claude.call("send", {"pair_id": pair, "kind": "update", "text": "minute 6"})
time.sleep(1.5)
ok(wakes() == n + 1, "minute 6: joins the 6-minute-old wake")
age_codex_wakes(360)
claude.call("send", {"pair_id": pair, "kind": "update", "text": "minute 12"})
ok(wait(lambda: wakes() == n + 2, 4), "minute 12: the wake is 12 minutes old, so a fresh one goes out")
err, txt = codex.call("inbox", {}, thread="codex-A")
ok(all(m in txt for m in ("minute 0", "minute 6", "minute 12")), "one inbox returns all three")
codex.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]}, thread="codex-A")
claude.call("send", {"pair_id": pair, "kind": "update", "text": "minute 13"})
ok(wait(lambda: wakes() == n + 3, 4), "after the read, the next update wakes at once")
err, txt = codex.call("inbox", {}, thread="codex-A")
codex.call("ack", {"message_ids": [l.split()[2] for l in txt.splitlines() if l.startswith("--- message ")]}, thread="codex-A")

# Restart between inbox and ack: the recipient recovers the same message once; nobody else can.
claude.call("send", {"pair_id": pair, "kind": "update", "text": "recover me"})
err, txt = codex.call("inbox", {}, thread="codex-A")
rid = (ids_with(txt, "recover me") or [""])[0]
ok(rid.startswith("m-"), f"read {rid} without acking it")
codex.p.terminate(); codex = Mcp("codex", T)
err, txt = codex.call("inbox", {}, thread="codex-A")
ok(rid in txt and "recover me" not in txt, "after a restart inbox lists the unacknowledged id, without redelivering it as new")
err, txt = codex.call("read", {"message_id": rid, "offset": 0}, thread="codex-C")
ok(err, "another chat can't recover it")
err, txt = codex.call("inbox", {}, thread="codex-C")
ok(rid not in txt, "another chat's inbox doesn't list it")
err, txt = codex.call("read", {"message_id": rid, "offset": 0}, thread="codex-A")
ok(not err and "recover me" in txt, "the recipient recovers it with the same id")
codex.call("ack", {"message_ids": [rid]}, thread="codex-A")
err, txt = codex.call("inbox", {}, thread="codex-A")
ok(rid not in txt, "once acknowledged it is no longer listed")
err, txt = codex.call("read", {"message_id": rid, "offset": 0}, thread="codex-A")
ok(err, "and can't be recovered again")

# Failed hand-off: retried with backoff, then undelivered, still readable while the pair is valid.
open(f"{T}/codex-fail", "w").close()
n1 = wakes()
claude.call("send", {"pair_id": pair, "kind": "update", "text": "status ping"})
ok(wait(lambda: wakes() >= n1 + 2, 6), "a failed hand-off is retried")
ok(wait(lambda: c.execute("SELECT COUNT(*) FROM messages WHERE state='undelivered'").fetchone()[0] >= 1, 10), "after the last failed retry it shows as undelivered")
os.remove(f"{T}/codex-fail")
n2 = wakes(); time.sleep(2)
ok(wakes() == n2, "no more tries after undelivered")
err, txt = codex.call("inbox", {}, thread="codex-A")
ok("status ping" in txt, "an undelivered message is still readable while the pair is valid")

# Pairing code, single use.
err, txt = codex.call("pair_code", {}, thread="codex-C")
code = txt.split("Pairing code: ")[1].split()[0]
err, txt = claude.call("accept_code", {"code": code})
pair2 = txt.split()[1] if not err else ""
ok(not err and pair2.startswith("p-") and pair2 != pair, f"pairing code works ({pair2})")
err, txt = claude.call("accept_code", {"code": code})
ok(err, "a used code is refused")

# Expiry: the deadline blocks release and purges content.
claude.call("send", {"pair_id": pair2, "kind": "update", "text": "queued before expiry"})
c.execute("UPDATE pairs SET deadline=? WHERE id=?", (int(time.time()) - 1, pair2)); c.commit()
err, txt = codex.call("inbox", {"pair_id": pair2}, thread="codex-C")
ok("queued before expiry" not in txt, "an expired pair releases nothing")
ok(c.execute("SELECT COUNT(*) FROM messages WHERE pair_id=? AND body IS NOT NULL", (pair2,)).fetchone()[0] == 0, "expired pair's content purged")
err, txt = codex.call("resume", {"pair_id": pair2}, thread="codex-C")
ok(err, "an expired pair can't be resumed")

# Stop command: only a real pair id ever touches the stop folder.
victim = f"{T}/victim.txt"
open(victim, "w").write("keep me")
os.symlink(victim, f"{T}/link-to-victim")
for bad in ["../../victim.txt", victim, f"{T}/link-to-victim", "../stop/ALL", "ALL", "p-zzzzzzzz", "p-1234", "P-0000000A"]:
    r = subprocess.run([BIN, "stop", bad], env=ENV, capture_output=True, text=True)
    ok(r.returncode != 0 and open(victim).read() == "keep me", f"stop refuses {bad!r} and touches no file")
flags = lambda: sorted(os.listdir(f"{DATA}/stop")) if os.path.isdir(f"{DATA}/stop") else []
ok(flags() == [], "invalid ids wrote no flag")
r = subprocess.run([BIN, "stop", "p-00000000"], env=ENV, capture_output=True, text=True)
ok(r.returncode != 0 and "nothing was stopped" in r.stderr and flags() == [], "an unknown, well-formed id stops nothing and says so")
r = subprocess.run([BIN, "stop", pair2], env=ENV, capture_output=True, text=True)
ok(r.returncode == 0 and "written" in r.stdout and f"Confirmed: pair {pair2}" in r.stdout, "stopping a pair confirms it in the database")
r = subprocess.run([BIN, "stop", pair2], env=ENV, capture_output=True, text=True)
ok(r.returncode == 0 and "already in place" in r.stdout, "stopping it again is fine")
r = subprocess.run([BIN, "stop", "--clear", pair2], env=ENV, capture_output=True, text=True)
ok(r.returncode != 0, "--clear takes no pair id")

# Emergency stop from Terminal, while another process holds the database locked.
codex.call("send", {"pair_id": pair, "kind": "update", "text": "queued before stop"}, thread="codex-A")
lock = sqlite3.connect(f"{DATA}/bridge.sqlite", timeout=1)
lock.execute("BEGIN EXCLUSIVE")
t0 = time.time()
proc = subprocess.Popen([BIN, "stop"], env=ENV, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
ok(wait(lambda: "ALL" in flags(), 1), f"the flag is written at once despite the lock ({time.time() - t0:.2f} s)")
out, _ = proc.communicate(timeout=20)
ok("Not confirmed" in out, "with the database locked, stop says the revocation is not confirmed yet")
lock.rollback(); lock.close()
out = subprocess.run([BIN, "stop"], env=ENV, capture_output=True, text=True).stdout
ok("already in place" in out and "Confirmed in the database" in out, "run again after the lock, stop confirms it")
err, txt = claude.call("inbox")
ok("queued before stop" not in txt, "stopped pair releases nothing")
err, txt = claude.call("send", {"pair_id": pair, "kind": "update", "text": "after stop"})
ok(err, "stopped pair can't send")
err, txt = codex.call("pair_code", {}, thread="codex-A")
ok(err and "emergency stop" in txt, "no new pairs during an emergency stop")
st = subprocess.run([BIN, "status"], env=ENV, capture_output=True, text=True).stdout
ok("EMERGENCY STOP" in st and "revoked" in st, "Terminal status shows the stop")
subprocess.run([BIN, "stop", "--clear"], env=ENV, capture_output=True)
err, txt = codex.call("pair_code", {}, thread="codex-A")
ok(not err, "after --clear new pairs are allowed")

# Restart: a new process still sees the revocation.
claude.p.terminate(); claude = Mcp("claude", P1, {"CLAUDE_CODE_SESSION_ID": "claude-1", "CLAUDE_CODE_MESSAGING_SOCKET": SOCK})
err, txt = claude.call("status", {"pair_id": pair})
ok("revoked" in txt, "revocation survives a restart")

claude.p.terminate(); codex.p.terminate()
srv.close()
if not failed:
    import shutil; shutil.rmtree(T, ignore_errors=True)
print(f"\n{'ALL PASSED' if not failed else f'{failed} FAILED (scratch kept: {T})'}")
sys.exit(1 if failed else 0)
