<div align="center">
  <img src="apps/powerchord-gui/src-tauri/icons/128x128.png" width="72" alt="">
  <h1>PowerChord</h1>
  <p>Power profiles, fan curves and hybrid graphics for Linux laptops.</p>
  <p><a href="README.tr.md">Türkçe</a> · <a href="#quick-start">Quick start</a> · <a href="docs/GUIDE.md">CLI & hardware</a> · <a href="docs/ROADMAP.md">Roadmap</a></p>
</div>

![PowerChord switches profiles, shows CPU and GPU fan speeds, then opens the battery, keyboard and overview tabs](docs/media/powerchord.gif)

<p align="center"><em>Turkish interface · Simulated telemetry · Tutulma theme</em></p>

PowerChord remembers how you want your laptop to run on battery and at your desk. A profile groups CPU power preferences, cooling, GPU power limits, display refresh rate and optional brightness. Use the desktop app or control the same daemon from the terminal.

**Hardware status** · The reference laptop is the Acer Nitro 16 AN16-41 with Ryzen 7 7840HS and RTX 4060 Laptop GPU. PowerChord detects what each laptop offers and leaves the rest to the firmware. Available controls depend on the kernel, firmware and drivers. See [what has been tested where](docs/COMPATIBILITY.md). The simulator works without Acer hardware.

## Quick start

On a Linux desktop, install Git, stable Rust with Cargo, a current Node.js LTS with npm and the [Tauri 2 Linux prerequisites](https://v2.tauri.app/start/prerequisites/#linux). Run as your regular user.

```sh
git clone https://github.com/rhymesofrivia/powerchord.git
cd powerchord
npm --prefix apps/powerchord-gui ci
npm --prefix apps/powerchord-gui run build
cargo build --locked --workspace
POWERCHORD_SOCKET=/dev/null ./target/debug/powerchord-gui
```

Look for **Simülasyon** at the top right. The socket override forces the embedded simulator even if a system daemon is running. The app can still save preferences. No kernel module or service installation is required. To exit completely, use the tray menu.

## System installation

On a systemd distribution with D-Bus, util-linux
(`runuser`) and the build prerequisites above, run from the repository root:

```sh
sudo ./scripts/install.sh
powerchord status
powerchord mode medium
powerchord battery-limit on  # use off to restore full charging
powerchord display status
```

The installer builds as the invoking user. Pass `--prebuilt` to reuse all three
binaries in `target/release`. It stops and masks DAMX, power-profiles-daemon,
tuned-ppd and TLP if installed, then enables PowerChord for KDE/GNOME power
menus. A failed installation restores the previous state. Log in again for tray
autostart. Run `sudo ./scripts/uninstall.sh` to remove the installation and give
those services their previous state back. Configuration stays in
`/etc/powerchord` unless you add `--purge`. For other init systems see the
[guide](docs/GUIDE.md#hardware-integration).

Changing settings needs an active local session. Over SSH, use `sudo`. See
[local access](SECURITY.md).

**Arch/CachyOS** · From `packaging/arch`, run `makepkg -s` to build the local
Git HEAD. Install the main `powerchord` package with your package manager.
Mask competing services with `sudo systemctl mask --now power-profiles-daemon.service damx-daemon.service`
if installed, then run `sudo systemctl enable --now powerchordd.service`.
The separate Acer DKMS package requires matching kernel headers and blacklists
`acer_wmi` and `linuwu_sense`. Install it only on compatible Acer systems.

Standard BAT thresholds use 80% or 100%. Lenovo conservation mode uses a
firmware-defined limit. Fan control depends on the driver. On generic laptops
the firmware manages cooling and PowerChord uses available ACPI platform profiles.

### Hyprland and Sway

For display refresh sync without a window, run the session agent as your user.
Add the tray line only if your session skips XDG autostart. The tray needs
a StatusNotifier host. Choose **PowerChord'u Göster** to open the window.

```ini
# Hyprland
exec-once = powerchord session-agent
exec-once = powerchord-gui --minimized
```

```ini
# Sway
exec powerchord session-agent
exec powerchord-gui --minimized
```

## Inside the app

| [Özet · Overview](docs/media/overview.png) | [Performans & Fan · Cooling](docs/media/cooling.png) |
| --- | --- |
| ![CPU and GPU usage and temperature history](docs/media/overview.png) | ![Paired fan dials and GPU power slider](docs/media/cooling.png) |
| Track temperatures over the last minute and compare fan speeds. | Choose automatic, full speed, a minimum fan speed or separate temperature curves. |
| **[Pil & GPU · Battery](docs/media/battery.png)** | **[Klavye & Cihaz · Keyboard](docs/media/keyboard.png)** |
| ![Battery protection and GPU activity](docs/media/battery.png) | ![Four independent keyboard lighting zones](docs/media/keyboard.png) |
| Check what keeps the discrete GPU awake and set an 80% charge limit on supported devices. | Adjust four lighting zones, backlight timeout and the desktop theme. |

## Profile defaults

| Desktop | CLI mode | GPU target | Panel |
| --- | --- | --- | ---: |
| Düşük | `low` | Sleep (D3cold) | 60 Hz |
| Orta | `medium` | Cool pacing (~62% max clock, ~75 °C) | 165 Hz |
| Verimli Yüksek | `max-llm` | Efficient cap (~80% max clock, ≤86 °C) | 165 Hz |
| Unleashed | `max` | Uncapped (firmware ceiling) | 165 Hz |

On GPUs that support writable power limits, you can set an explicit wattage with `powerchord tgp <W>` (and `default` to clear). On locked mobile VBIOS GPUs, PowerChord shows the active firmware ceiling alongside live wattage and applies the proportional clock/thermal pacing above automatically — never waking a sleeping GPU, and resetting on shutdown. In **Pil & GPU**, you can pick which profile activates automatically for **Gaming** and **Local LLM** workloads. On Acer Nitro v4 laptops, the physical mode key cycles **Orta → Verimli Yüksek → Unleashed** with synced EC LED colors (`yellow → red → purple`). A panel without the requested rate keeps its current mode. In **Manuel**, the slider sets a floor so the fan can still accelerate as temperatures rise.

## Going further

- [Release notes, changed behavior and how to go back](docs/RELEASE_NOTES.md)
- [Hardware compatibility and release evidence](docs/COMPATIBILITY.md) · [Release acceptance checklist](docs/RELEASE_CHECKLIST.md)
- [Engineering handoff and device-specific power and display requirements](docs/HANDOFF.md)
- [Run a simulated workload, inspect real telemetry or troubleshoot the connection](docs/GUIDE.md)
- [Explore the Rust daemon, Unix socket and Tauri/Svelte frontend](docs/ARCHITECTURE.md)
- [Run tests and contribute hardware reports](CONTRIBUTING.md) · [Report a security concern](SECURITY.md)

The [Rust workspace](Cargo.toml) is licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE). The [Acer WMI driver](drivers/powerchord-acer-wmi/powerchord_acer_wmi.c) carries its own [GPL-2.0-or-later license](drivers/powerchord-acer-wmi/LICENSE) and upstream credits.
