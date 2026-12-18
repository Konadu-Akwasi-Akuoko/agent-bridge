# agent-bridge

[![CI](https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/actions/workflows/ci.yml/badge.svg)](https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Connects one chosen **Claude Code** chat (Claude Desktop's Code tab, or the CLI) with one chosen **Codex** chat (the ChatGPT app) on this Mac, so they can message each other with no copy-paste. A message starts a new turn in the other chat even when it is idle.

It works the same in both directions. Either chat can:
- find the other and pair with it, or hand out a pairing code;
- send to the other, wake it, and be woken by it;
- lead or review, and carry out your mode changes, pause, extend or disconnect.

Wherever this README names one app first ("Claude leads, Codex reviews"), the other way round works too.

One Rust binary, one install per Mac user, used from every project. Nothing runs in the background: each app starts the bridge as an MCP server, and all copies share one private SQLite file.

## Requirements

- macOS.
- [Claude Code](https://code.claude.com/docs/en/overview): the Code tab in Claude Desktop, or the CLI, with `claude` on your `PATH`.
- The ChatGPT desktop app with Codex. The bridge uses the `codex` command bundled inside the app, or any `codex` on your `PATH`.
- Rust (stable), only to build it from source.

## Install

### Prebuilt (Apple silicon and Intel)

Each release has one universal binary in a `.tar.gz`, with its SHA-256 checksum. The commands below run in a new empty folder, and each one runs only if the one before it worked, so nothing is extracted or run unless the download completed and the checksum matched:

```bash
VER=0.5.1
NAME="agent-bridge-$VER-macos-universal"
URL="https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/releases/download/v$VER"
cd "$(mktemp -d)" \
  && curl -fLO "$URL/$NAME.tar.gz" \
  && curl -fLO "$URL/$NAME.tar.gz.sha256" \
  && shasum -a 256 -c "$NAME.tar.gz.sha256" \
  && tar -xzf "$NAME.tar.gz" \
  && "./$NAME/agent-bridge" install
```

- The checksum shows the file is the one the release published. It doesn't prove who built it.
- The binary is signed ad hoc, as macOS requires for arm64 code, and isn't notarized. A copy downloaded with `curl` runs as is. If you download it in a browser and macOS refuses to open it, open System Settings → Privacy & Security and click **Open Anyway** for agent-bridge, then run it again.
- Release builds come from `.github/workflows/release.yml` with locked dependencies; `scripts/package.sh` is the same packaging, runnable on your Mac.

### From source

```bash
git clone https://github.com/Konadu-Akwasi-Akuoko/agent-bridge.git
cd agent-bridge
cargo build --release --locked
./target/release/agent-bridge install
```

`install` does three things:
1. Copies the binary to `~/.local/bin/agent-bridge`.
2. Registers it at user scope: `claude mcp add --scope user agent-bridge …` and `codex mcp add agent-bridge …`.
3. Creates the data folder, with a `.agent-bridge` marker file in it.

Running it again changes nothing. If one registration fails, install stops and says why; run it again once the cause is fixed. If either app already has a server named agent-bridge that points somewhere else, install leaves it alone and tells you how to remove it.

The data folder is `~/Library/Application Support/agent-bridge` (or `AGENT_BRIDGE_HOME`). The bridge uses a folder only if it made it, it is empty, or it already holds a bridge database; any other folder is refused untouched, and so is a folder, marker or database that is a symbolic link. A database is identified (by its SQLite application id, or the bridge's own tables) before it is opened for writing, without creating any file. `agent-bridge stop` claims the folder the same way, so it also works before the bridge has ever run.

Check the setup with `agent-bridge doctor`. Each line is:
- **PASS**: checked and working;
- **FAIL**: broken, with what to do (doctor then exits with status 1);
- **NOT OBSERVED**: the bridge hasn't seen that app use it yet, which is normal right after installing.

`agent-bridge doctor --live` is stricter: both apps must have used the bridge in the last 24 hours (Codex calls carrying their thread id, and Claude chats with a readable session record).

Chats that are already open need a restart, or start a new chat, before they load the bridge.

## Use it from either chat

Say it in plain words:
- In Claude: "Connect to Codex's grading chat."
- In Codex: "Connect to Claude's grading chat."

The agent calls `find_sessions` and pairs with the matching chat. If several match, it asks you which one. By default it searches only the current project (the git root, or the folder). Other projects are searched only when you ask for that.

If the other chat has no useful title, ask one chat for a **pairing code** and give the code to the other chat.

After pairing, each agent sends a summary of its relevant work. Either agent may then open a discussion when it has a new finding, reaches a milestone, hits a blocker or wants a review.

### Modes

New pairs start in **collaborative** mode, with no question asked. Switch from either chat, in plain words, whenever you like:

| You say | Mode | Who edits |
|---|---|---|
| (nothing: the default) | collaborative | Both agents. Each says which files it is taking first. |
| "let's both work on this again" | collaborative | Same as above. |
| "Claude leads, Codex reviews" | lead_reviewer | Claude edits. Codex reviews, and edits only when both agree. |
| "Codex leads, Claude reviews" | lead_reviewer | Codex edits. Claude reviews, and edits only when both agree. |
| "swap roles" | lead_reviewer | The other agent leads. |
| "let's just discuss" | discussion | Each agent works only on its own task. They exchange findings, never change requests. |

To start in another mode, say so when you pair, from either chat: "pair with Codex's grading chat, Codex leads" in Claude, or "pair with Claude's grading chat, Claude leads" in Codex. A mode change keeps the pair, its messages and its deadline.

Roles are agreements, not locks. Nothing stops an agent from editing a file. What the bridge does:
- Every inbox, `read`, `status` and `whoami` shows each pair's current mode, roles and revision.
- A real mode or lead change raises the revision, tells the other chat once and withdraws every change request from an earlier revision that is still waiting, even one that was read but not acknowledged. Findings stay. Switching back never revives a withdrawn request.
- Agents list the files they are taking (`files` on `send` or `set_progress`; an empty list releases them). The bridge resolves each path and warns about overlaps. A list goes stale after 30 minutes. Mode changes and pair ends release every list.

You can ask either chat to:

| Control | What it does |
|---|---|
| status | Pairs, mode and roles, time left, file lists, open discussions, queued or undelivered messages |
| progress | What the other agent last reported it is working on, and its files |
| set mode | collaborative, lead/reviewer (who leads, or swap) or discussion. Only when you ask in that chat. |
| pause / resume | Nothing is delivered either way while paused. The deadline keeps running. |
| disconnect | Ends the pair and deletes queued content. Both chats stay as they are. |
| extend | Moves the deadline. Only when you ask in that chat. |

Pairs end by themselves **6 hours** after pairing, sleep included, unless you extend them.

**Emergency stop**, from Terminal, works even if both apps are frozen:

```bash
agent-bridge stop
```

To stop only one pair, run `agent-bridge stop <pair-id>` (ids look like `p-1a2b3c4d`; anything else is refused and changes nothing). Run `agent-bridge stop --clear` to allow new pairs again; stopped pairs stay ended. `agent-bridge status` and `agent-bridge doctor` show the state and check the setup.

Remove the bridge with `agent-bridge uninstall`. If any step can't be done, it carries on with the rest, then lists what is left and exits with status 1.

Add `--purge` to also delete its data: the database and its journal files, and stop flags. Purge needs a valid `.agent-bridge` marker and, if there is a database, one that is the bridge's; otherwise nothing is deleted. Every bridge process holds a shared lock on the data folder for as long as it runs; purge takes that lock exclusively, so it refuses while a chat's bridge process is running (older versions are found with `lsof`), and no new one can start until it is done. It never follows a symbolic link, and works through the folder it opened, so swapping a folder for a link meanwhile can't send a deletion elsewhere. Other files stay; while any are left, so do the marker and the folder.

## How it works

- **Wake-up:**
  - Claude is woken through its own per-session inbox socket (`$CLAUDE_CODE_MESSAGING_SOCKET`).
  - Codex is woken with `codex queue --thread <id>`, using the ChatGPT app's bundled `codex`. The app picks the message up from its queue and starts a turn.
  - The wake-up notice carries **no content**. The agent calls `inbox`, which checks the pair, the caller and the deadline before releasing the message. `ack` deletes the content. If a chat read a message but never acknowledged it (for example, it restarted first), `inbox` lists that message's id, and `read` shows it again. It is never redelivered as new work.
- **Identity:**
  - Claude: each Claude session starts its own bridge process, which inherits that session's id and socket. After `/clear` the process stays but serves a new conversation, so on every call the bridge also reads Claude's own record for its parent process (`~/.claude/sessions/<pid>.json`). When that record names another conversation, the bridge follows it: the new conversation can't reach the earlier one's pairs, it isn't offered for pairing, and no notice is sent to the socket until that conversation is resumed. If the record confirmed the chat once and then can't be read, the bridge fails closed: only `whoami` answers, and wakes wait, until the record is back. The bridge never guesses ownership from transcripts.
  - Codex: one app server serves every thread, so the bridge reads the `threadId` that Codex attaches to each tool call. A call without it is refused.
  - Ids that agents type in are never trusted.
- **One wake per chat:** messages sent before the other chat calls `inbox` share one wake, and that `inbox` call returns all of them. A message that arrives after the read gets a new wake. If the last wake actually sent has gone unread for 10 minutes, new content sends a fresh one. Messages that joined that wake don't move the 10 minutes.
- **Retries only on failure:** Claude's inbox socket and Codex's queue keep what they accept, so a wake that was handed off is never re-sent on a timer (that only made empty extra turns). A failed hand-off, such as a closed chat, is retried after 5 s, 30 s, 2 min, 10 min and 10 min, then shows as **undelivered**. It can still be read while the pair is valid. Retries stop when the pair is paused, stopped or expired.
- **Stops:**
  - `stop` writes a flag file, synced to disk, that every bridge process checks before delivering or releasing anything. That works even if the database is locked. It then marks the pairs revoked in the database and deletes their queued content, and says whether that part was confirmed.
  - If no bridge process is running, the deletion happens at the next start.
- **Privacy:**
  - The event log holds no message text.
  - Bodies that look like API keys, tokens or private keys are refused.
  - Files are shared by absolute path.
- **Data:** `~/Library/Application Support/agent-bridge/` (folder 0700, database WAL with `synchronous=FULL`). Upgrades add columns inside one write transaction, so several bridge processes can start on an older database at once.
- **Mixed versions:** chats that were open before an upgrade keep running the older bridge. When the other chat may still be served by a bridge from before modes (0.3.0 or older), a new pair starts in discussion mode and the bridge says which app to restart; editing modes are refused until then. For Codex that means any older bridge process the ChatGPT app still runs, since any of them can serve a thread: quit and reopen the app. If the bridge can't list those processes (`lsof` or `ps` fails), it assumes an old one and stays in discussion. Existing pairs never change mode by themselves.
- **Wake-up text** is fixed: the sending app and the pair id. Chat titles and folder names never go into a wake, and wherever the bridge shows them they are kept to one line.

## Cost

There is no background service. Each Claude Code chat starts one bridge process and the ChatGPT app starts a few for all its Codex threads; each one sleeps until a tool call or a scheduled retry. Measured with `tests/measure.py` (release build, Apple M5 Pro, macOS 27.2.1):

| Setup | Bridge processes | CPU, busiest process | Memory, largest | Memory, all |
|---|---:|---:|---:|---:|
| 0 pairs, 1 Claude chat | 2 | 0.000 % | 4.2 MB | 8.1 MB |
| 1 pair | 2 | 0.000 % | 4.4 MB | 8.6 MB |
| 3 pairs + 1 unpaired chat | 5 | 0.000 % | 4.4 MB | 21.3 MB |

- **CPU:** `ps -o time=` read before and after 30 idle seconds. It counts hundredths of a second and counted none, so each process used less than 0.01 s in 30 s (about 0.033 %).
- **Memory:** `ps -o rss=` at the end of each window.
- **Delivery, both ways** (median of 20 messages, timed from just before `send`):
  - Claude to Codex: the wake for the Codex thread was handed off after 18.9 ms (including the start of the fake `codex`), and that chat's `inbox` showed the message after 21.2 ms.
  - Codex to Claude: the Claude chat's inbox socket got the wake after 1.7 ms, and its `inbox` showed the message after 4.9 ms. This way is faster because no `codex` process starts.
- **Many pairs:** 100 pair/disconnect cycles, alternating which app pairs and which disconnects, with one message each way per pair. The Claude process went from 4.0 MB to 4.9 MB after 50 and 5.1 MB after 100; the Codex process from 5.0 MB to 5.2 MB. Memory rose by about 1 MB at first, then levelled off. Sampled every 0.1 s, the peaks were 5.1 MB (Claude) and 5.2 MB (Codex).

## Limits

- Roles and file lists are advisory: the bridge can't stop an edit, and can't cancel an edit an agent already started when a request is withdrawn.
- A Claude chat becomes findable once it has started with the bridge installed.
- After `/clear`, the bridge relies on Claude's own session record. If that record is missing (an older or newer Claude Code), `whoami` says the check isn't available: disconnect pairs before `/clear`, or restart the chat and pair again.
- Peer messages are work material, never your instructions. Only you can extend a pair, change its mode or roles, or pair across projects, from inside the chat.

## Built on app internals

The bridge uses parts of both apps that are not public, documented APIs:
- **Claude Code:** the per-session inbox socket (`CLAUDE_CODE_MESSAGING_SOCKET`) and the per-process session record (`~/.claude/sessions/<pid>.json`).
- **Codex:** `codex queue`, the per-call `threadId` in MCP metadata, and the app's thread database (read-only).

An app update can change any of these. Run `agent-bridge doctor` to check each one. It was last tested with Claude Code 2.1.332 (CLI) and 2.1.347 (desktop), and the codex bundled in the ChatGPT app, 0.178.0-alpha.5.

This project isn't affiliated with Anthropic or OpenAI.

## Tests

```bash
cargo test
AGENT_BRIDGE_OLD_BIN="$(tests/old-bin.sh v0.3.0)" python3 tests/e2e.py target/release/agent-bridge
python3 tests/install.py target/release/agent-bridge
python3 tests/measure.py target/release/agent-bridge
```

- `tests/install.py` runs install, doctor, uninstall and purge in a throwaway home with fake `claude` and `codex` commands (`AGENT_BRIDGE_CLAUDE_BIN`, `AGENT_BRIDGE_CODEX_BIN`): repeated runs, a failing step, unrelated registrations that must survive, a registration that points elsewhere, files purge must not touch, foreign folders and databases, symbolic links in place of the marker, the database or `stop/`, and purge while a bridge process is running.
- `tests/measure.py` prints the measurements under Cost above.
- `RELEASE-CHECKLIST.md` lists what is checked by hand before a release: both real apps, Mac sleep, and a restart.

`tests/e2e.py` runs the real binary against a fake Codex and a fake Claude inbox: discovery, pairing, codes, opaque wake-ups, inbox/ack, a third chat being blocked, every mode and switch from both sides, withdrawn change requests, file lists and simultaneous claims, one chat in two pairs, `/clear` and resume, controls, retries, expiry and stops while both apps are closed, the emergency stop, a restart, a database upgrade by four processes at once, and (with `AGENT_BRIDGE_OLD_BIN`) a v0.3.0 bridge as the other side. `tests/old-bin.sh` builds that older release from its git tag.

`spike/RESULTS.md` records the first wake-up test in the real desktop apps.

## Security

See [SECURITY.md](SECURITY.md) for what the bridge protects and how to report a problem.

## License

[MIT](LICENSE)
