#!/usr/bin/env bash
# Acer driver installer scenarios with fake dkms, modprobe, make and systemctl commands.
# Runs unprivileged, loads no module and touches nothing outside its temporary directory.
set -euo pipefail

if [[ $EUID == 0 ]]; then
  echo "Run this test as a regular user." >&2
  exit 1
fi
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf -- "${tmp:?}"' EXIT
mkdir -p "$tmp/path"

cat >"$tmp/path/fake" <<'FAKE'
#!/usr/bin/env bash
set -u
command="${0##*/} $*"
echo "$command" >>"$LOG"
modules=$POWERCHORD_TEST_ROOT/sys/module
# The stock driver must stay usable until the replacement is installed.
if [[ $command == "dkms build"* && -e $POWERCHORD_TEST_ROOT/etc/modprobe.d/powerchord-acer.conf ]]; then
  echo "blacklisted too early" >>"$LOG"
fi
# shellcheck disable=SC2053
[[ -n ${FAIL_ON:-} && $command == $FAIL_ON ]] && exit 1
# shellcheck disable=SC2053
[[ -n ${FAIL_TOO:-} && $command == $FAIL_TOO ]] && exit 1
registered=$POWERCHORD_TEST_ROOT.dkms
# Only fails for the new sources. The tests mark the old ones with a file.
# shellcheck disable=SC2053
[[ -n ${FAIL_NEW:-} && $command == $FAIL_NEW &&
  ! -e $POWERCHORD_TEST_ROOT/usr/src/powerchord-acer-wmi-0.1.0/old ]] && exit 1
package=powerchord-acer-wmi/0.1.0
kernel=7.4 arch=x86_64
[[ $command =~ \ -k\ ([^ ]+)\ -a\ ([^ ]+) ]] && kernel=${BASH_REMATCH[1]} arch=${BASH_REMATCH[2]}
case $command in
  "dkms status"*) cat "$registered" 2>/dev/null ;;
  "dkms add"*)
    [[ ! -e $registered ]] || exit 3
    echo "$package: added" >"$registered"
    ;;
  "dkms build"* | "dkms install"*)
    [[ -e $registered && -e $POWERCHORD_TEST_ROOT/usr/src/powerchord-acer-wmi-0.1.0/dkms.conf ]] || exit 3
    result=installed
    [[ $1 == install ]] || result=built
    others=$(grep -v -e ": added" -e ", $kernel, $arch:" "$registered")
    printf '%s\n' ${others:+"$others"} "$package, $kernel, $arch: $result" >"$registered"
    ;;
  "dkms remove"*) rm "$registered" 2>/dev/null || exit 3 ;;
  "modprobe -r "*) rmdir "$modules/$2" ;;
  "modprobe "*) mkdir -p "$modules/$1" ;;
  "systemctl show"*damx*)
    if [[ -n ${DAMX:-} ]]; then
      printf '%s\n' LoadState=loaded UnitFileState=enabled ActiveState=active
    else
      printf '%s\n' LoadState=not-found UnitFileState= ActiveState=inactive
    fi
    ;;
  "systemctl show"*) printf '%s\n' LoadState=not-found UnitFileState= ActiveState=inactive ;;
esac
exit 0
FAKE
chmod +x "$tmp/path/fake"
for command in dkms modprobe make systemctl; do
  ln -s fake "$tmp/path/$command"
done
export PATH="$tmp/path:$PATH"

fail() {
  echo "FAILED: $scenario: $*" >&2
  cat "$tmp/output" "$LOG" >&2 || true
  exit 1
}
run() { "$repo/scripts/install-acer-driver.sh" "$@" >"$tmp/output" 2>&1; }
begin() {
  scenario=$1
  export POWERCHORD_TEST_ROOT="$tmp/$1" LOG="$tmp/$1.log"
  mkdir -p "$POWERCHORD_TEST_ROOT/sys/class/dmi/id" "$POWERCHORD_TEST_ROOT/sys/module/acer_wmi" \
    "$POWERCHORD_TEST_ROOT/run/systemd/system"
  echo "$2" >"$POWERCHORD_TEST_ROOT/sys/class/dmi/id/sys_vendor"
  : >"$LOG"
  snapshot=$POWERCHORD_TEST_ROOT/var/lib/powerchord/acer-previous
}
loaded() { ls "$POWERCHORD_TEST_ROOT/sys/module"; }
blacklisted() { [[ -e $POWERCHORD_TEST_ROOT/etc/modprobe.d/powerchord-acer.conf ]]; }
source_copy() { echo "$POWERCHORD_TEST_ROOT/usr/src/powerchord-acer-wmi-0.1.0"; }
expect_original() {
  [[ $(loaded) == acer_wmi ]] || fail "loaded: $(loaded)"
  ! blacklisted || fail "still blacklisted"
  [[ ! -e $(source_copy) ]] || fail "sources left behind"
  [[ ! -e $POWERCHORD_TEST_ROOT.dkms ]] || fail "still registered with DKMS"
  [[ ! -e $POWERCHORD_TEST_ROOT/var/lib/powerchord ]] || fail "state left behind"
}

begin other-vendor LENOVO
run && fail "installed on another vendor"
[[ ! -s $LOG ]] || fail "ran commands"
expect_original
run --force || fail "--force"
[[ $(loaded) == powerchord_acer_wmi ]] || fail "not loaded"

begin install-and-rollback Acer
run || fail "install"
cmp "$repo/drivers/powerchord-acer-wmi/LICENSE" "$(source_copy)/LICENSE" || fail "wrong or missing driver license"
[[ $(loaded) == powerchord_acer_wmi ]] || fail "loaded: $(loaded)"
blacklisted || fail "not blacklisted"
if grep -q "too early" "$LOG"; then fail "blacklisted before the build"; fi
run || fail "reinstall"
run --rollback || fail "rollback"
expect_original

begin failures-are-undone Acer
for point in "make *" "dkms add*" "dkms build*" "dkms install*" "modprobe -r acer_wmi" \
  "modprobe powerchord_acer_wmi"; do
  FAIL_ON=$point run && fail "succeeded despite failing: $point"
  expect_original
done

begin damx-is-replaced-and-restored Acer
export DAMX=1
run || fail "install"
grep -q "systemctl mask damx-daemon.service" "$LOG" || fail "DAMX not stopped"
run --rollback || fail "rollback"
[[ $(tail -n 1 "$LOG") == "systemctl start damx-daemon.service" ]] || fail "DAMX not restored"
expect_original
FAIL_ON="modprobe powerchord_acer_wmi" run && fail "succeeded"
[[ $(tail -n 1 "$LOG") == "systemctl start damx-daemon.service" ]] || fail "DAMX not restored"
expect_original
unset DAMX

begin failed-upgrade-keeps-the-old-driver Acer
run || fail "install"
touch "$(source_copy)/old"
echo "previous license" >"$(source_copy)/LICENSE"
FAIL_ON="dkms build*" run && fail "upgrade succeeded"
[[ -e $(source_copy)/old ]] || fail "old sources lost"
[[ $(cat "$(source_copy)/LICENSE") == "previous license" ]] || fail "old license lost"
[[ $(loaded) == powerchord_acer_wmi ]] || fail "old driver not loaded"
blacklisted || fail "blacklist lost"
run --rollback || fail "rollback"
expect_original

begin incomplete-rollback-keeps-the-snapshot Acer
run || fail "install"
touch "$(source_copy)/old"
for second in "dkms add*" "dkms install*" "dkms remove*" "modprobe powerchord_acer_wmi"; do
  # The upgrade fails while building, then restoring the old driver fails as well.
  FAIL_ON="dkms build*" FAIL_TOO=$second run && fail "upgrade succeeded"
  [[ -e $snapshot/source/old ]] || fail "old driver sources lost after: $second"
  grep -q "incomplete" "$tmp/output" || fail "does not say that the rollback is incomplete"
  FAIL_ON="make -C*" run && fail "retry succeeded"
  [[ -e $snapshot/source/old ]] || fail "snapshot lost by a retry that changed nothing"
  # Another failed upgrade, but now the old driver can be restored.
  FAIL_ON="dkms build*" run && fail "retry succeeded"
  [[ -e $(source_copy)/old && $(loaded) == powerchord_acer_wmi ]] || fail "old driver not restored"
  blacklisted || fail "blacklist lost"
  [[ ! -e $snapshot ]] || fail "snapshot kept after a complete rollback"
done
run || fail "retry"
[[ ! -e $snapshot && $(loaded) == powerchord_acer_wmi ]] || fail "retry did not complete"
run --rollback || fail "rollback"
expect_original

begin dkms-state-is-kept-per-kernel Acer
run || fail "install"
touch "$(source_copy)/old"
all_kernels="powerchord-acer-wmi/0.1.0, 7.2, aarch64: built
powerchord-acer-wmi/0.1.0, 7.3-lts, x86_64: installed
powerchord-acer-wmi/0.1.0, 7.4, x86_64: installed"
echo "$all_kernels" >"$POWERCHORD_TEST_ROOT.dkms"
new_build="dkms build -m powerchord-acer-wmi -v 0.1.0"
FAIL_ON=$new_build run && fail "upgrade succeeded"
[[ $(sort "$POWERCHORD_TEST_ROOT.dkms") == "$all_kernels" ]] || fail "not restored: $(cat "$POWERCHORD_TEST_ROOT.dkms")"
[[ ! -e $snapshot ]] || fail "snapshot kept after a complete rollback"
for lost in "dkms install*-k 7.3-lts -a x86_64" "dkms build*-k 7.2 -a aarch64"; do
  FAIL_ON=$new_build FAIL_TOO=$lost run && fail "upgrade succeeded"
  grep -q "incomplete" "$tmp/output" || fail "does not say that the rollback is incomplete: $lost"
  grep -qF "7.4, x86_64: installed" "$POWERCHORD_TEST_ROOT.dkms" || fail "gave up on the other kernels"
  [[ $(loaded) == powerchord_acer_wmi ]] || fail "old driver not loaded"
  [[ -e $snapshot/source/old ]] || fail "snapshot lost"
done
# The snapshot still knows every kernel, also after a second failure.
FAIL_ON=$new_build run && fail "upgrade succeeded"
[[ $(sort "$POWERCHORD_TEST_ROOT.dkms") == "$all_kernels" ]] || fail "not restored by the retry"
# An upgrade that loses the driver for another kernel is a failed one.
FAIL_NEW="dkms install*-k 7.3-lts*" run && fail "upgrade succeeded"
grep -q "7.3-lts" "$tmp/output" || fail "does not mention the kernel without driver"
[[ $(sort "$POWERCHORD_TEST_ROOT.dkms") == "$all_kernels" ]] || fail "old builds not restored"
[[ -e $(source_copy)/old && $(loaded) == powerchord_acer_wmi ]] || fail "old driver not restored"
[[ ! -e $snapshot ]] || fail "snapshot kept after a complete rollback"
run || fail "upgrade"
grep -qF "7.3-lts, x86_64: installed" "$POWERCHORD_TEST_ROOT.dkms" || fail "other kernel lost its driver"
run --rollback || fail "rollback"
expect_original

begin snapshot-without-kernels-is-understood Acer
run || fail "install"
touch "$(source_copy)/old"
echo "powerchord-acer-wmi/0.1.0, 7.3-lts, x86_64: installed" >>"$POWERCHORD_TEST_ROOT.dkms"
FAIL_ON="dkms build*" FAIL_TOO="dkms add*" run && fail "upgrade succeeded"
# An earlier version only noted that the driver was installed, not for which kernels.
rm "$snapshot/builds"
touch "$snapshot/installed"
FAIL_ON=$new_build run && fail "upgrade succeeded"
[[ -e $(source_copy)/old && $(loaded) == powerchord_acer_wmi ]] || fail "old driver not restored"
grep -qF ", $(uname -r), $(uname -m): installed" "$POWERCHORD_TEST_ROOT.dkms" || fail "not installed"
[[ ! -e $snapshot ]] || fail "snapshot kept after a complete rollback"
run --rollback || fail "rollback"
expect_original

begin older-dkms-output-is-understood Acer
run || fail "install"
printf '%s\n' "powerchord-acer-wmi, 0.1.0, 7.3, x86_64: installed (original_module exists)" \
  "powerchord-acer-wmi, 0.1.0, 7.4, x86_64: installed" >"$POWERCHORD_TEST_ROOT.dkms"
FAIL_ON=$new_build run && fail "upgrade succeeded"
grep -qF "7.3, x86_64: installed" "$POWERCHORD_TEST_ROOT.dkms" || fail "not restored"
echo "powerchord-acer-wmi/0.1.0 unexpected" >"$POWERCHORD_TEST_ROOT.dkms"
: >"$LOG"
run && fail "went on without understanding DKMS"
if grep -qE "^(dkms (add|remove)|modprobe)" "$LOG"; then fail "changed something"; fi

begin rollback-can-be-retried Acer
run || fail "install"
: >"$LOG"
FAIL_ON="dkms status*" run --rollback && fail "went on without an answer from DKMS"
if grep -qE "^(dkms remove|modprobe)" "$LOG"; then fail "changed something"; fi
[[ -e $(source_copy) ]] && blacklisted || fail "removed files"
grep -q "Nothing was changed" "$tmp/output" || fail "does not say that nothing was changed"
FAIL_ON="modprobe -r*" run --rollback && fail "ignored that the driver is in use"
grep -q "Nothing was changed" "$tmp/output" || fail "does not say that nothing was changed"
# The machine must not stay without a driver, and the message must be true.
FAIL_ON="dkms remove*" run --rollback && fail "ignored that DKMS failed"
[[ $(loaded) == powerchord_acer_wmi ]] || fail "driver not loaded again"
FAIL_ON="dkms remove*" FAIL_TOO="modprobe powerchord_acer_wmi" run --rollback && fail "ignored DKMS"
[[ $(loaded) == acer_wmi ]] || fail "no driver loaded"
if grep -qi "nothing" "$tmp/output"; then fail "claims that nothing was changed"; fi
FAIL_ON="dkms remove*" run --rollback && fail "ignored that DKMS failed"
[[ $(loaded) == acer_wmi ]] || fail "loaded a second driver: $(loaded)"
run --rollback || fail "retry"
expect_original
run || fail "install"
FAIL_ON="modprobe acer_wmi" run --rollback && fail "ignored that acer_wmi did not load"
run --rollback || fail "retry"
expect_original
FAIL_ON="modprobe powerchord_acer_wmi" FAIL_TOO="modprobe acer_wmi" run && fail "succeeded"
[[ -e $POWERCHORD_TEST_ROOT/var/lib/powerchord/acer-modules ]] || fail "original modules forgotten"
run --rollback || fail "rollback"
expect_original

begin upgrade-from-the-first-release Acer
# It kept no record of the module it had replaced.
rmdir "$POWERCHORD_TEST_ROOT/sys/module/acer_wmi"
mkdir -p "$POWERCHORD_TEST_ROOT/sys/module/powerchord_acer_wmi" "$(source_copy)" \
  "$POWERCHORD_TEST_ROOT/etc/modprobe.d"
echo "powerchord-acer-wmi/0.1.0, 7.4, x86_64: installed" >"$POWERCHORD_TEST_ROOT.dkms"
touch "$(source_copy)/dkms.conf" "$POWERCHORD_TEST_ROOT/etc/modprobe.d/powerchord-acer.conf"
run || fail "upgrade"
run --rollback || fail "rollback"
expect_original

begin unknown-damx-state-aborts Acer
FAIL_ON="systemctl show*" run && fail "installed without knowing the state of DAMX"
if grep -qE "^(dkms (add|remove)|modprobe|systemctl (stop|mask|unmask))" "$LOG"; then
  fail "changed something"
fi
expect_original

echo "Acer driver scenarios passed."
