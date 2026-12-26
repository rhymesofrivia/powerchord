#!/usr/bin/env bash
# Run from a checkout after npm ci. No installation or hardware access.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
for file in scripts/*.sh scripts/*/*.sh packaging/files.sh packaging/arch/*.sh packaging/arch/PKGBUILD; do
  bash -n "$file"
done
if command -v shellcheck >/dev/null; then
  shellcheck -x -S warning scripts/*.sh scripts/*/*.sh packaging/files.sh packaging/arch/*.sh
fi
if [[ $EUID != 0 ]]; then
  for test in scripts/tests/*.sh; do
    "$test"
  done
fi
npm --prefix apps/powerchord-gui run check
npm --prefix apps/powerchord-gui test
npm --prefix apps/powerchord-gui run build
cargo test --locked --workspace
cargo clippy --locked --workspace -- -D warnings
cargo build --locked --release --workspace

bin="${CARGO_TARGET_DIR:-target}/release"
for binary in powerchordd powerchord powerchord-gui; do
  test -x "$bin/$binary"
done

tmp=$(mktemp -d)
cleanup() {
  if [[ -n ${pid:-} ]]; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" || true
  fi
  rm -f -- "$tmp"/{daemon.log,config.toml,ipc.sock}
  rmdir "$tmp"
}
trap cleanup EXIT
export POWERCHORD_SOCKET="$tmp/ipc.sock"
"$bin/powerchordd" --mock --no-dbus --socket "$POWERCHORD_SOCKET" \
  --config "$tmp/config.toml" >"$tmp/daemon.log" 2>&1 &
pid=$!
for ((i=0; i<100; i++)); do
  [[ -S $POWERCHORD_SOCKET ]] && break
  sleep 0.05
done
if [[ ! -S $POWERCHORD_SOCKET ]]; then
  cat "$tmp/daemon.log" >&2
  exit 1
fi
"$bin/powerchord" --socket "$POWERCHORD_SOCKET" mode low >/dev/null
"$bin/powerchord" --socket "$POWERCHORD_SOCKET" status --json | python3 -c '
import json, sys
snapshot = json.load(sys.stdin)
if not snapshot["is_mock"] or snapshot["config"]["active_chord"] != "low":
    sys.exit("Mock profile change failed")
'
echo "Verified release binaries and mock CLI/daemon profile change."
