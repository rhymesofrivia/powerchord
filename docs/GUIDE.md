# Running PowerChord

[English](../README.md) · [Türkçe](../README.tr.md) · [Architecture](ARCHITECTURE.md)

Build the workspace first. Run the examples from the repository root as your desktop user. Each example uses a private directory so the daemon cannot replace an existing PowerChord socket.

## Choose a connection

| Goal | Run | What changes |
| --- | --- | --- |
| Use the installed GUI | Launch PowerChord with its real daemon running | The GUI retries automatically when the daemon is offline. |
| Connect the GUI and CLI to one simulator | Start the mock daemon below | Both clients share its state and temporary TOML file. |
| Inspect physical sensors | Use the read-only CLI example below | The daemon reads Linux telemetry with hardware writes disabled. |

### Try a local model workload

In a fresh Bash shell, build the developer GUI and start a private mock daemon. Its socket and preferences stay in the temporary directory. If startup fails, inspect the log before continuing.

```bash
cargo build --locked -p powerchord-gui --features dev-mock
demo=$(mktemp -d)
export POWERCHORD_SOCKET="$demo/demo.sock"
./target/debug/powerchordd --mock --no-dbus --config "$demo/demo.toml" >"$demo/log" 2>&1 &
demo_pid=$!
sleep 1
./target/debug/powerchord status || cat "$demo/log"
```

In the same shell, launch the app and switch profiles. **Yüksek** should become active. Watch the fan gauges in **Performans & Fan** as the simulated load changes.

```bash
XDG_CONFIG_HOME="$demo/config" XDG_DATA_HOME="$demo/data" XDG_CACHE_HOME="$demo/cache" \
  ./target/debug/powerchord-gui --dev-mock &
./target/debug/powerchord mode high
./target/debug/powerchord sim workload llm
./target/debug/powerchord status --json
```

Use `sim workload idle` to cool down, `sim hdmi on` to simulate an external monitor, or `sim ac off` to simulate unplugging. The CLI accepts `fan auto`, `fan max` and `fan custom`. The GUI implements **Manuel** by adjusting the lower bound of a custom curve.

`powerchord` CLI output checks `LC_ALL`, `LC_MESSAGES` and `LANGUAGE`, then the saved GUI language (`tray-locale`), then `LANG` (defaulting to Turkish). Use `powerchord mode high` or `powerchord mode unleashed`. The older commands `mode max-llm` and `mode max` still work, and `status --json` retains the same profile IDs.

The desktop launcher reopens the existing PowerChord window if the app is already running in that session. The tray checks the daemon's active profile and disables profile changes while disconnected or read-only.

Quit the GUI from the tray with **Çıkış**. Stop the test daemon in the original shell.

```bash
kill -INT "$demo_pid"
wait "$demo_pid"
unset POWERCHORD_SOCKET
```

The temporary directory retains the test configuration and log for inspection.

### Read Linux telemetry

For a first hardware check, use only the CLI. The GUI and session agent can independently synchronize the internal display refresh rate when connected to a real backend. This example keeps them out of the session.

```bash
(
  probe=$(mktemp -d) || exit 1
  export POWERCHORD_SOCKET="$probe/probe.sock"
  ./target/debug/powerchordd --backend linux --read-only --no-dbus --config "$probe/config.toml" &
  pid=$!
  trap 'kill -INT "$pid" 2>/dev/null; wait "$pid"' EXIT
  sleep 1
  ./target/debug/powerchord status
)
```

To list every temperature and fan sensor with its source and validity, no daemon is needed:

```bash
./target/debug/powerchord diagnostics         # --json for a report to attach
```

It writes nothing and does not wake a sleeping GPU. Unknown device names, paths and labels are redacted.

Inspect the model and available sensors before drawing conclusions about support. A suspended NVIDIA GPU may show **Uykuda**. The daemon avoids waking it for NVML readings. A monitor wired directly to the GPU may keep it active.

## Hardware integration

- CPU settings depend on the kernel's exposed power interfaces. The NVIDIA driver, NVML and laptop firmware determine which GPU limits can be applied. `powerchord tgp 80` requests a limit, `tgp default` returns to the original one, and `status` tells whether it is applied, deferred or refused.
- Display detection uses the desktop session's available tool, such as `kscreen-doctor`, `hyprctl`, `swaymsg` or `xrandr`. Preview detection with `./target/debug/powerchord display status`.
- Independent fans and four-zone lighting need compatible Acer interfaces. The [driver installer](../scripts/install-acer-driver.sh) builds the module first, then replaces `damx-daemon.service` and the loaded module, and blacklists `acer_wmi` and `linuwu_sense` last. A failure restores the previous state, and `--rollback` does so later. It refuses to run on other brands. See the [driver and fan release checks](RELEASE_CHECKLIST.md#fan-control-driver-and-telemetry).
- The [systemd template](../packaging/systemd/powerchordd.service) expects a daemon in `/usr/bin` and conflicts with other power managers. A privileged Linux daemon applies the active profile at startup. Review [local access](../SECURITY.md) before deployment.
- Without systemd, install with `sudo ./scripts/install.sh --prebuilt --no-init` and start `/usr/bin/powerchordd --backend linux` as root from your init system. Run `powerchordd --restore-firmware-fans` whenever it stops. Without elogind, add users who may change settings to a `powerchord` group.
- For a package, `./scripts/install.sh --prebuilt --destdir DIR` only copies files. `POWERCHORD_BIN_SOURCE`, `POWERCHORD_UNIT_DIR` and `POWERCHORD_DBUS_DIR` override the locations.

## Configuration and troubleshooting

| Symptom | Check |
| --- | --- |
| The GUI is offline or its readings are stale | Check the real daemon and any `POWERCHORD_SOCKET` override. Run `powerchord status` from the same shell to inspect the connection. |
| CLI and GUI disagree in a development simulation | Start both clients with the same private socket and launch the opt-in GUI as above. |
| Controls are disabled | Check the daemon's read-only flag and reported device capabilities. |
| A change is refused | Settings need an active local session. Over SSH use `sudo`. See [local access](../SECURITY.md). |
| Settings are not saved | `powerchord status` names the reason. The system configuration must belong to root and be writable only by root: `sudo chown root:root /etc/powerchord/config.toml && sudo chmod 644 /etc/powerchord/config.toml`, then restart the service. |
| A setting has no effect | `powerchord status --json` lists each control under `controls` with its status and reason. |
| The fans ignore the curve | `sensors.fan_control` in the same output names the reason, for example a missing temperature. The firmware is in control until it returns. |
| Status says "Fan denetimi zamanında çalışamadı" | The fan control could not run for 4 s, usually because a GPU driver call hung. The firmware has the fans until readings are good for five seconds. The journal says `fan policy is stuck`. |
| The fans stay at a fixed speed | `sudo powerchordd --restore-firmware-fans` returns them to the firmware. |
| The refresh rate does not change | `powerchord display status` lists the available rates and why a switch was refused. |
| A `config.toml.bak-1` appeared | The file held something this version could not keep. The original is in the backup. |
| GUI shows an old build | Rebuild the frontend, then rebuild the Rust workspace. Exit via the tray before reopening. |
| Settings differ between sessions | User config defaults to `~/.config/powerchord/config.toml` under the XDG config directory. Root uses `/etc/powerchord/config.toml`. The daemon accepts `--config`. Grafit and Tutulma share a backend theme and store the finish locally. |

With no override, clients try the system socket at `/run/powerchord/powerchord.sock` if present, then the user path under `$XDG_RUNTIME_DIR` when the system socket is absent. See [socket resolution](../crates/powerchord-ipc/src/lib.rs) for the fallback path.
