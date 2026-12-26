# shellcheck shell=bash
# Records and restores the services PowerChord replaces. Sourced by install.sh and uninstall.sh.
#
# $state/services holds one "unit enabled-state active-state" line per service, captured before
# PowerChord first touched it. Later installs never overwrite an existing line, so the original
# state survives upgrades, reinstalls and interrupted runs. The state "unknown" only comes from
# the marker files of the first release. If systemd cannot tell us a state, nothing is changed.
#
# $state/previous exists only while an install is in progress. It is a complete snapshot made
# before the first change, so a rollback also works after a crash. Without its "daemon" file it
# belongs to an installation with --no-init, which covers files only.

# They serve the same D-Bus names or write the same power and fan controls.
# shellcheck disable=SC2034 # used by install.sh
POWERCHORD_CONFLICTS=(
  power-profiles-daemon.service
  tuned-ppd.service
  tlp.service
  tlp-pd.service
  damx-daemon.service
)

# Lets the tests run unprivileged against fake systemctl and busctl commands.
root=${POWERCHORD_TEST_ROOT:-}
if [[ -n $root && $EUID == 0 ]]; then
  echo "POWERCHORD_TEST_ROOT must not be used as root" >&2
  exit 1
fi
state=$root/var/lib/powerchord

warn() {
  echo "$*" >&2
}

require_root() {
  if [[ $EUID != 0 && -z $root ]]; then
    warn "This needs root, for example: sudo $0"
    exit 1
  fi
}

require_systemd() {
  local tool
  for tool in systemctl busctl; do
    if ! command -v "$tool" >/dev/null; then
      warn "$tool not found. On systems without systemd use --no-init."
      exit 1
    fi
  done
}

reload_managers() {
  systemctl daemon-reload &&
    busctl --system call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig
}

# Replaces a file in one step, so an interruption leaves the old or the new content.
write_atomic() {
  local target=$1
  cat >"$target.tmp"
  sync -- "$target.tmp"
  mv -f -- "$target.tmp" "$target"
}

# Sets load, enabled and active, which callers declare local, or fails without a clear answer.
# Uses one "show" call because is-enabled and is-active also fail for perfectly normal states.
query_unit() {
  local output='' key value
  load='' enabled='' active=''
  output=$(systemctl show -p LoadState -p UnitFileState -p ActiveState "$1") || output=''
  while IFS='=' read -r key value; do
    case $key in
      LoadState) load=$value ;;
      UnitFileState) enabled=$value ;;
      ActiveState) active=$value ;;
    esac
  done <<<"$output"
  if [[ $load == not-found && -n $active ]]; then
    enabled=none
  fi
  if [[ -z $load || -z $enabled || -z $active ]]; then
    warn "Cannot determine the state of $1."
    return 1
  fi
}

# Type=simple services count as started before they have had a chance to fail.
daemon_stays_running() {
  local load enabled active
  sleep "${POWERCHORD_SETTLE_SECONDS:-2}"
  query_unit powerchordd.service && [[ $active == active ]]
}

has_managed_state() {
  [[ -e $state/services || -e $state/previous/daemon ]] || compgen -G "$state/*.masked" >/dev/null
}

# DAMX conflicts with the daemon and with the Acer driver. Each uninstaller leaves it off while the
# other part is present, so that the last one restores it.
# shellcheck disable=SC2034 # used by uninstall.sh and install-acer-driver.sh
damx="damx-daemon.service"

# Also true for an interrupted installation and for one by the first release, which kept no record.
acer_driver_present() {
  [[ -e $root/etc/modprobe.d/powerchord-acer.conf || -e $state/acer-modules ||
    -d $state/acer-previous ]] || compgen -G "$root/usr/src/powerchord-acer-wmi-*" >/dev/null
}

# The same for the daemon. Needs the answer of "query_unit powerchordd.service" in load.
daemon_present() {
  [[ $load != not-found || -e $root/usr/bin/powerchordd || -d $state/previous ]]
}

is_recorded() {
  [[ -f $state/services ]] && grep -qF -- "$1 " "$state/services"
}

recorded_enabled() {
  awk -v unit="$1" '$1 == unit { print $2; exit }' "$state/services"
}

append_services() {
  (($#)) || return 0
  { cat -- "$state/services" 2>/dev/null || true; printf '%s\n' "$@"; } |
    write_atomic "$state/services"
}

# Earlier installers only left "<unit>.masked" markers for the units they had masked.
import_legacy_markers() {
  local unit lines=()
  local legacy=(power-profiles-daemon.service damx-daemon.service)
  for unit in "${legacy[@]}"; do
    if [[ -e $state/$unit.masked ]] && ! is_recorded "$unit"; then
      lines+=("$unit unknown unknown")
    fi
  done
  append_services "${lines[@]}"
  for unit in "${legacy[@]}"; do
    rm -f -- "${state:?}/${unit:?}.masked"
  done
}

# Collects what record_services will write. Changes nothing, so it can still abort safely.
plan_services() {
  local unit load enabled active
  planned_services=()
  for unit; do
    if is_recorded "$unit" || [[ -e $state/$unit.masked ]]; then
      continue
    fi
    query_unit "$unit" || return 1
    # Services that are not installed need no mask. A later reinstall picks up new ones.
    [[ $load == not-found ]] || planned_services+=("$unit $enabled $active")
  done
}

record_services() {
  append_services "${planned_services[@]}"
}

# Units that were already masked belong to the administrator and stay that way.
was_masked() {
  [[ $1 == masked || $1 == masked-runtime ]]
}

# Stops and masks the recorded ones among the given units.
replace_services() {
  local unit
  for unit; do
    if ! is_recorded "$unit" || was_masked "$(recorded_enabled "$unit")"; then
      continue
    fi
    # Block D-Bus activation before stopping. Otherwise a desktop client can
    # immediately restart power-profiles-daemon and cancel the stop job.
    if ! systemctl mask "$unit"; then
      # A unit file in /etc/systemd/system cannot be masked.
      warn "$unit could not be masked, disabling it instead"
      systemctl disable "$unit"
    fi
    systemctl stop "$unit" || return 1
  done
}

restore_service() {
  local unit=$1 old_enabled=$2 old_active=$3 load enabled active
  was_masked "$old_enabled" && return 0
  systemctl unmask "$unit" || return 1
  query_unit "$unit" || return 1
  # The service may have been uninstalled in the meantime. Only our mask was left.
  [[ $load == not-found ]] && return 0
  if [[ $old_enabled == enabled && $enabled != enabled ]]; then
    systemctl enable "$unit" || return 1
  fi
  if [[ $old_active == unknown && $enabled == enabled ]]; then
    old_active=active
  fi
  case $old_active in
    active | activating | reloading) systemctl start "$unit" || return 1 ;;
  esac
}

# Restores every recorded service that is not listed in the file $1, except DAMX while the Acer
# driver replaces it. Keeps going after errors.
restore_services_except() {
  local keep=$1 unit enabled active failed=0
  [[ -f $state/services ]] || return 0
  while read -r unit enabled active; do
    if [[ -f $keep ]] && grep -qF -- "$unit " "$keep"; then
      continue
    fi
    if [[ $unit == "$damx" ]] && acer_driver_present; then
      echo "$damx stays off, because the Acer driver replaces it as well."
      continue
    fi
    if ! restore_service "$unit" "$enabled" "$active"; then
      warn "Could not restore $unit (was $enabled, $active)"
      failed=1
    fi
  done <"$state/services"
  return "$failed"
}

# Copies the installed files to $state/previous.tmp.
save_files() {
  rm -rf -- "${state:?}/previous.tmp"
  mkdir -p "$state/previous.tmp/files" || return 1
  save_previous() {
    # -e alone is false for a dangling link.
    [[ -e $root$3 || -L $root$3 ]] || return 0
    mkdir -p "$state/previous.tmp/files${3%/*}" &&
      cp -a -- "$root$3" "$state/previous.tmp/files$3"
  }
  powerchord_files save_previous
}

# Returns every file to its state in $state/previous. Keeps going after errors.
restore_files() {
  local failed=0
  restore_previous() {
    local saved=$state/previous/files$3
    if [[ -e $saved || -L $saved ]]; then
      cp -a -- "$saved" "$root$3.powerchord-new" && mv -f -- "$root$3.powerchord-new" "$root$3"
    else
      rm -f -- "$root${3:?}" "$root${3:?}.powerchord-new"
    fi || failed=1
  }
  powerchord_files restore_previous
  return "$failed"
}

# Transaction for --no-init: covers the files and never asks systemd.
begin_file_transaction() {
  if [[ -e $state/previous/daemon ]]; then
    warn "An interrupted installation manages systemd services. Nothing was changed."
    warn "Run $0 without --no-init on the running system."
    return 1
  fi
  install -d -m755 "$state"
  if [[ -d $state/previous ]]; then
    warn "An earlier installation was interrupted. Continuing from its original state."
    return
  fi
  save_files
  sync
  mv -- "$state/previous.tmp" "$state/previous"
}

rollback_file_transaction() {
  # The snapshot does not contain the unit, so the unit is not restored or removed either.
  if ! POWERCHORD_UNIT_DIR='' restore_files; then
    warn "Rollback is incomplete. The original files are kept in $state/previous."
    warn "Run install.sh --no-init or uninstall.sh --no-init again."
    return 1
  fi
  commit_transaction
}

# Snapshot of installed files and recorded services, made visible in one step.
begin_transaction() {
  local load enabled active
  query_unit powerchordd.service || return 1
  install -d -m755 "$state"
  import_legacy_markers
  if [[ -d $state/previous && ! -e $state/previous/daemon ]]; then
    warn "An earlier installation with --no-init was interrupted. Restoring its original files."
    rollback_file_transaction || return 1
    install -d -m755 "$state"
  fi
  if [[ -d $state/previous ]]; then
    warn "An earlier installation was interrupted. Continuing from its original state."
    return
  fi
  save_files
  if [[ -f $state/services ]]; then
    cp -a -- "$state/services" "$state/previous.tmp/services"
  fi
  echo "$enabled $active" >"$state/previous.tmp/daemon"
  sync
  mv -- "$state/previous.tmp" "$state/previous"
}

commit_transaction() {
  # Renaming first keeps a half-deleted snapshot from being mistaken for a complete one.
  mv -- "$state/previous" "$state/previous.tmp"
  rm -rf -- "${state:?}/previous.tmp"
  rmdir --ignore-fail-on-non-empty "$state" 2>/dev/null || true
}

rollback_transaction() {
  local old_enabled='' old_active='' load enabled active failed=0
  read -r old_enabled old_active <"$state/previous/daemon" || failed=1
  if ! query_unit powerchordd.service; then
    failed=1
  elif [[ $load != not-found ]]; then
    systemctl stop powerchordd.service || failed=1
    if [[ $old_enabled != enabled ]]; then
      systemctl disable powerchordd.service || failed=1
    fi
  fi
  restore_files || failed=1
  reload_managers >/dev/null || failed=1
  restore_services_except "$state/previous/services" || failed=1
  if [[ $old_active == active ]]; then
    if ! systemctl start powerchordd.service || ! daemon_stays_running; then
      warn "The previous powerchordd is not running."
      failed=1
    fi
  fi
  if ((failed)); then
    warn "Rollback is incomplete. State is kept in $state. Run install.sh or uninstall.sh again."
    return 1
  fi
  local kept=''
  if acer_driver_present && ! grep -qsF -- "$damx " "$state/previous/services"; then
    kept=$(grep -sF -- "$damx " "$state/services")
  fi
  { cat -- "$state/previous/services" 2>/dev/null; echo "$kept"; } | grep . |
    write_atomic "$state/services"
  [[ -s $state/services ]] || rm -f -- "${state:?}/services"
  commit_transaction
}
