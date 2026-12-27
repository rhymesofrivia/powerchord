// Run with Node 22.18+ using node --test tests/hardware.test.mjs
import test from "node:test";
import { get } from "svelte/store";
import { dictionaries, readLocale, selectLocale, ui } from "../src/lib/i18n.ts";
import { hexColor, keyboardControls, keyboardResponse, pickedColor } from "../src/lib/keyboard.ts";
import assert from "node:assert/strict";
import {
  batteryInfo, cpuReading, fanReading, gpuClockCap, gpuLimit, panelRates, panelReading, temperature,
} from "../src/lib/hardware.ts";

function snapshot() {
  return {
    active_chord: "medium",
    capabilities: { has_dgpu: true, has_dgpu_tgp_control: false },
    device: { dgpu_min_tgp_w: 35, dgpu_max_tgp_w: 80 },
    config: { profiles: { medium: {
      id: "medium", dgpu_tgp_user_set: false, dgpu_tgp_limit_w: 70,
      cpu_epp: "balance_power", cpu_boost: true,
    } } },
    controls: { controls: [{
      id: "gpu-power-limit", status: "unsupported", unit: "mW",
      requested: 70000, observed: null,
    }] },
  };
}

test("a built-in watt value is not an explicit request", () => {
  const s = snapshot();
  assert.equal(gpuLimit(s).requested, null);
  assert.equal(gpuLimit(s).slider, null);
  s.config.profiles.medium.dgpu_tgp_user_set = true;
  assert.equal(gpuLimit(s).requested, 70);
});

test("keep an old out-of-range request separate from observed power", () => {
  const s = snapshot();
  s.capabilities.has_dgpu_tgp_control = true;
  s.config.profiles.medium.dgpu_tgp_limit_w = 140;
  Object.assign(s.controls.controls[0], { observed: 65000, status: "rejected" });
  assert.deepEqual(gpuLimit(s).slider, { min: 35, max: 80, value: 65 });
  assert.equal(gpuLimit(s).requested, 140);
});

test("show measured CPU policy, not the requested profile", () => {
  const s = snapshot();
  s.controls.controls.push({ id: "cpu-epp", observed: "balance_performance" },
    { id: "cpu-boost", observed: "off" });
  assert.deepEqual(cpuReading(s), { epp: "balance_performance", boost: false });
});

test("a stale sensor leaves a gap, zero RPM is valid, unknown percent stays unknown", () => {
  const t = { sensors: {
    cpu_temp: { status: "stale", value: 55 },
    cpu_fan: { status: "valid", value: 0, percent: null },
    gpu_fan: { status: "missing", value: null },
  }, dgpu_power_state: "d3-cold", gpu_temp_c: 51 };
  assert.equal(temperature(t, "cpu"), null);
  assert.equal(temperature(t, "gpu"), null);
  assert.deepEqual(fanReading(t, "cpu"), { rpm: 0, pct: null });
  assert.equal(fanReading(t, "gpu").rpm, null);
});

test("keep exact KDE observations and use distinct nominal targets", () => {
  const telemetry = { active_refresh_hz: 165, display: { report: null } };
  assert.equal(panelReading(telemetry), "Bilinmiyor");
  telemetry.display.report = {
    observed: { refresh_mhz: 60025 }, available_mhz: [59940, 60025, 165002],
  };
  assert.equal(panelReading(telemetry), "60,025 Hz");
  assert.deepEqual(panelRates({ telemetry }), { 60: "60 Hz", 165: "165 Hz" });
});

test("firmware protection is not a measured 80 percent threshold", () => {
  const s = snapshot();
  s.telemetry = {};
  s.controls.battery = {
    units: [], charge_limit: { kind: "vendor-health-mode", enabled: true },
    pct: null, external_power: null,
  };
  assert.doesNotMatch(batteryInfo(s).summary, /80/);
  assert.equal(batteryInfo(s).pct, "—");
});

test("separate requested, applied, and observed GPU power values", () => {
  const s = snapshot();
  s.capabilities.has_dgpu_tgp_control = true;
  s.config.profiles.medium.dgpu_tgp_user_set = true;
  s.config.profiles.medium.dgpu_tgp_limit_w = 75;
  Object.assign(s.controls.controls[0], {
    status: "mismatch", requested: 75000, applied: 70000, observed: 65000,
  });
  const limit = gpuLimit(s);
  assert.equal(limit.requested, 75);
  assert.equal(limit.applied, 70);
  assert.equal(limit.observed, 65);
  assert.equal(limit.note, "Hedef 75 W · Uygulanan 70 W · Okunan 65 W · Hedefle eşleşmiyor");
});

test("unsupported mobile GPU formats enforced ceiling cleanly", () => {
  const s = snapshot();
  Object.assign(s.controls.controls[0], {
    status: "unsupported", requested: null, applied: null, observed: 130770,
  });
  const limit = gpuLimit(s);
  assert.equal(limit.slider, null);
  assert.equal(limit.observed, 130.8);
  assert.equal(limit.note, "Okunan 130,8 W · Güç sınırı ayarlanamıyor");
});

test("opt-in GPU clock cap stays separate from wattage and defaults off", () => {
  const s = snapshot();
  s.controls.controls.push({
    id: "gpu-clock-limit", status: "firmware-default", unit: "MHz",
    range: { min: 600, max: 3105, step: 15, default: null },
  });
  let cap = gpuClockCap(s);
  assert.equal(cap.supported, true);
  assert.equal(cap.enabled, false);
  assert.equal(cap.value, 2100);
  s.config.profiles.medium.dgpu_clock_cap_mhz = 2250;
  cap = gpuClockCap(s);
  assert.equal(cap.enabled, true);
  assert.equal(cap.value, 2250);
});

test("language changes immediately, survives reload and falls back safely", async () => {
  const saved = new Map();
  globalThis.window = { localStorage: {
    getItem: key => saved.get(key),
    setItem: (key, value) => saved.set(key, value),
  } };
  try {
    assert.equal(readLocale(), "tr");
    assert.equal(get(ui).overview, "Özet");
    selectLocale("en");
    assert.equal(get(ui).overview, "Overview");
    assert.equal(readLocale(), "en");
    const englishReload = await import("../src/lib/i18n.ts?reload=en");
    assert.equal(get(englishReload.locale), "en");
    assert.equal(get(englishReload.ui).openBattery, "Open battery settings");
    selectLocale("invalid");
    assert.equal(readLocale(), "en");
    selectLocale("tr");
    assert.equal(readLocale(), "tr");
    const turkishReload = await import("../src/lib/i18n.ts?reload=tr");
    assert.equal(get(turkishReload.locale), "tr");
    assert.equal(get(turkishReload.ui).openBattery, "Pil ayarlarını aç");
    saved.set("powerchord.locale", "invalid");
    assert.equal(readLocale(), "tr");
    Object.defineProperty(window, "localStorage", { get() { throw Error("blocked"); } });
    assert.equal(readLocale(), "tr");
    selectLocale("en");
    assert.equal(get(ui).device, "Keyboard & Device");
  } finally {
    delete globalThis.window;
    selectLocale("tr");
  }
});

test("localize hardware readings without changing measurements or raw diagnostics", () => {
  const { en, tr } = dictionaries;
  const s = snapshot();
  s.telemetry = { battery_pct: 78, battery_power_w: -12.4, on_ac_power: false,
    estimated_hours_remaining: 3.5, display: { report: { observed: { refresh_mhz: 60025 } } } };
  s.config.battery_charge_limit_80 = true;
  s.controls.controls[0].observed = 130770;
  s.controls.controls[0].reason = "driver: ölçüm 130770";
  assert.equal(gpuLimit(s, en).note, "Measured 130.8 W · Power limit unavailable");
  assert.equal(gpuLimit(s, en).observed, gpuLimit(s, tr).observed);
  assert.equal(gpuLimit(s, en).reason, "driver: ölçüm 130770");
  assert.equal(panelReading(s.telemetry, en), "60.025 Hz");
  assert.equal(batteryInfo(s, en).remaining, "12.4 W · ~3.5 h");
  assert.equal(batteryInfo(s, tr).remaining, "12,4 W · ~3,5 sa");
  assert.equal(batteryInfo(s, en).pct, "78%");
  assert.equal(batteryInfo(s, tr).pct, "%78");
  assert.equal(batteryInfo(s, en).summary, "Battery protection on");
  s.is_mock = true;
  assert.equal(batteryInfo(s, en).summary, "80% limit on");
});

test("profile keys, fan accessibility values and known process descriptions", () => {
  const { en, tr } = dictionaries;
  for (const m of [tr, en]) {
    assert.deepEqual(Object.keys(m.profiles), ["low", "medium", "max-llm", "max"]);
    assert.equal(m.description("unknown diagnostic"), "unknown diagnostic");
    assert.equal(m.pct(undefined), "—");
    assert.equal(m.profiles.max, "Unleashed");
  }
  assert.equal(tr.profiles["max-llm"], "Yüksek");
  assert.equal(en.profiles["max-llm"], "High");
  assert.equal(en.pointValue(60, 45), "45% at 60°C");
  assert.equal(tr.pointValue(60, 45), "60°C için %45");
  assert.equal(en.description("NVML GPU süreci"), "NVML GPU process");
  const limited =
    "Sınırlı görünüm: etkin yerel oturumunuz olmadığı için süreç bilgileri gizlendi, ayarlar değiştirilemez.";
  assert.equal(tr.description(limited), limited);
  assert.equal(
    en.description(limited),
    "Limited view: process details are hidden and settings are read-only because you do not have an active local session.",
  );
  assert.equal(en.appCount(1), "1 app");
  assert.equal(en.appCount(2), "2 apps");
});

test("legacy keyboard capabilities fall back independently and honor explicit false", () => {
  const legacy = { has_four_zone_rgb: true };
  const all = ["static", "breathing", "wave", "off"];
  assert.deepEqual(keyboardControls(legacy, "wave").modes, all);
  assert.equal(keyboardControls(legacy, "wave").timeout, true);
  const zones = { ...legacy, has_keyboard_effects: false };
  assert.deepEqual(keyboardControls(zones, "static").modes, ["static", "off"]);
  assert.equal(keyboardControls(zones, "static").timeout, true);
  assert.equal(keyboardControls(zones, "off").brightness, false);
  const noTimer = keyboardControls({ ...legacy, has_keyboard_timeout: false }, "breathing");
  assert.deepEqual(noTimer.modes, all);
  assert.equal(noTimer.timeout, false);
});

test("effects-only hardware requires a supported effect for composite writes", () => {
  const effects = { has_four_zone_rgb: false, has_keyboard_effects: true };
  const wave = keyboardControls(effects, "wave");
  assert.deepEqual(wave.modes, ["breathing", "wave"]);
  assert.equal(wave.brightness, true);
  assert.equal(wave.timeout, false);
  const timer = { ...effects, has_keyboard_timeout: true };
  assert.equal(keyboardControls(timer, "breathing").timeout, true);
  const stale = keyboardControls(timer, "static");
  assert.equal(stale.supported, false);
  assert.equal(stale.timeout, false);
  assert.equal(stale.brightness, false);
  const timerOnly = keyboardControls({ has_four_zone_rgb: false, has_keyboard_timeout: true }, "off");
  assert.deepEqual(timerOnly.modes, []);
  assert.equal(timerOnly.timeout, false);
});

test("keyboard swatches accept exactly six hex digits and wait for saved values", () => {
  assert.equal(hexColor("00Aaff"), "#00aaff");
  assert.equal(hexColor("#BAD123"), "#bad123");
  for (const invalid of ["red", "##112233", "#ffee", "12345678", " 112233", "zz1122"]) {
    assert.equal(hexColor(invalid), undefined);
  }
  const input = { value: "#abcdef" };
  assert.equal(pickedColor(input, "00Aaff"), "#abcdef");
  assert.equal(input.value, "#00aaff");
});

test("an unverified RGB preference is distinct from rejection or simulator fallback", () => {
  const control = { id: "keyboard", status: "unverified", reason: "firmware" };
  const response = { snapshot: { is_mock: false, controls: { controls: [control] } } };
  assert.equal(keyboardResponse(response, false), response);
  for (const status of ["rejected", "failed", "unsupported", "read-only", "mismatch"]) {
    Object.assign(control, { status, reason: "driver rejected RGB" });
    assert.throws(() => keyboardResponse(response, false), /driver rejected RGB/);
  }
  const mock = { snapshot: { is_mock: true } };
  assert.throws(() => keyboardResponse(mock, false));
  assert.equal(keyboardResponse(mock, true), mock);
});

test("both languages describe RGB behavior, saved preferences and failures", () => {
  const { en, tr } = dictionaries;
  assert.match(en.waveHint, /fixed preset/);
  assert.match(tr.waveHint, /sabit/);
  assert.match(en.breathingHint, /first zone/);
  assert.match(tr.breathingHint, /ilk bölge/);
  assert.match(en.keyboardPreference, /saved preferences.*does not confirm/);
  assert.match(tr.keyboardPreference, /Kayıtlı tercihler.*doğrulanamıyor/);
  assert.match(en.keyboardFailed, /Could not apply/);
  assert.match(tr.keyboardFailed, /uygulanamadı/);
});
