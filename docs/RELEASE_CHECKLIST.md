# Release acceptance checklist

Use this checklist for the exact release candidate. Keep dated results in the
[compatibility evidence record](COMPATIBILITY.md#evidence-record), with the commit,
artifact, environment and outcome. For hardware, include the model, kernel,
firmware/driver, desktop, before/after readings and restoration. Check a box
only when the named acceptance is evidenced at the required level. Source
inspection and green CI alone leave acceptance boxes open. Older results
guide retesting and retain their original attribution.

## Evidence categories

| Evidence | What it establishes |
| --- | --- |
| Fixture | A reproducible test with recorded input, synthetic sysfs, or other fixed test data |
| Simulated | Behavior against a mock daemon, device, service manager or similar stand-in |
| Observed | Direct observation on the stated build and environment, such as read-only telemetry or a live desktop/VM check |
| Physical write verified | A real setting changed and was confirmed by readback, measurement or direct observation. Record restoration separately |
| Unsupported | Evidence identifies an unavailable capability on the stated platform. Verify safe refusal or gating before advertising that platform |
| Untested | No qualifying result for this candidate and environment |

Record failures with the applicable evidence type and outcome. For a supported
write, compare the requested and applied state. Where readback is unavailable,
record the physical result separately from the saved preference or preview.

## P0 — Release blockers

Clear these gates for the advertised features and platforms. If a platform
or optional capability is still unverified, narrow the published support
claim and document the gap. For physical tests, start with the
[read-only guide](GUIDE.md#read-linux-telemetry), record original values, and
stop at the first unexpected result. Keep a second terminal available for
`sudo powerchordd --restore-firmware-fans`.

### Turkish and English GUI

- [x] **Implementation.** The Turkish/English selector updates the GUI and
  document language, persists the locale locally and updates the native
  tray, which reads its saved locale at startup. The GUI localizes its own
  labels, readings and status text. Raw daemon diagnostics retain their wording.
- [x] **Fixtures.** Cover the Turkish default, switching both ways, saved
  locale and fallback for invalid or inaccessible storage, localized
  measurements and selected accessibility strings.
- [x] **Offline and simulated IPC.** A normal GUI rejects mock snapshots
  and simulation commands. Cover missing sockets, a dropped write reply,
  and reconnecting through a private socket. A developer session can use an
  explicitly selected mock daemon.
- [x] **Live daemon descriptor soak.** On `a8ffdec`, the installed daemon
  held 27 descriptors and four eventfds across all 46 one-minute samples
  with the dGPU driving an external display. The installed CLI succeeded
  46/46 times. See the [incident record](COMPATIBILITY.md#p0--daemon-descriptor-exhaustion).
- [ ] **Desktop acceptance.** Switch TR → EN → TR in the packaged GUI, fully
  quit from the tray and reopen in each selected locale, and check that the
  locale persists through upgrade. Exercise all tabs, dialogs and tray
  actions in both languages with keyboard-only navigation, visible focus
  and screen-reader names and announcements. Check for clipping and readable
  disabled/error states. Repeat connection and capability states with a
  real daemon. This check requires no device writes.
  Observed on `a8ffdec`: TR/EN switching, Turkish persisting after GUI restart,
  and Tab navigation. Verified on `683bdec`: live D-Bus single-instance GUI
  (`co.syndice.powerchord.Desktop`, second launch exited `0` on same PID) and
  tray menu order/checkmark (`Düşük → Orta → Yüksek → Unleashed`). Visual
  foreground focus, English relaunch, full accessibility and upgrade
  persistence remain open.

### Four-zone keyboard lighting

- [x] **Implementation.** The GUI gates per-zone color, effects and timeout
  by the reported capabilities, disables writes when read-only or offline,
  and reports rejected updates, including errors after partial writes. RGB
  accepted by the driver is shown as a saved preference and remains unverified.
- [x] **Fixtures and simulation.** Cover zone order and sysfs payloads for
  Static, Breathing, Wave and Off, brightness clamping, timeout and saved
  preferences. Exercise missing attributes, read-only rejection, invalid
  colors, failed writes and old daemon snapshots. If RGB is accepted and
  the timeout step fails, report the partial outcome and keep the saved
  preference. Release CLI and mock daemon exchange validated RGB requests.
- [ ] **Physical acceptance.** On supported four-zone hardware, set four
  distinct colors, change one zone at a time and confirm physical zone
  order, channel accuracy (red, green, blue and white) and that other
  zones stay unchanged. Verify Static, Breathing, Wave, Off, minimum and
  maximum brightness, and timeout on/off including wake on input. Test
  persistence after GUI relaunch, daemon restart and reboot, plus behavior
  after suspend and AC changes. Restore original settings. Check gating
  on physical read-only and unsupported setups. Acer mode-key LEDs have
  their own evidence and do not establish keyboard backlight behavior.
  The [AN16-41 spot check](COMPATIBILITY.md#four-zone-rgb-spot-check)
  covered independent zone changes, four effects, brightness endpoints,
  timeout and wake on the previous signed module. Furkan later confirmed the
  simultaneous four-color order when asked about the updated module. The
  remaining updated-driver checks, physical restoration and persistence stay open.

### Fan control, driver and telemetry

- [ ] **Fan writes and restore.** On the updated driver, exercise Auto,
  Full, manual minimum and separate CPU/GPU curves under changing load.
  Verify the applied setting, RPM and status, including CPU-only curve
  control while the dGPU sleeps and its fan remains firmware-managed.
  Confirm both fans return to firmware control when requested.
- [ ] **Recovery.** With a custom curve active, verify firmware takeover on
  daemon stop, `SIGKILL` before restart, stalled control loop and driver
  unload. Exercise bad/missing telemetry and rejected writes, suspend/resume
  and AC plug/unplug with the daemon running and stopped. Verify readback
  and RPM through each transition. The stopped system must stay in
  firmware control. Confirm safe resumption of policy when readings return.
  The [supervised AN16-41 checks](COMPATIBILITY.md#signed-driver-update-and-supervised-fan-checks)
  verified Max and the existing Medium curve, both returning to Auto, plus
  clean stop and `SIGKILL` restoring firmware control before restart. The
  [`683bdec` live checks](COMPATIBILITY.md#installed-683bdec-live-rc-checks--2026-12-27)
  additionally verified watchdog stall recovery (`SIGSTOP` → `WatchdogSec=30`
  → `ExecStopPost` `0,0` → restart), in-process `fan_guard` handover during
  an aborted freeze, and completed `s2idle` suspend/resume with custom curve
  reapplied and restored to `0,0`. Driver unload with a curve active, AC
  transitions with custom fans or a stopped daemon, changing load and
  bad-telemetry fault injection stay open.
- [ ] **Physical keys.** Validate the advertised turbo/full-speed behavior
  and readback, including retention across AC changes and clearing via the
  key or explicit mode/curve selection. Verify the supported Acer mode key
  cycles profiles and keeps its EC LEDs in sync. Record unsupported keys
  or models separately.
  The AN16-41 mode-key cycle and red/purple/yellow LEDs were observed on
  `a8ffdec` with the updated signed driver. Turbo-specific checks remain open.
- [ ] **Sensors and GPU sleep.** Compare diagnostics, GUI and CLI telemetry
  with kernel readings and units at idle, under load and after resume.
  Check missing/stale sensors, unknown values and source attribution.
  Verify read-only and live daemon polling keep a sleeping GPU asleep and
  let an idle GPU reach D3cold when blockers are removed. Record polling
  latency and external-display/process blockers.
  Verified on `683bdec` (AN16-41, `Orta`, fans `auto`, `HDMI-A-2` disconnected):
  sustained `D3cold` across five spaced live `powerchord status` polls
  (`+24,081 ms` suspended, `0 ms` active, max `4 ms` CLI latency), and ~5 min
  uninterrupted `D3cold` with Discord Phoenix (Sunbird) on Radeon Vulkan ICD
  after a ~26.7 s startup wake. Note the minor CLI gap observed on `683bdec`:
  `status` displayed a pending `60 W` target while the write-unsupported
  RTX 4060 slept (subsequently fixed on `mia/release-candidate` to preserve
  `Unsupported` while sleeping, with unit tests). Under-load,
  stale-sensor and post-resume sensor comparisons remain open.

### Power, displays and battery

- [ ] **GPU watts.** On advertised writable hardware, apply an in-range
  limit, confirm live watts and limit readback, and restore with
  `powerchord tgp default`. Check denial/out-of-range reporting and
  restoration after restart with a sleeping GPU when it wakes. On a locked
  VBIOS or unsupported backend, verify controls are gated, the reason is
  visible and an explicit watts request is refused.
- [ ] **GPU clocks.** Separately verify profile clock/thermal pacing and
  its reset on supported NVIDIA hardware. Check profile transitions,
  uncapped mode, shutdown and the legacy `gpu-reset-clocks` path. Confirm
  pacing leaves D3cold alone, unsupported operations are reported, and
  MHz caps, live watts, and the firmware watt ceiling have distinct labels.
- [ ] **Display.** Verify actual internal-panel refresh and optional
  brightness apply/readback and undo on each advertised desktop. Exercise
  unavailable rates, fractional rates, docking/hotplug, lid and resume.
  Preserve external monitor modes, resolution and scale and leave an
  external-only session alone.
- [ ] **Battery and profiles.** Check system-battery selection, Wh,
  charge rate, AC state and health against kernel telemetry. On each
  advertised backend, verify charge enable/disable, actual ceiling and
  restore, distinguishing 80/100 thresholds from firmware-defined
  conservation. Verify AC/battery profile memory, advertised gaming/LLM
  transitions and manual overrides, CPU EPP/boost/platform profile and
  exposed power-saving settings. Check capability gating, readback and
  restoration for advertised USB charging, LCD overdrive and boot sound.

### Desktop, installation and release

- [ ] **Desktop and permissions.** Verify the launcher, tray/autostart and
  session agent with no duplicate processes. Check KDE/GNOME power-menu
  actions, both PowerProfiles D-Bus names and holds, and Unix-socket
  authorization against the [access policy](../SECURITY.md). Exercise
  active local, switched-away, remote-only and privileged users, the
  same-UID SSH case, and fail-closed logind/elogind behavior. Verify
  process ownership, read-only snapshot redaction, configuration and
  runtime directory ownership/modes, and service startup under the
  installed sandbox.
- [ ] **Installer lifecycle.** In disposable systemd VMs, test fresh
  install, upgrade from the prior release, uninstall with retain/purge,
  and rollback after a failed or interrupted install. Verify binaries,
  config migration, desktop/service files, permissions and restoration
  of pre-existing power-manager state. Validate documented no-init
  staging and manual service recovery within their advertised scope.
- [ ] **Distribution coverage.** Verify real install/upgrade/remove/rollback
  on Arch and CachyOS for the main package with and without optional Acer
  DKMS. Verify the script path on advertised Debian, Ubuntu, Fedora and
  openSUSE versions. Record distro, architecture, init system and package
  source. For the DKMS claim, verify supported kernels, Secure Boot as
  advertised, load/unload, rollback and recovery from a failed kernel
  rebuild, including boot with the stock module blacklisted. Confirm an Acer
  module cannot be installed on unrelated hardware.
- [ ] **Release provenance and licenses.** Rebuild from the proposed tag's
  exact source in a clean environment using documented prerequisites and
  committed lockfiles. Run the [local checks](../CONTRIBUTING.md#local-checks)
  on that revision. Have a second tester reproduce and compare the
  artifacts and checksums, accounting for any build differences. Record tag,
  commit, toolchain, CI run and artifact checksums. Check packaged license
  texts and attribution for MIT/Apache-2.0 userspace and the separate
  GPL-2.0-or-later Acer driver.
- [ ] **Published support and known limits.** Match both READMEs and
  [release notes](RELEASE_NOTES.md) to the accepted candidate. State tested
  models/distros/desktops, untested paths, unsupported controls, GPU sleep
  blockers, missing readback, upgrade/rollback steps and any narrowed
  claims. Update screenshots and locale instructions where needed.

## Readiness and support scope

| Scope | Evidence available | Release gate still open |
| --- | --- | --- |
| AN16-41 on CachyOS, KDE Wayland | Exact userspace installed (`683bdec`), active-seat and D-Bus reads, 45-minute daemon soak with external display, D-Bus single-instance GUI and tray order/checkmark, language and Tab spot checks, signed driver upgrade, Max/custom/Auto, clean-stop/`SIGKILL`/watchdog/`fan_guard` recovery, custom-curve `s2idle` resume, sustained `D3cold` (including Discord Phoenix/Sunbird on Radeon Vulkan ICD), basic RGB checks on the previous module | Remaining fan modes, changing load, driver unload with curve active and custom-fan AC transitions, RGB acceptance on the updated module, power/display writes, session-policy variants, visual/EN relaunch and full desktop accessibility acceptance |
| Arch x86_64 packages | CI split packages, main-package lifecycle, license texts, unsigned DKMS build | Booted systemd lifecycle and rollback with optional DKMS, module load/unload, Secure Boot and recovery |
| Debian 13, Ubuntu 24.04, Fedora, openSUSE Tumbleweed x86_64 | CI build/tests and no-init file install/remove | Booted systemd VM lifecycle and rollback on each advertised distro. No disposable VM or container runner was available for this pass. |
| Other models, desktops and architectures | Only the desktop, vendor or sensor fixtures listed in the evidence record apply | Establish support per feature before advertising it. Writable GPU watts require a separate supported device. |
| Release artifacts | Local archived baseline checksums and six green CI jobs for `a8ffdec` | Independent clean rebuild of the proposed release revision, artifact comparison and license check, then final support claims and release notes. |

## Controlled acceptance runbook

1. **Desktop first.** Reserve a short supervised session with work saved.
   Record the exact userspace build, module, kernel, AC state and current
   settings. In the packaged GUI, switch TR → EN → TR, check native tray
   labels and keyboard focus/screen-reader output, and quit/reopen to check
   persistence. Return to the original locale. Check upgrade persistence and
   authorization/session variants in a disposable desktop session or VM.
2. **Cooling before other writes.** With the updated driver on a controlled
   machine, record automatic fan state, RPM and temperatures. Exercise the
   fan modes, independent curves and physical keys from the P0 checklist.
   While supervised, test the recovery transitions one at a time. Expect both
   fans to return to firmware control and temperatures to remain controlled.
   At the first unexpected result, stop load, restore firmware fan control
   using the recovery path above and verify both fans before continuing.
3. **Keyboard lighting.** Save the original preference and note visible
   lighting and timeout. Check one distinct color per zone and one-zone edits,
   then the four effects, brightness bounds, timeout and wake on input.
   Verify the visible result separately from the GUI preview. Check persistence
   through the listed relaunch and power transitions only after cooling recovery
   passes. Restore the original settings and verify visually.
4. **Power and display.** Record initial values. Compare idle, load and
   resume readings, and observe an actual D3cold transition without invoking
   a GPU probe. On capable devices, change one setting at a time and compare
   requested and observed state. Restore each setting before the next test.
   Verify external-display modes are preserved and test watt-limit denial on
   locked hardware. Use a separate writable device for watt-limit acceptance.
5. **Disposable hosts and release decision.** Run the real session/SSH,
   installer/rollback and driver tests on the advertised systems in isolation.
   Have a second tester build the proposed revision and record artifact
   hashes, toolchain and license contents. Publish support only within the
   accepted scope. Keep the release blocked while advertised P0 checks are open.

### Signed Acer DKMS maintenance on this CachyOS host

Wait for Furkan to confirm a supervised maintenance window. Leave the daemon
and module running during the read-only preflight.

```bash
uname -r
dkms status -m powerchord-acer-wmi
test -r "/usr/lib/modules/$(uname -r)/build/Makefile"
modinfo -F filename powerchord_acer_wmi
modinfo -F signer powerchord_acer_wmi
modinfo -F srcversion powerchord_acer_wmi
cat /sys/module/powerchord_acer_wmi/srcversion
bootctl status --no-pager
systemctl show powerchordd -p ActiveState -p ExecStopPost
```

On 2026-12-27, DKMS listed only `0.1.0` installed for `7.4.0-6-cachyos`.
Header Makefiles were readable for that kernel and `6.18.69-1-cachyos-lts`.
Secure Boot was enabled. The old module reported signer `DKMS module signing
key` and matching loaded/on-disk srcversion `DDCBE7861DD452E217DFD44`.
The installer state listed `acer_wmi` as the stock fallback and had no
`acer-previous` or `acer-previous.tmp` transaction. Installed DKMS sources
were unmanaged by pacman. The supervised upgrade then loaded the signed
candidate on `7.4.0-6-cachyos` with Secure Boot enabled. See the [maintenance
and fan evidence](COMPATIBILITY.md#signed-driver-update-and-supervised-fan-checks).
Recheck headers and signing trust before a later change.

1. **Preserve a return path.** While supervised, save the exact signed module
   image from `modinfo`, its checksum and metadata, the current DKMS source
   tree and registration list, and the blacklist and `/var/lib/powerchord`
   driver/service records outside the installer transaction directory. Verify
   the copies. Both source trees use version `0.1.0`, so check `srcversion`
   and signer as well as DKMS status. Keep signing keys in place.
2. **Put cooling in firmware control before touching DKMS.** Stop workload
   and the live daemon in the approved window. Check its shutdown and
   `ExecStopPost`, then confirm the old module's fan control reports automatic
   (`0,0` where the dual-fan interface is exposed) and fans respond. If needed,
   use the firmware-restore command above while the old module is still
   loaded. Abort before unloading if firmware control cannot be confirmed.
3. **Use the installer transaction.** Run `sudo ./scripts/install-acer-driver.sh`
   from the agreed RC. The script trial-builds, records the prior DKMS and
   service state, installs for previously installed kernels, then switches
   modules and updates the blacklist. Before starting the daemon, verify the
   intended module is loaded, its signature was accepted, DKMS is installed
   for the expected kernels, and the fans remain firmware-controlled.
4. **Recover with the daemon stopped.** If the installer fails, let its
   automatic rollback finish and verify the old module, registration and fan
   state. Preserve `acer-previous` if rollback is incomplete. A successful
   install deletes its transaction backup. To return to the previous custom
   module after success, use the separately saved old source through the
   same installer and verify the signed result against the saved identity.
   Keep the exact signed image as the recovery copy. If it must be restored
   manually, reconcile DKMS with the old source and build before restoring
   the image and running `depmod` for that kernel. `--rollback` instead removes
   the custom driver and returns to the recorded stock module. Resume the
   daemon only after verifying the selected driver and safe fan control.

## P1 — Deferred, non-release-blocking

- GNOME display-mode switching, native Debian/Ubuntu/Fedora/openSUSE packages,
  ARM and other unclaimed distribution/architecture support.
- Additional vendor fan providers, broader model/firmware qualification and
  validation of optional features outside the published support scope.
- Locales beyond Turkish and English; RGB effects or lighting hardware
  beyond the advertised four-zone interface.
