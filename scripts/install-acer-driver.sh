#!/usr/bin/env bash
# Optional: builds the out-of-tree Acer WMI driver with DKMS and switches to it.
#
# The stock acer_wmi driver is only blacklisted after the new one was built and installed for
# the running kernel. Any failure returns to the previous modules, sources and services.
set -euo pipefail

usage() {
  cat <<USAGE
Usage: sudo $0 [--force]
       sudo $0 --rollback

  --force     Continue on a machine that does not identify itself as an Acer.
  --rollback  Remove the driver and go back to the modules used before it.
USAGE
}

force=0 mode=install
for argument; do
  case $argument in
    --force) force=1 ;;
    --rollback) mode=rollback ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 1 ;;
  esac
done

cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=scripts/lib/services.sh
source scripts/lib/services.sh
require_root

name=powerchord-acer-wmi
version=0.1.0
module=powerchord_acer_wmi
# root, damx and state come from services.sh; root is empty outside the tests.
# shellcheck disable=SC2154
source_dir=$root/usr/src/$name-$version
blacklist=$root/etc/modprobe.d/powerchord-acer.conf
# shellcheck disable=SC2154
modules_file=$state/acer-modules
previous=$state/acer-previous

for tool in dkms modprobe make; do
  command -v "$tool" >/dev/null || { warn "$tool not found."; exit 1; }
done
has_systemd() {
  [[ -d $root/run/systemd/system ]]
}
is_loaded() {
  [[ -d $root/sys/module/$1 ]]
}

dkms_status() {
  dkms status -m "$name" -v "$version"
}

# Prints "kernel arch built|installed" for every build. Fails if DKMS says anything unknown about
# this driver, because a rollback could not bring that back.
dkms_builds() {
  local status line
  status=$(dkms_status) || return 1
  while IFS= read -r line; do
    if [[ $line =~ ^"$name"(/|,\ )"$version",\ ([^,]+),\ ([^:]+):\ (built|installed) ]]; then
      echo "${BASH_REMATCH[2]} ${BASH_REMATCH[3]} ${BASH_REMATCH[4]}"
    elif [[ $line == "$name"* && ! $line =~ :\ (added|broken) ]]; then
      warn "Cannot interpret the DKMS state: $line"
      return 1
    fi
  done <<<"$status"
}

unregister_driver() {
  local status
  status=$(dkms_status) || return 1
  if [[ -n $status ]]; then
    dkms remove -m "$name" -v "$version" --all || return 1
  fi
  rm -rf -- "${source_dir:?}"
}

# Changes nothing unless DKMS answers and the driver can be unloaded. These tell how far it got.
unloaded=0 removing=0
remove_driver() {
  if ! dkms_status >/dev/null; then
    warn "DKMS does not report its modules."
    return 1
  fi
  if is_loaded "$module"; then
    if ! modprobe -r "$module"; then
      warn "The driver could not be unloaded, for example because it is in use."
      return 1
    fi
    unloaded=1
  fi
  removing=1
  unregister_driver || return 1
  rm -f -- "${blacklist:?}"
}

# Loads the modules that were in use before the first installation.
load_original_modules() {
  local original failed=0
  [[ -f $modules_file ]] || return 0
  while read -r original; do
    modprobe "$original" || failed=1
  done <"$modules_file"
  return "$failed"
}

restore_damx() {
  is_recorded "$damx" || return 0
  restore_service "$damx" "$(recorded_enabled "$damx")" \
    "$(awk -v unit="$damx" '$1 == unit { print $3; exit }' "$state/services")" || return 1
  grep -vF -- "$damx " "$state/services" >"$state/services.tmp" || true
  mv -f -- "$state/services.tmp" "$state/services"
  [[ -s $state/services ]] || rm -f -- "${state:?}/services"
}

if [[ $mode == rollback ]]; then
  if ! remove_driver; then
    if ((!removing)); then
      warn "Nothing was changed."
    else
      warn "DKMS did not remove the driver completely."
    fi
    if ((unloaded)); then
      if modprobe "$module" && is_loaded "$module"; then
        warn "The driver is loaded again."
      elif load_original_modules; then
        warn "The modules from before its installation are loaded until the next boot."
      else
        warn "No replacement could be loaded. Reboot to get a driver."
      fi
    fi
    warn "Fix the cause and run $0 --rollback again."
    exit 1
  fi
  if ! load_original_modules; then
    warn "The original driver could not be loaded. Reboot, or run $0 --rollback again."
    exit 1
  fi
  if has_systemd && is_recorded "$damx"; then
    # Aborts if systemd gives no clear answer. Running this again continues here.
    query_unit powerchordd.service
    if daemon_present; then
      echo "$damx stays off until PowerChord is uninstalled, which replaces it as well."
    elif ! restore_damx; then
      warn "$damx could not be restored. Fix the cause and run $0 --rollback again."
      exit 1
    fi
  fi
  rm -rf -- "${modules_file:?}" "${previous:?}"
  rmdir --ignore-fail-on-non-empty "$state" 2>/dev/null || true
  echo "The Acer driver is removed."
  exit 0
fi

vendor=$(cat "$root/sys/class/dmi/id/sys_vendor" 2>/dev/null || true)
if [[ ${vendor,,} != acer* ]]; then
  if ((!force)); then
    warn "This machine reports the vendor '${vendor:-unknown}', not Acer. The driver talks to"
    warn "Acer firmware only and replaces acer_wmi. Use --force if you are certain."
    exit 1
  fi
  warn "Continuing on '${vendor:-unknown}' because of --force."
fi

# Compile a copy first. Nothing on the system has changed if this fails.
trial=$(mktemp -d)
trap 'rm -rf -- "${trial:?}"' EXIT
cp -a -- "drivers/$name/." "$trial"
if ! make -C "$trial"; then
  warn "The driver does not build for kernel $(uname -r). Are its headers installed?"
  exit 1
fi

planned_services=()
if has_systemd; then
  # Aborts here, before any change, when systemd does not report a clear state.
  plan_services "$damx"
fi

# Aborts here as well if the state is unclear.
status=$(dkms_status)
builds=$(dkms_builds)

# $previous is the state before this run: files to bring back and flags for what was in use.
install -d -m755 "$state"
if [[ -d $previous ]]; then
  warn "An earlier installation was interrupted. Continuing from its original state."
else
  rm -rf -- "${previous:?}.tmp"
  mkdir "$previous.tmp"
  if [[ -d $source_dir ]]; then
    cp -a -- "$source_dir" "$previous.tmp/source"
  fi
  if [[ -f $blacklist ]]; then
    cp -a -- "$blacklist" "$previous.tmp/blacklist"
  fi
  # One line per kernel and architecture. Absent if the driver is not registered with DKMS.
  if [[ -n $status ]]; then echo "$builds" >"$previous.tmp/builds"; fi
  if is_loaded "$module"; then touch "$previous.tmp/loaded"; fi
  if is_recorded "$damx"; then touch "$previous.tmp/damx-recorded"; fi
  sync
  mv -- "$previous.tmp" "$previous"
fi
if [[ -e $previous/installed && ! -e $previous/builds ]]; then
  # Left by an earlier version, which did not note the kernels. The running one had the driver, and
  # so did those that still have it.
  printf '%s\n' "$builds" "$(uname -r) $(uname -m) installed" | sort -u |
    write_atomic "$previous/builds"
fi
if [[ ! -f $modules_file ]]; then
  if is_loaded "$module"; then
    # Installed by the first release, which kept no record. It replaces the stock driver.
    echo acer_wmi
  else
    for original in acer_wmi linuwu_sense; do
      if is_loaded "$original"; then echo "$original"; fi
    done
  fi | write_atomic "$modules_file"
fi

restore_source() {
  [[ -d $previous/source ]] || return 0
  cp -a -- "$previous/source" "$source_dir" || return 1
  [[ -e $previous/builds ]] || return 0
  dkms add -m "$name" -v "$version" || return 1
  local kernel arch result command failed=0
  while read -r kernel arch result; do
    [[ -n $kernel ]] || continue
    command=install
    [[ $result == installed ]] || command=build
    if ! dkms "$command" -m "$name" -v "$version" -k "$kernel" -a "$arch" </dev/null; then
      warn "The driver for kernel $kernel ($arch) could not be restored."
      failed=1
    fi
  done <"$previous/builds"
  return "$failed"
}

# The other kernels that had the driver lost it with the old version.
install_for_other_kernels() {
  local kernel arch result
  [[ -e $previous/builds ]] || return 0
  while read -r kernel arch result; do
    if [[ $result != installed || $kernel == "$(uname -r)" ]]; then continue; fi
    if ! dkms install -m "$name" -v "$version" -k "$kernel" -a "$arch" </dev/null; then
      warn "The driver does not build for kernel $kernel ($arch), which had the old one."
      warn "Install the headers of that kernel, or remove the kernel."
      return 1
    fi
  done <"$previous/builds"
}

restore_modules() {
  if [[ -e $previous/loaded ]]; then
    modprobe "$module"
  else
    load_original_modules
  fi
}

roll_back() {
  local code=$? failed=0
  trap - EXIT
  trap '' INT TERM HUP
  set +e
  rm -rf -- "${trial:?}"
  warn "Driver installation failed, restoring the previous state."
  # Every step is attempted, but the old sources must not go below a registered new build.
  if remove_driver; then
    restore_source || failed=1
  else
    failed=1
  fi
  if [[ -f $previous/blacklist ]]; then
    install -Dm644 "$previous/blacklist" "$blacklist" || failed=1
  fi
  restore_modules || failed=1
  if [[ ! -e $previous/damx-recorded ]] && is_recorded "$damx"; then
    if ! query_unit powerchordd.service; then
      failed=1
    elif daemon_present; then
      warn "$damx stays off, because PowerChord replaces it as well."
    else
      restore_damx || failed=1
    fi
  fi
  if ((failed)); then
    warn "Rollback is incomplete. The original state is kept in $previous."
    warn "Run $0 again to retry, or $0 --rollback to return to the stock driver."
  else
    [[ -e $previous/loaded || -e $previous/source ]] || rm -f -- "${modules_file:?}"
    rm -rf -- "${previous:?}"
    rmdir --ignore-fail-on-non-empty "$state" 2>/dev/null
  fi
  exit "$((code ? code : 1))"
}
trap roll_back EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# DAMX drives linuwu_sense, which this driver replaces.
if has_systemd; then
  record_services
  replace_services "$damx"
fi

unregister_driver
# DKMS rebuilds these as root later, so they must not stay owned by the checkout's user.
install -Dm644 -t "$source_dir" "drivers/$name"/{LICENSE,dkms.conf,Makefile,powerchord_acer_wmi.c}
dkms add -m "$name" -v "$version"
dkms build -m "$name" -v "$version"
dkms install -m "$name" -v "$version"
install_for_other_kernels

for loaded in "$module" acer_wmi linuwu_sense; do
  if is_loaded "$loaded"; then
    modprobe -r "$loaded"
  fi
done
modprobe "$module"
if ! is_loaded "$module"; then
  warn "$module was built but did not load."
  exit 1
fi
# From the next boot on, the stock driver must not claim the device first.
install -Dm644 packaging/modprobe.d/powerchord-acer.conf "$blacklist"

trap - EXIT INT TERM HUP
rm -rf -- "${trial:?}" "${previous:?}"
echo "Installed. Controls exposed by the firmware:"
ls "$root/sys/devices/platform/acer-wmi/" 2>/dev/null || echo "  none (this model is not supported)"
echo "Undo with: sudo $0 --rollback"
