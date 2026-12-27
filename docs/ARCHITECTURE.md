# PowerChord Architecture

PowerChord is a modular Linux laptop power, thermal, fan, and hybrid dGPU control suite built with a **Pluggable Hardware Abstraction Layer (HAL)**. While initially tuned and validated against the **Acer Nitro 16 AN16-41** (AMD Ryzen 7 7840HS + Radeon 780M iGPU + NVIDIA GeForce RTX 4060 Laptop 140W dGPU on CachyOS Kernel 7.4 / KDE Plasma Wayland), the architecture separates hardware-specific logic from policy, IPC, and UI so it can scale across distros, compositors, and laptop vendors (ASUS, Lenovo, MSI, generic laptops).

## Layer Diagram

```text
powerchord-gui (Tauri 2, Svelte 5)   powerchord (CLI)   desktop power menu
          |                               |                    |
          +---- NDJSON, Unix socket ------+                    | D-Bus, both PowerProfiles names
                          |                                    |
                          v                                    v
powerchordd   auth.rs      who may change something, asked per request
              server.rs    bounded request handling and reduced snapshots
              dbus_bridge.rs, holds.rs   PowerProfiles including HoldProfile
              one tick per second
                          |  HardwareBackend trait
                          v
powerchord-core
  linux.rs, linux/power.rs      live backend and automation
  sensors.rs, cooling.rs        sensor validity and the fan state machine
  gpu.rs, gpu_power.rs, nvml.rs GPU discovery and power limits
  cpu.rs, platform.rs, battery.rs, control.rs
  display/                      session side: detect, plan, switch, verify, undo
  acer.rs                       VendorExtension for Acer interfaces
  config_store.rs               tolerant loading, backups, atomic saves
  mock.rs                       simulator
```

## Key Design Decisions

### 1. Requested, applied and observed are different things
A saved profile is a request. `snapshot.controls` reports for every control (`control_id` in `control.rs`) the device, unit, range or choices, and separately the *requested*, *selected*, *applied* and *observed* value, a status and a reason.

| Status | Meaning |
| --- | --- |
| `applied` | Confirmed by reading it back |
| `partial` | In force on some parts of the device; the others do not offer the choice |
| `unverified` | Accepted, but the hardware cannot tell what is in force |
| `mismatch` | Accepted, but the hardware reports something else |
| `deferred` | Waits, for example until a sleeping GPU wakes on its own |
| `rejected` | Outside the current limits; nothing was written |
| `firmware-default` | No request in force |
| `unsupported`, `failed`, `observed-only`, `read-only` | As named |

A range that cannot be read leaves the firmware in control. Requests are validated again at startup and on profile switches, AC changes, resume and hotplug. A target that does not fit is kept as a preference and reported, never clamped silently.

`DeviceCapabilities` tells clients which controls exist. `has_dgpu_tgp_control` becomes true only after a write that read back correctly.

### 2. Hysteresis Fan Curve Engine (`FanCurve`)
Pure Rust module that normalizes control points `(temp_c, speed_pct)`, performs linear interpolation between adjacent points, and applies configurable cooling hysteresis (default `3°C`). Rising temperatures respond immediately; falling temperatures only step down once they drop by at least `hysteresis_c` below the tracked effective temperature, preventing rapid fan hunting. Every curve commands at least 30% at 75 °C, rising to 90% at 95 °C, whatever its points say.

### 3. Chord Profiles (`Low`, `Medium`, `Max`, `MaxLlm`)
- **`low`**: `power` EPP, boost off, `low-power` platform profile, dGPU `Sleep` (`0W D3cold`), `60 Hz`, deep power saving on.
- **`medium`**: `balance_power` EPP, boost on, `balanced` platform profile, dGPU `OnDemand`, `165 Hz`.
- **`max`**: `performance` EPP, boost on, `performance` platform profile, dGPU `Active`, `165 Hz`, LCD overdrive on.
- **`max-llm`**: `balance_power` EPP, boost off (avoids heating the shared heatpipe during GPU-bound inference), `balanced` platform profile, dGPU `Active`, `165 Hz`, quiet sustainable custom fan curve.

The watt values stored in the built-in profiles (45, 70, 90 and 140 W) belong to the reference laptop. They are never written to a GPU. Only a value the user chose (`dgpu_tgp_user_set`) is applied, and only within the range the device reports at that moment. The refresh rates are targets for the internal panel, see section 7.

### 4. Socket and D-Bus
- Newline-delimited JSON over a Unix socket. `POWERCHORD_SOCKET` overrides the path. The root daemon uses `/run/powerchord/powerchord.sock`, a user daemon `$XDG_RUNTIME_DIR/powerchord.sock` or `/tmp/powerchord-$UID.sock`. Clients try the system socket first.
- The socket is bound before the backend is created, so a second daemon stops before it touches hardware. Clients refuse a server that runs neither as root nor as themselves.
- `auth.rs` classifies every request. A new `IpcRequest` does not compile until it is classified. The policy is in [SECURITY.md](../SECURITY.md).
- Added fields are optional, so older clients and daemons can still talk to each other.
- `dbus_bridge.rs` serves `org.freedesktop.UPower.PowerProfiles` and `net.hadess.PowerProfiles` from shared state: `power-saver` is `low`, `balanced` is `medium`, `performance` is `max` or `max-llm`. `HoldProfile` overrides the profile temporarily and pauses automation. The user's own choice stays the saved one. The bridge starts in the background, so the names can appear shortly after the socket. If another service owns them, the daemon continues without the bridge.
- The GUI needs a live daemon. It retains the last readings as stale while reconnecting and disables device controls. Only a developer build launched with `--dev-mock` accepts a mock daemon. The tray owns the desktop D-Bus name and runs the display session. It starts a separate Tauri process to show the window. Closing the window exits that process and releases its WebKit resources.

### 5. Sensors and cooling
- Channels are matched by driver, device path and label, never by `hwmonN` or `cardN`. Fans without a documented CPU or GPU meaning stay unassigned. ACPI zones do not stand in for a CPU sensor.
- A sample is `valid`, `missing`, `stale`, `invalid` or `suspended`. Zero RPM is a valid speed. Zero degrees is not a valid temperature. The plain fields such as `cpu_temp_c` predate this and are 0 when unknown; `telemetry.sensors` has the status, age and source.
- `cooling.rs` commands a custom curve only from valid samples. If a needed temperature disappears, both fans return to the firmware in the same tick. The curve resumes after five good ticks. A profile switch evaluates the new curve at once from fresh readings and never repeats an old speed. A GPU that is asleep leaves only its own fan to the firmware.
- The laptop's GPU fan follows the only discrete GPU that the kernel does not mark as removable, whichever GPU is selected for power limits. With none or several, the firmware keeps that fan and the CPU curve continues.
- An idle GPU is asked for telemetry every 15 to 60 s, because each query delays its suspend. This includes its hwmon sensors and applies to every GPU separately. An unreadable runtime status means it is not touched. Only a reading taken in the same tick controls a fan. Older ones are for display and become `stale` after two seconds. While a custom curve is active and fans can be written, the GPU is read every tick.
- Fan writes are read back, retried when they fail and repeated after resume and AC changes. The daemon returns the fans to the firmware when it stops. `ExecStopPost=` runs `powerchordd --restore-firmware-fans` for the cases where it could not, such as SIGKILL.
- A custom speed expires 4 s after the last completed evaluation. `fan_guard.rs` then returns the fans to the firmware from its own thread, which never calls a GPU driver, so a blocked driver cannot freeze a low speed. It shares one lock with the policy. Full speed is left alone.
- A refused speed withdraws custom fan control from the capabilities, even if the return to the firmware worked. It is offered again after an accepted speed, resume, an AC change or a newly found driver.
- The control loop reports each completed tick to systemd. After 30 s without one the daemon is killed, which returns the fans. Nothing slow may run under the backend lock: `iw` runs on its own thread with a deadline.
- After `shutdown()` the backend refuses every change. A new setter on `HardwareBackend` starts with `ensure_running()`.

### 6. Power
- GPUs are identified by PCI address, vendor, device and subsystem, and re-checked before each driver access. `power/runtime_status` is read first. A suspended GPU is never queried.
- Limits come from NVML or amdgpu `power1_cap` and are read again for every write. The original limit is restored on shutdown if PowerChord changed it. If the GPU sleeps then, or the daemon is killed, a record in `/run/powerchord/gpu-power-limits.json` lets the next start restore it once the GPU wakes. The record counts only for the same board, by NVML UUID or amdgpu `unique_id`, and only while the limit is recognizably PowerChord's: the value it set, or the nearest bound after the allowed range shrank. When in doubt nothing is written. A removable GPU without such an ID loses its record on unplug and restart. A working GPU stays selected when another one appears.
- PowerChord sets no GPU clocks. A clock cap cannot guarantee watts and an existing lock cannot be read. `powerchord gpu-reset-clocks` clears a lock left by older versions.
- RAPL package domains are shown, not written. EPP, boost and platform profiles do not establish a CPU watt range.
- Battery capacity is measured, dual batteries are combined, and missing AC data is not treated as unplugged. A percentage threshold, a firmware-defined limit (Lenovo conservation, `Long_Life`) and stopped charging (`inhibit-charge`) are different things. Only exactly 80 or 100% counts as `applied`, and `observations` lists each battery.

### 7. Displays
- Runs in the user session, in the GUI or `powerchord session-agent`. A lock keeps the two from competing. Adapters: KDE (`kscreen-doctor`), Hyprland (`hyprctl`), Sway (`swaymsg`) and X11 (`xrandr`). GNOME has none yet.
- Only the internal panel changes, only at its current resolution, and only to an advertised mode whose nominal rate matches: 59.94 satisfies 60. `[display] allow_nearest_rate = true` permits other rates and `external_connectors` opts in further outputs.
- After a switch the mode, interlacing and variable refresh are read back. If anything else changed, all disturbed outputs are put back. Without a match the current mode stays.
- `active_refresh_hz` is the *requested* rate, kept for older clients. `telemetry.display` has what the session observed.
- A rate the user sets by hand stays until the requested rate or the set of active outputs changes. On Hyprland a switch is refused, with a reason, when a VRR, HDR or ICC rule might apply.

### 8. Acer interfaces
`acer.rs` implements `VendorExtension` for `nitro_sense`, `predator_sense`, `four_zoned_kb` and the mainline battery limit.
- `fan_speed` holds `"cpu,gpu"`. 0 returns that fan to the firmware, `"100,100"` is full speed.
- Full speed set outside PowerChord, such as with the turbo key, is left alone by automation, profile holds, AC changes and resume. If a platform profile or AC change makes the driver lower it, it is put back. It ends with the key, or when the user chooses a profile, fan mode or curve. If PowerChord is already commanding full speed, the two cannot be told apart.
- The driver in `drivers/powerchord-acer-wmi/` restored saved manual speeds on AC changes, with nothing watching the temperature. The version here does not, and returns the fans to the firmware when it is unloaded. It has been compiled, not loaded.

### 9. Automation and configuration
- AC and workload changes switch the profile with 2 ticks to enter and 8 to leave, and respect a manual choice. An idle `ollama serve` does not count as a workload. Workloads are followed during a hold and count once it ends. One whose rule is off never displaces one whose rule is on.
- Only the profile the user chose is saved. Automatic switches and holds are temporary. The battery rule also applies at startup. Turning a rule off ends its effect at the next tick.
- A single bad value in `config.toml` falls back to its default and the rest is kept. Before anything is lost, the original is preserved as `config.toml.bak-N`. Saves are atomic.
