# shellcheck shell=bash
# Shared manifest. Callback arguments are mode, source path and absolute destination.
#
# Overrides for distribution packaging, all optional:
#   POWERCHORD_BIN_SOURCE  directory with the built binaries (default target/release)
#   POWERCHORD_UNIT_DIR    systemd unit directory, empty to leave the unit out
#   POWERCHORD_DBUS_DIR    D-Bus system policy directory
powerchord_files() {
  local action=$1 binary size
  local bin_source=${POWERCHORD_BIN_SOURCE:-target/release}
  local unit_dir=${POWERCHORD_UNIT_DIR-/usr/lib/systemd/system}
  local dbus_dir=${POWERCHORD_DBUS_DIR:-/usr/share/dbus-1/system.d}
  for binary in powerchordd powerchord powerchord-gui powerchord-gui-window; do
    "$action" 755 "$bin_source/$binary" "/usr/bin/$binary"
  done
  local icons=apps/powerchord-gui/src-tauri/icons
  for size in 32x32 128x128; do
    "$action" 644 "$icons/$size.png" "/usr/share/icons/hicolor/$size/apps/powerchord.png"
  done
  "$action" 644 "$icons/icon.png" /usr/share/icons/hicolor/256x256/apps/powerchord.png
  "$action" 644 LICENSE-MIT /usr/share/licenses/powerchord/LICENSE-MIT
  "$action" 644 LICENSE-APACHE /usr/share/licenses/powerchord/LICENSE-APACHE
  "$action" 644 packaging/desktop/powerchord.desktop /usr/share/applications/powerchord.desktop
  "$action" 644 packaging/desktop/powerchord-autostart.desktop /etc/xdg/autostart/powerchord-autostart.desktop
  "$action" 644 packaging/dbus/powerchord-powerprofiles.conf "$dbus_dir/powerchord-powerprofiles.conf"
  if [[ -n $unit_dir ]]; then
    "$action" 644 packaging/systemd/powerchordd.service "$unit_dir/powerchordd.service"
  fi
}

# Installs below $powerchord_dest, which is empty for the running system.
powerchord_install_file() {
  # powerchord_dest is set by the script that sources this manifest.
  # shellcheck disable=SC2154
  install -Dm"$1" "$2" "$powerchord_dest$3"
}
