# PowerChord engineering handoff

## Start here

> Phases 6 to 9 are implemented and Phase 10 is prepared. This document is kept as the
> requirements. For the current state see the [architecture](ARCHITECTURE.md), the
> [evidence](COMPATIBILITY.md) and the [release acceptance checklist](RELEASE_CHECKLIST.md).

Extend PowerChord across Linux devices while preserving the existing desktop
design. Start with a failing regression test for sensor loss in Phase 6.
Fix it, verify the result and continue through the work below in small commits.
Record blocked hardware tests and continue independent work. The tasks below
are planned work. Phases 1–5 describe the implementation through `6fd45a4`.

Read [architecture](ARCHITECTURE.md), [local access](../SECURITY.md) and
[compatibility evidence](COMPATIBILITY.md). Check the working tree and preserve
local edits. Install the [build prerequisites](../README.md#quick-start) and
Python 3, then run from the repository root:

```sh
npm --prefix apps/powerchord-gui ci
./scripts/verify.sh
```

The script checks shell syntax, Svelte, the frontend build, Rust tests, Clippy
and three release binaries. It starts a private mock daemon and verifies a CLI
profile change over a temporary socket. It does not exercise physical controls.

### Working agreement

- Leave `apps/powerchord-gui/src/**` unchanged for this backend pass. Keep old
  IPC clients and TOML files readable. Track any required UI changes separately,
  including sliders, stale values, units and unsupported controls.
- Use temporary sysfs/procfs trees and fake driver and compositor responses.
  During development avoid `sudo`, `systemctl`, `pacman`, `makepkg -si` and
  writes to `/sys`, `/etc` or `/usr`. Reserve installs, driver loading and
  live writes for explicitly authorized test sessions.
- Report changed files, checks, unverified combinations and the next task.
  Keep simulation, fixtures, hardware observations and verified writes distinct.
  Leave publication to the maintainer.

## Phase 6 — Sensor reliability and cooling

Trace `read_hwmon_cpu_and_fans`, `refresh_telemetry` and `tick` in
[linux.rs](../crates/powerchord-core/src/linux.rs). Missing temperatures can
become zero before curve evaluation. Distinguish missing, stale, invalid,
suspended and valid samples, including valid zero RPM. If a required temperature
disappears during custom cooling, stop manual commands and restore firmware
control through the supported driver. Check the Acer protocol in
[acer.rs](../crates/powerchord-core/src/acer.rs). Surface and retry failed
restoration. Test recovery, shutdown and read-only mode. Never guess PWM values.

Match hwmon channels by driver, device path, channel index and labels. Distinguish
CPU package, cores, GPU, storage and board sensors. Use known thermal zone types
as a fallback. Keep ambiguous fans unassigned. Remove the universal 5400 RPM
assumption. Add redacted read-only diagnostics with source, units, freshness
and validity. Test reordered devices, duplicate names, missing labels, multiple
fans, fanless machines, malformed readings and renumbering after resume.

## Phase 7 — Device-specific profiles

**A saved profile is a request.** Track supported choices, requested value,
selected value, applied value and observed telemetry separately. Include units,
device identity, source and failure reason. Unknown limits should leave firmware
in control. Revalidate persisted targets at startup, profile switches, AC changes,
resume and hotplug. Preserve user preferences across temporary restrictions.
Use the same validation for CLI, GUI IPC, automation and D-Bus-triggered profiles.

### CPU power and GPU power

- CPU thermal design power (TDP), sustained and burst package limits, GPU
  power targets (TGP) and measured draw are different quantities. Current
  CPU controls include EPP, boost and platform profiles. They do not establish
  a writable CPU watt range. Expose CPU watt controls only for a documented
  driver with known domains, units, time windows, constraints and permissions.
- Discover each CPU package and GPU independently. Account for shared APU
  budgets, firmware modes, AC versus battery, adapter limits and dynamic boost.
  Never add domain maxima to infer an available system budget. Keep suspended
  GPUs asleep. Check runtime status before NVML access.
- Audit `discover_hardware`, `set_dgpu_tgp_limit`, `update_chord_profile` and
  the profile application path in `linux.rs`. The live backend imports mock
  limits, initially assumes 45–140 W and infers control from GPU presence.
  NVML telemetry can refine the bounds while setters still use fixed limits.
  Replace these assumptions throughout the path, including CLI help and
  validation. Verify min, max, step where available, default and actual
  readback per device. Reject unsupported explicit requests with a reason.
- [nvml.rs](../crates/powerchord-core/src/nvml.rs) maps watts to a fixed clock
  range and uses 140 W as a reset threshold. A clock cap cannot guarantee
  watts. Separate clock control from power control, require explicit opt-in
  and restore the original state. Report denied, deferred and failed actions.
- Test synthetic 10–25 W CPU and 35–80 W GPU ranges, a GPU above 140 W, a
  locked GPU, no dGPU, multiple GPUs, unknown bounds, changed limits after
  unplugging, readback mismatch and an old 140 W profile on an 80 W device.
  Assert no out-of-range write or silent clock substitution.

### Displays and refresh rates

- [display/mod.rs](../crates/powerchord-core/src/display/mod.rs) currently chooses the
  closest rate at the current resolution for an internal panel. The Linux
  snapshot populates `active_refresh_hz` from the profile. Read the actual mode
  from the user session after changes. Treat 60 and 165 Hz as reference targets.
- Enumerate advertised modes per connected output and resolution. Preserve
  fractional rates and mode IDs. Convert millihertz exactly once. Distinguish
  configured mode timing from variable refresh behavior. Keep the current mode
  when detection fails or no allowed match exists. Define a tolerance for
  nominal matches and make wider substitutions explicit.
- Preserve resolution, scale, position, rotation, mirroring and other outputs.
  Keep external changes opt-in. Re-detect after docking, lid changes, hotplug
  and resume even when the requested Hz is unchanged. Check both the GUI
  session code and CLI session agent for stale caches and competing writes.
  Revert failed changes when the previous mode is still available.
- Test KDE, Hyprland, Sway and X11 fixtures with 59.94/60, 119.88/120,
  144, 165 and 240 Hz, a fixed 60 Hz panel, mixed-DPI dual displays, an
  external-only session and a rejected switch. A 165 Hz request must never
  force a lower resolution or change another monitor.

### Batteries and other controls

Replace the 90 Wh assumption with measured design capacity when available.
Handle removable and dual batteries, missing AC data and partial writes.
Distinguish percentage thresholds from firmware-defined Lenovo conservation.
Probe RGB, fan, USB, brightness and platform controls independently. Avoid
using an Acer model name, GPU brand or file presence alone as proof of support.

## Phase 8 — Authorization and recovery

Review [daemon access](../crates/powerchordd/src/main.rs), active local sessions,
process ownership, socket permissions and both D-Bus names. Test denied
mutations and concurrent users. Exercise interrupted installs, upgrades,
pre-existing masks, service restoration and retained user configuration.

## Phase 9 — Distribution coverage

Build CI on clean Arch and Debian-based systems, then verify Fedora and
openSUSE dependencies. Separate file staging from init management for
non-systemd distributions. Verify the main package independently of Acer DKMS.
The Arch recipe packages local Git HEAD. Test the committed revision.

## Phase 10 — Community release

Fill the [test matrix](COMPATIBILITY.md) with reproducible evidence. Review
license texts, driver credits, translations and package contents. Publish
known limitations, rollback steps and a tested platform list with the release
candidate. Require an independent build and review before tagging stable.
