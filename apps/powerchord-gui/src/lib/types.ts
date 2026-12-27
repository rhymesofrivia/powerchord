export interface TemperatureSample {
  at: number;
  cpu: number | null;
  gpu: number | null;
}

export type ChordId = "low" | "medium" | "max" | "max-llm";
export type CpuEpp = "power" | "balance_power" | "balance_performance" | "performance";
export type PlatformProfile =
  | "low-power"
  | "quiet"
  | "balanced"
  | "balanced-performance"
  | "performance";
export type DgpuPolicy = "sleep" | "on-demand" | "active";
export type FanMode = "auto" | "max" | "custom";
export type DgpuPowerState = "d3-cold" | "d0-active";
export type MockWorkload = "idle" | "moderate" | "gaming" | "local-llm";
export type RgbEffect = "static" | "breathing" | "wave" | "off";
export type UsbOffCharging = "off" | "limit10" | "limit20" | "limit30";
export type ThemeId = "slate-dark" | "nitro-clean" | "daylight";

export interface FanPoint {
  temp_c: number;
  speed_pct: number;
}

export interface FanCurve {
  points: FanPoint[];
  hysteresis_c: number;
}

export interface DeviceInfo {
  vendor: string;
  model: string;
  cpu_model: string;
  igpu_model: string;
  dgpu_model: string;
  dgpu_min_tgp_w: number;
  dgpu_max_tgp_w: number;
  battery_design_wh: number;
}

export interface DeviceCapabilities {
  has_dgpu: boolean;
  has_dgpu_tgp_control: boolean;
  dgpu_wired_outputs: string[];
  has_independent_fans: boolean;
  has_custom_fan_curve: boolean;
  has_battery_charge_limit: boolean;
  has_four_zone_rgb: boolean;
  has_keyboard_effects?: boolean;
  has_keyboard_timeout?: boolean;
  has_usb_off_charging: boolean;
  has_lcd_overdrive: boolean;
  has_boot_sound: boolean;
  has_display_hz_control: boolean;
}

export interface ChordProfile {
  id: ChordId;
  cpu_epp: CpuEpp;
  cpu_boost: boolean;
  platform_profile: PlatformProfile;
  dgpu_policy: DgpuPolicy;
  dgpu_tgp_limit_w: number;
  dgpu_tgp_user_set?: boolean;
  dgpu_clock_cap_mhz?: number | null;
  display_refresh_hz: number;
  brightness_pct: number | null;
  deep_power_save: boolean;
  lcd_overdrive: boolean;
  fan_mode: FanMode;
  cpu_fan_curve: FanCurve;
  gpu_fan_curve: FanCurve;
}

export interface AutomationConfig {
  auto_low_on_battery: boolean;
  auto_max_on_gaming: boolean;
  auto_max_llm_on_llm: boolean;
  gaming_target?: ChordId;
  llm_target?: ChordId;
}

export interface KeyboardConfig {
  zones: [string, string, string, string];
  brightness: number;
  effect: RgbEffect;
  timeout_30s: boolean;
}

export interface PowerChordConfig {
  active_chord: ChordId;
  battery_charge_limit_80: boolean;
  usb_off_charging: UsbOffCharging;
  lcd_overdrive: boolean;
  boot_sound: boolean;
  theme: ThemeId;
  automation: AutomationConfig;
  keyboard: KeyboardConfig;
  profiles: Record<ChordId, ChordProfile>;
}

export interface DgpuProcess {
  pid: number;
  name: string;
  vram_mb: number;
  note: string;
  releasable: boolean;
  /** Identifies the process together with `pid`. Missing for simulated ones. */
  start_time?: number;
}

export interface SimScenarioState {
  hdmi_connected: boolean;
  discord_gpu_hog: boolean;
  on_ac_power: boolean;
  workload: MockWorkload;
}

export interface TelemetrySnapshot {
  sensors?: SensorReport | null;
  display?: { report: {
    observed: { refresh_mhz: number } | null;
    available_mhz: number[];
    reason: string | null;
  } | null } | null;
  cpu_temp_c: number;
  gpu_temp_c: number;
  cpu_usage_pct: number;
  gpu_usage_pct: number;
  cpu_fan_rpm: number;
  gpu_fan_rpm: number;
  cpu_fan_pct: number;
  gpu_fan_pct: number;
  dgpu_power_state: DgpuPowerState;
  dgpu_power_w: number;
  dgpu_wake_reasons: string[];
  dgpu_processes: DgpuProcess[];
  battery_pct: number;
  battery_power_w: number;
  estimated_hours_remaining: number | null;
  on_ac_power: boolean;
  active_refresh_hz: number;
  warnings: string[];
}

export interface SystemSnapshot {
  controls?: ControlReport;
  device: DeviceInfo;
  capabilities: DeviceCapabilities;
  config: PowerChordConfig;
  active_chord: ChordId;
  telemetry: TelemetrySnapshot;
  sim: SimScenarioState;
  backend_name: string;
  is_mock: boolean;
  read_only: boolean;
  tick_count: number;
}

export interface GuiStateResponse {
  snapshot: SystemSnapshot;
}

export const CHORD_META: Record<
  ChordId,
  { title: string; subtitle: string; badge: string }
> = {
  low: {
    title: "Düşük / Pil",
    subtitle: "60 Hz · Boost Kapalı · dGPU Uyku Hedefi",
    badge: "Sessiz & Uzun Pil",
  },
  medium: {
    title: "Orta / Dengeli",
    subtitle: "165 Hz · 70W TGP · İsteğe Bağlı dGPU",
    badge: "Günlük Kullanım",
  },
  max: {
    title: "Unleashed",
    subtitle: "165 Hz · 140W TGP · Overdrive Açık",
    badge: "Tam Performans",
  },
  "max-llm": {
    title: "Yüksek",
    subtitle: "90W Tatlı Nokta · CPU Boost Kapalı",
    badge: "Verimli AI",
  },
};

export const THEME_OPTIONS: { id: ThemeId; name: string; desc: string }[] = [
  {
    id: "slate-dark",
    name: "Slate Dark",
    desc: "Dengeli koyu gri + sakin mavi/turkuaz vurgu",
  },
  {
    id: "nitro-clean",
    name: "Nitro Clean",
    desc: "Koyu antrasit + zarif kehribar/kırmızı vurgu",
  },
  {
    id: "daylight",
    name: "Daylight",
    desc: "Ferah, yüksek okunabilirlikli açık tema",
  },
];

interface SensorReading {
  status: string;
  value: number | null;
  percent?: number | null;
}

interface SensorReport {
  cpu_temp: SensorReading;
  gpu_temp: SensorReading;
  cpu_fan: SensorReading;
  gpu_fan: SensorReading;
  fan_control?: { state: string; reason: string | null };
}

interface ControlReport {
  controls: {
    id: string;
    status: string;
    reason: string | null;
    observed: number | string | null;
    applied?: number | string | null;
    requested: number | string | null;
    unit: string;
    range?: { min: number; max: number; step?: number | null; default?: number | null } | null;
  }[];
  battery: {
    pct: number | null;
    power_w: number | null;
    external_power: boolean | null;
    units: { name: string; present: boolean; full_wh: number | null; design_wh: number | null }[];
    charge_limit: { kind: string; enabled: boolean | null; percent: number | null } | null;
  };
}
