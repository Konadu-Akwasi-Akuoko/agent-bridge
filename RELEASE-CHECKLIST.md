# Release checklist

Automated before every release (CI and `scripts/package.sh`): unit tests, the end-to-end test with a v0.3.0 bridge on the other side, the installer test, the tag-version check, both architectures, the signature, and a test of the extracted archive.

These need the real apps and a real Mac, so they are done by hand.

## Before tagging

1. `cargo test`, then `tests/e2e.py` three times in a row, all passing.
2. A review of the stage's diff (Codex), and its findings fixed or recorded.
3. `Cargo.toml` and `CHANGELOG.md` carry the new version.

## In both apps

Quit and reopen the ChatGPT app first, and start new Claude Code chats: chats that were open before the upgrade keep the older bridge. Run every item twice, once started from Claude and once from Codex, and swap the lead between the runs.

1. `agent-bridge doctor --live` passes after one call from each app.
2. Pair two chats by name, with no question about modes: both see collaborative from the first message.
3. Switch modes in plain words from each app: discussion, "Claude leads", "swap roles", back to collaborative. Each change wakes the other chat once.
4. In lead/reviewer mode, a full review round: the lead asks for a review, the reviewer answers, the lead acknowledges.
5. In collaborative mode, in a scratch repository, both agents edit different files, then both take one same file: the second gets the overlap warning.
6. A pair across two projects, asked for by the user in words; and a third, unrelated chat sees nothing of the pair.
7. `/clear` in the Claude chat: the new conversation can't read the pair; resuming the old one brings it back.
8. Stop one pair from a chat, and everything with `agent-bridge stop` in Terminal.

## On the Mac

1. Sleep the Mac for 10 minutes with a pair open and a message waiting. After waking, the message arrives once, and `doctor` passes.
2. Restart the Mac with a pair open. After both apps are open again, the pair is still there with its mode and deadline, and a waiting message is delivered.

## After publishing

1. Download the archive and its `.sha256` from the release page in a browser, check it with `shasum -a 256 -c`, and run `install` from the extracted folder. If macOS refuses, Privacy & Security → Open Anyway works.
2. `agent-bridge --version` shows the new version.
3. A broken download stops the README install block: change one byte of the `.tar.gz` (or its `.sha256`) and run the block; it must stop at `shasum` with nothing extracted or installed.
4. The published `.tar.gz` and `.sha256` match the archive `scripts/package.sh` made and tested locally (`cmp` both, or compare the checksums).
5. `agent-bridge uninstall --purge` on a test folder (`AGENT_BRIDGE_HOME=/tmp/ab-test`) with a file of your own in it leaves that file, the marker and the folder.
