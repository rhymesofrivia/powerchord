# Linux compatibility and release evidence

Record each feature separately. A model can report temperatures while leaving
fan control to firmware. Use the [release acceptance checklist](RELEASE_CHECKLIST.md)
for the candidate decision.

**Initial hardware checks were performed on an Acer Nitro 16 AN16-41**
(CachyOS / kernel 7.4.0-5-cachyos / KDE Plasma Wayland / NVIDIA 620.85.02).
The updated `powerchord-acer-wmi` DKMS module was built with `LLVM=1` and
loaded in that session. Physical recovery with the updated driver remains
untested for daemon stop, `SIGKILL`, suspend/resume, AC changes and module
unload. Earlier Phases 6 to 9 development used read-only observations on a
Lenovo laptop, temporary sysfs fixtures and simulated drivers.

| Area | Evidence | Next check |
| --- | --- | --- |
| Acer fans | Fixture: curve, per-fan automatic mode, lost sensors, failed writes, resume, driver reload, daemon stop and crash | Updated-driver fan writes and recovery |
| Acer driver changes | Earlier DKMS build signed and loaded on AN16-41. Candidate driver source matches the unsigned builds and ACPI stubs below | Candidate load, recovery, unload and rollback |
| Sensor discovery | Observed on AMD Lenovo and AN16-41. Fixture: Intel, AMD, reordered and duplicate devices, fanless | Candidate readings during idle, load and resume |
| GPU power limits | Simulated NVML and amdgpu: 10 to 140+ W ranges, locked GPU, several GPUs, hotplug, unplugging. Unsupported for writes on the AN16-41 RTX 4060 | Watt limit readback and restore on supported hardware |
| GPU clocks | Physical write verified: legacy clock reset on AN16-41 | Candidate profile pacing and reset |
| GPU sleep | Observed on AN16-41: read-only D3cold and sustained D3cold with the daemon running after removing blockers | Candidate idle-to-sleep transition and polling |
| Four-zone RGB | Fixture: Acer sysfs protocol payloads and failures. Simulated: capability gating and preference persistence. Physical writes untested | Zone mapping, color, effects, gating and persistence on hardware |
| TR/EN GUI | Fixture: locale persistence and fallback, readings and selected accessibility strings. Native tray code compiled | Packaged GUI and tray, relaunch/upgrade, accessibility and live-daemon states |
| CPU EPP, boost, platform profile, ASPM | Fixture | AMD and Intel hardware |
| Charge limits | Fixture: 80/100 thresholds, conservation mode, dual batteries. Observed: `Long_Life` recognized as firmware-defined | ASUS, ThinkPad, MSI, IdeaPad with the actual ceiling |
| Display modes | Observed read-only on KDE: 60, 120 and 240 Hz detected. Physical write verified: AN16-41 panel refresh with external HDMI preserved. Fixture: KDE, Hyprland, Sway, X11, fractional rates, rejected switches | Candidate switches, docking, lid and resume on each advertised desktop |
| Authorization | Private D-Bus with simulated logind | Real sessions, user switching, SSH, elogind |
| systemd service | Container unit validation via `systemd-analyze verify`. Observed clean startup and D-Bus registration in earlier AN16-41 checks | Candidate sandbox and permissions with NVIDIA and `iw` |
| Installer | Simulated systemd: install, upgrade, failure, interruption, removal | A real distribution in a VM |

### Automated baseline

| Distribution | Build, tests, simulator | Install and remove files | Packages |
| --- | --- | --- | --- |
| Arch Linux | Yes | Yes | Main package without DKMS; driver compiled through DKMS |
| Debian 13, Ubuntu 24.04, Fedora, openSUSE Tumbleweed | Yes | Yes | None yet |

[CI run 52093979197](https://github.com/rhymesofrivia/powerchord/actions/runs/52093979197)
passed **6/6 jobs** on commit `f79bd88` (five verification jobs and the separate
Arch package job). This is x86_64 container evidence. Verification uses fixtures
and a simulated daemon, plus real file staging without an init system. The
Arch job builds both packages, installs, reinstalls and removes the main
package and builds the driver through DKMS without loading it. Live systemd
installer lifecycle and physical device behavior require separate evidence.

### Local release candidate · 2026-12-27

Verified code revision `dbac9c5a4a898a4b56414368a99d51ab36fa693b` integrates
three branches on base `f79bd889de07c1745f72ae064bf9cf42035f44e3`.

- TR/EN and GUI capability gating `324a3cf45b50fe9890aef27968ce614175f4c91f`
- RGB backend fixtures and driver guards `4ad1de9ae08e788d2bd241abb2b16ca9ede8cf4e`
- Release checklist `3c274bb814946e9f922f0a0fe4dee7a8709d438c`

| Evidence | Local result on x86_64 CachyOS |
| --- | --- |
| Build and fixtures | `cargo test --offline --locked --workspace` with Rust 1.100.1 passed 434 tests (433 core, IPC, CLI and daemon, plus one native GUI test). Node 26.15.1 passed 17 tests. `npm run check` reported zero errors and warnings, and `npm run build` succeeded. |
| Simulated IPC | Built the baseline and candidate CLI and daemon offline. Both mixed-version pairings exchanged status and RGB requests over private mock sockets. The GUI capability helper consumed both JSON snapshots. The Rust response round trip preserved missing flags for the legacy fallback and explicit `false` for independent gating. The mock daemon rejected an invalid color and retained four distinct zones in order across restart. |
| Driver build and fixtures | The integrated `drivers/` tree matches `4ad1de9` byte for byte. That branch reported unsigned builds for `7.4.0-6-cachyos` and `6.18.69-1-cachyos-lts`, and 13 passing ACPI stub cases. The integration verified source identity. |
| Read-only observation | Acer Nitro AN16-41 on `7.4.0-6-cachyos` exposed `per_zone_mode`, `four_zone_mode` and `backlight_timeout` in sysfs metadata. Physical RGB application and restoration remain untested. |

The baseline predates the candidate checks below.

### RC software acceptance · 2026-12-27

The laptop installation of `76f6a555e70fac964c5e9d5fa7b395642f3909da` was
reported to use the real daemon and match all three release binaries. Its
existing configuration and installed Acer driver were preserved. This report
applies to that build and driver.

| Evidence | Result |
| --- | --- |
| Local checks on `8e1c643d8582083f18a0cada9d09648766255905` | Verified from a Git archive with local dependency caches on CachyOS x86_64, Rust 1.100.1 and Node 26.15.1. Offline verification passed 438 Rust and 17 frontend tests, Svelte check and build, Clippy, release build, and the release CLI/daemon mock IPC smoke test for profiles and RGB. ShellCheck was unavailable locally. |
| GUI fixtures | Both locale reloads and localized accessible labels passed. Default-feature native tests rejected mock snapshots and all four simulation commands, and exercised transport loss and reconnect. The launcher and autostart entries passed desktop-file validation. Packaged tray behavior and screen-reader checks remain open. |
| Rootless staging and lifecycle | `install.sh --prebuilt --destdir` staged the unit, distro unit-directory override and no-init layouts. The staged service definition passed offline verification. Simulated installs, upgrades, interruption recovery, rollback, removal, config retain/purge and power-manager restoration passed, along with separate simulated Acer DKMS rollback. |
| Arch package layout | Both split archives staged with prebuilt release binaries. Checks covered root archive ownership, the autostart backup entry, the optional DKMS split, both userspace licenses, and the separate Acer driver license. Real package-manager transactions and independent clean package builds remain open. |

The final rootless stage matched all three local release binaries byte for
byte. The staged GUI rejected `--dev-mock` before opening a window. SHA-256
checksums for this local build follow.

| Binary | SHA-256 |
| --- | --- |
| `powerchord` | `24ac20d8a8d8e79d9c167cd566466b87e773333b374e85c0d080c3ef694b0c4d` |
| `powerchordd` | `47e7a0894b436b360d0be85dfcb270d34f2ecbf06703217b763ef460576d6205` |
| `powerchord-gui` | `b834566b7d6bdab74440aa53436f0aa14f6678cc1b6b9dbc18d8c19daa009a5e` |

The driver source is unchanged from the earlier build and stub evidence.
Physical RGB output, fan recovery, power and display settings, active desktop
authorization, and the distribution and release provenance gates remain open.

### Installed RC and CI · 2026-12-27

On `d92260ab23066f400520dbdae03e0251fd0d874a`, [CI run 52105791127](https://github.com/rhymesofrivia/powerchord/actions/runs/52105791127)
passed all six jobs. The five distro jobs passed file install and removal
without init, including removal of the empty app license directory. The Arch
package job passed main-package lifecycle checks and DKMS build and removal
in the container. The run
has no downloadable Actions artifacts. The application, driver and lockfile
sources match the archived `8e1c643` build above.

Read-only checks on the installed AN16-41 ran on CachyOS x86_64,
`7.4.0-6-cachyos`, KDE Plasma Wayland. All three installed binaries matched
the SHA-256 values above, and the running GUI executable matched the installed
file. The existing Acer WMI driver was retained at install. The loaded module
and the on-disk module reported srcversion `DDCBE7861DD452E217DFD44`.

| Observation | Result |
| --- | --- |
| Service and permissions | One daemon ran as root and one GUI ran as the desktop user. The installed unit matched the candidate. `NoNewPrivs=1` and `Seccomp=2` were visible on the daemon. The unit reported a 30-second watchdog and `ProtectSystem=strict`. The root-owned runtime/config directories were `0755`, the config file `0644`, and the socket `0666`. |
| Active session and IPC | The account had an active local Wayland seat. CLI `status` returned `is_mock=false`, `read_only=false` and profile `medium`. Both PowerProfiles bus names belonged to the daemon and returned `balanced`. This covers authorized reads. Writes, holds, redaction and other session states remain open on the installed build. |
| Telemetry | Snapshot/CLI CPU temperature was 44.75/44.8 °C and fan speeds were 1521/1471 RPM. Nearby kernel readings were 44.75 °C and 1520/1470 RPM. Battery was 80% on AC with 0 mA reported by the kernel. The KDE report and CLI agreed on `eDP-1` at 165.002 Hz. |
| GPU and RGB capabilities | The dGPU was already runtime-active in D0 before and after the snapshot reads and reported 4.9 W. This sample leaves sleep and wake behavior open. GPU watt control was unavailable; per-zone RGB, effects and timeout were advertised. No RGB requests were sent. |
| Desktop files | Launcher and autostart entries matched the candidate and passed desktop-file validation. An isolated headless display with a representative tray and accessibility stack was unavailable. Locale, tray, and screen-reader behavior remain open. |

### P0 · Daemon descriptor exhaustion

The installed `d92260a` daemon on the AN16-41 began reporting `EMFILE` on
socket accept at 16:13:26 TRT, about 34 minutes after startup. Its descriptor
limit was 2,048. The process remained active while the socket queue grew and
the GUI reported offline. The laptop had an enabled HDMI output on the dGPU.

The Linux backend fixture reproduced 2,402 NVML initializations across
2,400 OnDemand ticks with an enabled dGPU display. The fix reuses NVML while
DRM reports a connected, enabled output and releases it when the output stops
driving a display. The suspended-GPU guard still prevents NVML access. A
separate mock IPC run held the same descriptor count over 2,500 connections.
Persistent `EMFILE` or `ENFILE` now exits through backend shutdown after a
brief retry window so systemd can recover the process. An isolated mock with
a limit of 18 descriptors verified the failure exit and shutdown path.

A privileged census of the exhausted PID `244558` found 2,048 descriptors:
2,029 `anon_inode:[eventfd]`, nine sockets, four pipes, two `/dev/other`, two
eventpoll and two `/dev/nvidia-uvm`. This establishes what accumulated. The
internal NVIDIA code path that retained those eventfds remains unverified.

On 2026-12-27 at 16:34:47 TRT, the laptop received the exact three release
binaries for `a8ffdec8e776b4e5d60390924f8e4ce7c6d61128`. Both configs and the
old loaded Acer DKMS driver were preserved. [CI run 52114986939](https://github.com/rhymesofrivia/powerchord/actions/runs/52114986939)
passed all six jobs on that revision.

| Live observation | Result |
| --- | --- |
| Descriptor soak, 16:34:47–17:19:47 TRT | All 46 one-minute samples on PID `270509` showed exactly 27 descriptors and four eventfds. The same PID was active at 17:21:32. |
| Installed CLI, 16:35:52–17:20:52 TRT | 46/46 status calls succeeded, with a maximum latency of 5 ms. Every sample was real and non-read-only, with the external display attached and dGPU `d0-active`. The journal showed no `EMFILE` after installation. |
| User-observed GUI | TR/EN switching, Turkish selection persisting after GUI restart, and Tab navigation. English relaunch, tray behavior, complete keyboard and screen-reader checks, and upgrade persistence remain open. |

The installed soak passed beyond the original failure window for the active
dGPU/external-display case. GPU sleep, fan recovery and acceptance with the
updated Acer driver remain separate gates.

### Four-zone RGB spot check

On 2026-12-27 at 17:25–17:31 TRT, on the AN16-41, using the installed
`a8ffdec` GUI and real daemon with the
previous signed DKMS module (`DDCBE7861DD452E217DFD44`), Furkan observed four
independently adjustable zones, Static, Breathing, Wave and Off, brightness
endpoints 0 and 100, the 30-second timeout and wake on keypress. The exact
physical zone order and channel accuracy were not established.

At 17:31 the daemon reported saved zones `#a51d2d,#c64600,#a51d2d,#a51d2d`,
brightness 0, Static and timeout on. The installed CLI restored the earlier
saved preference (all `#f5c211`, brightness 0, Static, timeout off), and a
snapshot confirmed it. Furkan then said he had already adjusted the lighting
himself. No further write was made. Physical restoration and persistence
across GUI/daemon restart, reboot, suspend and AC changes remain unverified.

The test transcript places the RGB checks before the signed driver upgrade.
It confirms that the zones could be adjusted individually. When checking four
different colors at once, the daemon reported four identical saved colors.
In a later follow-up about the updated module (`5CAEB9E2EB03CBFCC552FFC`),
Furkan confirmed he had already seen red, green, blue and white simultaneously
in that order. This is a user-observed result. There is no matching daemon
snapshot for that later check, and physical restoration and power-transition
persistence remain open.

### Signed driver update and supervised fan checks

On 2026-12-27 at 17:36–17:40 TRT, the AN16-41 ran `a8ffdec` userspace on
CachyOS `7.4.0-6-cachyos` with Secure Boot enabled. Before replacing the
installed `powerchord-acer-wmi/0.1.0`, the supervised preflight verified a
root-only backup outside the installer transaction. It held the old module,
source, installer state, blacklist and configuration. The old signed module
(`DDCBE7861DD452E217DFD44`) had SHA-256
`78ef055c3c2d7dfb4ae05861da2866e31fba7ac11635e0726cb42888bb0c2db0`.

The daemon was stopped and `fan_speed=0,0` confirmed firmware control before
the switch. The installer trial build and DKMS rebuild, signing, install and
load succeeded. The installed C source matched the RC, and loaded and
on-disk srcversion matched at `5CAEB9E2EB03CBFCC552FFC`, signed by `DKMS module
signing key`. Firmware control was confirmed again before starting the
daemon. The installed CLI then reported a real writable backend (PID `363827`).

| TRT | Physical check | Readback and restoration |
| --- | --- | --- |
| 17:39:02–17:39:15 | Auto → Max for about 10 s → Auto | Started at 1491/1439 RPM and 46.8/47 °C. Max read `100,100`, at 7023/6933 then 6933/6867 RPM. Auto returned to `0,0`. |
| 17:39:40–17:39:52 | Existing Medium custom curve → Auto | Started at 1486/1437 RPM and 44.3/43 °C. Custom read `29,24`, at 2607/2356 then 2619/2361 RPM. Firmware `0,0` returned at 1801/1553 RPM. |
| 17:40 | Clean stop and restart after custom `31,25` | Stop restored firmware `0,0`, which held at the three-second check. Restart showed Auto. |
| 17:40 | `SIGKILL` while custom `30,26` | PID `365905` exited. Readback was already `0,0` with `ActiveState=activating` and `MainPID=0`. PID `366035` came up in Auto at `0,0`, 44.3/44 °C and 1908/1648 RPM. |

These checks cover the signed current-kernel upgrade and the specific fan
transitions above. Manual minimum, changing-load curves, CPU-only cooling
while the dGPU sleeps, watchdog stall, driver unload with a curve active,
suspend/resume, AC transitions and rollback remain unverified on this setup.

On the same build and driver, at 17:43–17:48 TRT, three separate Acer mode-key
presses cycled Medium → Verimli Yüksek (`max-llm`, red LED) → Unleashed (`max`,
purple) → Medium (yellow). The daemon journal confirmed each transition, and
Furkan observed the LEDs with the GUI closed. Readback was `0,0` at each
checkpoint and the original Medium profile was restored. The separate turbo
key was not exercised.

At 17:49–17:50 TRT, with the daemon running, fans in Auto and HDMI attached,
unplugging AC selected Low (green LED) and reported battery power at 79%.
Reconnecting AC restored Medium (yellow LED). Both samples reported firmware
fan control (`0,0`), CPU/GPU temperatures near 44 °C and the same daemon
remained active. AC transitions with custom fans or a stopped daemon remain
untested.

At 17:51–17:53 TRT, disconnecting HDMI disabled `HDMI-A-2` while `eDP-1`
stayed enabled and Furkan confirmed the internal display remained visible.
The dGPU stayed active in D0 across three spaced sysfs reads, and the daemon
listed four GPU clients. HDMI reconnected and both DRM outputs were enabled
again. Medium, AC power and firmware fan control (`0,0`) were retained.
This check leaves D3cold and display mode preservation open.

At 17:55 TRT, the requested KDE suspend did not enter kernel suspend. No
systemd suspend entry appeared during the attempt, and `systemd-inhibit`
listed an active T3 Code `sleep` blocker. The same daemon remained active
in Medium with firmware fan control. After Furkan closed T3 Code and retried,
the kernel entered `s2idle` at 17:56:52 and resumed at 17:57:05 TRT. Both DRM
outputs were enabled after resume with AC attached. The same real, writable
daemon (PID `366035`) responded in Medium. Fans reported firmware `0,0`,
1529/1473 RPM and CPU/GPU temperatures of 45.5/46 °C. The saved keyboard
preference survived unchanged (four `#a51d2d` zones, brightness 0, Static,
timeout off). Physical RGB behavior and custom-curve recovery through
suspend remain open.

### Installed profile-label update

The AN16-41 received the CLI and GUI binaries built from `fc8cec8`. Both
installed files matched the release binaries byte for byte. The existing
daemon stayed active at PID `366035`, and the signed Acer module remained at
`5CAEB9E2EB03CBFCC552FFC`. The installed CLI reported `Orta` against the
live daemon. Against an isolated mock daemon, the same CLI printed exactly
`Yüksek` with Turkish and `High` with English, and `Unleashed` in both.
The stable JSON and command IDs remained `max-llm` and `max`. The packaged
GUI labels were not visually rechecked during the update.

### Installed 683bdec live RC checks · 2026-12-27

On the AN16-41 (`7.4.0-6-cachyos`, KDE Plasma 6 Wayland, Secure Boot enabled),
`/usr/bin/powerchord` and `/usr/bin/powerchord-gui` were replaced atomically
from the `683bdec` release build while preserving the running `powerchordd`
(PID `366035`), the already byte-identical `.desktop` files, and the signed
Acer DKMS module (`5CAEB9E2EB03CBFCC552FFC`).

| Binary | SHA-256 |
| --- | --- |
| `powerchord` | `07bd33a458d27bb55935f50378859c5f6008f190fae813797300582e9fe2f57a` |
| `powerchord-gui` | `b8fed8c21e7323d0c67db45fb1877ce3cbe584621e447f673caf713f4b8fc584` |

Read-only CLI checks confirmed `powerchord mode --help` lists primary values
`low, medium, high, unleashed`, and `powerchord status` reported the active
Turkish label (`Yüksek`, later `Orta`). Three minor CLI observations were
recorded: `status` remained Turkish even with `LANG=en_US.UTF-8` and
`LC_ALL=en_US.UTF-8`, panicked with `Broken pipe` when piped into `head`,
and printed a pending `60 W` GPU power target while the write-unsupported
RTX 4060 slept in `D3cold`. Those three issues were subsequently fixed on
`mia/release-candidate` (TR/EN CLI localization honoring `LC_ALL`/`LC_MESSAGES`/`LANGUAGE`,
saved GUI locale and `LANG`; graceful `BrokenPipe` exit; and preserving
`Unsupported` GPU power status during `D3cold`) and covered by unit tests and
`scripts/verify.sh`.

On the live KDE Plasma 6 Wayland session, `powerchord-gui` claimed
`co.syndice.powerchord.Desktop` on the session bus and registered its
StatusNotifierItem tray entry. A second invocation exited `0` with no output
and spawned no second process; `com.canonical.dbusmenu.GetLayout` exposed
`Düşük → Orta → Yüksek → Unleashed` with a checkmark on the active profile
(`Yüksek`). Visual foreground-focus confirmation, English relaunch, and full
keyboard/screen-reader accessibility checks remain open.

| TRT | Supervised recovery check | Readback and restoration |
| --- | --- | --- |
| 19:42:39–19:43:15 | Watchdog stall (`SIGSTOP` on PID `366035` with custom `45,33`, 3857/2894 RPM, 54.0 °C) | At `t+30s` (`19:43:09`), `WatchdogSec=30` terminated the frozen daemon (`status=6/ABRT`, `result=watchdog`). `ExecStopPost` logged firmware handover and `fan_speed=0,0` held across `auto-restart` (`3673/2702` → `3106/2077 RPM`). Restarted at `19:43:12` as PID `503229` (`active/running`, writable, hotkey and D-Bus bridge reattached) and resumed the persisted custom curve (`36,31`, 3194/2725 RPM, 50.1/49.0 °C). |
| 19:47:45–19:48:09 | Aborted `s2idle` / in-process `fan_guard` stall | User-space freeze timed out after 20.004 s (`Device or resource busy`) on an unrelated GPU client stuck in `nvidia_uvm`. During the pause, `fan_guard` handed fans to firmware (`AUTO FAN MODE`, `CPU=0, GPU=0`); once tasks thawed at `19:48:09`, PID `503229` automatically resumed the custom curve (`36,27` → `30,24`, 2629/2359 RPM). |
| 19:54:57–19:56:38 | Completed `s2idle` suspend/resume with custom curve (`30,25`) | Kernel entered `s2idle` at `19:54:57` and exited at `19:56:00` (~63 s, `Finished System Suspend`). On wake (`19:55:59`), `fan_guard` handed fans to firmware (`0,0`); within 1 s of `PM: suspend exit` (`19:56:01`), PID `503229` reapplied the custom curve (`32,22` → `28,24`, 2554/2353 RPM, 41.0/41.0 °C). Logs also showed a transient fail-closed session auth timeout and automatic recovery during suspend transition. `powerchord fan auto` restored firmware `0,0` (1923/1725 RPM). |

Read-only dGPU sleep checks used only sysfs, procfs, `/proc/*/fd` symlink
inspection, and `powerchord status` (no NVML/GPU probe):

- With `HDMI-A-2` disconnected and remaining NVIDIA user clients closed
  (`Orta` profile, `power/control=auto`, fans `auto`), both `0000:01:00.0`
  (dGPU) and `0000:01:00.1` (audio) entered `D3cold / suspended`
  (`Video Memory: Off`). Across five spaced live `powerchord status` polls
  over ~24 s, `runtime_suspended_time` grew by `24,081 ms`,
  `runtime_active_time` grew by `0 ms`, maximum CLI latency was `4 ms`, and
  the CLI reported `D3cold (0.0W Uykuda)`.
- Launching Discord Phoenix (Sunbird) with the Radeon Vulkan ICD
  (`radeon_icd.json`) opened only AMD `/dev/dri/renderD128` (zero
  `/dev/nvidia*` descriptors across the system; `Xwayland` held only
  `/dev/dri/card2`). After a brief ~26.7 s startup wake (`29012684 ms` →
  `29039405 ms` active), the dGPU returned to `D3cold / suspended`
  (`Video Memory: Off`) and remained uninterrupted for ~5 min (`168305 ms` →
  `472354 ms` suspended, `0 ms` active delta) under live daemon and CLI
  polling.

## Evidence record

Copy one row per feature into a [hardware report](../.github/ISSUE_TEMPLATE/hardware.md).
Use the [release evidence categories](RELEASE_CHECKLIST.md#evidence-categories).
Include a redacted reproduction for failures.

| Commit | Model / CPU / GPU | Distro / kernel / driver | Desktop | Feature / source | Result and units | Restored? |
| --- | --- | --- | --- | --- | --- | --- |
| 60903a9 | Lenovo 21U0 / Ryzen 9 8940HX / AMD iGPU + NVIDIA dGPU | CachyOS / 7.4.0-4 | KDE Plasma | CPU temperature, fan RPM, battery, panel mode | observed | nothing written |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | `powerchord diagnostics` (`k10temp` Tctl and `acer` `fan1`/`fan2`) and read-only D3cold without NVML loaded | observed | nothing written |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / pre-PR#2 DKMS | KDE Plasma Wayland | Fan full speed (7000/6867 RPM), custom `29,0` while GPU D3cold (CPU ~2600, GPU ~1430 RPM), return to `0,0` | physical write verified | yes (`0,0`) |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | RTD3 D3cold with `powerchordd` running (~7 min 32 s uninterrupted after HDMI was unplugged and Discord used the Radeon Vulkan ICD) | observed | n/a |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | GPU TGP limit (range 5–140 W read, current limit N/A, mobile VBIOS write unsupported, slider hidden) | unsupported | n/a |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | `eDP-1` refresh switch 165.002 -> 60.025 -> 165.002 Hz preserving `HDMI-A-2`, resolution and scale 1.15 | physical write verified | yes (165.002 Hz) |
| aeee598 | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 | KDE Plasma Wayland | `BAT1` charge-based Wh (90.61 design / 66.44 full, ~73.3% health) & `scope=Device` headset filter | observed | nothing written |
| 45c15af | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / updated DKMS | KDE Plasma Wayland | Updated `powerchord-acer-wmi` (`LLVM=1`, 0 warnings, MOK-signed) installed and loaded; hardware mode key (`KEY_PROG4`) cycles `Orta → Verimli Yüksek → Unleashed` with synced EC LEDs (yellow / red / purple) | physical write verified | n/a |
| 42a125f | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-5 / NVIDIA 620.85.02 | KDE Plasma Wayland | `powerchord gpu-reset-clocks` cleared stale 1125 MHz lock (33.1 W → 98.7 W at 98% load) | physical write verified | yes |
| 683bdec | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-6 / `powerchord-acer-wmi` `5CAEB9E2EB03CBFCC552FFC` | KDE Plasma 6 Wayland | Single-instance D-Bus GUI (`co.syndice.powerchord.Desktop`, second launch exit `0`, same PID) and tray menu order/checkmark (`Düşük → Orta → Yüksek → Unleashed`) | observed | nothing written |
| 683bdec | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-6 / `powerchord-acer-wmi` `5CAEB9E2EB03CBFCC552FFC` | KDE Plasma 6 Wayland | Watchdog stall (`SIGSTOP` → `WatchdogSec=30` → `ExecStopPost` `0,0` → restart), in-process `fan_guard` handover during aborted freeze, and completed `s2idle` suspend/resume (~63 s) with custom curve reapplied within 1 s | physical write verified | yes (`0,0`) |
| 683bdec | Acer Nitro 16 AN16-41 / Ryzen 7 7840HS / RTX 4060 | CachyOS / 7.4.0-6 / NVIDIA 620.85.02 | KDE Plasma 6 Wayland | Sustained `D3cold` under live daemon/CLI polling (`+24,081 ms` suspended, `0 ms` active, max `4 ms` CLI) and ~5 min uninterrupted `D3cold` with Discord Phoenix (Sunbird) on Radeon Vulkan ICD after ~26.7 s startup wake | observed | nothing written |

Omit serial numbers, machine IDs, usernames, absolute personal paths, process
lists and raw configuration dumps. Review attachments before sharing.
