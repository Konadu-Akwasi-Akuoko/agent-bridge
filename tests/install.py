#!/usr/bin/env python3
"""Installer test: install, doctor, uninstall and purge against fake `claude` and `codex` commands.

Everything runs in a temporary HOME, CODEX_HOME and AGENT_BRIDGE_HOME, so the real apps, their
registrations and the real data folder are never touched.
Usage: python3 tests/install.py [path/to/agent-bridge]
"""
import json, os, shutil, sqlite3, stat, subprocess, sys, tempfile, time

BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/debug/agent-bridge")
T = tempfile.mkdtemp(prefix="agent-bridge-install-")
HOME, CODEX, DATA, FAKES = f"{T}/home", f"{T}/codex", f"{T}/data", f"{T}/fakes"
for d in (HOME, CODEX, FAKES):
    os.makedirs(d)

# Fake `claude mcp …`: registrations live in a JSON file in the fake HOME.
FAKE_CLAUDE = f"{FAKES}/claude"
open(FAKE_CLAUDE, "w").write(r'''#!/usr/bin/env python3
import json, os, sys
path = os.path.join(os.environ["HOME"], ".fake-claude.json")
reg = json.load(open(path)) if os.path.exists(path) else {}
a = sys.argv[1:]
if a == ["--version"]:
    print("2.1.999 (Claude Code)"); sys.exit(0)
if a[:2] == ["mcp", "get"]:
    if os.environ.get("FAKE_FAIL") == "claude-get": print("boom: claude get failed", file=sys.stderr); sys.exit(1)
    if a[2] in reg:
        cmd = reg[a[2]]
        print(f"{a[2]}:\n  Scope: User config (available in all your projects)\n  Status: ok\n  Type: stdio\n  Command: {cmd[0]}\n  Args: {' '.join(cmd[1:])}\n  Environment:\n")
        sys.exit(0)
    print(f'No MCP server named "{a[2]}". Configured servers: ' + ", ".join(reg), file=sys.stderr); sys.exit(1)
if a[:2] == ["mcp", "add"]:
    if os.environ.get("FAKE_FAIL") == "claude-add": print("boom: claude add failed", file=sys.stderr); sys.exit(1)
    assert a[2:4] == ["--scope", "user"], a
    name, cmd = a[4], a[a.index("--") + 1:]
    if name in reg: print("already exists", file=sys.stderr); sys.exit(1)
    reg[name] = cmd; json.dump(reg, open(path, "w")); sys.exit(0)
if a[:2] == ["mcp", "remove"]:
    name = a[-1]
    if name not in reg: print("No MCP server found with name: " + name, file=sys.stderr); sys.exit(1)
    del reg[name]; json.dump(reg, open(path, "w")); sys.exit(0)
print("fake claude: unexpected " + " ".join(a), file=sys.stderr); sys.exit(2)
''')

# Fake `codex mcp …`: edits $CODEX_HOME/config.toml the way the real one adds a section.
FAKE_CODEX = f"{FAKES}/codex"
open(FAKE_CODEX, "w").write(r'''#!/usr/bin/env python3
import json, os, re, sys
path = os.path.join(os.environ["CODEX_HOME"], "config.toml")
toml = open(path).read() if os.path.exists(path) else ""
a = sys.argv[1:]
if a == ["--version"]:
    print("codex-cli 0.0.0-fake"); sys.exit(0)
if a[:1] == ["queue"]:
    sys.exit(0)
if a[:2] == ["mcp", "add"]:
    if os.environ.get("FAKE_FAIL") == "codex-add": print("boom: codex add failed", file=sys.stderr); sys.exit(1)
    name, cmd = a[2], a[a.index("--") + 1:]
    if f"[mcp_servers.{name}]" in toml: print("already exists", file=sys.stderr); sys.exit(1)
    toml += f"\n[mcp_servers.{name}]\ncommand = {json.dumps(cmd[0])}\nargs = {json.dumps(cmd[1:])}\n"
    open(path, "w").write(toml); sys.exit(0)
if a[:2] == ["mcp", "get"]:
    name = a[2]
    if os.environ.get("FAKE_WARN"): print("WARNING: proceeding, even though we could not update PATH", file=sys.stderr)
    m = re.search(r"\[mcp_servers\." + re.escape(name) + r"\]\ncommand = (.*)\nargs = (.*)\n", toml)
    if not m: print(f"Error: No MCP server named '{name}' found.", file=sys.stderr); sys.exit(1)
    assert a[3:] == ["--json"], a
    print(json.dumps({"name": name, "enabled": True, "transport": {"type": "stdio", "command": json.loads(m.group(1)), "args": json.loads(m.group(2))}}))
    sys.exit(0)
if a[:2] == ["mcp", "remove"]:
    if os.environ.get("FAKE_FAIL") == "codex-remove": print("boom: codex remove failed", file=sys.stderr); sys.exit(1)
    name = a[2]
    new = re.sub(r"\n?\[mcp_servers\." + re.escape(name) + r"\]\n(?:[^\[\n][^\n]*\n?)*", "\n", toml)
    if new == toml: print("No MCP server named " + name, file=sys.stderr); sys.exit(1)
    open(path, "w").write(new); sys.exit(0)
print("fake codex: unexpected " + " ".join(a), file=sys.stderr); sys.exit(2)
''')
for f in (FAKE_CLAUDE, FAKE_CODEX):
    os.chmod(f, 0o755)

# Unrelated registrations that every step must leave alone.
json.dump({"other-server": ["/opt/other", "serve"]}, open(f"{HOME}/.fake-claude.json", "w"))
OTHER_TOML = 'model = "gpt-test"\n\n[mcp_servers.other-server]\ncommand = "/opt/other"\nargs = ["serve"]\n'
open(f"{CODEX}/config.toml", "w").write(OTHER_TOML)

ENV = {k: v for k, v in os.environ.items() if not k.startswith("CLAUDE_CODE_")}
ENV.update(HOME=HOME, CODEX_HOME=CODEX, AGENT_BRIDGE_HOME=DATA,
           AGENT_BRIDGE_CLAUDE_BIN=FAKE_CLAUDE, AGENT_BRIDGE_CODEX_BIN=FAKE_CODEX,
           PATH="/usr/bin:/bin")  # no real claude or codex can be reached
INSTALLED = f"{HOME}/.local/bin/agent-bridge"

failed = 0
LAST = [""]
def ok(cond, label):
    global failed
    print(("PASS " if cond else "FAIL ") + label)
    if not cond: print("     last output: " + LAST[0].strip().replace("\n", "\n     "))
    if not cond:
        failed += 1

def run(*args, env=None, binary=None):
    r = subprocess.run([binary or BIN, *args], env=dict(ENV, **(env or {})), capture_output=True, text=True, timeout=60)
    LAST[0] = r.stdout + r.stderr
    return r.returncode, r.stdout + r.stderr

def claude_reg():
    return json.load(open(f"{HOME}/.fake-claude.json"))

def codex_toml():
    return open(f"{CODEX}/config.toml").read()

def others_intact():
    return claude_reg().get("other-server") == ["/opt/other", "serve"] and OTHER_TOML.strip() in codex_toml()

# Install.
code, out = run("install")
ok(code == 0 and os.access(INSTALLED, os.X_OK), "install copies the binary to ~/.local/bin")
ok(claude_reg().get("agent-bridge") == [INSTALLED, "mcp", "--client", "claude"], "install registers with Claude Code at user scope")
ok(codex_toml().count("[mcp_servers.agent-bridge]") == 1 and INSTALLED in codex_toml(), "install registers with Codex")
ok(others_intact(), "install leaves unrelated registrations alone")
ok(stat.S_IMODE(os.stat(DATA).st_mode) == 0o700 and os.path.exists(f"{DATA}/.agent-bridge"), "the data folder is private and marked as the bridge's")

code, out = run("install")
ok(code == 0 and "already registered" in out and codex_toml().count("[mcp_servers.agent-bridge]") == 1, "installing again changes nothing")

# Doctor in a fresh Terminal: nothing observed yet is not a failure.
code, out = run("doctor")
ok(code == 0 and "FAIL" not in out, "doctor passes a fresh install")
ok("NOT OBSERVED" in out and "PASS" in out, "doctor marks what it hasn't seen yet as NOT OBSERVED")
code, out = run("doctor", "--live")
ok(code == 1 and "FAIL" in out, "doctor --live fails (exit 1) until both apps have been seen")

# A Codex call with a threadId, then a Claude session start, are recorded for doctor.
os.makedirs(f"{HOME}/.claude/sessions", exist_ok=True)
db = sqlite3.connect(f"{CODEX}/state_5.sqlite")
db.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT, title TEXT, name TEXT, source TEXT, archived INTEGER, updated_at INTEGER)")
db.execute("INSERT INTO threads VALUES ('codex-A', ?, 'chat', NULL, 'vscode', 0, ?)", (T, int(time.time())))
db.commit(); db.close()

def mcp_session(client, calls, extra=None):
    p = subprocess.Popen([INSTALLED, "mcp", "--client", client], env=dict(ENV, **(extra or {})), cwd=T,
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    lines = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}]
    for i, (name, meta) in enumerate(calls):
        lines.append({"jsonrpc": "2.0", "id": i + 2, "method": "tools/call", "params": {"name": name, "arguments": {}, "_meta": meta}})
    out, _ = p.communicate("".join(json.dumps(l) + "\n" for l in lines), timeout=30)
    return out

mcp_session("codex", [("whoami", {"threadId": "no-such-thread"}), ("whoami", {"thread_id": ""})])
code, out = run("doctor")
line = [l for l in out.splitlines() if "threadId" in l]
ok(line and line[0].startswith("NOT OBSERVED"), "a call with an unknown thread id isn't counted as Codex working")
mcp_session("codex", [("whoami", {"threadId": "codex-A"})])
code, out = run("doctor")
line = [l for l in out.splitlines() if "threadId" in l]
ok(code == 0 and line and line[0].startswith("PASS"), "doctor sees Codex's threadId after one call")
mcp_session("claude", [], {"CLAUDE_CODE_SESSION_ID": "claude-0", "CLAUDE_CODE_MESSAGING_SOCKET": f"{T}/no.sock"})
code, out = run("doctor")
ok(code == 0 and any(l.startswith("NOT OBSERVED") and "Claude Code chats" in l for l in out.splitlines()),
   "a server started only to be checked (no tool call, as `claude mcp get` does) isn't counted as a chat")
json.dump({"pid": os.getpid(), "sessionId": "claude-1", "messagingSocketPath": f"{T}/no.sock"}, open(f"{HOME}/.claude/sessions/{os.getpid()}.json", "w"))
mcp_session("claude", [("whoami", None)], {"CLAUDE_CODE_SESSION_ID": "claude-1", "CLAUDE_CODE_MESSAGING_SOCKET": f"{T}/no.sock"})
code, out = run("doctor", "--live")
ok(code == 0 and "FAIL" not in out, "doctor --live passes once both apps were seen")
code, out = run("doctor", env={"CLAUDE_CODE_MESSAGING_SOCKET": f"{T}/no.sock"})
ok(code == 1 and any(l.startswith("FAIL") and "inbox" in l for l in out.splitlines()), "doctor fails an unreachable Claude inbox in a Claude shell")

# A registration under the name that isn't this installation is reported, never overwritten.
reg = claude_reg(); good = reg["agent-bridge"]; reg["agent-bridge"] = ["/opt/elsewhere/agent-bridge", "mcp", "--client", "claude"]
json.dump(reg, open(f"{HOME}/.fake-claude.json", "w"))
code, out = run("doctor")
ok(code == 1 and any(l.startswith("FAIL") and "registered differently" in l for l in out.splitlines()), "doctor fails a registration that points elsewhere")
code, out = run("install")
ok(code == 1 and "isn't this one" in out and claude_reg()["agent-bridge"][0] == "/opt/elsewhere/agent-bridge", "install refuses to overwrite it")
reg["agent-bridge"] = good; json.dump(reg, open(f"{HOME}/.fake-claude.json", "w"))
code, out = run("doctor", env={"FAKE_WARN": "1"})
ok(any(l.startswith("PASS") and "Codex registration" in l for l in out.splitlines()), "a warning from codex on stderr doesn't break the registration check")
code, out = run("doctor", env={"FAKE_FAIL": "claude-get"})
ok(code == 1 and "boom: claude get failed" in out, "a failing check is a FAIL, not a missing registration")

# A failing step stops install with the app's own error, and a retry finishes the job.
code, out = run("uninstall")
ok(code == 0 and "agent-bridge" not in claude_reg() and "[mcp_servers.agent-bridge]" not in codex_toml(), "uninstall removes both registrations")
ok(not os.path.exists(INSTALLED) and os.path.exists(f"{DATA}/bridge.sqlite"), "uninstall removes the binary and keeps the data")
ok(others_intact(), "uninstall leaves unrelated registrations alone")
code, out = run("uninstall")
ok(code == 0 and "nothing removed" in out and others_intact(), "uninstalling twice is harmless")
run("install")
code, out = run("uninstall", env={"FAKE_FAIL": "codex-remove"})
ok(code == 1 and "incomplete" in out and "boom: codex remove failed" in out, "a failed removal makes uninstall fail and says why")
ok("[mcp_servers.agent-bridge]" in codex_toml(), "and the registration it couldn't remove is still there")
code, out = run("uninstall")
ok(code == 0 and "[mcp_servers.agent-bridge]" not in codex_toml(), "running uninstall again finishes it")
code, out = run("install", env={"FAKE_FAIL": "codex-add"})
ok(code != 0 and "boom: codex add failed" in out, "a failed Codex registration fails install and says why")
ok("agent-bridge" in claude_reg() and others_intact(), "the step that worked stays, nothing else changed")
code, out = run("install")
ok(code == 0 and "[mcp_servers.agent-bridge]" in codex_toml() and "already registered" in out, "running install again completes it")

# Purge refuses while a bridge process still has the database open.
holder = subprocess.Popen([BIN, "mcp", "--client", "codex"], env=ENV, cwd=T, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True)
holder.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}) + "\n"); holder.stdin.flush()
time.sleep(1)
code, out = run("uninstall", "--purge")
ok(code == 1 and "still running" in out and os.path.exists(f"{DATA}/bridge.sqlite"), "purge refuses while a bridge process runs")
holder.stdin.close(); holder.wait(timeout=10)
run("install")

# Purge deletes only the bridge's own files.
open(f"{DATA}/sentinel.txt", "w").write("not the bridge's")
open(f"{DATA}/.agent-bridge.tmp-backup", "w").write("a user's file with a marker-like name")
open(f"{DATA}/bridge.lock", "w").write("a user's file the bridge doesn't make")
os.makedirs(f"{DATA}/stop", exist_ok=True)
open(f"{DATA}/stop/ALL", "w").write("1")
open(f"{DATA}/stop/notes.txt", "w").write("not a flag")
code, out = run("uninstall", "--purge")
left = sorted(os.listdir(DATA)) if os.path.isdir(DATA) else []
ok(code == 0 and left == [".agent-bridge", ".agent-bridge.tmp-backup", "bridge.lock", "sentinel.txt", "stop"] and os.listdir(f"{DATA}/stop") == ["notes.txt"], f"purge keeps files it doesn't own ({left})")
ok(open(f"{DATA}/sentinel.txt").read() == "not the bridge's", "the unrelated file is untouched")
ok(others_intact(), "purge leaves unrelated registrations alone")
code, out = run("uninstall", "--purge")
ok(code == 0 and os.path.exists(f"{DATA}/sentinel.txt"), "purging twice is harmless")

# A stop folder swapped for a link is never followed.
OUTSIDE = f"{T}/outside-stop"; os.makedirs(OUTSIDE); open(f"{OUTSIDE}/ALL", "w").write("someone else's")
os.remove(f"{DATA}/stop/notes.txt"); os.rmdir(f"{DATA}/stop"); os.symlink(OUTSIDE, f"{DATA}/stop")
run("install"); code, out = run("uninstall", "--purge")
ok(os.path.exists(f"{OUTSIDE}/ALL") and os.path.islink(f"{DATA}/stop"), "purge doesn't follow a stop folder that is a link")
os.remove(f"{DATA}/stop"); os.makedirs(f"{DATA}/stop"); open(f"{DATA}/stop/notes.txt", "w").write("x")

# A v0.4.0 marker (written before the format line) still counts.
open(f"{DATA}/.agent-bridge", "w").write("This folder belongs to agent-bridge. `agent-bridge uninstall --purge` deletes only its own files here.\n")
code, out = run("doctor")
ok("isn't agent-bridge's" not in out, "a marker written by v0.4.0 is still accepted")

os.remove(f"{DATA}/sentinel.txt"); os.remove(f"{DATA}/stop/notes.txt"); os.remove(f"{DATA}/.agent-bridge.tmp-backup"); os.remove(f"{DATA}/bridge.lock")
run("install"); run("uninstall", "--purge")
ok(not os.path.exists(DATA), "purge removes the data folder when nothing else is in it")

# A folder that isn't the bridge's is never claimed or purged.
def snapshot(d):
    out = {}
    for root, dirs, files in os.walk(d):
        for n in dirs + files:
            p = os.path.join(root, n); st = os.lstat(p)
            out[os.path.relpath(p, d)] = (stat.S_IMODE(st.st_mode), st.st_size, os.readlink(p) if os.path.islink(p) else None)
    return out, stat.S_IMODE(os.stat(d).st_mode)
def foreign_db(path):
    f = sqlite3.connect(path); f.execute("CREATE TABLE notes (x TEXT)"); f.execute("INSERT INTO notes VALUES ('mine')"); f.commit(); f.close()

STRANGER = f"{T}/stranger"
os.makedirs(STRANGER); os.chmod(STRANGER, 0o755)
open(f"{STRANGER}/bridge.sqlite-wal", "w").write("someone else's")
foreign_db(f"{STRANGER}/bridge.sqlite")
before = snapshot(STRANGER)
code, out = run("doctor", env={"AGENT_BRIDGE_HOME": STRANGER})
ok(code == 1 and "isn't agent-bridge's data folder" in out and snapshot(STRANGER) == before, "doctor on a foreign folder changes nothing in it (no marker, same mode)")
code, out = run("uninstall", "--purge", env={"AGENT_BRIDGE_HOME": STRANGER})
ok(snapshot(STRANGER) == before and "not treated as the bridge's" in out, "purge leaves a folder without the marker alone")

# A marker that is a link, or a marker beside someone else's database, authorizes nothing.
REAL_MARKER = f"{T}/elsewhere/.agent-bridge"
os.makedirs(os.path.dirname(REAL_MARKER)); open(REAL_MARKER, "w").write("agent-bridge-data 1\n")
LINKED = f"{T}/linked"; os.makedirs(LINKED); foreign_db(f"{LINKED}/bridge.sqlite"); os.symlink(REAL_MARKER, f"{LINKED}/.agent-bridge")
before = snapshot(LINKED)
code, out = run("doctor", env={"AGENT_BRIDGE_HOME": LINKED})
ok(code == 1 and snapshot(LINKED) == before, "doctor refuses a linked marker")
code, out = run("uninstall", "--purge", env={"AGENT_BRIDGE_HOME": LINKED})
ok(snapshot(LINKED) == before, "purge ignores a linked marker")
MIXED = f"{T}/mixed"; os.makedirs(MIXED); foreign_db(f"{MIXED}/bridge.sqlite"); open(f"{MIXED}/.agent-bridge", "w").write("agent-bridge-data 1\n")
before = snapshot(MIXED)
code, out = run("uninstall", "--purge", env={"AGENT_BRIDGE_HOME": MIXED})
ok(code == 1 and "not a bridge database" in out and snapshot(MIXED) == before, "purge refuses a marker beside a foreign database")
code, out = run("doctor", env={"AGENT_BRIDGE_HOME": MIXED})
ok(code == 1 and snapshot(MIXED) == before, "and doctor doesn't touch that database")

# A marker beside an empty-schema database of another application: nothing is changed.
EMPTYFOREIGN = f"{T}/empty-foreign"; os.makedirs(EMPTYFOREIGN); open(f"{EMPTYFOREIGN}/.agent-bridge", "w").write("agent-bridge-data 1\n")
f = sqlite3.connect(f"{EMPTYFOREIGN}/bridge.sqlite"); f.execute("PRAGMA application_id=7"); f.commit(); f.close()
raw = open(f"{EMPTYFOREIGN}/bridge.sqlite", "rb").read(); before = snapshot(EMPTYFOREIGN)
code, out = run("doctor", env={"AGENT_BRIDGE_HOME": EMPTYFOREIGN})
ok(code == 1 and "not an agent-bridge database" in out and snapshot(EMPTYFOREIGN) == before and open(f"{EMPTYFOREIGN}/bridge.sqlite", "rb").read() == raw,
   "an empty-schema database of another application is refused untouched")

# An emergency stop before the bridge ever ran makes the folder the bridge's, and it works after.
FIRST = f"{T}/first-stop"
code, out = run("stop", env={"AGENT_BRIDGE_HOME": FIRST})
ok(os.path.exists(f"{FIRST}/stop/ALL") and os.path.exists(f"{FIRST}/.agent-bridge"), "stop before first use writes its flag in a marked folder")
code, out = run("doctor", env={"AGENT_BRIDGE_HOME": FIRST})
ok("isn't agent-bridge's" not in out and "data folder" in out and not any(l.startswith("FAIL") and "data folder" in l for l in out.splitlines()), "and the bridge still opens that folder")
code, out = run("stop", "--clear", env={"AGENT_BRIDGE_HOME": FIRST})
ok(code == 0 and not os.path.exists(f"{FIRST}/stop/ALL"), "and stop --clear lifts it")

# Processes starting at once all get the same folder.
RACE = f"{T}/race"
procs = [subprocess.Popen([BIN, "status"], env=dict(ENV, AGENT_BRIDGE_HOME=RACE), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) for _ in range(8)]
outs = [p.communicate(timeout=30) for p in procs]
ok(all(p.returncode == 0 for p in procs), "eight processes starting at once on a new folder all succeed" + ("" if all(p.returncode == 0 for p in procs) else f" ({[o[0][:120] for o in outs]})"))
ok(sorted(n for n in os.listdir(RACE) if n.startswith(".agent-bridge")) == [".agent-bridge"], "and leave one marker, no temporary files")

# A data folder given as a relative path is purged all the way.
os.makedirs(f"{T}/rel", exist_ok=True)
r = subprocess.run([BIN, "status"], env=dict(ENV, AGENT_BRIDGE_HOME="data-rel"), cwd=f"{T}/rel", capture_output=True, text=True)
r = subprocess.run([BIN, "uninstall", "--purge"], env=dict(ENV, AGENT_BRIDGE_HOME="data-rel"), cwd=f"{T}/rel", capture_output=True, text=True)
ok(r.returncode == 0 and not os.path.exists(f"{T}/rel/data-rel"), "purge of a relative data folder removes it" + ("" if r.returncode == 0 else f" ({r.stdout + r.stderr})"))

# The data folder given as a link is refused.
os.makedirs(f"{T}/real-data"); os.symlink(f"{T}/real-data", f"{T}/data-link")
code, out = run("doctor", env={"AGENT_BRIDGE_HOME": f"{T}/data-link"})
ok(code == 1 and "symbolic link" in out and os.listdir(f"{T}/real-data") == [], "a data folder that is a link is refused")
ok(others_intact(), "unrelated registrations survive every step")

if not failed:
    shutil.rmtree(T, ignore_errors=True)
print(f"\n{'ALL PASSED' if not failed else f'{failed} FAILED (scratch kept: {T})'}")
sys.exit(1 if failed else 0)
