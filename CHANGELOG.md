# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.5.1] — 2026-12-17

### Fixed
- doctor: count a Claude chat only when it calls a tool
- Retry new-database setup while another process holds it

## [0.5.0] — 2026-12-17

### Added
- doctor: PASS, FAIL or NOT OBSERVED for each check, and `--live` to require both apps seen in the last 24 hours
- install, uninstall and purge that touch only the bridge's own registrations and files
- Prebuilt universal macOS binary with a SHA-256 checksum on each release
- Measurements of processes, idle CPU, memory and delivery time

### Fixed
- Claim and purge only the bridge's own data folder and database
- Lock the data folder so purge never runs beside a bridge process
- Read a database's WAL before trusting its identity
- Check registrations through the same commands that write them
- Make uninstall fail when a step could not be done
- Build releases read-only and publish them in a separate checked job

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
