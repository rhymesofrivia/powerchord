# PowerChord Roadmap

## Phase 1 — Foundation, Simulator & GUI (Completed)
Unprivileged user-space workspace with zero changes to `/sys`, `/etc`, or `/usr`.

- [x] Rust workspace layout (`powerchord-core`, `powerchord-ipc`, `powerchordd`, `powerchord-cli`, `apps/powerchord-gui/src-tauri`)
- [x] `DeviceInfo` & `DeviceCapabilities` models for Acer Nitro 16 AN16-41
- [x] Four chord profiles (`Low`, `Medium`, `Max`, `MaxLlm`) with TOML config persistence (`~/.config/powerchord/config.toml`)
- [x] Pure Rust `FanCurve` linear interpolation engine with 3°C hysteresis and unit tests
- [x] `HardwareBackend` trait and `MockNitro16Backend` 1-second physics simulator (thermals, RPM, battery watt draw, D3cold/D0 dGPU states)
- [x] Simulation scenario switches (`hdmi_connected`, `discord_gpu_hog`, `on_ac_power`, `workload`)
- [x] NDJSON Unix Domain Socket IPC (`powerchord-ipc`)
- [x] Async background daemon (`powerchordd --mock`) with automation loop
- [x] CLI client (`powerchord status|mode|fan|tgp|sim`)
- [x] Tauri v2 + Svelte 5 + TypeScript desktop GUI with 3 themes (`Slate Dark`, `Nitro Clean`, `Daylight`), 4 Turkish tabs, interactive SVG fan curve editor, dGPU wake-blocker table, and system tray
- [x] Automated unit tests, clippy check, frontend typecheck/build, workspace build, and end-to-end daemon smoke test

## Phase 2 — Standard Linux Power & dGPU Control (Completed)
- [x] Phase 1 hardening fixes (`custom-protocol` standalone GUI, destroy-on-close tray WebView with 0 MB background RAM, drag draft guards, `proc.releasable` & capability-gated UI, atomic config save, root/user socket paths, hysteresis reset)
- [x] `LinuxStandardBackend` with injectable `sysfs_root` / `proc_root` and safe automatic `read_only` mode when unprivileged
- [x] Dynamic DMI/CPU/GPU/DRM connector discovery (`HDMI-A-2` live status)
- [x] `amd-pstate-epp` governor-before-EPP ordering and AMD/Intel CPU boost handling
- [x] `platform_profile` and deep power save (`pcie_aspm`, `snd_hda_intel`) integration
- [x] System battery filtering (skips wireless headset/mouse batteries) and `current_now * voltage_now` Watt calculation
- [x] NVIDIA RTD3 `runtime_status` guard (never calls NVML when suspended) + runtime `libloading` NVML wrapper with locked-clock fallback for mobile VBIOS
- [x] `/proc/[pid]/fd` + NVML dGPU process watcher with safe `releasable` filtering (`SIGTERM`) and optional `allow_pcie_remove` infrastructure
- [x] `org.freedesktop.UPower.PowerProfiles` / `net.hadess.PowerProfiles` D-Bus bridge (`zbus`) with graceful fallback when `power-profiles-daemon` is active
- [x] `packaging/systemd/powerchordd.service` unit template
- [x] Fake-sysfs unit tests + live unprivileged read-only hardware smoke test on Acer Nitro AN16-41

## Phase 3 — Acer Nitro 16 Kernel 7.4+ WMI/DKMS Layer (Completed)
- [x] Phase 2 live-audit fixes (drop NVML under `Sleep`/`OnDemand`, exclude self PID from dGPU blockers, `peer_cred` validation on mutating IPC commands, dynamic GUI status badge / `D3cold` `"Uykuda"` / dynamic output warnings)
- [x] Kernel 7.4+ compatible DKMS driver package in `drivers/powerchord-acer-wmi/` (`strncpy` -> `memcpy`, bitwise `&` -> logical `&&`, `LLVM=1` auto-detection for Clang-built CachyOS kernels)
- [x] Unprivileged module compile verification on `7.4.0-5-cachyos` (`powerchord_acer_wmi.ko` built with 0 errors and 0 warnings)
- [x] `packaging/modprobe.d/powerchord-acer.conf` and manual `scripts/install-acer-driver.sh` installer helper (not executed automatically)
- [x] Pluggable `VendorExtension` trait and `AcerNitroExtension` (`nitro_sense` / `predator_sense` / `four_zoned_kb` / mainline battery-limit fallbacks)
- [x] Exact sysfs protocol support: fan curves with `1..=100` clamp + write deduplication + safe `"0,0"` reset on shutdown, battery limiter, USB charging, LCD overdrive, boot sound, backlight timeout, and 4-zone RGB (`Static`/`Off`/`Breathing`/`Wave`)
- [x] Initial hardware state sync and CLI subcommands (`battery-limit`, `rgb`, `overdrive`)
- [x] Fake-sysfs unit tests for `AcerNitroExtension` and live read-only check confirming `powerchordd` is excluded from dGPU processes

## Phase 4 — Wayland Automation & Workload Detection (Completed)
- [x] Phase 3 transition fixes (`apply_active_profile` syncs `fan_mode` and `lcd_override`, applies initial profile on live startup, adds `Quiet` / `BalancedPerformance` with firmware battery-mode fallback)
- [x] Multi-desktop Wayland/X11 `DisplayManager` (`kscreen-doctor -j`, `hyprctl -j monitors`, `swaymsg`, `xrandr`) targeting internal panels only (`eDP-*`/`LVDS-*`/`DSI-*`) with closest fractional Hz matching
- [x] User-session sync in `powerchord-gui` (real daemon only) + CLI `powerchord display status` & `powerchord session-agent`
- [x] Optional per-chord backlight brightness control (`amdgpu_bl*` -> `intel_backlight` -> `nvidia_wmi_ec_backlight`, default `None`) + GUI toggle/slider with drag guard
- [x] Real hardware automation engine: AC/Battery chord memory, VRAM-guarded LLM detection (ignores idle `ollama serve`), Gaming detection, 2-tick enter / 8-tick exit hysteresis, manual override respect
- [x] `wlan0` Wi-Fi deep power saving (`iw dev <iface> set power_save <on|off>`) alongside PCIe ASPM & audio PM
- [x] Preserved user-verified `drivers/powerchord-acer-wmi/dkms.conf` and `packaging/modprobe.d/powerchord-acer.conf` updates
- [x] Unit tests (`fan_speed` `"0,0"` reset, `kscreen-doctor -j`, Hyprland parser, backlight conversion, AC/Battery + VRAM-guarded LLM automation) and live read-only `powerchord display status` check

## Phase 5 — Multi-Vendor Detection & Packaging (Completed)
- [x] Standard BAT charge thresholds and Lenovo conservation mode with fake-sysfs tests
- [x] Tray-only startup with `--minimized` or `--tray` and on-demand WebView creation
- [x] Desktop launcher, XDG autostart, systemd service and both PowerProfiles D-Bus names
- [x] Cross-distro systemd installer, uninstaller and Arch/CachyOS packages with optional Acer DKMS

All five phases are complete. See [installation and CLI examples](../README.md#system-installation)
and [Hyprland/Sway session setup](../README.md#hyprland-and-sway).

## Phases 6–10 — Implemented, not verified on hardware

See the [requirements](HANDOFF.md), the [evidence](COMPATIBILITY.md) and the
[draft release notes](RELEASE_NOTES.md).

- [x] 6. Sensor discovery and safe fan recovery
- [x] 7. Per-device CPU and GPU power limits, display modes and batteries
- [x] 8. Authorization and installation recovery
- [x] 9. Continuous integration on five distributions, Arch packages and staging without systemd
- [ ] 10. Community validation and release candidate
  - [ ] [Checks that need the Acer](ACER_CHECKLIST.md)
  - [ ] License texts
  - [ ] An independent build and review before tagging

### Open

- [ ] Interface labels that assume the reference laptop
- [ ] GNOME display adapter
- [ ] Packages for Debian, Fedora and openSUSE
- [ ] Fan providers for other vendors. Lenovo fans can be read but not yet controlled
