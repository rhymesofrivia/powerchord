<script lang="ts">
  import { ui } from "../i18n";
  import { hexColor, keyboardControls, keyboardResponse, pickedColor } from "../keyboard";
  import type { KeyboardConfig } from "../types";
  import { api } from "../api";
  import { appearances, type Appearance } from "../appearance";
  import type { SettingsProps } from "../display";
  import ToggleSwitch from "./ToggleSwitch.svelte";
  import Segments from "./Segments.svelte";
  import RangeSlider from "./RangeSlider.svelte";
  import KeyboardVisualizer from "./KeyboardVisualizer.svelte";
  let {
    snapshot,
    locked,
    write,
    appearance,
    chooseAppearance,
    appearanceLocked,
  }: SettingsProps & {
    appearance: Appearance;
    appearanceLocked: boolean;
    chooseAppearance: (value: Appearance) => void;
  } = $props();
  const config = $derived(snapshot.config),
    kb = $derived(config.keyboard),
    c = $derived(snapshot.capabilities);
  const controls = $derived(keyboardControls(c, kb.effect));
  const labels = $derived({
    static: $ui.steady, breathing: $ui.breathing, wave: $ui.wave, off: $ui.off,
  });
  function save(keyboard: KeyboardConfig) {
    const wasMock = snapshot.is_mock;
    return write(async () => keyboardResponse(await api.setKeyboard(keyboard), wasMock), "keyboard");
  }
  function firstColor(input: HTMLInputElement) {
    const zones: KeyboardConfig["zones"] = [...kb.zones];
    zones[0] = pickedColor(input, zones[0]);
    void save({ ...kb, zones });
  }
</script>

<div class="stack">
  <h1>{$ui.device}</h1>
  {#if controls.modes.length}
    <section class="box">
      <h2>{$ui.lighting}</h2>
      <small>{snapshot.is_mock ? $ui.keyboardSimulation : $ui.keyboardPreference}</small>
      {#if !controls.supported}
        <small role="status">{$ui.unavailableEffect}</small>
      {:else if kb.effect === "static"}
        <KeyboardVisualizer {kb} disabled={locked} onchange={save} />
      {:else if kb.effect === "breathing"}
        <label class="row">
          <div>{$ui.firstColor}<small>{$ui.breathingHint}</small></div>
          <input type="color" disabled={locked} value={hexColor(kb.zones[0])}
            onchange={(e) => firstColor(e.currentTarget)} />
        </label>
      {:else if kb.effect === "wave"}
        <small>{$ui.waveHint}</small>
      {/if}
      <div class="pair">
        {#if controls.brightness}
          <RangeSlider
            label={$ui.kbBrightness}
            min={0}
            max={100}
            value={kb.brightness}
            disabled={locked}
            onchange={(brightness) => save({ ...kb, brightness })}
          />
        {/if}
        <div class="between">
          {$ui.effect}
          <div class="segments" role="group" aria-label={$ui.effect}>
            {#each controls.modes as effect}
              <button disabled={locked} aria-pressed={kb.effect === effect}
                onclick={() => save({ ...kb, effect })}>
                {labels[effect]}
              </button>
            {/each}
          </div>
        </div>
      </div>
      {#if controls.timeout}
        <ToggleSwitch
          label={$ui.timeout}
          disabled={locked}
          checked={kb.timeout_30s}
          onchange={(timeout_30s) => save({ ...kb, timeout_30s })}
        />
      {/if}
    </section>
  {/if}
  <section class="box">
    <h2>{$ui.appearance}</h2>
    {#if c.has_usb_off_charging}
      <div class="row">
        <div>
          {$ui.usb}<small>
            {$ui.usbHint}
          </small>
        </div>
        <Segments
          label={$ui.usb}
          disabled={locked}
          value={config.usb_off_charging}
          options={{
            off: $ui.off,
            limit10: $ui.pct(10),
            limit20: $ui.pct(20),
            limit30: $ui.pct(30),
          }}
          onchange={(v) => write(() => api.setUsbOffCharging(v))}
        />
      </div>
    {/if}
    {#if c.has_lcd_overdrive}<ToggleSwitch
        label="LCD Overdrive"
        checked={config.lcd_overdrive}
        disabled={locked}
        onchange={(v) => write(() => api.setLcdOverdrive(v))}
      />{/if}
    {#if c.has_boot_sound}<ToggleSwitch
        label={$ui.boot}
        checked={config.boot_sound}
        disabled={locked}
        onchange={(v) => write(() => api.setBootSound(v))}
      />{/if}
    <div class="row">
      {$ui.theme}
      <div class="segments" role="group" aria-label={$ui.theme}>
        {#each appearances as theme}
          <button
            class="flex"
            disabled={appearanceLocked}
            aria-pressed={appearance === theme.id}
            onclick={() => chooseAppearance(theme.id)}
          >
            <span style:background={theme.swatch}></span>{$ui.themes[theme.id]}
          </button>
        {/each}
      </div>
    </div>
  </section>
</div>

<style>
  .pair {
    margin-top: 16px;
    gap: 32px;
  }
  span {
    width: 12px;
    height: 12px;
    border-radius: 3px;
    border: 1px solid var(--line);
  }
  @media (max-width: 1060px) {
    .pair {
      grid-template-columns: 1fr;
      gap: 8px;
    }
  }
</style>
