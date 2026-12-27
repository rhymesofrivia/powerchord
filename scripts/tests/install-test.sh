#!/usr/bin/env bash
# Installer scenarios against a temporary root with fake systemctl and busctl commands.
# Runs unprivileged and touches nothing outside its temporary directory.
set -euo pipefail

if [[ $EUID == 0 ]]; then
  echo "Run this test as a regular user." >&2
  exit 1
fi
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf -- "${tmp:?}"' EXIT
mkdir -p "$tmp/path" "$tmp/bin"

# Unit state lives in $FAKE/<unit>/{installed,enabled,active,masked}.
# FAIL_ON and KILL_ON are patterns for the argument list. KILL_ON simulates a power loss,
# or an interruption when SIGNAL is TERM.
cat >"$tmp/path/systemctl" <<'FAKE'
#!/usr/bin/env bash
set -u
echo "systemctl $*" >>"$FAKE/log"
# shellcheck disable=SC2053
[[ -n ${KILL_ON:-} && "$*" == $KILL_ON ]] && { kill -"${SIGNAL:-KILL}" "$PPID"; exit 1; }
# shellcheck disable=SC2053
[[ -n ${FAIL_ON:-} && "$*" == $FAIL_ON ]] && exit 1
command=$1 now=0 unit=${!#}
[[ " $* " == *" --now "* ]] && now=1
dir=$FAKE/$unit
installed() {
  if [[ $unit == powerchordd.service ]]; then
    [[ -e $POWERCHORD_TEST_ROOT/usr/lib/systemd/system/$unit ]]
  else
    [[ -e $dir/installed ]]
  fi
}
case $command in
  daemon-reload) ;;
  show)
    active=inactive enabled=disabled
    [[ -e $dir/active ]] && active=active
    [[ -e $dir/enabled ]] && enabled=enabled
    if [[ -e $dir/masked ]]; then load=masked enabled=masked
    elif installed; then load=loaded
    else load=not-found enabled=; fi
    # Like the real command, print bare values with --value and pairs otherwise.
    if [[ " $* " == *" --value "* ]]; then echo "$load"
    else printf '%s\n' "LoadState=$load" "UnitFileState=$enabled" "ActiveState=$active"; fi
    ;;
  is-enabled)
    if [[ -e $dir/masked ]]; then echo masked; exit 1; fi
    installed || { echo not-found; exit 4; }
    [[ -e $dir/enabled ]] && { echo enabled; exit 0; }
    echo disabled; exit 1
    ;;
  is-active)
    [[ -e $dir/active ]] && { echo active; exit 0; }
    echo inactive; exit 3
    ;;
  stop)
    # A desktop D-Bus request can immediately reactivate an unmasked service.
    if [[ -e $dir/dbus-activation && ! -e $dir/masked && -e $dir/active ]]; then
      echo "Job for $unit canceled." >&2
      exit 1
    fi
    rm -f "$dir/active"
    ;;
  start | restart)
    [[ -e $dir/masked ]] && exit 1
    installed || exit 5
    mkdir -p "$dir"
    [[ -n ${CRASHING:-} && $unit == "$CRASHING" ]] || touch "$dir/active"
    ;;
  mask) mkdir -p "$dir"; touch "$dir/masked" ;;
  unmask) rm -f "$dir/masked" ;;
  enable) mkdir -p "$dir"; touch "$dir/enabled" ;;
  disable) rm -f "$dir/enabled"; ((now)) && rm -f "$dir/active" ;;
  *) echo "unexpected: systemctl $*" >&2; exit 99 ;;
esac
exit 0
FAKE
cat >"$tmp/path/busctl" <<'FAKE'
#!/usr/bin/env bash
echo "busctl $*" >>"$FAKE/log"
FAKE
# Just enough DKMS and modules for install-acer-driver.sh, which has its own detailed tests.
cat >"$tmp/path/dkms" <<'FAKE'
#!/usr/bin/env bash
status=$FAKE/dkms
case $1 in
  status) cat "$status" 2>/dev/null || true ;;
  add) echo "powerchord-acer-wmi/0.1.0: added" >"$status" ;;
  install) echo "powerchord-acer-wmi/0.1.0, 7.4, x86_64: installed" >"$status" ;;
  remove) rm "$status" ;;
esac
FAKE
cat >"$tmp/path/modprobe" <<'FAKE'
#!/usr/bin/env bash
modules=$POWERCHORD_TEST_ROOT/sys/module
if [[ $1 == -r ]]; then rmdir "$modules/$2"; else mkdir -p "$modules/$1"; fi
FAKE
printf '#!/bin/sh\n' >"$tmp/path/make"
# Fails or, with INSTALL_SIGNAL, is interrupted while copying a file that matches FAIL_FILE.
real_install=$(command -v install)
export real_install
cat >"$tmp/path/install" <<'FAKE'
#!/usr/bin/env bash
# shellcheck disable=SC2053
if [[ -n ${FAIL_FILE:-} && "$*" == $FAIL_FILE ]]; then
  [[ -z ${INSTALL_SIGNAL:-} ]] || kill -"$INSTALL_SIGNAL" "$PPID"
  exit 1
fi
exec "$real_install" "$@"
FAKE
chmod +x "$tmp/path/"*
export PATH="$tmp/path:$PATH" POWERCHORD_SETTLE_SECONDS=0 POWERCHORD_BIN_SOURCE="$tmp/bin"

PPD=power-profiles-daemon.service
TLP=tlp.service

fail() {
  echo "FAILED: $scenario: $*" >&2
  [[ -f $tmp/output ]] && cat "$tmp/output" >&2
  exit 1
}
version() {
  local binary
  for binary in powerchordd powerchord powerchord-gui powerchord-gui-window; do
    echo "$1" >"$tmp/bin/$binary"
  done
}
unit() {
  local name=$1 flag
  shift
  mkdir -p "$FAKE/$name"
  for flag; do touch "$FAKE/$name/$flag"; done
}
# Prints the state flags of a unit in a fixed order.
flags() {
  local flag result=''
  for flag in installed enabled active masked; do
    [[ -e $FAKE/$1/$flag ]] && result+="$flag "
  done
  echo "${result% }"
}
expect() {
  [[ $(flags "$1") == "$2" ]] || fail "$1 is '$(flags "$1")', expected '$2'"
}
run_install() { "$repo/scripts/install.sh" --prebuilt "$@" >"$tmp/output" 2>&1; }
run_acer() { "$repo/scripts/install-acer-driver.sh" "$@" >"$tmp/output" 2>&1; }
run_uninstall() { "$repo/scripts/uninstall.sh" "$@" >"$tmp/output" 2>&1; }
installed_version() { cat "$POWERCHORD_TEST_ROOT/usr/bin/powerchordd" 2>/dev/null || echo none; }
expect_clean() {
  [[ $(installed_version) == none ]] || fail "files are left behind"
  [[ ! -e $POWERCHORD_TEST_ROOT/usr/share/licenses/powerchord/LICENSE-MIT &&
    ! -e $POWERCHORD_TEST_ROOT/usr/share/licenses/powerchord/LICENSE-APACHE ]] || fail "licenses are left behind"
  [[ ! -e $POWERCHORD_TEST_ROOT/var/lib/powerchord ]] || fail "state is left behind"
  expect powerchordd.service ""
}
begin() {
  scenario=$1
  export POWERCHORD_TEST_ROOT="$tmp/$1/root" FAKE="$tmp/$1/units"
  mkdir -p "$POWERCHORD_TEST_ROOT" "$FAKE"
  version 1
  unit "$PPD" installed enabled active
}

begin dbus-activation-during-stop
rm "$FAKE/$PPD/enabled"
touch "$FAKE/$PPD/dbus-activation"
run_install || fail "D-Bus reactivated the power profiles daemon"
expect "$PPD" "installed masked"
run_uninstall || fail "uninstall after D-Bus activation"
expect "$PPD" "installed active"
expect_clean

begin install-and-uninstall
unit "$TLP" installed
run_install || fail "install"
expect "$PPD" "installed enabled masked"
expect "$TLP" "installed masked"
expect tuned-ppd.service ""
expect powerchordd.service "enabled active"
[[ ! -e $POWERCHORD_TEST_ROOT/var/lib/powerchord/previous ]] || fail "snapshot kept"
mkdir -p "$POWERCHORD_TEST_ROOT/etc/powerchord"
echo user >"$POWERCHORD_TEST_ROOT/etc/powerchord/config.toml"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect "$TLP" "installed"
expect_clean
[[ -f $POWERCHORD_TEST_ROOT/etc/powerchord/config.toml ]] || fail "config deleted"
grep -q "Kept the system configuration" "$tmp/output" || fail "does not mention the config"
run_uninstall --purge || fail "second uninstall"
[[ ! -e $POWERCHORD_TEST_ROOT/etc/powerchord ]] || fail "purge kept the config"

begin reinstall-keeps-original-state
run_install || fail "install"
version 2
run_install || fail "reinstall"
[[ $(installed_version) == 2 ]] || fail "not upgraded"
unit "$TLP" installed enabled active # installed by the user after PowerChord
run_install || fail "third install"
expect "$TLP" "installed enabled masked"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect "$TLP" "installed enabled active"
expect_clean

begin existing-masks-are-kept
unit "$TLP" installed enabled masked
run_install || fail "install"
run_uninstall || fail "uninstall"
expect "$TLP" "installed enabled masked"
expect "$PPD" "installed enabled active"

begin failed-first-install-is-undone
unit "$TLP" installed enabled active
for point in "daemon-reload" "stop $TLP" "enable powerchordd.service" "restart powerchordd.service"; do
  FAIL_ON=$point run_install && fail "succeeded despite failing: $point"
  expect "$PPD" "installed enabled active"
  expect "$TLP" "installed enabled active"
  # A permanently failing daemon-reload also fails the rollback, which must stay retryable.
  if [[ $point == daemon-reload ]]; then
    [[ -d $POWERCHORD_TEST_ROOT/var/lib/powerchord/previous ]] || fail "state was dropped"
    run_uninstall || fail "uninstall after failed rollback"
  fi
  expect_clean
done
CRASHING=powerchordd.service run_install && fail "accepted a crashing daemon"
expect "$PPD" "installed enabled active"
expect_clean

begin failed-upgrade-returns-to-the-old-version
run_install || fail "install"
license_dir=$POWERCHORD_TEST_ROOT/usr/share/licenses/powerchord
for license in LICENSE-MIT LICENSE-APACHE; do
  cmp "$repo/$license" "$license_dir/$license" || fail "wrong or missing $license"
  printf 'previous %s\n' "$license" >"$license_dir/$license"
done
version 2
unit "$TLP" installed active
FAIL_ON="restart powerchordd.service" run_install && fail "upgrade succeeded"
[[ $(installed_version) == 1 ]] || fail "old version not restored"
for license in LICENSE-MIT LICENSE-APACHE; do
  [[ $(cat "$license_dir/$license") == "previous $license" ]] || fail "$license not restored"
done
expect powerchordd.service "enabled active"
expect "$PPD" "installed enabled masked"
expect "$TLP" "installed active"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect_clean

begin interrupted-by-signal
SIGNAL=TERM KILL_ON="mask $PPD" run_install && fail "ignored the signal"
expect "$PPD" "installed enabled active"
expect_clean

begin power-loss-then-retry
for point in "stop $PPD" "mask $PPD" "enable powerchordd.service"; do
  { KILL_ON=$point run_install; } 2>/dev/null && fail "survived: $point"
done
run_install || fail "retry"
expect powerchordd.service "enabled active"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect_clean

begin power-loss-then-failure-or-uninstall
{ KILL_ON="enable powerchordd.service" run_install; } 2>/dev/null && fail "survived"
expect "$PPD" "installed enabled masked"
FAIL_ON="restart powerchordd.service" run_install && fail "succeeded"
expect "$PPD" "installed enabled active"
expect_clean
{ KILL_ON="enable powerchordd.service" run_install; } 2>/dev/null && fail "survived"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect_clean

begin upgrade-from-marker-files
unit "$PPD" masked
rm -f "$FAKE/$PPD/active"
mkdir -p "$POWERCHORD_TEST_ROOT/var/lib/powerchord"
touch "$POWERCHORD_TEST_ROOT/var/lib/powerchord/$PPD.masked"
run_install || fail "install"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect_clean

begin uninstall-can-be-retried
run_install || fail "install"
FAIL_ON="start $PPD" run_uninstall && fail "ignored a restore failure"
run_uninstall || fail "retry"
expect "$PPD" "installed enabled active"
expect_clean

begin replaced-service-was-removed
run_install || fail "install"
rm -f "$FAKE/$PPD/installed" "$FAKE/$PPD/enabled"
run_uninstall || fail "uninstall"
expect "$PPD" ""

begin unknown-service-state-aborts-before-any-change
unit "$TLP" installed enabled masked
for query in "show*$TLP" "show*$PPD" "show*powerchordd.service" "show*" "is-*"; do
  : >"$FAKE/log"
  # Failing is-enabled or is-active calls alone must not matter.
  if FAIL_ON=$query run_install; then
    [[ $query == "is-*" ]] || fail "installed despite failing: $query"
    run_uninstall || fail "uninstall"
  elif grep -qE "systemctl (stop|start|restart|mask|unmask|enable|disable)" "$FAKE/log"; then
    fail "changed services although this failed: $query"
  fi
  expect "$TLP" "installed enabled masked"
  expect "$PPD" "installed enabled active"
  expect_clean
done

begin uninstall-without-init-keeps-managed-state
run_install || fail "install"
run_uninstall --no-init && fail "dropped the state of masked services"
[[ $(installed_version) == 1 ]] || fail "files were removed"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
KILL_ON="stop $PPD" run_install 2>/dev/null && fail "survived"
run_uninstall --no-init && fail "dropped an interrupted transaction"
run_uninstall || fail "uninstall"
expect_clean

begin rollback-verifies-the-old-daemon
run_install || fail "install"
version 2
unit "$TLP" installed active
snapshot=$POWERCHORD_TEST_ROOT/var/lib/powerchord/previous
# Both the new and the restored daemon fail: first to start, then right after starting.
FAIL_ON="*start powerchordd.service" run_install && fail "upgrade succeeded"
[[ -d $snapshot ]] || fail "transaction dropped although the old daemon did not start"
[[ $(installed_version) == 1 ]] || fail "old version not restored"
expect "$TLP" "installed active"
CRASHING=powerchordd.service run_install && fail "upgrade succeeded"
[[ -d $snapshot ]] || fail "transaction dropped although the old daemon crashed"
run_install || fail "retry"
[[ ! -d $snapshot && $(installed_version) == 2 ]] || fail "retry did not complete"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect "$TLP" "installed active"
expect_clean

# State left by the first release: it masked units even when they were not installed, marked
# only those it had masked itself, and knew nothing about TLP.
original_release() {
  unit "$PPD" installed enabled masked
  rm -f "$FAKE/$PPD/active"
  unit damx-daemon.service masked
  unit "$TLP" installed enabled active
  local path
  for path in usr/bin usr/lib/systemd/system var/lib/powerchord etc/powerchord; do
    mkdir -p "$POWERCHORD_TEST_ROOT/$path"
  done
  echo original >"$POWERCHORD_TEST_ROOT/usr/bin/powerchordd"
  echo original >"$POWERCHORD_TEST_ROOT/usr/lib/systemd/system/powerchordd.service"
  echo settings >"$POWERCHORD_TEST_ROOT/etc/powerchord/config.toml"
  touch "$POWERCHORD_TEST_ROOT/var/lib/powerchord/"{"$PPD",damx-daemon.service}.masked
  unit powerchordd.service enabled active
}
expect_config() {
  [[ $(cat "$POWERCHORD_TEST_ROOT/etc/powerchord/config.toml") == settings ]] || fail "config changed"
}

begin upgrade-from-the-first-release
original_release
FAIL_ON="enable powerchordd.service" run_install && fail "succeeded"
[[ $(installed_version) == original ]] || fail "original not restored"
expect powerchordd.service "enabled active"
expect "$PPD" "installed enabled masked"
expect damx-daemon.service "masked"
expect "$TLP" "installed enabled active"
expect_config
run_install || fail "upgrade"
expect powerchordd.service "enabled active"
expect_config
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect damx-daemon.service ""
expect "$TLP" "installed enabled active"
expect_config
rm -r "$POWERCHORD_TEST_ROOT/etc/powerchord"
expect_clean

begin first-release-kept-an-administrators-mask
original_release
rm "$POWERCHORD_TEST_ROOT/var/lib/powerchord/$PPD.masked"
run_install || fail "upgrade"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled masked"

begin staging
stage="$tmp/staging/pkg"
run_install --destdir "$stage" || fail "stage"
[[ -x $stage/usr/bin/powerchordd && -x $stage/usr/bin/powerchord-gui-window ]] || fail "binary missing"
[[ -f $stage/usr/lib/systemd/system/powerchordd.service ]] || fail "unit missing"
run_install --destdir "$stage-openrc" --no-init || fail "stage without init"
[[ ! -e $stage-openrc/usr/lib/systemd ]] || fail "unit staged without systemd"
POWERCHORD_UNIT_DIR=/lib/systemd/system run_install --destdir "$stage-deb" || fail "override"
[[ -f $stage-deb/lib/systemd/system/powerchordd.service ]] || fail "unit dir ignored"
run_install --destdir / && fail "accepted / as staging directory"
[[ ! -e $FAKE/log ]] || fail "staging called systemctl"
expect "$PPD" "installed enabled active"

begin no-init
run_install --no-init || fail "install"
[[ $(installed_version) == 1 ]] || fail "files missing"
run_uninstall --no-init || fail "uninstall"
expect_clean
[[ ! -e $POWERCHORD_TEST_ROOT/usr/share/licenses/powerchord ]] || fail "license directory is left behind"
[[ ! -e $FAKE/log ]] || fail "systemctl was called"

begin no-init-keeps-unrelated-licenses
run_install --no-init || fail "install"
license_dir=$POWERCHORD_TEST_ROOT/usr/share/licenses/powerchord
printf 'local notice\n' >"$license_dir/local-notice"
run_uninstall --no-init || fail "uninstall"
expect_clean
[[ $(cat "$license_dir/local-notice") == 'local notice' ]] || fail "unrelated license file was removed or changed"
[[ ! -e $FAKE/log ]] || fail "systemctl was called"

begin no-init-is-a-transaction
new_file="*powerchord-autostart.desktop*" # one of the last files
FAIL_FILE=$new_file run_install --no-init && fail "ignored a copy that failed"
[[ -z $(find "$POWERCHORD_TEST_ROOT" -type f) ]] || fail "files are left behind"
expect_clean
run_install --no-init || fail "install"
version 2
for signal in "" TERM INT HUP; do
  INSTALL_SIGNAL=$signal FAIL_FILE=$new_file run_install --no-init && fail "ignored: ${signal:-failure}"
  [[ $(cat "$POWERCHORD_TEST_ROOT/usr/bin/"*) == $'1\n1\n1\n1' ]] || fail "mixed versions after ${signal:-failure}"
  [[ ! -e $POWERCHORD_TEST_ROOT/var/lib/powerchord ]] || fail "state is left behind"
  [[ -z $(find "$POWERCHORD_TEST_ROOT" -name "*.powerchord-new") ]] || fail "temporary file left"
done
# After a power loss the next failure still returns to the files from before.
power_loss() {
  { INSTALL_SIGNAL=KILL FAIL_FILE=$new_file run_install --no-init; } 2>/dev/null && fail "survived"
  [[ $(installed_version) == 2 ]] || fail "was not interrupted halfway"
}
power_loss
FAIL_FILE=$new_file run_install --no-init && fail "ignored a copy that failed"
[[ $(cat "$POWERCHORD_TEST_ROOT/usr/bin/"*) == $'1\n1\n1\n1' ]] || fail "original files lost"
power_loss
run_install --no-init || fail "retry"
[[ $(cat "$POWERCHORD_TEST_ROOT/usr/bin/"*) == $'2\n2\n2\n2' ]] || fail "retry did not complete"
[[ ! -e $POWERCHORD_TEST_ROOT/var/lib/powerchord ]] || fail "state is left behind"
version 1
run_install --no-init || fail "downgrade"
version 2
power_loss
run_uninstall --no-init || fail "uninstall after a power loss"
expect_clean
[[ ! -e $FAKE/log ]] || fail "systemctl was called"

begin rollback-keeps-links
mkdir -p "$POWERCHORD_TEST_ROOT/usr/"{bin,lib/other}
echo linked >"$POWERCHORD_TEST_ROOT/usr/lib/other/powerchordd"
ln -s ../lib/other/powerchordd "$POWERCHORD_TEST_ROOT/usr/bin/powerchordd"
ln -s /missing/powerchord "$POWERCHORD_TEST_ROOT/usr/bin/powerchord"
for option in --no-init ""; do
  FAIL_FILE=$new_file run_install $option && fail "ignored a copy that failed"
  [[ $(installed_version) == linked ]] || fail "relative link lost ($option)"
  [[ $(readlink "$POWERCHORD_TEST_ROOT/usr/bin/powerchordd") == ../lib/other/powerchordd ]] ||
    fail "relative link changed"
  [[ $(readlink "$POWERCHORD_TEST_ROOT/usr/bin/powerchord") == /missing/powerchord ]] ||
    fail "dangling link lost"
  [[ ! -e $POWERCHORD_TEST_ROOT/usr/bin/powerchord-gui &&
    ! -e $POWERCHORD_TEST_ROOT/usr/bin/powerchord-gui-window ]] || fail "new file left behind"
done

begin no-init-and-systemd-transactions-do-not-mix
run_install --no-init || fail "install"
mkdir -p "$POWERCHORD_TEST_ROOT/usr/lib/systemd/system"
echo packaged >"$POWERCHORD_TEST_ROOT/usr/lib/systemd/system/powerchordd.service"
version 2
power_loss
# Continuing with systemd first completes the rollback of the files.
FAIL_ON="restart powerchordd.service" run_install && fail "succeeded"
[[ $(installed_version) == 1 ]] || fail "original files lost"
[[ $(cat "$POWERCHORD_TEST_ROOT/usr/lib/systemd/system/powerchordd.service") == packaged ]] || fail "unit lost"
expect "$PPD" "installed enabled active"
{ KILL_ON="stop $PPD" run_install; } 2>/dev/null && fail "survived"
run_install --no-init && fail "took over a transaction that manages services"
[[ $(installed_version) == 2 ]] || fail "changed files"
run_uninstall || fail "uninstall"
expect "$PPD" "installed enabled active"
expect_clean

# DAMX conflicts with the daemon and with the Acer driver. It returns with the last of them.
DAMX=damx-daemon.service
begin_damx() {
  begin "$1"
  unit "$DAMX" installed enabled active
  mkdir -p "$POWERCHORD_TEST_ROOT/sys/class/dmi/id" "$POWERCHORD_TEST_ROOT/sys/module/linuwu_sense" \
    "$POWERCHORD_TEST_ROOT/run/systemd/system"
  echo Acer >"$POWERCHORD_TEST_ROOT/sys/class/dmi/id/sys_vendor"
}
for installed_first in run_install run_acer; do
  for removed_first in daemon driver; do
    begin_damx "damx-$installed_first-$removed_first"
    "$installed_first" || fail "first install"
    run_install || fail "install"
    run_acer || fail "driver install"
    expect "$DAMX" "installed enabled masked"
    if [[ $removed_first == daemon ]]; then
      run_uninstall || fail "uninstall"
      grep -q "$DAMX" "$tmp/output" || fail "does not say that DAMX stays off"
      expect "$PPD" "installed enabled active"
      expect "$DAMX" "installed enabled masked"
      run_uninstall --purge || fail "second uninstall"
      expect "$DAMX" "installed enabled masked"
      run_acer --rollback || fail "driver rollback"
    else
      run_acer --rollback || fail "driver rollback"
      expect "$DAMX" "installed enabled masked"
      run_uninstall || fail "uninstall"
    fi
    expect "$DAMX" "installed enabled active"
    expect "$PPD" "installed enabled active"
    expect_clean
  done
done

# A failed installation of one part must not bring DAMX back while the other part is there.
begin_damx damx-failed-daemon-installation-beside-the-driver
{ KILL_ON="enable powerchordd.service" run_install; } 2>/dev/null && fail "survived"
run_acer || fail "driver install"
FAIL_ON="restart powerchordd.service" run_install && fail "succeeded"
expect "$PPD" "installed enabled active"
expect "$DAMX" "installed enabled masked"
grep -q "$DAMX stays off" "$tmp/output" || fail "does not say that DAMX stays off"
[[ ! -e $POWERCHORD_TEST_ROOT/var/lib/powerchord/previous ]] || fail "snapshot kept"
run_acer --rollback || fail "driver rollback"
expect "$DAMX" "installed enabled active"
expect_clean

begin_damx damx-failed-driver-installation-beside-the-daemon
{ KILL_ON="mask $DAMX" run_acer; } 2>/dev/null && fail "survived"
run_install || fail "install"
FAIL_FILE="*dkms.conf*" run_acer && fail "succeeded"
expect "$DAMX" "installed enabled masked"
[[ ! -e $POWERCHORD_TEST_ROOT/var/lib/powerchord/acer-previous ]] || fail "snapshot kept"
run_uninstall || fail "uninstall"
expect "$DAMX" "installed enabled active"
expect_clean

begin_damx damx-with-a-driver-from-the-first-release
run_install || fail "install"
mkdir -p "$POWERCHORD_TEST_ROOT/etc/modprobe.d"
touch "$POWERCHORD_TEST_ROOT/etc/modprobe.d/powerchord-acer.conf"
run_uninstall || fail "uninstall"
expect "$DAMX" "installed enabled masked"
run_acer --rollback || fail "driver rollback"
expect "$DAMX" "installed enabled active"
expect_clean

begin_damx damx-and-files-installed-without-systemd
run_acer || fail "driver install"
run_install --no-init || fail "install"
run_acer --rollback || fail "driver rollback"
expect "$DAMX" "installed enabled masked"
run_uninstall || fail "uninstall"
expect "$DAMX" "installed enabled active"
expect_clean

echo "Installer scenarios passed."
