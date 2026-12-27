<script lang="ts">
  import { ui } from "../i18n";
  import { batteryInfo, cpuReading, fanReading, gpuLimit, panelReading, temperature, TEMPERATURE_HISTORY_MS } from "../hardware";
  import Rotor from "./Rotor.svelte";
  import type { SystemSnapshot, TemperatureSample } from "../types";
  import { gpuName, power } from "../display";
  import Icon from "./Icon.svelte";
  let {
    snapshot,
    history,
    inspect,
  }: {
    snapshot: SystemSnapshot;
    history: TemperatureSample[];
    inspect: () => void;
  } = $props();
  const t = $derived(snapshot.telemetry),
    p = $derived(snapshot.config.profiles[snapshot.active_chord]),
    caps = $derived(snapshot.capabilities);
  const cpu = $derived(cpuReading(snapshot));
  const battery = $derived(batteryInfo(snapshot, $ui));
  const limit = $derived(gpuLimit(snapshot, $ui).observed);
  const asleep = $derived(t.dgpu_power_state === "d3-cold");
  const isExternalDisplayWarning = (w: string) =>
    w.includes("bağlantısı") || w.includes("takılı");
  const warning = $derived(
    t.warnings.find(
      (w) =>
        !/^salt[- ]okunur/i.test(w) &&
        (snapshot.active_chord === "low" || !isExternalDisplayWarning(w)),
    ),
  );
  const canInspectWarning = $derived(
    !!warning &&
      !/^sınırlı görünüm/i.test(warning) &&
      (isExternalDisplayWarning(warning) ||
        caps.has_dgpu ||
        /pil|şarj/i.test(warning)),
  );
  const devices = $derived(
    (["cpu", "gpu"] as const).map((key) => {
      const gpu = key === "gpu",
        sleep = gpu && asleep;
      return {
        key,
        gpu,
        sleep,
        temp: temperature(t, key),
        fan: fanReading(t, key),
        usage: sleep
          ? 0
          : Math.max(
              0,
              Math.min(100, Math.round(gpu ? t.gpu_usage_pct : t.cpu_usage_pct)),
            ),
      };
    }),
  );
  function trace(key: "cpu" | "gpu") {
    let path = "";
    let previous = -Infinity;
    const latest = history.at(-1)?.at ?? 0;
    for (const sample of history) {
      const value = sample[key];
      if (value === null) {
        previous = -Infinity;
        continue;
      }
      const x = Math.round(300 * (1 - (latest - sample.at) / TEMPERATURE_HISTORY_MS));
      const y = Math.min(60, Math.max(0, 100 - value));
      const command = sample.at - previous > 10_000 ? "M" : "L";
      path += `${command}${x} ${y}`;
      previous = sample.at;
    }
    return path;
  }
</script>

<div class="overview stack">
  <div class="page-heading">
    <h1>{$ui.summary}</h1>
    <span class="flex muted">
      <Icon name="performance" size={16} />{$ui.history}
    </span>
  </div>
  {#if warning}<div class="notice between">
      <span>
        {isExternalDisplayWarning(warning)
          ? $ui.external
          : $ui.description(warning)}
      </span>{#if canInspectWarning}<button onclick={inspect}>{$ui.inspect}</button>{/if}
    </div>{/if}
  <div class={["pair", { single: !caps.has_dgpu }]}>
    {#each devices as { key, gpu, sleep, temp, usage, fan }}
      {#if !gpu || caps.has_dgpu}
        <section
          class="box"
          style:--tone={gpu ? "var(--other)" : "var(--accent)"}
        >
          <h2 class="section-title">
            <Icon name={key} size={21} />{gpu
              ? gpuName(snapshot.device.dgpu_model)
              : snapshot.device.cpu_model}
          </h2>
          <div class="thermal">
            <div class="dial">
              <svg viewBox="0 0 128 128" aria-hidden="true">
                <defs>
                  <linearGradient id={"ring-" + key} x2="1" y2=".35">
                    <stop stop-color="var(--accent)" /><stop
                      offset="1"
                      stop-color="var(--other)"
                    />
                  </linearGradient>
                </defs>
                <circle
                  cx="64"
                  cy="64"
                  r="54"
                  stroke="var(--muted)"
                  opacity=".33"
                  fill="none"
                  stroke-width="2"
                  stroke-dasharray="1 4.655"
                />
                <circle
                  cx="64"
                  cy="64"
                  r="60"
                  fill="none"
                  stroke="var(--line)"
                  stroke-width="4"
                />
                <circle
                  cx="64"
                  cy="64"
                  r="60"
                  fill="none"
                  stroke={"url(#ring-" + key + ")"}
                  stroke-width="5"
                  stroke-dasharray={usage * 3.77 + " 378"}
                  transform="rotate(-90 64 64)"
                />
              </svg>
              <div><strong>{$ui.pct(usage)}</strong><small>{$ui.usage}</small></div>
            </div>
            <div class="trend">
              <div class={["temperature", { hot: temp !== null && temp >= 80 }]}>
                {#if sleep}<span>{$ui.sleep}</span>{:else if temp === null}<span>—</span>{:else}{$ui.decimal(temp)}<sup>
                    °C
                  </sup>{/if}
              </div>
              <svg
                aria-hidden="true"
                viewBox="0 0 300 64"
                preserveAspectRatio="none"
              >
                {#each [10, 35, 60] as y}<path
                    d={"M0 " + y + "h300"}
                    stroke="var(--line)"
                    stroke-dasharray="3 3"
                  />{/each}
                <path
                  d={trace(key)}
                  fill="none"
                  stroke="var(--tone)"
                  stroke-width="1.8"
                  vector-effect="non-scaling-stroke"
                />
                {#if temp !== null}<circle
                    cx="295"
                    cy={Math.min(60, Math.max(2, 100 - temp))}
                    r="3"
                    fill="var(--tone)"
                  />{/if}
              </svg>
            </div>
          </div>
          <div class="details">
            {#if gpu}
              <div class="between">
                <span class="muted">{$ui.draw}</span><b>
                  {power(t, $ui)}{#if limit !== null}
                    <span class="muted">/ {$ui.number(limit)} W</span>{/if}
                </b>
              </div>
              <div class="track">
                <div
                  style:width={(sleep || !limit
                    ? 0
                    : Math.min(
                        100,
                        (t.dgpu_power_w / limit) *
                          100,
                      )) + "%"}
                ></div>
              </div>
            {:else}
              <div class="between">
                <span class="muted">{$ui.priority}</span><b>
                  {$ui.priorities[cpu.epp as keyof typeof $ui.priorities] ?? "—"}
                </b>
              </div>
              <div class="between">
                <span class="muted">Turbo Boost</span><b>
                  {cpu.boost === null ? "—" : cpu.boost ? $ui.on : $ui.off}
                </b>
              </div>
            {/if}
          </div>
          {#if !gpu || caps.has_independent_fans}
            <div class="between fan">
              <div class="flex">
                <Rotor
                  size={44}
                  rpm={fan.rpm ?? 0}
                  pct={fan.pct ?? 0}
                />{caps.has_independent_fans
                  ? gpu
                    ? $ui.gpuFan
                    : $ui.cpuFan
                  : "Fan"}
              </div>
              <div>
                <strong>{fan.rpm ?? "—"}</strong>
                <span class="muted">
                  RPM{#if fan.pct != null} · {$ui.pct(fan.pct)}{/if}
                </span>
              </div>
            </div>
          {/if}
        </section>
      {/if}
    {/each}
  </div>
  <div class="strip box">
    <div>
      <div class="flex muted"><Icon name="battery" />{$ui.batteryPower}</div>
      <strong>{battery.pct}</strong> · {battery.remaining}
      <small>
        {[battery.ac && battery.flow, caps.has_battery_charge_limit && battery.summary].filter(Boolean).join(" · ")}
      </small>
    </div>
    <div>
      <div class="flex muted"><Icon name="display" />{$ui.panel}</div>
      <strong>{panelReading(t, $ui)}</strong><small>
        {$ui.savings(p.deep_power_save)}
      </small>
    </div>
    {#if caps.has_dgpu}
      <button onclick={inspect}>
        <span class="between">
          <span class="flex muted"><Icon name="gpu" />{$ui.processes}</span><Icon
            name="right"
            size={16}
          />
        </span><strong>{$ui.appCount(t.dgpu_processes.length)}</strong><small>
          {asleep ? $ui.sleep : $ui.active} · {power(t, $ui)}
        </small>
      </button>
    {/if}
  </div>
</div>

<style>
  .overview {
    height: 100%;
    grid-template-rows: auto;
    grid-template-columns: minmax(0, 1fr);
    display: flex;
    flex-direction: column;
  }
  .pair {
    min-height: 368px;
    flex: 1;
  }
  .single {
    grid-template-columns: 1fr;
  }
  section {
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    gap: 16px;
    padding: 6px 0 12px;
  }
  section :global(svg) {
    color: var(--tone);
  }
  .thermal {
    display: flex;
    align-items: center;
    gap: 22px;
  }
  .dial {
    width: clamp(118px, 14vw, 178px);
    position: relative;
  }
  .dial svg {
    width: 100%;
  }
  .dial > div {
    position: absolute;
    inset: 0;
    display: grid;
    align-content: center;
    text-align: center;
  }
  .dial strong {
    font-size: clamp(24px, 3vw, 38px);
    letter-spacing: -1px;
  }
  .trend {
    flex: 1;
    min-width: 0;
  }
  .trend svg {
    width: 100%;
    height: 60px;
  }
  .temperature {
    font-size: clamp(30px, 3.2vw, 46px);
    font-weight: 550;
    letter-spacing: -2px;
    line-height: 1.25;
  }
  .hot {
    color: var(--warn);
  }
  .temperature span {
    font-size: 0.67em;
    color: var(--tone);
    letter-spacing: -1px;
  }
  sup {
    font-weight: 450;
    letter-spacing: 0;
    font-size: 0.46em;
    vertical-align: top;
    line-height: 2;
    color: var(--muted);
  }
  .details {
    display: grid;
    gap: 9px;
    min-height: 50px;
  }
  .track {
    height: 5px;
    border-radius: 4px;
    background: var(--line);
    margin-top: 9px;
    overflow: hidden;
  }
  .track div {
    height: 100%;
    background: var(--tone);
    transition: width 0.25s;
  }
  .fan {
    border-top: 1px solid var(--line);
    padding-top: 18px;
  }
  strong {
    font-size: 21px;
    letter-spacing: -0.5px;
  }
  .strip {
    display: flex;
    padding: 20px 0 8px;
    border-top: 1px solid var(--line);
  }
  .strip > div,
  .strip > button {
    flex: 1;
    text-align: left;
    padding: 4px 20px;
    font-size: 13px;
  }
  .strip > * + * {
    border-left: 1px solid var(--line);
    border-radius: 0;
  }
  .strip strong {
    display: inline-block;
    margin-top: 10px;
  }
  @media (max-height: 740px), (max-width: 1040px) {
    .dial {
      width: 118px;
    }
    .trend svg {
      height: 42px;
    }
    .thermal {
      gap: 14px;
    }
    section {
      gap: 8px;
    }
    .fan {
      padding-top: 10px;
    }
    .strip {
      padding-block: 10px;
    }
  }
  @media (max-height: 690px) {
    .pair {
      min-height: 315px;
    }
    section {
      gap: 10px;
      padding-block: 14px;
    }
    .strip {
      padding-block: 12px;
    }
    .fan {
      padding-top: 12px;
    }
  }
  @media (max-width: 1040px) {
    section {
      padding: 0;
    }
    .strip > div,
    .strip > button {
      padding: 4px 12px;
    }
    .fan strong {
      font-size: 17px;
    }
  }
</style>
