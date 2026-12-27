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
for binary in powerchordd powerchord powerchord-gui powerchord-gui-window; do
  test -x "$bin/$binary"
done
tray_libraries=$(ldd "$bin/powerchord-gui")
if grep -E 'lib(webkit|javascriptcore|EGL)' <<<"$tray_libraries"; then
  echo "The tray links to WebKit or EGL" >&2
  exit 1
fi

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
"$bin/powerchord" --socket "$POWERCHORD_SOCKET" rgb breathing \
  --color '#A1B2C3' --brightness 75 --timeout off >/dev/null
if "$bin/powerchord" --socket "$POWERCHORD_SOCKET" rgb static --color red >/dev/null 2>&1; then
  echo "Invalid mock RGB color was accepted" >&2
  exit 1
fi
"$bin/powerchord" --socket "$POWERCHORD_SOCKET" status --json | python3 -c '
import json, sys
snapshot = json.load(sys.stdin)
if not snapshot["is_mock"] or snapshot["config"]["active_chord"] != "low":
    sys.exit("Mock profile change failed")
keyboard = snapshot["config"]["keyboard"]
if keyboard != dict(effect="breathing", zones=["#a1b2c3"] * 4, brightness=75, timeout_30s=False):
    sys.exit("Mock RGB request did not preserve the normalized settings")
'
en_status=$(LC_ALL=en_US.UTF-8 "$bin/powerchord" --socket "$POWERCHORD_SOCKET" status)
grep -q 'Mode          : Low' <<<"$en_status"
grep -q 'Battery' <<<"$en_status"
tr_status=$(LC_ALL=tr_TR.UTF-8 "$bin/powerchord" --socket "$POWERCHORD_SOCKET" status)
grep -q 'Mod           : Düşük' <<<"$tr_status"
pipe_stderr=$(mktemp)
trap 'rm -f -- "$pipe_stderr"; cleanup' EXIT
"$bin/powerchord" --socket "$POWERCHORD_SOCKET" status 2>"$pipe_stderr" | head -n 1 >/dev/null
if [[ -s $pipe_stderr ]]; then
  cat "$pipe_stderr" >&2
  exit 1
fi
rm -f -- "$pipe_stderr"
trap cleanup EXIT
echo "Verified release binaries and mock CLI/daemon profile and RGB changes."
