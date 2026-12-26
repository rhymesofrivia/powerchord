# Linux compatibility and release evidence

Record each feature separately. A model can report temperatures while leaving
fan control to firmware. A passing build alone says nothing about that control.

**No control has been verified on physical hardware since the Phase 5 handoff.** Phases 6 to 9 were developed on a Lenovo laptop that has no Acer interfaces. On it, PowerChord only read values. Every write below was tested against temporary sysfs trees and simulated drivers.

| Area | Evidence | Next check |
| --- | --- | --- |
| Acer fans | Fixture: curve, per-fan automatic mode, lost sensors, failed writes, resume, driver reload, daemon stop and crash | [Acer checklist](ACER_CHECKLIST.md) |
| Acer driver changes | Compiled with 0 warnings, never loaded | Load, AC change and unload on an Acer |
| Sensor discovery | Observed on one AMD Lenovo. Fixture: Intel, AMD, reordered and duplicate devices, fanless | Intel, ARM, more vendors |
| GPU power limits | Simulated NVML and amdgpu: 10 to 140+ W ranges, locked GPU, several GPUs, hotplug, unplugging | Any laptop that accepts a limit, on AC and battery |
| GPU sleep | Observed: the suspended NVIDIA GPU stayed suspended while the daemon ran read-only | Whether an idle GPU falls asleep with the 15 to 60 s polling |
| CPU EPP, boost, platform profile, ASPM | Fixture | AMD and Intel hardware |
| Charge limits | Fixture: 80/100 thresholds, conservation mode, dual batteries. Observed: `Long_Life` recognized as firmware-defined | ASUS, ThinkPad, MSI, IdeaPad with the actual ceiling |
| Display modes | Observed read-only on KDE: 60, 120 and 240 Hz detected. Fixture: KDE, Hyprland, Sway, X11, fractional rates, rejected switches | Real switches, docking, lid and resume on each desktop |
| Authorization | Private D-Bus with simulated logind | Real sessions, user switching, SSH, elogind |
| systemd sandbox | `systemd-analyze verify` | Running service with the NVIDIA driver and `iw` |
| Installer | Simulated systemd: install, upgrade, failure, interruption, removal | A real distribution in a VM |

### Automated on every change

| Distribution | Build, tests, simulator | Install and remove files | Packages |
| --- | --- | --- | --- |
| Arch Linux | Yes | Yes | Main package without DKMS; driver compiled through DKMS |
| Debian 13, Ubuntu 24.04, Fedora, openSUSE Tumbleweed | Yes | Yes | None yet |

These run in containers without laptop hardware or systemd, on x86_64 only.

## Test sequence

1. Run [local checks](../CONTRIBUTING.md#local-checks) on clean builds. Keep synthetic
   sysfs fixtures reproducible. Include unavailable sensors and denied writes.
2. Test packaging in disposable VMs. Start with Arch/CachyOS, Debian/Ubuntu,
   Fedora and openSUSE. Record versions, architecture, package source and init
   system. Track non-systemd support separately. Verify both D-Bus names and
   pre-existing service state before and after removal.
3. On physical machines start with the [read-only guide](GUIDE.md). Compare
   each measurement against the kernel source with units and timestamp.
   Check idle, AC changes and resume. Confirm that polling preserves GPU sleep.
4. In an authorized hardware session, record original settings. Check a
   single supported control at a time, read back the applied value and confirm
   restoration. Stop on missing telemetry or failed recovery. Skip unsupported
   controls. Do not load an Acer driver on unrelated systems.
5. Cover KDE and GNOME power menus, Hyprland and Sway session agents and an
   X11 session. Record the tray host and check for duplicate startup processes.

## Evidence record

Copy one row per feature into a [hardware report](../.github/ISSUE_TEMPLATE/hardware.md).
Use one of **untested**, **simulated**, **fixture**, **observed**, **write verified**,
**unsupported** or **failed**. Include a redacted reproduction for failures.

| Commit | Model / CPU / GPU | Distro / kernel / driver | Desktop | Feature / source | Result and units | Restored? |
| --- | --- | --- | --- | --- | --- | --- |
| 60903a9 | Lenovo 21U0 / Ryzen 9 8940HX / AMD iGPU + NVIDIA dGPU | CachyOS / 7.4.0-4 | KDE Plasma | CPU temperature, fan RPM, battery, panel mode | observed | nothing written |
| | | | | | | |

Omit serial numbers, machine IDs, usernames, absolute personal paths, process
lists and raw configuration dumps. Review attachments before sharing.

## Release decision

- [ ] For each advertised platform, publish tested versions and remaining gaps.
- [ ] Missing readings cannot silently command a lower fan speed. Read-only tests pass.
- [ ] Privileged operations have authorization tests and a documented policy.
- [ ] Each advertised package passes install, upgrade, removal and recovery checks.
- [ ] Release notes describe unsupported features, rollback and known issues.
- [ ] A second tester can reproduce the release build from the tagged source.
