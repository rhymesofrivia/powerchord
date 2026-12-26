# Linux compatibility and release evidence

Record each feature separately. A model can report temperatures while leaving
fan control to firmware. A passing build alone says nothing about that control.

**Initial hardware checks were performed on an Acer Nitro 16 AN16-41** (CachyOS / Kernel 7.4.0-5-cachyos / KDE Plasma Wayland / NVIDIA 620.85.02). The updated `powerchord-acer-wmi` DKMS driver (with `acer_fan_lock`, `IS_ERR` fix, unload restore, and `KEY_PROG4` mode-key forwarding) is built with `LLVM=1` (0 warnings) and loaded. `SIGKILL` recovery and suspend/resume with a custom curve have not yet been exercised on physical hardware. Earlier Phases 6 to 9 development was tested read-only on a Lenovo laptop against temporary sysfs trees and simulated drivers.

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
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | `powerchord diagnostics` & read-only D3cold | observed | nothing written |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / pre-PR#2 DKMS | KDE Plasma Wayland | Fan full speed (7000/6867 RPM), custom `29,0` while GPU D3cold (CPU ~2600, GPU ~1430 RPM), return to `0,0` | write verified | yes (`0,0`) |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | RTD3 D3cold with `powerchordd` running (~7 min 32 s uninterrupted when Discord uses Radeon Vulkan ICD) | observed | n/a |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | GPU TGP limit (range 5–140 W read, current limit N/A, mobile VBIOS write unsupported) | unsupported | n/a |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | `eDP-1` refresh switch 165.002 -> 60.025 -> 165.002 Hz preserving `HDMI-A-2`, resolution and scale 1.15 | write verified | yes (165.002 Hz) |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 | KDE Plasma Wayland | `BAT1` charge-based Wh (90.61 design / 66.44 full, ~73.3% health) & `scope=Device` headset filter | observed | nothing written |
| 45c15af | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / updated DKMS | KDE Plasma Wayland | Updated `powerchord-acer-wmi` (`LLVM=1`, 0 warnings) installed & loaded; hardware mode key (`KEY_PROG4`) cycles `Orta → Verimli Yüksek → Unleashed` with synced EC LEDs (yellow / red / purple) | write verified | n/a |
| 42a125f | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | `powerchord gpu-reset-clocks` cleared stale 1125 MHz lock (33.1 W → 98.7 W at 98% load) | write verified | yes |

Omit serial numbers, machine IDs, usernames, absolute personal paths, process
lists and raw configuration dumps. Review attachments before sharing.

## Release decision

- [ ] For each advertised platform, publish tested versions and remaining gaps.
- [ ] Missing readings cannot silently command a lower fan speed. Read-only tests pass.
- [ ] Privileged operations have authorization tests and a documented policy.
- [ ] Each advertised package passes install, upgrade, removal and recovery checks.
- [ ] Release notes describe unsupported features, rollback and known issues.
- [ ] A second tester can reproduce the release build from the tagged source.
