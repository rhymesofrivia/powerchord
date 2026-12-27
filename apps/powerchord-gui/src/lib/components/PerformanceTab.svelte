<script lang="ts">
  import { ui } from "../i18n";
  import { gpuClockCap, gpuLimit, panelRates, panelReading } from "../hardware";
  import { api } from "../api";
  import type { ChordProfile, CpuEpp } from "../types";
  import {
    power,
    gpuName,
    type SettingsProps,
  } from "../display";
  import ToggleSwitch from "./ToggleSwitch.svelte";
  import Segments from "./Segments.svelte";
  import RangeSlider from "./RangeSlider.svelte";
  import Icon from "./Icon.svelte";
  import Cooling from "./Cooling.svelte";
  let { snapshot, locked, write }: SettingsProps = $props();
  const p = $derived(snapshot.config.profiles[snapshot.active_chord]),
    c = $derived(snapshot.capabilities),
    d = $derived(snapshot.device);
  const limit = $derived(gpuLimit(snapshot, $ui));
  const clock = $derived(gpuClockCap(snapshot));
  const rates = $derived(panelRates(snapshot));
  const count = $derived(Object.keys(rates).length);
  const patch = (fields: Partial<ChordProfile>) =>
    write(() => api.updateChordProfile({ ...p, ...fields }));

  let brightness = $state(70);
  $effect(() => {
    if (p.brightness_pct !== null) brightness = p.brightness_pct;
  });
</script>

<div class="performance">
  {#if c.has_independent_fans || c.has_custom_fan_curve}
    <Cooling {snapshot} {locked} {write} />
  {:else}
    <h1>{$ui.profile($ui.profiles[p.id])}</h1>
  {/if}
  {#if c.has_dgpu}
    <section class="power">
      {#if limit.slider}
        {#key limit.slider.min + "/" + limit.slider.max}
          <RangeSlider
            watts
            label={gpuName(d.dgpu_model) + " " + $ui.powerLimit + " (TGP)"}
            min={limit.slider.min}
            max={limit.slider.max}
            value={limit.slider.value}
            disabled={locked}
            onchange={(v) => write(() => api.setDgpuTgpLimit(v))}
          />
        {/key}
      {:else}
        <div class="between">
          <b>{gpuName(d.dgpu_model)} {$ui.powerLimit}</b>
          <b>
            {power(snapshot.telemetry, $ui)}{#if limit.observed !== null}
              <span class="muted"> / {$ui.number(limit.observed)} W</span>{/if}
          </b>
        </div>
      {/if}
      {#if !snapshot.is_mock}
        <div class="between">
          <small title={limit.reason ?? undefined}>
            {[
              limit.slider ? power(snapshot.telemetry, $ui) : null,
              limit.note,
              clock.status === "applied" && clock.reason ? clock.reason : null,
            ].filter(Boolean).join(" · ")}
          </small>
          {#if limit.requested}
            <button disabled={locked} onclick={() => write(() => api.setDgpuTgpLimit(0))}>
              {$ui.reset}
            </button>
          {/if}
        </div>
      {/if}
    </section>
  {/if}

  <div class="pair settings">
    <section class="box">
      <h2><Icon name="cpu" />{$ui.cpuPower}</h2>
      <label class="row">
        {$ui.priority}
        <select
          disabled={locked}
          value={p.cpu_epp}
          onchange={(e) => patch({ cpu_epp: e.currentTarget.value as CpuEpp })}
        >
          {#each Object.entries($ui.priorities) as [value, name]}<option {value}>
              {name}
            </option>{/each}
        </select>
      </label>
      <ToggleSwitch
        label="CPU Turbo Boost"
        checked={p.cpu_boost}
        disabled={locked}
        onchange={(cpu_boost) => patch({ cpu_boost })}
      />
      <ToggleSwitch
        label={$ui.deep}
        checked={p.deep_power_save}
        disabled={locked}
        onchange={(deep_power_save) => patch({ deep_power_save })}
      />
    </section>
    <section class="box">
      <h2><Icon name="display" />{$ui.panel}</h2>
      <div class="row">
        <div>{$ui.refresh}<small>{$ui.current} {panelReading(snapshot.telemetry, $ui)}</small></div>
        {#if c.has_display_hz_control && count > 1}
          {#if count <= 2}
            <Segments
              label={$ui.refresh}
              options={rates}
              value={String(p.display_refresh_hz)}
              disabled={locked}
              onchange={(v) => patch({ display_refresh_hz: Number(v) })}
            />
          {:else}
            <select aria-label={$ui.refresh} disabled={locked}
              value={String(p.display_refresh_hz)}
              onchange={(e) => patch({ display_refresh_hz: Number(e.currentTarget.value) })}>
              {#if !rates[p.display_refresh_hz]}
                <option disabled value={String(p.display_refresh_hz)}>{$ui.target} {p.display_refresh_hz} Hz</option>
              {/if}
              {#each Object.entries(rates) as [value, name]}<option {value}>{name}</option>{/each}
            </select>
          {/if}
        {:else}
          <small title={snapshot.telemetry.display?.report?.reason ?? undefined}>
            {count === 1 ? $ui.singleRate : $ui.target + " " + p.display_refresh_hz + " Hz"}
          </small>
        {/if}
      </div>
      <ToggleSwitch
        label={$ui.switchBrightness}
        checked={p.brightness_pct !== null}
        disabled={locked}
        onchange={(v) => patch({ brightness_pct: v ? brightness : null })}
      />
      {#if p.brightness_pct !== null}
        <RangeSlider
          label={$ui.brightness}
          min={5}
          max={100}
          value={p.brightness_pct}
          disabled={locked}
          onchange={(brightness_pct) => patch({ brightness_pct })}
        />
      {/if}
    </section>
  </div>
</div>

<style>
  .performance {
    display: grid;
    gap: 12px;
  }
  .power {
    border-block: 1px solid var(--line);
    padding: 14px 0 10px;
  }
  .settings .box {
    padding-top: 4px;
  }
  .settings h2 {
    font-size: 15px;
    color: var(--text);
  }
  .settings h2:after {
    display: none;
  }
  .settings :global(.row) {
    padding-block: 9px;
    min-height: 46px;
  }
  select {
    font: inherit;
    font-size: 13px;
    color: var(--text);
    appearance: none;
    background:
      linear-gradient(45deg, transparent 50%, var(--muted) 50%) right 14px
        center/5px 5px no-repeat,
      linear-gradient(135deg, var(--muted) 50%, transparent 50%) right 9px
        center/5px 5px no-repeat,
      var(--surface);
    border: 1px solid var(--line);
    border-radius: 4px;
    padding: 7px 30px 7px 10px;
  }
  select:enabled {
    cursor: pointer;
  }
  h2 {
    margin-bottom: 4px;
  }
  .row {
    min-height: 48px;
    flex-wrap: wrap;
  }
  @media (max-width: 960px) {
    .pair {
      grid-template-columns: 1fr;
    }
  }
</style>
