#!/bin/sh
# Build, check and package a universal macOS release of agent-bridge.
#
#   scripts/package.sh [vX.Y.Z]
#
# Writes dist/agent-bridge-X.Y.Z-macos-universal.tar.gz and its .sha256, after checking that:
# - the tag (if given) matches the version in Cargo.toml;
# - both builds use the locked dependencies;
# - the binary holds arm64 and x86_64;
# - its ad hoc signature verifies;
# - the archive matches its checksum, and the binary extracted from it passes the installer test.
set -eu
cd "$(dirname "$0")/.."

ver=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
tag=${1:-}
if [ -n "$tag" ] && [ "$tag" != "v$ver" ]; then
  echo "tag $tag does not match the version in Cargo.toml ($ver)" >&2
  exit 1
fi

for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --locked --target "$target"
done

name="agent-bridge-$ver-macos-universal"
out="dist/$name"
rm -rf "$out" "$out.tar.gz" "$out.tar.gz.sha256"
mkdir -p "$out"
lipo -create -output "$out/agent-bridge" \
  target/aarch64-apple-darwin/release/agent-bridge \
  target/x86_64-apple-darwin/release/agent-bridge

archs=$(lipo -archs "$out/agent-bridge")
case " $archs " in
  *" arm64 "*) ;;
  *) echo "no arm64 slice: $archs" >&2; exit 1 ;;
esac
case " $archs " in
  *" x86_64 "*) ;;
  *) echo "no x86_64 slice: $archs" >&2; exit 1 ;;
esac

# Ad hoc: macOS requires a signature to run arm64 code. It does not identify the publisher.
codesign --force --sign - "$out/agent-bridge"
codesign --verify --strict --verbose=1 "$out/agent-bridge"

cp LICENSE README.md CHANGELOG.md SECURITY.md "$out/"
tar -C dist -czf "$out.tar.gz" "$name"
(cd dist && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")

# Test what a user downloads: checksum, extract into an empty folder, run the extracted binary.
check=$(mktemp -d)
trap 'rm -rf "$check"' EXIT
(cd dist && shasum -a 256 -c "$name.tar.gz.sha256")
tar -C "$check" -xzf "$out.tar.gz"
bin="$check/$name/agent-bridge"
"$bin" --version | grep -Fqx "agent-bridge $ver"
python3 tests/install.py "$bin"
if arch -x86_64 /usr/bin/true 2>/dev/null; then
  arch -x86_64 "$bin" --version | grep -Fqx "agent-bridge $ver"
  echo "x86_64 slice runs (Rosetta)"
else
  echo "x86_64 slice not run: Rosetta isn't installed here"
fi

echo "packaged $out.tar.gz ($archs)"
