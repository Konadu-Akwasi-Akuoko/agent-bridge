# Milestone 1: wake-up in the real desktop apps (2026-12-17) — PASS

Apps: Claude Code 2.1.332 (Claude Desktop, Code tab), Codex desktop in ChatGPT.app (bundled codex-cli 0.178.0-alpha.5).
Test chats: one Claude chat (socket /tmp/cc-socks/<pid>.sock) and one throwaway Codex thread. A control Codex thread stayed quiet.

| Test | Result |
|---|---|
| Claude → idle Codex: bundled `codex queue --thread <id> --message …` | Codex app picked the item from `~/.codex/queue_1.sqlite` and started a turn in 4–16 s. `--resume` warns "start a local daemon" (the app does not use the daemon socket) — harmless, not needed. |
| Codex → busy Claude: a 15-line Node test script (since deleted) writing one `type:user` line to the socket from Codex's sandbox | Delivered; arrived as a peer message. Not held (crossSessionInbound untouched). |
| Codex starts → idle Claude | Woke the idle Claude chat and started a new turn with no user input. |
| Claude replies → idle Codex | Picked up in 4 s. |

Identity findings:
- Claude: each session starts its own MCP processes, and they inherit `CLAUDE_CODE_SESSION_ID` and `CLAUDE_CODE_MESSAGING_SOCKET` (checked with `ps eww`). No per-call MCP `_meta` identity found in the Claude binary. Identity = the MCP process's parent session (socket path is per Claude process).
- Codex: source attaches `_meta.threadId` and `_meta.sessionId` to every MCP tools/call (codex-rs/core/src/mcp_tool_call.rs, `with_mcp_tool_call_ids_meta`). Codex MCP servers are children of the app's app-server (pid owning `~/.codex/ipc/ipc.sock`), shared by all threads, so per-call `_meta` is the only valid identity there.
- Codex hooks need user trust (`[hooks.state]` trusted_hash in config.toml); the existing SessionStart hook is disabled.
- Thread names/titles: `~/.codex/state_5.sqlite` table `threads` (id, name, title, cwd, archived).
