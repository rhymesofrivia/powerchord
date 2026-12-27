#!/usr/bin/env bash
# Removes PowerChord and gives the services it replaced their original state back.
set -euo pipefail

usage() {
  cat <<USAGE
Usage: sudo $0 [--purge] [--no-init]

  --purge    Also delete the system configuration in /etc/powerchord.
  --no-init  Do not use systemd. For installations made with --no-init.
USAGE
}

purge=0 init=1
for argument; do
  case $argument in
    --purge) purge=1 ;;
    --no-init) init=0 ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 1 ;;
  esac
done

cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=packaging/files.sh
source packaging/files.sh
# shellcheck source=scripts/lib/services.sh
source scripts/lib/services.sh
require_root

if ((init)); then
  require_systemd
  query_unit powerchordd.service
  import_legacy_markers
  # Stopping lets the daemon hand the fans back to the firmware.
  # load is set by query_unit.
  # shellcheck disable=SC2154
  if [[ $load != not-found ]]; then
    systemctl disable --now powerchordd.service
  fi
elif has_managed_state || [[ -e $root/usr/lib/systemd/system/powerchordd.service ]]; then
  # Only systemd can give the masked services back. Without the records they stay masked.
  warn "This installation manages systemd services. Nothing was removed."
  warn "Run $0 without --no-init on the running system."
  exit 1
fi

remove_file() {
  # root comes from services.sh and is empty outside the tests.
  # shellcheck disable=SC2154
  rm -f -- "$root${3:?}" "$root${3:?}.powerchord-new"
}
powerchord_files remove_file
# Remove the app directory only when its own files were the last entries.
rmdir --ignore-fail-on-non-empty -- "$root/usr/share/licenses/powerchord" 2>/dev/null || true

# state and damx are set by services.sh.
# shellcheck disable=SC2154
keep=$state/services.keep
rm -f -- "${keep:?}"
if ((init)); then
  reload_managers
  if acer_driver_present && is_recorded "$damx"; then
    grep -F -- "$damx " "$state/services" >"$keep"
  fi
  if ! restore_services_except "$keep"; then
    rm -f -- "${keep:?}"
    warn "Some services were not restored. Fix the cause and run $0 again."
    exit 1
  fi
fi
if [[ -e $keep ]]; then
  mv -f -- "$keep" "$state/services"
  echo "$damx stays off, because the Acer driver replaces it as well."
else
  rm -f -- "${state:?}/services"
fi
rm -rf -- "${state:?}/services.tmp" "${state:?}/previous" "${state:?}/previous.tmp"
rmdir --ignore-fail-on-non-empty "$state" 2>/dev/null || true

config=$root/etc/powerchord
if ((purge)); then
  rm -rf -- "${config:?}"
elif [[ -d $config ]]; then
  echo "Kept the system configuration in $config (use --purge to delete it)."
fi
if acer_driver_present; then
  echo "The Acer kernel driver is still installed. Remove it with scripts/install-acer-driver.sh --rollback."
fi
echo "Per-user settings in ~/.config/powerchord are never touched."
echo "PowerChord is removed."
