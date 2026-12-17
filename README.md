# agent-bridge

[![CI](https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/actions/workflows/ci.yml/badge.svg)](https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Connects one chosen **Claude Code** chat (Claude Desktop's Code tab, or the CLI) with one chosen **Codex** chat (the ChatGPT app) on this Mac, so they can message each other with no copy-paste. A message starts a new turn in the other chat even when it is idle.

One Rust binary, one install per Mac user, used from every project. Nothing runs in the background: each app starts the bridge as an MCP server, and all copies share one private SQLite file.

## Requirements

- macOS.
- [Claude Code](https://code.claude.com/docs/en/overview): the Code tab in Claude Desktop, or the CLI, with `claude` on your `PATH`.
- The ChatGPT desktop app with Codex. The bridge uses the `codex` command bundled inside the app, or any `codex` on your `PATH`.
- Rust (stable) to build it.

## Install

```bash
git clone https://github.com/Konadu-Akwasi-Akuoko/agent-bridge.git
cd agent-bridge
cargo build --release
./target/release/agent-bridge install
```

`install` does three things:
1. Copies the binary to `~/.local/bin/agent-bridge`.
2. Registers it at user scope: `claude mcp add --scope user agent-bridge …` and `codex mcp add agent-bridge …`.
3. Creates the data folder.

Chats that are already open need a restart, or start a new chat, before they load the bridge.

## Use it from either chat

Say it in plain words:
- In Claude: "Connect to Codex's grading chat."
- In Codex: "Connect to Claude's grading chat."

The agent calls `find_sessions` and pairs with the matching chat. If several match, it asks you which one. By default it searches only the current project (the git root, or the folder). Other projects are searched only when you ask for that.

If the other chat has no useful title, ask one chat for a **pairing code** and give the code to the other chat.

After pairing, each agent sends a summary of its relevant work. Either agent may then open a discussion when it has a new finding, reaches a milestone, hits a blocker or wants a review. You can ask either chat to:

| Control | What it does |
|---|---|
| status | Pairs, time left, open discussions, queued or undelivered messages |
| progress | What the other agent last reported it is working on |
| pause / resume | Nothing is delivered either way while paused. The deadline keeps running. |
| disconnect | Ends the pair and deletes queued content. Both chats stay as they are. |
| extend | Moves the deadline. Only when you ask in that chat. |

Pairs end by themselves **6 hours** after pairing, sleep included, unless you extend them.

**Emergency stop**, from Terminal, works even if both apps are frozen:

```bash
agent-bridge stop
```

To stop only one pair, run `agent-bridge stop <pair-id>` (ids look like `p-1a2b3c4d`; anything else is refused and changes nothing). Run `agent-bridge stop --clear` to allow new pairs again; stopped pairs stay ended. `agent-bridge status` and `agent-bridge doctor` show the state and check the setup.

Remove the bridge with `agent-bridge uninstall`. Add `--purge` to also delete its data.

## How it works

- **Wake-up:**
  - Claude is woken through its own per-session inbox socket (`$CLAUDE_CODE_MESSAGING_SOCKET`).
  - Codex is woken with `codex queue --thread <id>`, using the ChatGPT app's bundled `codex`. The app picks the message up from its queue and starts a turn.
  - The wake-up notice carries **no content**. The agent calls `inbox`, which checks the pair, the caller and the deadline before releasing the message. `ack` deletes the content. If a chat read a message but never acknowledged it (for example, it restarted first), `inbox` lists that message's id, and `read` shows it again. It is never redelivered as new work.
- **Identity:**
  - Claude: each Claude session starts its own bridge process, which inherits that session's id and socket.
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
- **Data:** `~/Library/Application Support/agent-bridge/` (folder 0700, database WAL with `synchronous=FULL`).

## Limits (stage 1)

- Only **discussion** mode: agents exchange findings and recommendations and can't ask each other to make changes. Lead/reviewer and collaborative modes come in stage 2.
- A Claude chat becomes findable once it has started with the bridge installed.
- After `/clear` in a Claude chat, that chat's bridge process keeps the old session id until the chat restarts.
- Peer messages are work material, never your instructions. Only you can extend a pair, change its mode or pair across projects, from inside the chat.

## Built on app internals

The bridge uses parts of both apps that are not public, documented APIs:
- **Claude Code:** the per-session inbox socket (`CLAUDE_CODE_MESSAGING_SOCKET`).
- **Codex:** `codex queue`, the per-call `threadId` in MCP metadata, and the app's thread database (read-only).

An app update can change any of these. Run `agent-bridge doctor` to check each one. It was last tested with Claude Code 2.1.332 and the codex bundled in the ChatGPT app, 0.178.0-alpha.5.

This project isn't affiliated with Anthropic or OpenAI.

## Tests

```bash
cargo test
python3 tests/e2e.py target/release/agent-bridge
```

`tests/e2e.py` runs the real binary against a fake Codex and a fake Claude inbox: discovery, pairing, codes, opaque wake-ups, inbox/ack, a third chat being blocked, discussion rules, controls, retries, expiry, the emergency stop and a restart.

`spike/RESULTS.md` records the first wake-up test in the real desktop apps.

## Security

See [SECURITY.md](SECURITY.md) for what the bridge protects and how to report a problem.

## License

[MIT](LICENSE)
