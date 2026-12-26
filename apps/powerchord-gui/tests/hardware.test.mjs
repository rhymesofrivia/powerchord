// Run with Node 22.18+ using node --test tests/hardware.test.mjs
import test from "node:test";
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
  assert.equal(limit.note, "Okunan 130.8 W · Güç sınırı ayarlanamıyor");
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
