# Security policy

## Reporting a problem

Please report security problems privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability**. Don't open a public issue for them.

Include the steps to reproduce, what you expected, what happened, and the versions of agent-bridge, Claude Code and the ChatGPT app you used.

## What the bridge protects

agent-bridge runs on one Mac, for one macOS user. It assumes that user's own processes are trusted. It protects against:

- **One chat reading or controlling another chat's pair.** Every call is checked against the caller's identity, which the host app supplies: the session id for Claude Code, the per-call `threadId` for Codex. Ids that an agent types in are never trusted.
- **Message content leaking.** Wake-up notices carry no content. Content is deleted when it is acknowledged, and when a pair is disconnected, stopped or expires. The event log never stores message text. The data folder is readable only by its owner (0700 folder, 0600 files).
- **A peer agent acting as the user.** Peer messages are labelled as work material. Extending a pair, changing its mode and pairing across projects need the user's own words in that chat.
- **Leaking credentials by accident.** Text that looks like an API key, token or private key is refused.

It does not protect against other software running as the same macOS user, which can read the user's files anyway.
