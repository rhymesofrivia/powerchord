#!/usr/bin/env bash
# Builds and installs PowerChord, or stages its files for a package.
set -euo pipefail

usage() {
  cat <<USAGE
Usage: sudo $0 [--prebuilt] [--no-init]
       $0 --destdir DIR [--prebuilt] [--no-init]

  --prebuilt     Install the binaries in target/release without building
                 (POWERCHORD_BIN_SOURCE selects another directory).
  --destdir DIR  Only copy files below DIR. Needs no root and changes no services.
  --no-init      Do not use systemd: leave the unit out and start nothing.
USAGE
}

prebuilt=0 destdir='' init=1
while (($#)); do
  case $1 in
    --prebuilt) prebuilt=1 ;;
    --no-init) init=0 ;;
    --destdir)
      destdir=${2:-}
      [[ -n $destdir ]] || { usage >&2; exit 1; }
      shift
      ;;
    --destdir=?*) destdir=${1#*=} ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 1 ;;
  esac
  shift
done
if [[ -n $destdir ]]; then
  destdir=$(realpath -m -- "$destdir")
  if [[ $destdir == / ]]; then
    echo "--destdir must not be /. Run without it to install on this system." >&2
    exit 1
  fi
fi

cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=packaging/files.sh
source packaging/files.sh
# shellcheck source=scripts/lib/services.sh
source scripts/lib/services.sh

if ((!init)); then
  export POWERCHORD_UNIT_DIR=
fi
if [[ -z $destdir ]]; then
  require_root
  if ((init)); then
    require_systemd
  fi
fi

# Expanded by the shell of the building user, not here.
# shellcheck disable=SC2016
build='
  export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
  export CARGO_TARGET_DIR="$PWD/target"
  npm --prefix apps/powerchord-gui ci
  npm --prefix apps/powerchord-gui run build
  cargo build --release --workspace --locked
'
if ((!prebuilt)); then
  if [[ $EUID != 0 ]]; then
    bash -ec "$build"
  else
    # Never run build scripts as root. sudo and doas name the user who called them.
    builder=${SUDO_USER:-${DOAS_USER:-}}
    if [[ -z $builder || $(id -u -- "$builder") == 0 ]]; then
      echo "Cannot tell which user should build. Build as a regular user, then run:" >&2
      echo "  $0 --prebuilt" >&2
      exit 1
    fi
    home=$(getent passwd "$builder" | cut -d: -f6)
    runuser -u "$builder" -- env HOME="$home" bash -ec "$build"
  fi
fi

check_source() {
  [[ -f $2 && -s $2 ]] || { echo "Missing file: $2" >&2; exit 1; }
}
powerchord_files check_source

if [[ -n $destdir ]]; then
  # Used by powerchord_install_file.
  # shellcheck disable=SC2034
  powerchord_dest=$destdir
  powerchord_files powerchord_install_file
  echo "Staged files in $destdir"
  exit 0
fi

# Replaces files by renaming, so a running binary keeps working until it is restarted.
replace_file() {
  # root comes from services.sh and is empty outside the tests.
  # shellcheck disable=SC2154
  install -Dm"$1" "$2" "$root$3.powerchord-new"
  mv -f -- "$root$3.powerchord-new" "$root$3"
}

# Runs the given rollback, however the script ends before it is told otherwise.
roll_back_on_exit() {
  rollback=$1
  on_exit() {
    local code=$?
    trap - EXIT
    trap '' INT TERM HUP
    set +e
    echo "Installation failed, restoring the previous state." >&2
    "$rollback"
    exit "$((code ? code : 1))"
  }
  trap on_exit EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap 'exit 129' HUP
}

if ((!init)); then
  begin_file_transaction
  roll_back_on_exit rollback_file_transaction
  powerchord_files replace_file
  trap - EXIT INT TERM HUP
  commit_transaction
  cat <<NOTE
Files installed. No service was changed. Next steps:
  - Reload the D-Bus configuration or reboot.
  - Stop and disable other power managers: ${POWERCHORD_CONFLICTS[*]%.service}.
  - Run "/usr/bin/powerchordd --backend linux" as root from your init system.
  - Without elogind, add users who may change settings to a "powerchord" group.
NOTE
  exit 0
fi

# Both abort here, before any change, when systemd does not report a clear state.
plan_services "${POWERCHORD_CONFLICTS[@]}"
begin_transaction
roll_back_on_exit rollback_transaction

record_services
powerchord_files replace_file
reload_managers
replace_services "${POWERCHORD_CONFLICTS[@]}"
systemctl enable powerchordd.service
# A restart loads the new binary and claims both D-Bus names.
systemctl restart powerchordd.service
if ! daemon_stays_running; then
  echo "powerchordd did not stay running. See: journalctl -u powerchordd" >&2
  exit 1
fi

trap - EXIT INT TERM HUP
commit_transaction
echo "PowerChord is installed and running."
