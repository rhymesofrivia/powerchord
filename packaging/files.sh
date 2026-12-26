# Shared manifest. Callback arguments are mode, repository source and absolute destination.
# shellcheck shell=bash
powerchord_files() {
  local action=$1 binary size
  for binary in powerchordd powerchord powerchord-gui; do
    "$action" 755 "target/release/$binary" "/usr/bin/$binary"
  done
  local icons=apps/powerchord-gui/src-tauri/icons
  for size in 32x32 128x128; do
    "$action" 644 "$icons/$size.png" "/usr/share/icons/hicolor/$size/apps/powerchord.png"
  done
  "$action" 644 "$icons/icon.png" /usr/share/icons/hicolor/256x256/apps/powerchord.png
  "$action" 644 packaging/desktop/powerchord.desktop /usr/share/applications/powerchord.desktop
  "$action" 644 packaging/desktop/powerchord-autostart.desktop /etc/xdg/autostart/powerchord-autostart.desktop
  "$action" 644 packaging/dbus/powerchord-powerprofiles.conf /usr/share/dbus-1/system.d/powerchord-powerprofiles.conf
  "$action" 644 packaging/systemd/powerchordd.service /usr/lib/systemd/system/powerchordd.service
}

powerchord_install_file() {
  install -Dm"$1" "$2" "$powerchord_dest$3"
}
