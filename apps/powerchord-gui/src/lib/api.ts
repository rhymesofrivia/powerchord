import { invoke } from "@tauri-apps/api/core";
import type {
  AutomationConfig,
  ChordId,
  ChordProfile,
  FanCurve,
  FanMode,
  GuiStateResponse,
  KeyboardConfig,
  MockWorkload,
  ThemeId,
  UsbOffCharging,
} from "./types";

export const api = {
  setTrayLanguage: (english: boolean) => invoke<void>("set_tray_language", { english }),
  getState: () => invoke<GuiStateResponse>("get_state"),
  setChord: (chord: ChordId) => invoke<GuiStateResponse>("set_chord", { chord }),
  setFanMode: (mode: FanMode) => invoke<GuiStateResponse>("set_fan_mode", { mode }),
  setDgpuTgpLimit: (watts: number) =>
    invoke<GuiStateResponse>("set_dgpu_tgp_limit", { watts }),
  updateChordProfile: (profile: ChordProfile) =>
    invoke<GuiStateResponse>("update_chord_profile", { profile }),
  setFanCurves: (chord: ChordId, cpuCurve: FanCurve, gpuCurve: FanCurve) =>
    invoke<GuiStateResponse>("set_fan_curves", {
      chord,
      cpuCurve,
      gpuCurve,
    }),
  setBatteryChargeLimit80: (enabled: boolean) =>
    invoke<GuiStateResponse>("set_battery_charge_limit_80", { enabled }),
  setAutomation: (automation: AutomationConfig) =>
    invoke<GuiStateResponse>("set_automation", { automation }),
  setKeyboard: (keyboard: KeyboardConfig) =>
    invoke<GuiStateResponse>("set_keyboard", { keyboard }),
  setUsbOffCharging: (mode: UsbOffCharging) =>
    invoke<GuiStateResponse>("set_usb_off_charging", { mode }),
  setLcdOverdrive: (enabled: boolean) =>
    invoke<GuiStateResponse>("set_lcd_overdrive", { enabled }),
  setBootSound: (enabled: boolean) =>
    invoke<GuiStateResponse>("set_boot_sound", { enabled }),
  setTheme: (theme: ThemeId) => invoke<GuiStateResponse>("set_theme", { theme }),
  releaseDgpuProcess: (pid: number, startTime?: number) =>
    invoke<GuiStateResponse>("release_dgpu_process", { pid, startTime }),
  setSimHdmi: (connected: boolean) =>
    invoke<GuiStateResponse>("set_sim_hdmi", { connected }),
  setSimDiscordHog: (enabled: boolean) =>
    invoke<GuiStateResponse>("set_sim_discord_hog", { enabled }),
  setSimAcPower: (onAc: boolean) =>
    invoke<GuiStateResponse>("set_sim_ac_power", { onAc }),
  setSimWorkload: (workload: MockWorkload) =>
    invoke<GuiStateResponse>("set_sim_workload", { workload }),
};
