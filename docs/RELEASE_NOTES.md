# Release notes (draft for the next release)

These notes cover changes since the earlier [handoff](HANDOFF.md). See the
[hardware evidence](COMPATIBILITY.md) and
[release acceptance checklist](RELEASE_CHECKLIST.md) for candidate status.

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
- On supported NVIDIA GPUs with locked watt controls, profiles can apply
  clock and thermal pacing while the GPU is awake. The watt ceiling and
  clock cap are separate. Use `powerchord gpu-reset-clocks` to clear a
  legacy clock lock.
- Controls the laptop does not have are refused, not stored.
- Idle GPUs are read every 15 to 60 s, so their values can lag.
- With `auto_low_on_battery`, starting on battery activates the low profile.

**Displays**
- A profile asking for 165 Hz changes nothing on a panel without that rate. `allow_nearest_rate = true` below `[display]` restores the old behavior.
- The refresh rate control appears once the desktop session has reported a panel with more than one rate.

**Desktop and keyboard**
- The GUI and tray support Turkish and English and remember the selected language.
- The desktop launcher enforces a single GUI instance via D-Bus (`co.syndice.powerchord.Desktop`), and the tray orders profiles **Low → Medium → High → Unleashed** with a checkmark on the active profile.
- `powerchord` CLI output localizes Turkish and English (checking `LC_ALL`, `LC_MESSAGES`, and `LANGUAGE`, then the saved GUI language, then `LANG`, defaulting to Turkish), uses `high` and `unleashed` as primary mode names (`max-llm`/`max` stay as aliases), and exits cleanly on downstream broken pipes.
- The desktop app reconnects automatically when the real daemon is unavailable. Controls are locked and previous readings are marked stale. A change without a daemon reply is shown as unconfirmed and is never retried automatically. [Simulation is a developer opt-in](GUIDE.md#try-a-local-model-workload).
- Four-zone controls follow the daemon's per-zone, effects and timeout capabilities. If RGB is accepted and the timeout step fails, the app reports that partial outcome and keeps the previous saved preference.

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

- On the AN16-41, physical checks have passed for Max/custom/Auto fan transitions, clean-stop/`SIGKILL`/watchdog/`fan_guard` recovery, custom-curve `s2idle` resume, sustained `D3cold` under live polling (including Discord Phoenix/Sunbird on Radeon Vulkan ICD), the mode-key LED cycle, and basic RGB spot checks (see the [evidence record](COMPATIBILITY.md#evidence-record)). Full updated-driver RGB acceptance/persistence, remaining fan modes/AC custom-fan transitions/driver unload, desktop accessibility/upgrade checks, writable GPU watts on a separate supported device, and booted distro VM lifecycles remain open.
- The AN16-41 RTX 4060 mobile VBIOS has refused explicit watt-limit writes. An
  external monitor or active client can keep the discrete GPU awake. The Acer
  keyboard color preview shows settings because the driver exposes no
  color readback.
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
