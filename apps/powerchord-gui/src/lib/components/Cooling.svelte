<script lang="ts">
  import { fanReading, temperature } from "../hardware";
  import { api } from "../api";
  import type { FanCurve } from "../types";
  import { profiles, type SettingsProps } from "../display";

  import Rotor from "./Rotor.svelte";
  import RangeSlider from "./RangeSlider.svelte";
  import FanCurveEditor from "./FanCurveEditor.svelte";
  let { snapshot, locked, write }: SettingsProps = $props();
  const p = $derived(snapshot.config.profiles[snapshot.active_chord]),
    c = $derived(snapshot.capabilities),
    t = $derived(snapshot.telemetry);
  const control = $derived(t.sensors?.fan_control);
  const dual = $derived(c.has_independent_fans && c.has_dgpu);
  const options = {
    auto: "Otomatik",
    max: "Tam hız",
    manual: "Manuel",
    custom: "Özel eğri",
  };
  type Mode = keyof typeof options;
  const modes = Object.keys(options) as Mode[];
  type Pair = { cpu: FanCurve; gpu: FanCurve };
  type Manual = { base: Pair; applied: Pair };
  const storageKey = () =>
    [
      "powerchord",
      snapshot.is_mock,
      snapshot.device.model,
      p.id,
      "manual",
    ].join("/");
  function read(): Manual | null {
    try {
      return JSON.parse(localStorage.getItem(storageKey()) || "null");
    } catch {
      return null;
    }
  }
  // Keep the editable curve separate from the minimum-speed version sent to the daemon.
  let saved = $state.raw<Manual | null>(read());
  const curves = $derived({ cpu: p.cpu_fan_curve, gpu: p.gpu_fan_curve });
  const matching = $derived(
    saved && JSON.stringify(saved.applied) === JSON.stringify(curves)
      ? saved
      : null,
  );
  let preview = $state(false);
  const active = $derived(
    p.fan_mode === "custom" && matching ? "manual" : p.fan_mode,
  );
  const view = $derived(preview ? "manual" : active);
  let cpu = $state(0),
    gpu = $state(0);
  function edit() {
    cpu = curves.cpu.points[0]?.speed_pct ?? 0;
    gpu = curves.gpu.points[0]?.speed_pct ?? 0;
    preview = true;
  }
  async function select(mode: Mode) {
    if (mode === "manual") {
      edit();
      return;
    }
    preview = false;
    if (mode === "custom" && matching) {
      const { cpu, gpu } = matching.base;
      await write(async () => {
        const response = await api.setFanCurves(p.id, cpu, gpu);
        saved = null;
        try {
          localStorage.removeItem(storageKey());
        } catch {
          storageError = true;
        }
        return response;
      });
    } else if (mode !== p.fan_mode) await write(() => api.setFanMode(mode));
  }
  function floor(curve: FanCurve, min: number) {
    let speed = min;
    return {
      ...curve,
      points: curve.points.map((point) => ({
        ...point,
        speed_pct: (speed = Math.max(speed, point.speed_pct)),
      })),
    };
  }
  async function apply() {
    const base = matching?.base ?? curves;
    const applied = {
      cpu: floor(base.cpu, cpu),
      gpu: dual ? floor(base.gpu, gpu) : base.gpu,
    };
    const record = { base, applied };
    await write(async () => {
      const response = await api.setFanCurves(p.id, applied.cpu, applied.gpu);
      saved = record;
      try {
        localStorage.setItem(storageKey(), JSON.stringify(record));
      } catch {
        storageError = true;
      }
      preview = false;
      return response;
    });
  }
  let storageError = $state(false);
</script>

<section class="box">
  <div class="between controls">
    <h1>{profiles[p.id]} profili</h1>
    <span class="muted">Fan modu</span>
    <div class="modes" role="group" aria-label="Fan kontrolü">
      {#each modes as id}
        <button
          disabled={locked ||
            (id === "custom" || id === "manual"
              ? !c.has_custom_fan_curve
              : !c.has_independent_fans)}
          aria-pressed={view === id}
          onclick={() => select(id)}
        >
          {options[id]}
        </button>
      {/each}
    </div>
  </div>
  {#if control && ["fallback", "failed", "unconfirmed"].includes(control.state)}
    <small role="status">{control.state === "fallback" ? "Fanlar otomatik modda." : "Fan ayarı doğrulanamadı."} {control.reason ?? ""}</small>
  {/if}
  {#snippet gauge(title: string, chip: "cpu" | "gpu", tone: string)}
    {const fan = $derived(fanReading(t, chip))}
    {const pct = $derived(fan.pct ?? 0)}
    {const temp = $derived(temperature(t, chip))}
    <div class="gauge" style:--tone={tone}>
      <svg class="scale" viewBox="0 0 240 180" aria-hidden="true">
        <g transform="rotate(150 120 120)" stroke-width="5" fill="none">
          <circle
            cx="120"
            cy="120"
            r="111"
            stroke="var(--line)"
            stroke-dasharray="465 700"
          />
          <circle
            cx="120"
            cy="120"
            r="111"
            stroke="var(--tone)"
            stroke-dasharray={4.65 * Math.max(0, Math.min(100, pct)) + " 700"}
          />
        </g>
        {#each Array(41) as _, i}
          <path
            transform={"rotate(" + (i * 6 - 120) + " 120 120)"}
            d={i % 5 ? "M120 18v4" : "M120 18v9"}
            stroke={i * 2.5 <= pct && pct > 0 ? "var(--tone)" : "var(--muted)"}
            opacity={i % 5 ? 0.42 : 0.88}
            stroke-width={i % 5 ? 1 : 2}
          />
        {/each}
      </svg>
      <Rotor rpm={fan.rpm ?? 0} {pct} />
      <b>{title}</b>
      <div class="rpm">{fan.rpm ?? "—"} <em>RPM</em></div>
      <div class="metrics">
        <span>{chip === "gpu" && t.dgpu_power_state === "d3-cold" ? "Uykuda" : temp === null ? "—" : temp.toFixed(1) + " °C"}</span>
        <span>{fan.pct === null ? "—" : "%" + fan.pct}</span>
      </div>
    </div>
  {/snippet}
  <div class="fans">
    {@render gauge(
      dual ? "CPU fanı" : "Sistem fanı",
      "cpu",
      "var(--accent)",
    )}
    {#if dual}{@render gauge(
        "GPU fanı",
        "gpu",
        "var(--other)",
      )}{/if}
  </div>
  {#if c.has_custom_fan_curve && view === "manual"}
    <div class="manual">
      <small>
        Minimum hızı belirle. Sıcaklık arttığında eğri daha yüksek hız
        isteyebilir. Özel eğriye dönünce önceki ayarlar geri gelir.
      </small>
      {#if preview}
        <div class="pair">
          <RangeSlider
            label="CPU alt sınırı"
            value={cpu}
            min={matching?.base.cpu.points[0]?.speed_pct ??
              curves.cpu.points[0]?.speed_pct ??
              0}
            max={100}
            disabled={locked}
            onchange={async (v) => {
              cpu = v;
            }}
          />
          {#if dual}<RangeSlider
              label="GPU alt sınırı"
              value={gpu}
              min={matching?.base.gpu.points[0]?.speed_pct ??
                curves.gpu.points[0]?.speed_pct ??
                0}
              max={100}
              disabled={locked}
              onchange={async (v) => {
                gpu = v;
              }}
            />{/if}
        </div>
        <div class="between">
          <button onclick={() => (preview = false)}>Vazgeç</button><button
            class="action"
            disabled={locked}
            onclick={apply}
          >
            Sınırları uygula
          </button>
        </div>
      {:else}
        <div class="between">
          <b>
            CPU %{curves.cpu.points[0]?.speed_pct}{#if dual}
              · GPU %{curves.gpu.points[0]?.speed_pct}{/if}
          </b><button class="action" disabled={locked} onclick={edit}>
            Düzenle
          </button>
        </div>
      {/if}
    </div>
  {:else if c.has_custom_fan_curve && view === "custom"}
    <div class="pair">
      <FanCurveEditor
        title="CPU eğrisi"
        curve={p.cpu_fan_curve}
        currentTemp={temperature(t, "cpu")}
        disabled={locked}
        onchange={(v) =>
          write(() => api.setFanCurves(p.id, v, p.gpu_fan_curve))}
      />
      {#if dual}<FanCurveEditor
          title="GPU eğrisi"
          curve={p.gpu_fan_curve}
          currentTemp={temperature(t, "gpu")}
          asleep={t.dgpu_power_state === "d3-cold"}
          accentColor="var(--other)"
          disabled={locked}
          onchange={(v) =>
            write(() => api.setFanCurves(p.id, p.cpu_fan_curve, v))}
        />{/if}
    </div>
  {/if}
  {#if storageError}<small role="alert">
      Önceki eğri yalnızca bu oturumda geri yüklenebilir.
    </small>{/if}
</section>

<style>
  section {
    padding: 0;
  }
  .controls {
    gap: 14px;
  }
  h1 {
    margin-right: auto;
    font-size: 22px;
  }
  .modes {
    display: flex;
    padding: 3px;
    background: var(--surface);
    border-radius: 5px;
  }
  .modes button {
    padding: 7px 17px;
    color: var(--muted);
    font-weight: 550;
    font-size: 13px;
    border-radius: 3px;
  }
  .modes button[aria-pressed="true"] {
    color: var(--selected, white);
    background: var(--solid);
  }
  .fans {
    display: grid;
    grid-auto-columns: minmax(0, 1fr);
    grid-auto-flow: column;
    padding: 22px 0 10px;
  }
  .gauge {
    position: relative;
    display: grid;
    justify-items: center;
    grid-template-rows: 64px 24px 44px 32px;
    align-items: center;
    padding-top: 41px;
    white-space: nowrap;
  }
  .scale {
    position: absolute;
    width: 240px;
    top: 0;
    left: 50%;
    transform: translateX(-50%);
  }
  .gauge + .gauge:before {
    position: absolute;
    content: "";
    inset: 12% auto 6% 0;
    border-left: 1px solid var(--line);
  }
  .rpm {
    font-size: 32px;
    font-weight: 620;
    letter-spacing: -1px;
  }
  em {
    color: var(--muted);
    font: 500 13px system-ui;
    letter-spacing: 0.3px;
  }
  .metrics {
    font-size: 15px;
    font-weight: 550;
    display: grid;
    grid-template-columns: 74px 74px;
    text-align: center;
  }
  .metrics span + span {
    border-left: 1px solid var(--line);
    color: var(--tone);
  }
  .pair,
  .manual {
    padding-top: 18px;
    margin-top: 14px;
    border-top: 1px solid var(--line);
  }
  .manual .pair {
    padding: 0 0 12px;
    border: 0;
  }

  @media (max-width: 1050px) {
    .modes button {
      padding-inline: 12px;
    }
    .controls span {
      display: none;
    }
    h1 {
      font-size: 19px;
    }
  }
</style>
