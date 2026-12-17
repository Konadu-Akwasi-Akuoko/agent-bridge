#!/bin/sh
# Build an earlier release of agent-bridge for the mixed-version end-to-end checks.
# Usage: tests/old-bin.sh [tag]   (default v0.3.0); prints the binary's path.
set -eu
TAG="${1:-v0.3.0}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/target/old-src/$TAG"
if [ ! -x "$ROOT/target/old/$TAG/debug/agent-bridge" ]; then
  rm -rf "$SRC"
  mkdir -p "$SRC"
  git -C "$ROOT" archive "$TAG" | tar -x -C "$SRC"
  cargo build --locked --quiet --manifest-path "$SRC/Cargo.toml" --target-dir "$ROOT/target/old/$TAG" >&2
fi
echo "$ROOT/target/old/$TAG/debug/agent-bridge"
