# Security policy

## Reporting a problem

Please report security problems privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability**. Don't open a public issue for them.

Include the steps to reproduce, what you expected, what happened, and the versions of agent-bridge, Claude Code and the ChatGPT app you used.

## What the bridge protects

agent-bridge runs on one Mac, for one macOS user. It assumes that user's own processes are trusted. It protects against:

- **One chat reading or controlling another chat's pair.** Every call is checked against the caller's identity, which the host app supplies: the session id for Claude Code, the per-call `threadId` for Codex. Ids that an agent types in are never trusted.
- **Message content leaking.** Wake-up notices carry no content. Content is deleted when it is acknowledged, and when a pair is disconnected, stopped or expires. The event log never stores message text. The data folder is readable only by its owner (0700 folder, 0600 files).
- **A peer agent acting as the user.** Peer messages are labelled as work material. Extending a pair, changing its mode or roles, and pairing across projects need the user's own words in that chat.
- **A cleared Claude chat reaching its earlier conversation's pairs.** After `/clear`, the bridge follows Claude's own per-process session record, so the new conversation can't read or control the earlier one's pairs, and no notice goes to its socket. If that record confirmed the chat once and then can't be read, pair content and controls are withheld until it can. A Claude Code version that writes no usable record at all gets no such check: `whoami` says so.
- **Uninstall deleting what isn't the bridge's.** The bridge takes a data folder only if it created it, it was empty, or it holds a bridge database (checked by SQLite application id, or by the bridge's own tables for older databases); anything else is refused before any change. `uninstall --purge` needs a valid marker and a bridge database, never follows a symbolic link, deletes relative to the folder it opened (`openat`/`unlinkat`), refuses while any bridge process runs (a lock on the folder that every process holds shared, plus `lsof` for older versions), checks the database's inode again right before deleting it, and deletes only the database files and stop flags; the marker and folder go only once nothing else is left.
- **A peer faking the bridge's own notices.** Agents can only send the listed triggers; the markers the bridge uses for agreement changes and pairing summaries are set by the bridge alone.
- **Peer-supplied text passing as the bridge's.** Chat titles, folder names and file paths are kept to one line, without control characters, wherever the bridge shows them; wake-ups contain none of them.
- **Stale change requests.** A mode or lead change withdraws every change request from the earlier revision, including ones read but not acknowledged.
- **Leaking credentials by accident.** Text that looks like an API key, token or private key is refused.

## Trust boundary

- **Pairing grants no authority.** In every mode, each agent works only within the task and permissions its own user already gave it. A collaborative or lead/reviewer pair lets the agents coordinate; it doesn't let one agent widen what the other may do.
- **Only the user changes modes or roles,** in either chat. A peer message can't.
- **`user_words` is the agent's declaration.** The bridge can't verify that the quoted words came from the user: it records the agent's claim and refuses calls without one. The app's own permission prompts remain the real control.
- **`asks_for_changes` is declared by the sender.** A message that asks for changes without setting it isn't withdrawn on a mode change. Agents are told to recheck the current mode and revision before acting on anything.
- **Roles and file lists are advisory.** Nothing locks a file.

It does not protect against other software running as the same macOS user, which can read the user's files anyway.

## Known gaps

Left open after review, each needing another process of the same user, or a deliberately prepared folder, to matter:

- A zero-byte `bridge.sqlite` in a folder that already has a valid marker is taken as a new, empty database.
- A folder with a valid marker but no database lets purge delete files with the bridge's own names there (its journal files and stop flags).
- Purge checks a file's identity and then deletes it in two steps, so a process of the same user could swap the file in between.
- `doctor` checks Claude Code's registration (scope, command, arguments), not whether Claude Code can currently start it.
- A Codex folder that can't be read, or a Claude session record that can't be read, may be reported as not found rather than as an error.
