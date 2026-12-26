import type { ChordProfile, SystemSnapshot, TelemetrySnapshot } from "./types";

type Chip = "cpu" | "gpu";

export function temperature(t: TelemetrySnapshot, chip: Chip) {
  if (chip === "gpu" && t.dgpu_power_state === "d3-cold") return null;
  const sample = t.sensors?.[`${chip}_temp`];
  if (sample) return sample.status === "valid" ? sample.value : null;
  return t[`${chip}_temp_c`] || null;
}

export function fanReading(t: TelemetrySnapshot, chip: Chip) {
  const sample = t.sensors?.[`${chip}_fan`];
  if (!sample) return { rpm: t[`${chip}_fan_rpm`], pct: t[`${chip}_fan_pct`] };
  if (sample.status !== "valid" || sample.value === null) return { rpm: null, pct: null };
  return { rpm: Math.round(sample.value), pct: sample.percent ?? null };
}

export function panelRates(s: SystemSnapshot): Record<string, string> {
  const report = s.telemetry.display?.report;
  const rates = s.is_mock ? [60000, 165000] : report?.available_mhz ?? [];
  const result: Record<string, string> = {};
  for (const mhz of rates) {
    const hz = Math.round(mhz / 1000);
    // The profile accepts whole Hz. Match the daemon's 0.5% nominal tolerance.
    if (hz > 0 && Math.abs(mhz - hz * 1000) <= hz * 5) result[hz] = hz + " Hz";
  }
  return result;
}

export function panelReading(t: TelemetrySnapshot) {
  const mhz = t.display?.report?.observed?.refresh_mhz;
  const hz = mhz ? mhz / 1000 : t.display ? null : t.active_refresh_hz;
  return hz ? hz.toLocaleString("tr-TR", { maximumFractionDigits: 3 }) + " Hz" : "Bilinmiyor";
}

export function profileWatts(s: SystemSnapshot, p: ChordProfile) {
  if (!s.capabilities.has_dgpu || !p.dgpu_tgp_limit_w) return null;
  // As in ChordProfile, a non-default legacy value is an explicit request.
  const defaults = { low: 45, medium: 70, max: 140, "max-llm": 90 };
  return s.is_mock || p.dgpu_tgp_user_set || p.dgpu_tgp_limit_w !== defaults[p.id]
    ? p.dgpu_tgp_limit_w : null;
}

export function gpuLimit(s: SystemSnapshot) {
  const p = s.config.profiles[s.active_chord];
  const state = s.controls?.controls.find(c => c.id === "gpu-power-limit");
  const watts = (v: unknown) =>
    state?.unit === "mW" && typeof v === "number" && v > 0
      ? Math.round((v / 1000) * 10) / 10 : null;
  const requested = profileWatts(s, p);
  const applied = s.is_mock ? requested : watts(state?.applied);
  const observed = s.is_mock ? requested : watts(state?.observed);
  const min = s.device.dgpu_min_tgp_w, max = s.device.dgpu_max_tgp_w;
  const valid = s.capabilities.has_dgpu_tgp_control && min > 0 && max > min;
  const target = [requested, observed].find(v => v !== null && v >= min && v <= max);
  const slider = valid && target != null ? { min, max, value: Math.round(target) } : null;
  const labels: Record<string, string> = {
    "firmware-default": "Üretici ayarı", applied: "Uygulandı", deferred: "Bekliyor",
    unsupported: "Güç sınırı ayarlanamıyor", rejected: "Hedef reddedildi",
    mismatch: "Hedefle eşleşmiyor", failed: "Uygulanamadı", unverified: "Doğrulanamadı",
    "read-only": "Salt okunur", "observed-only": "Yalnızca ölçüm",
  };
  const note = [
    requested && "Hedef " + requested + " W",
    applied && applied !== observed && "Uygulanan " + applied + " W",
    observed && "Okunan " + observed + " W",
    labels[state?.status ?? ""] ?? (!slider ? "Güç sınırı ayarlanamıyor" : null),
  ].filter(Boolean).join(" · ");
  return { slider, requested, applied, observed, note, reason: state?.reason };
}

export function gpuClockCap(s: SystemSnapshot) {
  const p = s.config.profiles[s.active_chord];
  const state = s.controls?.controls.find(c => c.id === "gpu-clock-limit");
  const supported = s.capabilities.has_dgpu && Boolean(state?.range);
  const min = state?.range?.min ?? 600;
  const max = state?.range?.max ?? 3000;
  const requested = typeof p.dgpu_clock_cap_mhz === "number" ? p.dgpu_clock_cap_mhz : null;
  const enabled = requested !== null;
  const value = Math.min(max, Math.max(min, requested ?? Math.min(2100, max)));
  return {
    supported,
    enabled,
    value,
    min,
    max,
    status: state?.status ?? "firmware-default",
    reason: state?.reason ?? null,
  };
}

export function batteryInfo(s: SystemSnapshot) {
  const b = s.is_mock ? undefined : s.controls?.battery;
  const limit = b?.charge_limit;
  const threshold = s.is_mock || limit?.kind === "percent-threshold";
  const enabled = limit ? limit.enabled : s.config.battery_charge_limit_80;
  const label = threshold ? "%80 pil koruma sınırı" : "Üretici pil koruması";
  const pct = b ? b.pct : s.telemetry.battery_pct;
  const power = b ? b.power_w : s.telemetry.battery_power_w;
  const ac = b ? b.external_power : s.telemetry.on_ac_power;
  const hours = s.telemetry.estimated_hours_remaining;
  const flow = power == null ? "" : Math.abs(power).toFixed(1) + " W";
  return {
    label, enabled, units: b?.units.filter(u => u.present) ?? [],
    pct: pct == null ? "—" : "%" + Math.round(pct),
    ac, flow,
    remaining: ac == null ? "Kaynak bilinmiyor" : ac ? "Fişte" :
      [flow, hours == null ? "" : "~" + hours.toFixed(1) + " sa"].filter(Boolean).join(" · ") || "—",
    summary: (threshold ? "%" + (limit?.percent ?? 80) + " sınırı" : "Pil koruması") +
      (enabled == null ? " belirsiz" : enabled ? " açık" : " kapalı"),
  };
}

export function cpuReading(s: SystemSnapshot) {
  const profile = s.config.profiles[s.active_chord];
  const control = (id: string) => s.controls?.controls.find(c => c.id === id);
  const epp = control("cpu-epp");
  const boost = control("cpu-boost");
  return {
    epp: epp ? epp.observed : profile.cpu_epp,
    boost: !boost ? profile.cpu_boost : boost.observed === "on" ? true :
      boost.observed === "off" ? false : null,
  };
}
