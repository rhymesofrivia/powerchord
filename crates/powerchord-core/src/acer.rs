use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::backend::CoreError;
use crate::battery::{ChargeLimit, ChargeLimitInfo};
use crate::config::{KeyboardConfig, PowerChordConfig, RgbEffect, UsbOffCharging};
use crate::control::{control_id, is_writable_attr, sysfs_write};
use crate::device::DeviceCapabilities;
use crate::fan::FanCommand;
use crate::sensors::{SensorClass, SensorQuantity, VendorHwmonMap};

/// Pluggable vendor-specific extension layered on top of `LinuxStandardBackend`.
///
/// Allows vendor plugins (Acer Nitro/Predator, ASUS, Lenovo, MSI) to expose
/// fan curves, battery limits, keyboard RGB, and firmware toggles uniformly.
pub trait VendorExtension: Send {
    fn name(&self) -> &'static str;
    fn augment_capabilities(&self, caps: &mut DeviceCapabilities);
    /// Which kind of charge limit this provider drives and its current hardware state.
    fn charge_limit_info(&self) -> Option<ChargeLimitInfo> {
        None
    }
    /// Copies hardware state into a configuration that was never saved by the user.
    fn sync_initial_config(&self, config: &mut PowerChordConfig);

    fn set_battery_charge_limit_80(
        &mut self,
        enabled: bool,
        read_only: bool,
    ) -> Result<(), CoreError>;

    // Battery-only implementations leave cooling to firmware. Controls a provider does not have
    // are refused, so a request can never appear to succeed.
    /// Whether a writable fan interface with a known protocol was found.
    fn has_fan_control(&self) -> bool {
        false
    }
    /// The setting currently reported by the driver. `None` if it cannot be read or understood,
    /// for example because the driver was unloaded.
    fn read_fan_command(&self) -> Option<FanCommand> {
        None
    }
    /// Applies `command` and confirms it by readback. Does nothing if it is already in effect.
    /// After an error the fan state is unknown and the next call must write again.
    fn apply_fan_command(&mut self, _: FanCommand, _: bool) -> Result<(), CoreError> {
        Ok(())
    }
    /// Forces the next `apply_fan_command` to write even if the readback already matches.
    fn invalidate_fan_state(&mut self) {}
    fn set_usb_off_charging(&mut self, _: UsbOffCharging, _: bool) -> Result<(), CoreError> {
        Err(unsupported())
    }
    fn set_lcd_overdrive(&mut self, _: bool, _: bool) -> Result<(), CoreError> {
        Err(unsupported())
    }
    fn set_boot_sound(&mut self, _: bool, _: bool) -> Result<(), CoreError> {
        Err(unsupported())
    }
    fn set_keyboard(&mut self, _: &KeyboardConfig, _: bool) -> Result<(), CoreError> {
        Err(unsupported_keyboard())
    }
    /// Whether the last accepted write of a control (see `control_id`) could not be confirmed.
    fn is_unverified(&self, _control: &str) -> bool {
        false
    }
}

pub(crate) fn unsupported() -> CoreError {
    CoreError::InvalidParameter("bu cihaz bu denetimi desteklemiyor".to_string())
}

pub(crate) fn unsupported_keyboard() -> CoreError {
    CoreError::Unsupported("bu cihaz klavye RGB denetimini desteklemiyor".into())
}

/// Charge limiting through standard kernel interfaces, for machines without a vendor provider.
pub struct GenericLaptopExtension {
    limit: ChargeLimit,
}

impl GenericLaptopExtension {
    pub fn probe(root: &Path) -> Option<Self> {
        ChargeLimit::probe(root).map(|limit| Self { limit })
    }
}

impl VendorExtension for GenericLaptopExtension {
    fn name(&self) -> &'static str {
        "GenericLaptopExtension"
    }

    fn augment_capabilities(&self, caps: &mut DeviceCapabilities) {
        caps.has_battery_charge_limit = true;
    }

    fn charge_limit_info(&self) -> Option<ChargeLimitInfo> {
        Some(self.limit.info())
    }

    fn sync_initial_config(&self, config: &mut PowerChordConfig) {
        if let Some(enabled) = self.limit.info().enabled {
            config.battery_charge_limit_80 = enabled;
        }
    }

    fn set_battery_charge_limit_80(
        &mut self,
        enabled: bool,
        read_only: bool,
    ) -> Result<(), CoreError> {
        if read_only {
            return Ok(());
        }
        self.limit.set(enabled).map_err(CoreError::InvalidParameter)
    }
}

/// Channel meaning of the `acer` hwmon device, as defined by acer-wmi (mainline and the bundled
/// driver share the tables): temp1 CPU, temp2 GPU, temp3 external, fan1 CPU, fan2 GPU.
pub const HWMON_MAP: VendorHwmonMap = VendorHwmonMap {
    driver: "acer",
    class: |quantity, index| match (quantity, index) {
        (SensorQuantity::Temperature, 1) => Some(SensorClass::CpuPackage),
        (SensorQuantity::Temperature, 2) => Some(SensorClass::Gpu),
        (SensorQuantity::Temperature, 3) => Some(SensorClass::Board),
        (SensorQuantity::FanSpeed, 1) => Some(SensorClass::CpuFan),
        (SensorQuantity::FanSpeed, 2) => Some(SensorClass::GpuFan),
        _ => None,
    },
};

/// Acer Nitro / Predator WMI vendor extension speaking the `powerchord_acer_wmi` sysfs protocol.
pub struct AcerNitroExtension {
    sense_dir: Option<PathBuf>,
    rgb_dir: Option<PathBuf>,
    battery_limit: Option<ChargeLimit>,
    /// `fan_speed`, if it existed and spoke the `"cpu,gpu"` protocol when probed.
    fan_path: Option<PathBuf>,
    /// Last `(cpu_pct, gpu_pct)` written to `fan_speed` and confirmed by readback, to avoid
    /// redundant WMI/EC calls. `None` when the hardware state is unknown.
    last_fan_pair: Option<(u8, u8)>,
    /// Inode of the attribute that was written. It changes when the driver is reloaded, which
    /// resets what the driver reports but not necessarily the hardware.
    fan_inode: Option<u64>,
    /// Replaced by tests to simulate a driver that ignores a write.
    write_fan: fn(&Path, &str) -> std::io::Result<()>,
    /// Controls whose last write the driver accepted without telling what is in force.
    unverified: BTreeSet<&'static str>,
}

impl AcerNitroExtension {
    /// Probes `<sysfs_root>` for `nitro_sense`, `predator_sense`, `four_zoned_kb`,
    /// or mainline Acer battery charge limit fallbacks.
    pub fn probe(sysfs_root: &Path) -> Option<Self> {
        let acer_platform = sysfs_root.join("devices/platform/acer-wmi");
        let nitro = acer_platform.join("nitro_sense");
        let predator = acer_platform.join("predator_sense");

        let sense_dir = if nitro.is_dir() {
            Some(nitro)
        } else if predator.is_dir() {
            Some(predator)
        } else {
            None
        };

        let rgb_candidate = acer_platform.join("four_zoned_kb");
        let rgb_dir = rgb_candidate.is_dir().then_some(rgb_candidate);

        let health_mode = sense_dir
            .as_ref()
            .and_then(|d| ChargeLimit::vendor_switch(d.join("battery_limiter")))
            .or_else(|| find_acer_wmi_battery_health_mode(sysfs_root));

        if sense_dir.is_none() && rgb_dir.is_none() && health_mode.is_none() {
            return None;
        }
        let battery_limit = health_mode.or_else(|| ChargeLimit::probe(sysfs_root));

        let fan_path = sense_dir
            .as_ref()
            .map(|dir| dir.join("fan_speed"))
            .filter(|path| match fs::read_to_string(path) {
                Ok(text) => parse_fan_pair(&text).is_some(),
                // Present but momentarily unreadable: keep it, so that fans can be restored.
                Err(err) => err.kind() != std::io::ErrorKind::NotFound,
            });

        Some(Self {
            sense_dir,
            rgb_dir,
            battery_limit,
            fan_path,
            last_fan_pair: None,
            fan_inode: None,
            write_fan: |path, value| fs::write(path, value),
            unverified: BTreeSet::new(),
        })
    }

    fn sense_file(&self, name: &str) -> Option<PathBuf> {
        let path = self.sense_dir.as_ref()?.join(name);
        path.exists().then_some(path)
    }

    /// Writes one attribute and checks what the driver reports afterwards. The driver shows `-1`
    /// for firmware answers it does not recognise; those are accepted but noted as unverified.
    fn write_toggle(
        &mut self,
        control: &'static str,
        name: &str,
        value: &str,
        read_only: bool,
    ) -> Result<(), CoreError> {
        let path = self
            .sense_file(name)
            .filter(|p| is_writable_attr(p))
            .ok_or_else(unsupported)?;
        if read_only {
            return Ok(());
        }
        sysfs_write(&path, value)?;
        let seen = read_trimmed(&path).filter(|seen| !seen.is_empty() && seen != "-1");
        match seen {
            Some(seen) if seen != value => {
                return Err(CoreError::InvalidParameter(format!(
                    "{name}: istenen {value}, geri okunan {seen}"
                )))
            }
            Some(_) => self.unverified.remove(control),
            None => self.unverified.insert(control),
        };
        Ok(())
    }

    fn rgb_file(&self, name: &str) -> Option<PathBuf> {
        let path = self.rgb_dir.as_ref()?.join(name);
        (path.is_file() && is_writable_attr(&path)).then_some(path)
    }

    fn keyboard_timeout_file(&self) -> Option<PathBuf> {
        self.sense_file("backlight_timeout")
            .filter(|path| path.is_file() && is_writable_attr(path))
    }

    fn write_fan_pair(&mut self, pair: (u8, u8)) -> Result<(), CoreError> {
        // The interface can disappear with the driver. That is an error rather than success: the
        // driver does not reset the fans when it is unloaded.
        let Some(path) = &self.fan_path else {
            return Ok(());
        };
        let read_back = || -> std::io::Result<Option<(u8, u8)>> {
            fs::read_to_string(path).map(|text| parse_fan_pair(&text))
        };
        let confirmed = self.last_fan_pair.take();
        let inode = fs::metadata(path)?.ino();
        let reloaded = self.fan_inode.replace(inode) != Some(inode);
        let current = read_back();
        if confirmed == Some(pair) && !reloaded && matches!(current, Ok(Some(p)) if p == pair) {
            self.last_fan_pair = confirmed;
            return Ok(());
        }
        // Another driver may have taken over the path. An I/O error alone must not prevent a
        // return to automatic control.
        if matches!(current, Ok(None)) {
            return Err(CoreError::InvalidParameter(
                "fan_speed bilinmeyen bir biçimde, yazılmadı".to_string(),
            ));
        }
        (self.write_fan)(path, &format!("{},{}", pair.0, pair.1))?;
        let actual = read_back()?;
        if actual != Some(pair) {
            return Err(CoreError::InvalidParameter(format!(
                "fan_speed geri okuması uyuşmuyor (istenen {pair:?}, okunan {actual:?})"
            )));
        }
        self.last_fan_pair = Some(pair);
        Ok(())
    }
}

impl VendorExtension for AcerNitroExtension {
    fn name(&self) -> &'static str {
        "AcerNitroExtension"
    }

    fn augment_capabilities(&self, caps: &mut DeviceCapabilities) {
        let has_fans = self.read_fan_command().is_some();
        caps.has_independent_fans |= has_fans;
        caps.has_custom_fan_curve |= has_fans;
        if let Some(ref dir) = self.sense_dir {
            if is_writable_attr(&dir.join("usb_charging")) {
                caps.has_usb_off_charging = true;
            }
            if is_writable_attr(&dir.join("lcd_override")) {
                caps.has_lcd_overdrive = true;
            }
            if is_writable_attr(&dir.join("boot_animation_sound")) {
                caps.has_boot_sound = true;
            }
        }
        if self.battery_limit.is_some() {
            caps.has_battery_charge_limit = true;
        }
        if self.rgb_file("per_zone_mode").is_some() {
            caps.has_four_zone_rgb = true;
        }
        caps.has_keyboard_effects = Some(self.rgb_file("four_zone_mode").is_some());
        caps.has_keyboard_timeout = Some(self.keyboard_timeout_file().is_some());
    }

    fn charge_limit_info(&self) -> Option<ChargeLimitInfo> {
        self.battery_limit.as_ref().map(ChargeLimit::info)
    }

    fn sync_initial_config(&self, config: &mut PowerChordConfig) {
        if let Some(enabled) = self.charge_limit_info().and_then(|i| i.enabled) {
            config.battery_charge_limit_80 = enabled;
        }

        if let Some(p) = self.sense_file("usb_charging") {
            if let Some(val) = read_trimmed(&p) {
                config.usb_off_charging = match val.as_str() {
                    "10" => UsbOffCharging::Limit10,
                    "20" => UsbOffCharging::Limit20,
                    "30" => UsbOffCharging::Limit30,
                    _ => UsbOffCharging::Off,
                };
            }
        }

        if let Some(p) = self.sense_file("lcd_override") {
            if let Some(val) = read_trimmed(&p) {
                config.lcd_overdrive = val == "1";
            }
        }

        if let Some(p) = self.sense_file("boot_animation_sound") {
            if let Some(val) = read_trimmed(&p) {
                config.boot_sound = val == "1";
            }
        }

        match self
            .sense_file("backlight_timeout")
            .and_then(|p| read_trimmed(&p))
            .as_deref()
        {
            Some("1") => config.keyboard.timeout_30s = true,
            Some("0") => config.keyboard.timeout_30s = false,
            _ => {}
        }
    }

    fn has_fan_control(&self) -> bool {
        self.fan_path.is_some()
    }

    fn read_fan_command(&self) -> Option<FanCommand> {
        let (cpu, gpu) = parse_fan_pair(&fs::read_to_string(self.fan_path.as_ref()?).ok()?)?;
        let duty = |raw: u8| (raw > 0).then_some(raw);
        Some(FanCommand {
            cpu: duty(cpu),
            gpu: duty(gpu),
        })
    }

    fn apply_fan_command(
        &mut self,
        command: FanCommand,
        read_only: bool,
    ) -> Result<(), CoreError> {
        if read_only {
            return Ok(());
        }
        // The driver takes 0 as "firmware controls this fan", also for a single fan, so an
        // explicit 0 % becomes the lowest manual duty.
        let raw = |duty: Option<u8>| duty.map_or(0, |pct| pct.clamp(1, 100));
        self.write_fan_pair((raw(command.cpu), raw(command.gpu)))
    }

    fn invalidate_fan_state(&mut self) {
        self.last_fan_pair = None;
    }

    fn set_battery_charge_limit_80(
        &mut self,
        enabled: bool,
        read_only: bool,
    ) -> Result<(), CoreError> {
        let limit = self.battery_limit.as_ref().ok_or_else(unsupported)?;
        if read_only {
            return Ok(());
        }
        limit.set(enabled).map_err(CoreError::InvalidParameter)
    }

    fn set_usb_off_charging(
        &mut self,
        mode: UsbOffCharging,
        read_only: bool,
    ) -> Result<(), CoreError> {
        let val = match mode {
            UsbOffCharging::Off => "0",
            UsbOffCharging::Limit10 => "10",
            UsbOffCharging::Limit20 => "20",
            UsbOffCharging::Limit30 => "30",
        };
        self.write_toggle(control_id::USB_OFF_CHARGING, "usb_charging", val, read_only)
    }

    fn set_lcd_overdrive(&mut self, enabled: bool, read_only: bool) -> Result<(), CoreError> {
        let value = if enabled { "1" } else { "0" };
        self.write_toggle(control_id::LCD_OVERDRIVE, "lcd_override", value, read_only)
    }

    fn set_boot_sound(&mut self, enabled: bool, read_only: bool) -> Result<(), CoreError> {
        let value = if enabled { "1" } else { "0" };
        self.write_toggle(control_id::BOOT_SOUND, "boot_animation_sound", value, read_only)
    }

    fn set_keyboard(
        &mut self,
        keyboard: &KeyboardConfig,
        timeout_changed: bool,
    ) -> Result<(), CoreError> {
        let file = match keyboard.effect {
            RgbEffect::Static | RgbEffect::Off => "per_zone_mode",
            RgbEffect::Breathing | RgbEffect::Wave => "four_zone_mode",
        };
        keyboard
            .validate_colors()
            .map_err(CoreError::InvalidParameter)?;
        let path = self.rgb_file(file).ok_or_else(|| {
            CoreError::Unsupported(format!("klavye efekti desteklenmiyor: {file}"))
        })?;
        let timeout_path = self.keyboard_timeout_file();
        if timeout_changed && timeout_path.is_none() {
            return Err(CoreError::Unsupported(
                "klavye zaman aşımı denetimi desteklenmiyor".into(),
            ));
        }

        let brightness = keyboard.brightness.min(100);
        let payload = match keyboard.effect {
            // Exact 6-char hex WITHOUT '#' prefix required by kernel parser.
            RgbEffect::Static => {
                let [z1, z2, z3, z4] = keyboard.zones.each_ref().map(|z| normalize_hex6(z));
                format!("{z1},{z2},{z3},{z4},{brightness}")
            }
            RgbEffect::Off => "000000,000000,000000,000000,0".to_string(),
            RgbEffect::Breathing => {
                let (r, g, b) = hex_to_rgb(&keyboard.zones[0]);
                format!("1,0,{brightness},0,{r},{g},{b}")
            }
            // Kernel requires mode=3, direction!=0, and RGB=0,0,0.
            RgbEffect::Wave => format!("3,5,{brightness},1,0,0,0"),
        };
        sysfs_write(&path, &payload)?;
        if let Some(path) = timeout_path {
            let timeout = if keyboard.timeout_30s { "1" } else { "0" };
            if read_trimmed(&path).as_deref() != Some(timeout) {
                self.write_toggle(control_id::KEYBOARD, "backlight_timeout", timeout, false)
                    .map_err(|err| CoreError::KeyboardTimeoutAfterRgb(Box::new(err)))?;
            }
        }
        // We don't confirm the RGB payload against firmware, even when the timeout is confirmed.
        self.unverified.insert(control_id::KEYBOARD);
        Ok(())
    }

    fn is_unverified(&self, control: &str) -> bool {
        self.unverified.contains(control)
    }
}

fn find_acer_wmi_battery_health_mode(sysfs_root: &Path) -> Option<ChargeLimit> {
    let dir = sysfs_root.join("bus/wmi/drivers/acer-wmi-battery");
    let entries = fs::read_dir(dir).ok()?;
    entries
        .flatten()
        .find_map(|entry| ChargeLimit::vendor_switch(entry.path().join("health_mode")))
}

/// Parses the driver's `"cpu,gpu"` duty pair.
fn parse_fan_pair(text: &str) -> Option<(u8, u8)> {
    let (cpu, gpu) = text.trim().split_once(',')?;
    let duty = |s: &str| s.trim().parse::<u8>().ok().filter(|pct| *pct <= 100);
    Some((duty(cpu)?, duty(gpu)?))
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// Normalizes a hex color string to lowercase 6-character RGB without leading `#`.
pub fn normalize_hex6(input: &str) -> String {
    let cleaned: String = input
        .trim()
        .trim_start_matches('#')
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(6)
        .collect();
    if cleaned.len() == 6 {
        cleaned.to_ascii_lowercase()
    } else {
        "38bdf8".to_string()
    }
}

fn hex_to_rgb(input: &str) -> (u8, u8, u8) {
    let hex = normalize_hex6(input);
    let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(56);
    let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(189);
    let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(248);
    (r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_fake_acer_sysfs(label: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("powerchord-acer-{label}-{nanos}"));
        let sense = base.join("devices/platform/acer-wmi/nitro_sense");
        let rgb = base.join("devices/platform/acer-wmi/four_zoned_kb");
        fs::create_dir_all(&sense).unwrap();
        fs::create_dir_all(&rgb).unwrap();

        for (file, initial) in [
            ("fan_speed", "0,0"),
            ("battery_limiter", "1"),
            ("usb_charging", "20"),
            ("lcd_override", "0"),
            ("backlight_timeout", "1"),
            ("boot_animation_sound", "0"),
        ] {
            fs::write(sense.join(file), initial).unwrap();
        }
        fs::write(rgb.join("per_zone_mode"), "").unwrap();
        fs::write(rgb.join("four_zone_mode"), "").unwrap();

        (base.clone(), base)
    }

    #[test]
    fn probes_nitro_sense_and_four_zoned_kb_capabilities() {
        let (base, sysfs) = make_fake_acer_sysfs("caps");
        let ext = AcerNitroExtension::probe(&sysfs).expect("extension should be detected");
        let mut caps = DeviceCapabilities {
            has_dgpu: true,
            has_dgpu_tgp_control: true,
            dgpu_wired_outputs: vec![],
            has_independent_fans: false,
            has_custom_fan_curve: false,
            has_battery_charge_limit: false,
            has_four_zone_rgb: false,
            has_keyboard_effects: Some(false),
            has_keyboard_timeout: Some(false),
            has_usb_off_charging: false,
            has_lcd_overdrive: false,
            has_boot_sound: false,
            has_display_hz_control: false,
        };
        ext.augment_capabilities(&mut caps);
        assert!(caps.has_independent_fans);
        assert!(caps.has_custom_fan_curve);
        assert!(caps.has_battery_charge_limit);
        assert!(caps.has_four_zone_rgb);
        assert_eq!(caps.has_keyboard_effects, Some(true));
        assert_eq!(caps.has_keyboard_timeout, Some(true));
        assert!(caps.has_usb_off_charging);
        assert!(caps.has_lcd_overdrive);
        assert!(caps.has_boot_sound);

        let mut cfg = PowerChordConfig::default();
        cfg.battery_charge_limit_80 = false;
        cfg.usb_off_charging = UsbOffCharging::Off;
        ext.sync_initial_config(&mut cfg);
        assert!(cfg.battery_charge_limit_80);
        assert_eq!(cfg.usb_off_charging, UsbOffCharging::Limit20);
        assert!(cfg.keyboard.timeout_30s);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fan_commands_are_deduplicated_against_the_readback() {
        let (base, sysfs) = make_fake_acer_sysfs("fan");
        let fan_path = sysfs.join("devices/platform/acer-wmi/nitro_sense/fan_speed");
        let read = || fs::read_to_string(&fan_path).unwrap();
        let mut ext = AcerNitroExtension::probe(&sysfs).unwrap();
        let command = |cpu, gpu| FanCommand { cpu, gpu };

        // 0 % is not "auto", which the kernel spells 0.
        ext.apply_fan_command(command(Some(0), Some(45)), false).unwrap();
        assert_eq!(read(), "1,45");
        // The driver prints a trailing newline, which also shows whether we wrote again.
        fs::write(&fan_path, "1,45\n").unwrap();
        ext.apply_fan_command(command(Some(1), Some(45)), false).unwrap();
        assert_eq!(read(), "1,45\n");
        // Same request, but something else changed the fans.
        fs::write(&fan_path, "0,0\n").unwrap();
        ext.apply_fan_command(command(Some(1), Some(45)), false).unwrap();
        assert_eq!(read(), "1,45");
        // Same request and readback, but the firmware may have been reset.
        fs::write(&fan_path, "1,45\n").unwrap();
        ext.invalidate_fan_state();
        ext.apply_fan_command(command(Some(1), Some(45)), false).unwrap();
        assert_eq!(read(), "1,45");

        ext.apply_fan_command(command(Some(50), None), false).unwrap();
        assert_eq!(read(), "50,0", "one fan can be left to the firmware");
        ext.apply_fan_command(FanCommand::FIRMWARE, true).unwrap();
        assert_eq!(read(), "50,0", "read-only mode writes nothing");
        ext.apply_fan_command(FanCommand::FIRMWARE, false).unwrap();
        assert_eq!(read(), "0,0");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_write_the_driver_ignores_is_an_error() {
        let (base, sysfs) = make_fake_acer_sysfs("fan-ignored");
        let mut ext = AcerNitroExtension::probe(&sysfs).unwrap();
        ext.write_fan = |_, _| Ok(());
        let command = FanCommand {
            cpu: Some(50),
            gpu: None,
        };
        // Also on repetition: a mismatch must not be remembered as success.
        for _ in 0..2 {
            assert!(ext.apply_fan_command(command, false).is_err());
        }
        assert!(ext.apply_fan_command(FanCommand::FIRMWARE, false).is_ok(), "already 0,0");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_unknown_fan_protocol_is_never_written() {
        let (base, sysfs) = make_fake_acer_sysfs("fan-proto");
        let fan_path = sysfs.join("devices/platform/acer-wmi/nitro_sense/fan_speed");
        fs::write(&fan_path, "auto").unwrap();
        let mut ext = AcerNitroExtension::probe(&sysfs).unwrap();
        assert!(!ext.has_fan_control());
        ext.apply_fan_command(FanCommand::FIRMWARE, false).unwrap();
        assert_eq!(fs::read_to_string(&fan_path).unwrap(), "auto");

        // The same if another driver takes over the path later.
        fs::write(&fan_path, "0,0").unwrap();
        let mut ext = AcerNitroExtension::probe(&sysfs).unwrap();
        fs::write(&fan_path, "auto").unwrap();
        assert!(ext.apply_fan_command(FanCommand::FIRMWARE, false).is_err());
        assert_eq!(fs::read_to_string(&fan_path).unwrap(), "auto");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn writes_exact_acer_rgb_and_sense_protocols() {
        let (base, sysfs) = make_fake_acer_sysfs("proto");
        let sense = sysfs.join("devices/platform/acer-wmi/nitro_sense");
        let rgb = sysfs.join("devices/platform/acer-wmi/four_zoned_kb");
        fs::write(sense.join("backlight_timeout"), "0").unwrap();
        let mut ext = AcerNitroExtension::probe(&sysfs).unwrap();

        let kb_static = KeyboardConfig {
            zones: [
                "#FF0000".into(),
                "00ff00".into(),
                "#0000ff".into(),
                "fedcba".into(),
            ],
            brightness: 65,
            effect: RgbEffect::Static,
            timeout_30s: true,
        };
        ext.set_keyboard(&kb_static, false).unwrap();
        assert_eq!(
            fs::read_to_string(rgb.join("per_zone_mode")).unwrap(),
            "ff0000,00ff00,0000ff,fedcba,65"
        );
        assert_eq!(
            fs::read_to_string(sense.join("backlight_timeout")).unwrap(),
            "1"
        );

        let kb_wave = KeyboardConfig {
            effect: RgbEffect::Wave,
            brightness: 65,
            ..kb_static.clone()
        };
        ext.set_keyboard(&kb_wave, false).unwrap();
        assert_eq!(
            fs::read_to_string(rgb.join("four_zone_mode")).unwrap(),
            "3,5,65,1,0,0,0"
        );

        let kb_breath = KeyboardConfig {
            effect: RgbEffect::Breathing,
            brightness: 50,
            zones: ["#ff8000".into(), "#000000".into(), "#000000".into(), "#000000".into()],
            timeout_30s: false,
        };
        ext.set_keyboard(&kb_breath, false).unwrap();
        assert_eq!(
            fs::read_to_string(rgb.join("four_zone_mode")).unwrap(),
            "1,0,50,0,255,128,0"
        );
        assert_eq!(
            fs::read_to_string(sense.join("backlight_timeout")).unwrap(),
            "0"
        );

        let kb_off = KeyboardConfig {
            effect: RgbEffect::Off,
            ..kb_static
        };
        ext.set_keyboard(&kb_off, false).unwrap();
        assert_eq!(
            fs::read_to_string(rgb.join("per_zone_mode")).unwrap(),
            "000000,000000,000000,000000,0"
        );

        ext.set_battery_charge_limit_80(false, false).unwrap();
        ext.set_usb_off_charging(UsbOffCharging::Limit30, false)
            .unwrap();
        ext.set_lcd_overdrive(true, false).unwrap();
        ext.set_boot_sound(true, false).unwrap();

        assert_eq!(
            fs::read_to_string(sense.join("battery_limiter")).unwrap(),
            "0"
        );
        assert_eq!(
            fs::read_to_string(sense.join("usb_charging")).unwrap(),
            "30"
        );
        assert_eq!(
            fs::read_to_string(sense.join("lcd_override")).unwrap(),
            "1"
        );
        assert_eq!(
            fs::read_to_string(sense.join("boot_animation_sound")).unwrap(),
            "1"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
