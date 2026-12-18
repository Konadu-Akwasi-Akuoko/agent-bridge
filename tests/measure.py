#!/usr/bin/env python3
"""Measure agent-bridge's cost on this Mac: processes, idle CPU and memory, wake latency, and memory
over many pair/disconnect cycles.

Runs the real binary against a fake Codex and a fake Claude inbox (nothing touches the real apps).
Usage: python3 tests/measure.py [path/to/agent-bridge] [--idle SECONDS]
Prints a Markdown report. Build with `cargo build --release` first and pass target/release/agent-bridge.

Method:
- Processes: one bridge process per Claude chat, plus one per Codex app server (the fake runs one).
- Idle CPU: `ps -o time=` (CPU time used) read at the start and end of an idle window; CPU % is the
  difference over the window's length. Memory is `ps -o rss=` at the end of the window.
- Delivery: the clock starts just before `send` in the Claude chat. Wake: until the fake
  `codex queue` call for that chat's thread is recorded (the fake codex is a shell script, so its
  start-up time is included). Arrival: until that chat's `inbox` returns the probe's own text.
- Cycles: 50 pairs made and disconnected in a row, alternating which app pairs and which
  disconnects, with one message each way per pair; memory sampled every 0.1 s for the peak.
"""
import json, os, socket, sqlite3, statistics, subprocess, sys, tempfile, threading, time

args = [a for a in sys.argv[1:] if not a.startswith("--")]
BIN = os.path.abspath(args[0] if args else "target/release/agent-bridge")
IDLE = int(sys.argv[sys.argv.index("--idle") + 1]) if "--idle" in sys.argv else 30
T = tempfile.mkdtemp(prefix="agent-bridge-measure-")
HOME, CODEX, DATA, P1 = f"{T}/home", f"{T}/codex", f"{T}/data", f"{T}/work/project"
for d in (HOME, CODEX, DATA, f"{P1}/.git"):
    os.makedirs(d, exist_ok=True)
SOCK, CALLS, FAKE = f"{T}/claude.sock", f"{T}/codex-calls.log", f"{T}/fake-codex"
with open(FAKE, "w") as f:
    f.write(f'#!/bin/sh\nprintf "%s\\n" "$*" >> "{CALLS}"\nexit 0\n')
os.chmod(FAKE, 0o755)
db = sqlite3.connect(f"{CODEX}/state_5.sqlite")
db.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT, title TEXT, name TEXT, source TEXT, archived INTEGER, updated_at INTEGER)")
db.executemany("INSERT INTO threads VALUES (?,?,?,?,?,?,?)", [(f"codex-{i}", P1, f"chat {i}", None, "vscode", 0, int(time.time())) for i in range(1, 10)])
db.commit(); db.close()

srv = socket.socket(socket.AF_UNIX); srv.bind(SOCK); srv.listen(16)
claude_wakes = []  # when each wake reached the fake Claude inbox
def serve():
    while True:
        try:
            c, _ = srv.accept()
        except OSError:
            return
        while c.recv(65536):
            pass
        c.close()
        claude_wakes.append(time.perf_counter())
threading.Thread(target=serve, daemon=True).start()

ENV = dict(os.environ, HOME=HOME, CODEX_HOME=CODEX, AGENT_BRIDGE_HOME=DATA, AGENT_BRIDGE_CODEX_BIN=FAKE)
for k in ("CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_MESSAGING_SOCKET", "AGENT_BRIDGE_FAST_RETRY"):
    ENV.pop(k, None)

class Mcp:
    def __init__(self, client, extra=None):
        self.p = subprocess.Popen([BIN, "mcp", "--client", client], cwd=P1, env=dict(ENV, **(extra or {})),
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "m", "version": "0"}})
    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n"); self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())
    def call(self, name, args=None, thread=None):
        params = {"name": name, "arguments": args or {}}
        if thread: params["_meta"] = {"threadId": thread}
        r = self.rpc("tools/call", params)["result"]
        if r["isError"]:
            raise RuntimeError(r["content"][0]["text"])
        return r["content"][0]["text"]

def claude(i):
    return Mcp("claude", {"CLAUDE_CODE_SESSION_ID": f"claude-{i}", "CLAUDE_CODE_MESSAGING_SOCKET": SOCK})

def secs(cpu):
    """`ps -o time=` value ([[dd-]hh:]mm:ss.ss) in seconds."""
    days, _, rest = cpu.rpartition("-")
    total = 0.0
    for part in rest.split(":"):
        total = total * 60 + float(part)
    return total + (int(days) * 86400 if days else 0)

def sample(pids):
    out = subprocess.run(["/bin/ps", "-o", "pid=,rss=,time=", "-p", ",".join(map(str, pids))], capture_output=True, text=True).stdout
    return {int(p): (int(r), secs(t)) for p, r, t in (l.split() for l in out.splitlines() if l.strip())}

def idle(procs, label):
    pids = [m.p.pid for m in procs]
    a = sample(pids); t0 = time.time()
    time.sleep(IDLE)
    b = sample(pids); dt = time.time() - t0
    cpu = [(b[p][1] - a[p][1]) / dt * 100 for p in pids]
    rss = [b[p][0] / 1024 for p in pids]
    return f"| {label} | {len(pids)} | {max(cpu):.3f} % | {sum(cpu):.3f} % | {max(rss):.1f} MB | {sum(rss):.1f} MB |"

def ms(x):
    return f"{x * 1000:.1f} ms"

rows, notes = [], []
codex = Mcp("codex")
chats = [claude(1)]
rows.append(idle([codex] + chats, "0 pairs, 1 Claude chat"))

pairs = [chats[0].call("pair", {"session": "codex-1"}).split()[1]]
rows.append(idle([codex] + chats, "1 pair"))

for i in (2, 3):
    chats.append(claude(i))
    pairs.append(chats[-1].call("pair", {"session": f"codex-{i}"}).split()[1])
chats.append(claude(4))  # an unrelated chat with no pair
rows.append(idle([codex] + chats, "3 pairs + 1 unpaired chat"))

# Wake latency: send in Claude -> codex queue recorded; then the Codex inbox round trip.
def drain(thread):
    txt = codex.call("inbox", {}, thread=thread)
    ids = sorted(set(w for w in txt.replace("(", " ").replace(")", " ").split() if w.startswith("m-") and len(w) == 14))
    codex.call("ack", {"message_ids": ids}, thread=thread)
for i in range(1, len(pairs) + 1):
    drain(f"codex-{i}")  # the pairing announcements, so each probe gets its own wake
wake, arrive, read = [], [], []
def calls():
    return open(CALLS).read().splitlines() if os.path.exists(CALLS) else []
for k in range(20):
    text = f"latency probe {k}"
    before = len(calls())
    t0 = time.perf_counter()
    chats[0].call("send", {"pair_id": pairs[0], "kind": "update", "text": text})
    while not any("--thread codex-1" in l for l in calls()[before:]):
        if time.perf_counter() - t0 > 5:
            raise RuntimeError("no wake for codex-1 within 5 s")
        time.sleep(0.001)
    wake.append(time.perf_counter() - t0)
    while True:
        t1 = time.perf_counter()
        txt = codex.call("inbox", {}, thread="codex-1")
        if text in txt:
            read.append(time.perf_counter() - t1)
            break
        if time.perf_counter() - t0 > 5:
            raise RuntimeError("probe never arrived in the inbox")
    arrive.append(time.perf_counter() - t0)
    drain("codex-1")

# The other way: send in Codex -> the Claude chat's inbox socket gets the wake -> its inbox shows it.
def drain_claude(m):
    txt = m.call("inbox", {})
    ids = sorted(set(w for w in txt.replace("(", " ").replace(")", " ").split() if w.startswith("m-") and len(w) == 14))
    if ids:
        m.call("ack", {"message_ids": ids})
drain_claude(chats[0])
cwake, carrive = [], []
for k in range(20):
    text = f"reverse probe {k}"
    before = len(claude_wakes)
    t0 = time.perf_counter()
    codex.call("send", {"pair_id": pairs[0], "kind": "update", "text": text}, thread="codex-1")
    while len(claude_wakes) == before:
        if time.perf_counter() - t0 > 5:
            raise RuntimeError("no Claude wake within 5 s")
        time.sleep(0.001)
    cwake.append(claude_wakes[before] - t0)
    while text not in chats[0].call("inbox", {}):
        if time.perf_counter() - t0 > 5:
            raise RuntimeError("reverse probe never arrived in the Claude inbox")
    carrive.append(time.perf_counter() - t0)
    drain_claude(chats[0])

# 50 pair/disconnect cycles between a fresh Claude chat and one Codex thread. Odd cycles are paired
# from Codex and disconnected from Claude, even ones the other way, and each pair carries one
# message each way, so both processes do the work.
cyc = claude(9)
watch = [cyc.p.pid, codex.p.pid]
start = sample(watch)
peak = {p: 0 for p in watch}
stop = threading.Event()
def peaks():
    while not stop.is_set():
        for p, (r, _) in sample(watch).items():
            peak[p] = max(peak[p], r)
        time.sleep(0.1)
th = threading.Thread(target=peaks); th.start()
t0 = time.time()
rounds = []
for _ in range(2):
    for k in range(50):
        if k % 2:
            pid = codex.call("pair", {"session": "claude-9"}, thread="codex-9").split()[1]
        else:
            pid = cyc.call("pair", {"session": "codex-9"}).split()[1]
        cyc.call("send", {"pair_id": pid, "kind": "update", "text": f"cycle {k} from Claude"})
        codex.call("send", {"pair_id": pid, "kind": "update", "text": f"cycle {k} from Codex"}, thread="codex-9")
        if k % 2:
            cyc.call("disconnect", {"pair_id": pid})
        else:
            codex.call("disconnect", {"pair_id": pid}, thread="codex-9")
    time.sleep(1)
    rounds.append(sample(watch))
took = time.time() - t0
stop.set(); th.join()
end = rounds[-1]

chip = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip()
osv = subprocess.run(["sw_vers", "-productVersion"], capture_output=True, text=True).stdout.strip()
ver = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()
print(f"## Measurements ({ver}, {chip}, macOS {osv})\n")
print(f"Idle window {IDLE} s per row. CPU from `ps -o time=` before and after; memory is `ps -o rss=` at the end.\n")
print("| Setup | Bridge processes | CPU, busiest process | CPU, all | Memory, largest | Memory, all |")
print("|---|---:|---:|---:|---:|---:|")
print("\n".join(rows))
print(f"\nClaude to Codex, over 20 messages, timed from just before `send`: wake (codex queue for the chat's thread, fake codex included) median {ms(statistics.median(wake))}, max {ms(max(wake))}; "
      f"arrival (the chat's inbox shows the message) median {ms(statistics.median(arrive))}, max {ms(max(arrive))}.")
print(f"Codex to Claude, the same way: wake (the chat's inbox socket received it) median {ms(statistics.median(cwake))}, max {ms(max(cwake))}; "
      f"arrival median {ms(statistics.median(carrive))}, max {ms(max(carrive))}.")
print(f"Codex `inbox` call that returned the message: median {ms(statistics.median(read))}, max {ms(max(read))}.")
mb = lambda s, p: f"{s[p][0] / 1024:.1f}"
print(f"\nTwo rounds of 50 pair/disconnect cycles (alternating sides, one message each way) in {took:.1f} s. Memory (start -> after 50 -> after 100, peak):")
print(f"Claude process {mb(start, cyc.p.pid)} -> {mb(rounds[0], cyc.p.pid)} -> {mb(rounds[1], cyc.p.pid)} MB, peak {peak[cyc.p.pid] / 1024:.1f} MB; "
      f"Codex process {mb(start, codex.p.pid)} -> {mb(rounds[0], codex.p.pid)} -> {mb(rounds[1], codex.p.pid)} MB, peak {peak[codex.p.pid] / 1024:.1f} MB.")

for m in [codex, cyc] + chats:
    m.p.terminate()
srv.close()
import shutil; shutil.rmtree(T, ignore_errors=True)
