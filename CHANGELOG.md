# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.0] — 2026-12-17

### Added
- Collaborative and lead/reviewer modes, switched from either chat in plain words
- Follow Claude's session record after /clear
- Upgrade the schema under one write lock

### Fixed
- Release content only while the pair is valid
- Fail closed once Claude's record of a confirmed chat is lost
- Find old Codex bridges, and fail safe when the process list can't be read
- Reserve the bridge's triggers and wake once per agreement change
- Keep message order and bridge-made discussion ids
- Send a command's error output to a temporary file

## [0.3.0] — 2026-12-17

### Added
- inbox: list unacknowledged messages

### Fixed
- stop: accept only pair ids and write flags safely
- send: leave nothing behind when refused
- wake: time reminders from the last real wake

## [0.2.0] — 2026-12-17

### Added
- Pair a Claude Code chat with a Codex chat

### Fixed
- Wake a chat once per read

[0.4.0]: https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/releases/tag/v0.4.0
[0.3.0]: https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/releases/tag/v0.3.0
[0.2.0]: https://github.com/Konadu-Akwasi-Akuoko/agent-bridge/releases/tag/v0.2.0
