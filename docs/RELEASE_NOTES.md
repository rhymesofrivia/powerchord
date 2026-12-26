# Release notes (draft for the next release)

Phases 6 to 9 of the [handoff](HANDOFF.md). See [what has been tested on hardware](COMPATIBILITY.md) before you rely on any control.

## Fixed

- A lost CPU temperature counted as 0 °C and slowed the fans to the lowest point of the curve. The firmware now takes over in the same second.
- Fans could keep a manual speed after the daemon crashed, was killed or lost its control loop, or while a GPU driver call hung.
- An external GPU could set the speed of the laptop's own GPU fan.
- The GPU power range was assumed to be 45 to 140 W on every laptop with a second GPU. When the driver refused, clocks were capped instead.
- A refresh rate could be reported as active because it had been requested.
- Any local account could change settings and stop other users' processes.
- One invalid value in the configuration file discarded all of it.
- Automatic switches were saved as the chosen profile. After a restart, a game's profile stayed active. Older versions may have saved such a switch, so check the active profile once.

## Changed behavior

**Fans**
- Fan settings made by other tools are replaced within a second. Full speed from the turbo key is kept until you press it again or choose a profile, fan mode or curve.
- systemd restarts the daemon if its control loop stops for 30 s. The fans return to the firmware first.
- Curves command at least 30% at 75 °C, rising to 90% at 95 °C.
- The Acer driver reports no maximum speed, so the fan percentage is unknown and older displays show 0.
- Fans that no driver documents as CPU or GPU fans are listed as unassigned.

**Power**
- The built-in 45, 70, 90 and 140 W are not applied any more. Set a value yourself with `powerchord tgp`. In an existing configuration, any other value counts as your choice.
- PowerChord sets no GPU clocks. Run `powerchord gpu-reset-clocks` once if an older version capped them.
- Controls the laptop does not have are refused, not stored.
- Idle GPUs are read every 15 to 60 s, so their values can lag.
- With `auto_low_on_battery`, starting on battery activates the low profile.

**Displays**
- A profile asking for 165 Hz changes nothing on a panel without that rate. `allow_nearest_rate = true` below `[display]` restores the old behavior.
- The refresh rate control appears once the desktop session has reported a panel with more than one rate.

**Access**
- Settings need an active local session. SSH needs `sudo`.
- `sudo powerchord` refuses a daemon run by a regular user.
- A system configuration that is not owned by root or that others can write, for example a link into a home directory, is ignored with a warning.
- DAMX stays off until both PowerChord and the Acer driver are removed.
- An Acer driver upgrade fails, and the previous builds return, if the driver cannot be built for every kernel that had it. Keep the headers of those kernels installed.
- Update the app and the daemon together. The daemon refuses to stop a GPU process for an older app.
- If the configuration is a link to another disk, mount that disk before the daemon starts. Otherwise nothing is saved until a restart.
- The service conflicts with tuned-ppd, TLP and tlp-pd in addition to power-profiles-daemon and DAMX. The installer gives them back on removal.

## Known limits

- No control has been verified on physical hardware in this release.
- GNOME has no display adapter. Refresh rates stay as they are.
- A GPU limit left by a killed daemon, or while the GPU sleeps at shutdown, stays until the daemon runs again and the GPU wakes. Without systemd there is no record of the original.
- The original GPU limit is restored only on the board it was read from and only if nothing else changed the limit since. Otherwise the limit stays as found.
- Stopping a GPU process needs Linux 5.3 or later.
- An external GPU that the kernel does not mark as removable, such as over OCuLink, passes for a built-in one. If it is the only discrete GPU, it drives the laptop's GPU fan.
- Packages exist only for Arch. Other distributions use `install.sh`. ARM is untested.

## Going back

1. `sudo ./scripts/uninstall.sh` returns the fans to the firmware and gives replaced services their previous state. On Arch, remove the package.
2. `sudo ./scripts/install-acer-driver.sh --rollback` returns to the previous Acer module.
3. Install the older version. It ignores settings it does not know. A `config.toml.bak-N` exists if this version could not keep something from your file.
