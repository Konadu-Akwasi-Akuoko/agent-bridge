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
    if a[2] in reg: print(a[2] + ": " + " ".join(reg[a[2]])); sys.exit(0)
    print("No MCP server found with name: " + a[2], file=sys.stderr); sys.exit(1)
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
if a[:2] == ["mcp", "remove"]:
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
def ok(cond, label):
    global failed
    print(("PASS " if cond else "FAIL ") + label)
    if not cond:
        failed += 1

def run(*args, env=None, binary=None):
    r = subprocess.run([binary or BIN, *args], env=dict(ENV, **(env or {})), capture_output=True, text=True, timeout=60)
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
ok(code != 0 and "FAIL" in out, "doctor --live fails until both apps have been seen")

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

mcp_session("codex", [("whoami", {"threadId": "codex-A"})])
code, out = run("doctor")
line = [l for l in out.splitlines() if "threadId" in l]
ok(code == 0 and line and line[0].startswith("PASS"), "doctor sees Codex's threadId after one call")
json.dump({"pid": os.getpid(), "sessionId": "claude-1", "messagingSocketPath": f"{T}/no.sock"}, open(f"{HOME}/.claude/sessions/{os.getpid()}.json", "w"))
mcp_session("claude", [("whoami", None)], {"CLAUDE_CODE_SESSION_ID": "claude-1", "CLAUDE_CODE_MESSAGING_SOCKET": f"{T}/no.sock"})
code, out = run("doctor", "--live")
ok(code == 0 and "FAIL" not in out, "doctor --live passes once both apps were seen")
code, out = run("doctor", env={"CLAUDE_CODE_MESSAGING_SOCKET": f"{T}/no.sock"})
ok(code != 0 and any(l.startswith("FAIL") and "inbox" in l for l in out.splitlines()), "doctor fails an unreachable Claude inbox in a Claude shell")

# A failing step stops install with the app's own error, and a retry finishes the job.
code, out = run("uninstall")
ok(code == 0 and "agent-bridge" not in claude_reg() and "[mcp_servers.agent-bridge]" not in codex_toml(), "uninstall removes both registrations")
ok(not os.path.exists(INSTALLED) and os.path.exists(f"{DATA}/bridge.sqlite"), "uninstall removes the binary and keeps the data")
ok(others_intact(), "uninstall leaves unrelated registrations alone")
code, out = run("uninstall")
ok(code == 0 and "nothing removed" in out and others_intact(), "uninstalling twice is harmless")
code, out = run("install", env={"FAKE_FAIL": "codex-add"})
ok(code != 0 and "boom: codex add failed" in out, "a failed Codex registration fails install and says why")
ok("agent-bridge" in claude_reg() and others_intact(), "the step that worked stays, nothing else changed")
code, out = run("install")
ok(code == 0 and "[mcp_servers.agent-bridge]" in codex_toml() and "already registered" in out, "running install again completes it")

# Purge deletes only the bridge's own files.
open(f"{DATA}/sentinel.txt", "w").write("not the bridge's")
os.makedirs(f"{DATA}/stop", exist_ok=True)
open(f"{DATA}/stop/ALL", "w").write("1")
open(f"{DATA}/stop/notes.txt", "w").write("not a flag")
code, out = run("uninstall", "--purge")
left = sorted(os.listdir(DATA)) if os.path.isdir(DATA) else []
ok(code == 0 and left == ["sentinel.txt", "stop"] and os.listdir(f"{DATA}/stop") == ["notes.txt"], f"purge keeps files it doesn't own ({left})")
ok(open(f"{DATA}/sentinel.txt").read() == "not the bridge's", "the unrelated file is untouched")
ok(others_intact(), "purge leaves unrelated registrations alone")
code, out = run("uninstall", "--purge")
ok(code == 0 and os.path.exists(f"{DATA}/sentinel.txt"), "purging twice is harmless")

os.remove(f"{DATA}/sentinel.txt"); os.remove(f"{DATA}/stop/notes.txt")
run("install"); run("uninstall", "--purge")
ok(not os.path.exists(DATA), "purge removes the data folder when nothing else is in it")

# A folder that isn't the bridge's is never purged.
STRANGER = f"{T}/stranger"
os.makedirs(STRANGER)
open(f"{STRANGER}/bridge.sqlite-wal", "w").write("someone else's")
code, out = run("uninstall", "--purge", env={"AGENT_BRIDGE_HOME": STRANGER})
ok(os.path.exists(f"{STRANGER}/bridge.sqlite-wal") and "not the bridge's" in out, "purge refuses a folder without the bridge's marker")
ok(others_intact(), "unrelated registrations survive every step")

if not failed:
    shutil.rmtree(T, ignore_errors=True)
print(f"\n{'ALL PASSED' if not failed else f'{failed} FAILED (scratch kept: {T})'}")
sys.exit(1 if failed else 0)
