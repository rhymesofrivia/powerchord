# Checks that need the Acer

Phases 6 to 9 were written without access to an Acer. This list is what only its owner can establish. Record results in the [evidence table](COMPATIBILITY.md#evidence-record).

Stay at the machine, keep a second terminal open, and stop at the first unexpected result. This returns the fans to the firmware at any time:

```sh
sudo powerchordd --restore-firmware-fans
```

## 1. Reading only

- [ ] `powerchord diagnostics` shows the CPU temperature, both fans and the right source for each. Compare with `sensors`.
- [ ] The daemon with `--read-only` keeps a sleeping GPU asleep: `cat /sys/bus/pci/devices/*/power/runtime_status`.

## 2. Driver

Review `drivers/powerchord-acer-wmi/powerchord_acer_wmi.c` first. The changes concern saved fan speeds, unloading and two error paths.

- [ ] `sudo ./scripts/install-acer-driver.sh` builds and loads it. `--rollback` brings back the previous module.
- [ ] Set the fans to 60%, then plug and unplug AC with the daemon stopped. The fans must not return to a fixed speed.
- [ ] Unloading the module returns the fans to automatic.

## 3. Fans

- [ ] `powerchord fan custom` follows the curve under load. `powerchord status` agrees with what you hear.
- [ ] With a sleeping GPU, the CPU fan follows the curve and the GPU fan stays with the firmware (`"N,0"` in `fan_speed`). **This per-fan combination is taken from the driver source and has never been tried.**
- [ ] `systemctl stop powerchordd` returns both fans to automatic.
- [ ] `systemctl kill -s KILL powerchordd` does too, before the service restarts.
- [ ] Custom mode survives suspend and an AC change.
- [ ] The turbo key gives full speed, and the daemon leaves it alone until you clear it or choose a mode. It also survives plugging and unplugging AC.

## 4. GPU

- [ ] `powerchord tgp 100` either reads back 100 W or reports that the firmware refuses it. Earlier versions capped clocks instead. If the firmware refuses, the slider disappears.
- [ ] `powerchord tgp default` restores the original limit.
- [ ] `systemctl restart powerchordd` while a limit is set and the GPU sleeps: the original limit returns when the GPU wakes.
- [ ] After closing everything that uses it, the GPU reaches D3cold within a few minutes while the daemon runs.

## 5. Desktop and service

- [ ] Profile switches change the panel between 60 and 165 Hz and leave an external monitor alone.
- [ ] The KDE power menu switches profiles. SSH and a switched-away user cannot.
- [ ] The service runs without permission errors: `journalctl -u powerchordd`.

## 6. Decisions for the maintainers

- [ ] **License texts.** The workspace declares MIT or Apache-2.0 and the driver GPL-2.0-or-later, but the repository contains no license files.
- [ ] **Missing driver after a kernel update.** The DKMS package blacklists `acer_wmi`, so a failed build leaves no Acer driver at all. Replacing that line in `powerchord-acer.conf` could load the stock driver instead. This is untested, including early boot:
  `install acer_wmi /usr/bin/modprobe --ignore-install powerchord_acer_wmi || /usr/bin/modprobe --ignore-install acer_wmi`
- [ ] **Turbo key.** From the driver source, its own turbo switch is enabled only for the PH315-53. Does the firmware handle the key on Predator v4 and Nitro v4 models, and can that state be read? Should `acer_predator_state_restore` bring back a saved `100,100` after an AC change?
- [ ] **Interface.** Some labels still assume the reference laptop: the 45 to 140 W slider, the 60 and 165 Hz buttons, the watts on the profile cards, "%80" for firmware-defined limits, and 0 where a value is unknown. The data for each is in the snapshot. The design was left unchanged.
