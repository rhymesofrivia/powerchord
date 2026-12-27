<script lang="ts">
  import { ui } from "../i18n";
  import { batteryInfo } from "../hardware";
  import { api } from "../api";
  import { gpuName, power, type SettingsProps } from "../display";
  import type { AutomationConfig, ChordId } from "../types";
  import ToggleSwitch from "./ToggleSwitch.svelte";
  import Segments from "./Segments.svelte";
  let { snapshot, locked, write }: SettingsProps = $props();
  const battery = $derived(batteryInfo(snapshot, $ui));
  const t = $derived(snapshot.telemetry),
    auto = $derived(snapshot.config.automation),
    sim = $derived(snapshot.sim),
    c = $derived(snapshot.capabilities);
  const asleep = $derived(t.dgpu_power_state === "d3-cold");
  const saveAutomation = (patch: Partial<AutomationConfig>) =>
    write(() =>
      api.setAutomation({
        ...auto,
        gaming_target: auto.gaming_target ?? "max",
        llm_target: auto.llm_target ?? "max-llm",
        ...patch,
      }),
    );
  const ports = $derived(
    c.dgpu_wired_outputs.filter((port) =>
      t.dgpu_wake_reasons.some((reason) => reason.includes(port)),
    ),
  );
</script>

<div class="stack">
  <h1>{$ui.batteryTab}</h1>
  <div class={[{ pair: c.has_dgpu }]}>
    <section class="box">
      <h2>{$ui.automation}</h2>
      {#if c.has_battery_charge_limit}
        <ToggleSwitch
          label={battery.label}
          hint={battery.enabled === null ? $ui.unknownLimit : undefined}
          checked={battery.enabled ?? snapshot.config.battery_charge_limit_80}
          disabled={locked}
          onchange={(v) => write(() => api.setBatteryChargeLimit80(v))}
        />
      {/if}
      {#each battery.units as unit}
        {#if unit.full_wh != null || unit.design_wh != null}
          <div class="row">
            {unit.name}
            <small>{$ui.full} {unit.full_wh == null ? "—" : $ui.decimal(unit.full_wh)} Wh · {$ui.design} {unit.design_wh == null ? "—" : $ui.decimal(unit.design_wh)} Wh</small>
          </div>
        {/if}
      {/each}
      <ToggleSwitch
        label={$ui.lowBattery}
        checked={auto.auto_low_on_battery}
        disabled={locked}
        onchange={(v) => saveAutomation({ auto_low_on_battery: v })}
      />
      <ToggleSwitch
        label={$ui.autoGame}
        checked={auto.auto_max_on_gaming}
        disabled={locked}
        onchange={(v) => saveAutomation({ auto_max_on_gaming: v })}
      />
      {#if auto.auto_max_on_gaming}
        <label class="row">
          {$ui.gameProfile}
          <select
            disabled={locked}
            value={auto.gaming_target ?? "max"}
            onchange={(e) =>
              saveAutomation({ gaming_target: e.currentTarget.value as ChordId })}
          >
            {#each Object.entries($ui.profiles) as [value, name]}<option {value}>{name}</option>{/each}
          </select>
        </label>
      {/if}
      <ToggleSwitch
        label={$ui.autoLlm}
        checked={auto.auto_max_llm_on_llm}
        disabled={locked}
        onchange={(v) => saveAutomation({ auto_max_llm_on_llm: v })}
      />
      {#if auto.auto_max_llm_on_llm}
        <label class="row">
          {$ui.llmProfile}
          <select
            disabled={locked}
            value={auto.llm_target ?? "max-llm"}
            onchange={(e) =>
              saveAutomation({ llm_target: e.currentTarget.value as ChordId })}
          >
            {#each Object.entries($ui.profiles) as [value, name]}<option {value}>{name}</option>{/each}
          </select>
        </label>
      {/if}
    </section>
    {#if c.has_dgpu}
      <section class="box">
        <h2>{gpuName(snapshot.device.dgpu_model)}</h2>
        <div class="reading">{power(t, $ui)}</div>
        <b>{asleep ? $ui.sleep + " · D3cold" : $ui.active + " · D0"}</b>
        {#if ports.length}<p>
            {$ui.connected(ports.join(", "))}
          </p>
        {:else if c.dgpu_wired_outputs.length}<p>
            {$ui.outputs} · {c.dgpu_wired_outputs.join(", ")}
          </p>{/if}
        {#each t.dgpu_wake_reasons.filter((r) => !ports.some( (port) => r.includes(port) ) && !t.dgpu_processes.some( (proc) => r.includes(proc.name) )) as reason}<small>
            {$ui.description(reason)}
          </small>{/each}
      </section>
    {/if}
  </div>
  {#if c.has_dgpu}
    <section class="box">
      <h2>{$ui.apps}</h2>
      {#if !t.dgpu_processes.length}<p class="empty">
          {$ui.noApps}
        </p>
      {:else}
        <table>
          <thead>
            <tr>
              <th>{$ui.app}</th><th>PID</th><th>VRAM</th><th>{$ui.role}</th><th>
                {$ui.action}
              </th>
            </tr>
          </thead>
          <tbody>
            {#each t.dgpu_processes as proc (proc.pid)}
              <tr>
                <th scope="row">{proc.name}</th><td>{proc.pid}</td><td>
                  {proc.vram_mb} MB
                </td><td>{$ui.description(proc.note)}</td><td>
                  {#if proc.releasable}<button
                      class="action"
                      disabled={locked}
                      onclick={() =>
                        write(() => api.releaseDgpuProcess(proc.pid, proc.start_time))}
                    >
                      {$ui.release}
                    </button>{:else}{$ui.protected}{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </section>
  {/if}
  {#if snapshot.is_mock === true}
    <details class="box">
      <summary>{$ui.simulation}</summary>
      <ToggleSwitch
        label={$ui.hdmi}
        disabled={locked}
        checked={sim.hdmi_connected}
        onchange={(v) => write(() => api.setSimHdmi(v))}
      />
      <ToggleSwitch
        label={$ui.discord}
        disabled={locked}
        checked={sim.discord_gpu_hog}
        onchange={(v) => write(() => api.setSimDiscordHog(v))}
      />
      <ToggleSwitch
        label={$ui.ac}
        disabled={locked}
        checked={sim.on_ac_power}
        onchange={(v) => write(() => api.setSimAcPower(v))}
      />
      <div class="row">
        {$ui.workload}<Segments
          label={$ui.workload}
          disabled={locked}
          value={sim.workload}
          options={{
            idle: $ui.idle,
            moderate: $ui.moderate,
            gaming: $ui.gaming,
            "local-llm": $ui.llm,
          }}
          onchange={(v) => write(() => api.setSimWorkload(v))}
        />
      </div>
    </details>
  {/if}
</div>

<style>
  .reading {
    font-size: 36px;
    font-weight: 550;
    letter-spacing: -1px;
    margin: 16px 0 2px;
  }
  b {
    color: var(--other);
  }
  p {
    margin-top: 20px;
    color: var(--muted);
  }
  .empty {
    text-align: center;
    padding: 24px 0;
  }
  table {
    width: 100%;
    text-align: left;
    border-collapse: collapse;
    font-size: 13px;
    margin-top: 14px;
  }
  td,
  th {
    padding: 10px 6px;
    border-bottom: 1px solid var(--line);
    overflow-wrap: anywhere;
  }
  thead,
  td {
    color: var(--muted);
  }
  td:last-child {
    white-space: nowrap;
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
</style>
