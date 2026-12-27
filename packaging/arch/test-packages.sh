#!/usr/bin/env bash
# Installs, reinstalls and removes the built packages. Changes the system it runs on, so it only
# accepts a container. Run as root: test-packages.sh DIRECTORY_WITH_PACKAGES [--with-dkms]
set -euo pipefail

packages=${1:?usage: $0 DIRECTORY_WITH_PACKAGES}
if [[ $EUID != 0 || -d /run/systemd/system || ${POWERCHORD_DISPOSABLE:-} != 1 ]]; then
  echo "Run as root in a disposable container with POWERCHORD_DISPOSABLE=1." >&2
  exit 1
fi
fail() { echo "FAILED: $*" >&2; exit 1; }

shopt -s nullglob
main=("$packages"/powerchord-[0-9]*.pkg.tar*)
acer=("$packages"/powerchord-acer-wmi-dkms-*.pkg.tar*)
[[ ${#main[@]} == 1 && ${#acer[@]} == 1 ]] || fail "expected one package of each kind in $packages"

echo "== The main package installs and runs without the Acer driver"
pacman -U --noconfirm "${main[0]}"
pacman -Qq powerchord >/dev/null
for package in dkms powerchord-acer-wmi-dkms; do
  if pacman -Qq "$package" 2>/dev/null; then fail "$package was pulled in"; fi
done
if pacman -Qlq powerchord | grep -E 'modprobe\.d|/usr/src/'; then fail "driver files in main package"; fi
for binary in powerchordd powerchord powerchord-gui powerchord-gui-window; do
  [[ -x /usr/bin/$binary ]] || fail "missing executable: /usr/bin/$binary"
  libraries=$(ldd "/usr/bin/$binary") || fail "ldd failed for $binary"
  if grep 'not found' <<<"$libraries"; then fail "$binary misses libraries"; fi
done
powerchord --help >/dev/null
powerchordd --help >/dev/null
systemd-analyze verify /usr/lib/systemd/system/powerchordd.service

echo "== Reinstalling keeps local changes"
echo '# local change' >>/etc/xdg/autostart/powerchord-autostart.desktop
pacman -U --noconfirm "${main[0]}"
grep -q '# local change' /etc/xdg/autostart/powerchord-autostart.desktop || fail "change was lost"

echo "== Removal leaves nothing but the saved change"
mapfile -t files < <(pacman -Qlq powerchord | grep -v '/$')
pacman -R --noconfirm powerchord
for file in "${files[@]}"; do
  [[ ! -e $file ]] || fail "$file was left behind"
done

if [[ ${2:-} == --with-dkms ]]; then
  echo "== The Acer driver builds through DKMS"
  pacman -S --noconfirm --needed dkms linux linux-headers
  pacman -U --noconfirm "${acer[0]}"
  status=$(dkms status powerchord-acer-wmi)
  echo "$status"
  [[ $status == *installed* ]] || fail "DKMS did not build the driver"
  pacman -R --noconfirm powerchord-acer-wmi-dkms
  [[ -z $(dkms status powerchord-acer-wmi) ]] || fail "the driver is still registered"
  [[ ! -e /usr/lib/modprobe.d/powerchord-acer.conf ]] || fail "acer_wmi is still blacklisted"
fi
echo "Package tests passed."
