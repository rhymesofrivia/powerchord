<script lang="ts">
  import { batteryInfo } from "../hardware";
  import { api } from "../api";
  import { gpuName, power, profiles, type SettingsProps } from "../display";
  import type { AutomationConfig, ChordId } from "../types";
  import ToggleSwitch from "./ToggleSwitch.svelte";
  import Segments from "./Segments.svelte";
  let { snapshot, locked, write }: SettingsProps = $props();
  const battery = $derived(batteryInfo(snapshot));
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
  <h1>Pil & GPU</h1>
  <div class={[{ pair: c.has_dgpu }]}>
    <section class="box">
      <h2>Pil ve otomasyon</h2>
      {#if c.has_battery_charge_limit}
        <ToggleSwitch
          label={battery.label}
          hint={battery.enabled === null ? "Mevcut sınır okunamadı" : undefined}
          checked={battery.enabled ?? snapshot.config.battery_charge_limit_80}
          disabled={locked}
          onchange={(v) => write(() => api.setBatteryChargeLimit80(v))}
        />
      {/if}
      {#each battery.units as unit}
        {#if unit.full_wh != null || unit.design_wh != null}
          <div class="row">
            {unit.name}
            <small>Tam {unit.full_wh?.toFixed(1) ?? "—"} Wh · Tasarım {unit.design_wh?.toFixed(1) ?? "—"} Wh</small>
          </div>
        {/if}
      {/each}
      <ToggleSwitch
        label="Pilde otomatik Düşük mod"
        checked={auto.auto_low_on_battery}
        disabled={locked}
        onchange={(v) => saveAutomation({ auto_low_on_battery: v })}
      />
      <ToggleSwitch
        label="Oyun algılandığında profil değiştir"
        checked={auto.auto_max_on_gaming}
        disabled={locked}
        onchange={(v) => saveAutomation({ auto_max_on_gaming: v })}
      />
      {#if auto.auto_max_on_gaming}
        <label class="row">
          Oyun profili
          <select
            disabled={locked}
            value={auto.gaming_target ?? "max"}
            onchange={(e) =>
              saveAutomation({ gaming_target: e.currentTarget.value as ChordId })}
          >
            {#each Object.entries(profiles) as [value, name]}<option {value}>{name}</option>{/each}
          </select>
        </label>
      {/if}
      <ToggleSwitch
        label="Yerel LLM algılandığında profil değiştir"
        checked={auto.auto_max_llm_on_llm}
        disabled={locked}
        onchange={(v) => saveAutomation({ auto_max_llm_on_llm: v })}
      />
      {#if auto.auto_max_llm_on_llm}
        <label class="row">
          Yerel LLM profili
          <select
            disabled={locked}
            value={auto.llm_target ?? "max-llm"}
            onchange={(e) =>
              saveAutomation({ llm_target: e.currentTarget.value as ChordId })}
          >
            {#each Object.entries(profiles) as [value, name]}<option {value}>{name}</option>{/each}
          </select>
        </label>
      {/if}
    </section>
    {#if c.has_dgpu}
      <section class="box">
        <h2>{gpuName(snapshot.device.dgpu_model)}</h2>
        <div class="reading">{power(t)}</div>
        <b>{asleep ? "Uykuda · D3cold" : "Aktif · D0"}</b>
        {#if ports.length}<p>
            {ports.join(", ")} bağlantısı ekran kartını uyanık tutuyor.
          </p>
        {:else if c.dgpu_wired_outputs.length}<p>
            Doğrudan bağlı çıkışlar · {c.dgpu_wired_outputs.join(", ")}
          </p>{/if}
        {#each t.dgpu_wake_reasons.filter((r) => !ports.some( (port) => r.includes(port) ) && !t.dgpu_processes.some( (proc) => r.includes(proc.name) )) as reason}<small>
            {reason}
          </small>{/each}
      </section>
    {/if}
  </div>
  {#if c.has_dgpu}
    <section class="box">
      <h2>Harici ekran kartını kullanan uygulamalar</h2>
      {#if !t.dgpu_processes.length}<p class="empty">
          Şu anda ekran kartını kullanan uygulama yok.
        </p>
      {:else}
        <table>
          <thead>
            <tr>
              <th>Uygulama</th><th>PID</th><th>VRAM</th><th>Rol</th><th>
                İşlem
              </th>
            </tr>
          </thead>
          <tbody>
            {#each t.dgpu_processes as proc (proc.pid)}
              <tr>
                <th scope="row">{proc.name}</th><td>{proc.pid}</td><td>
                  {proc.vram_mb} MB
                </td><td>{proc.note}</td><td>
                  {#if proc.releasable}<button
                      class="action"
                      disabled={locked}
                      onclick={() =>
                        write(() => api.releaseDgpuProcess(proc.pid, proc.start_time))}
                    >
                      Serbest bırak
                    </button>{:else}Korunuyor{/if}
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
      <summary>Simülasyon</summary>
      <ToggleSwitch
        label="HDMI bağlantısı"
        disabled={locked}
        checked={sim.hdmi_connected}
        onchange={(v) => write(() => api.setSimHdmi(v))}
      />
      <ToggleSwitch
        label="Discord GPU kullanımı"
        disabled={locked}
        checked={sim.discord_gpu_hog}
        onchange={(v) => write(() => api.setSimDiscordHog(v))}
      />
      <ToggleSwitch
        label="Güç adaptörü bağlı"
        disabled={locked}
        checked={sim.on_ac_power}
        onchange={(v) => write(() => api.setSimAcPower(v))}
      />
      <div class="row">
        İş yükü<Segments
          label="İş yükü"
          disabled={locked}
          value={sim.workload}
          options={{
            idle: "Boşta",
            moderate: "Orta",
            gaming: "Oyun",
            "local-llm": "Yerel LLM",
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
</style>
