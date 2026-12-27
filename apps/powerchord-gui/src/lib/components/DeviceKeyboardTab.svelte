<script lang="ts">
  import { ui } from "../i18n";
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
  }: SettingsProps & {
    appearance: Appearance;
    chooseAppearance: (value: Appearance) => void;
  } = $props();
  const config = $derived(snapshot.config),
    kb = $derived(config.keyboard),
    c = $derived(snapshot.capabilities);
</script>

<div class="stack">
  <h1>{$ui.device}</h1>
  {#if c.has_four_zone_rgb}
    <section class="box">
      <h2>{$ui.lighting}</h2>
      <KeyboardVisualizer
        {kb}
        disabled={locked}
        onchange={(v) => write(() => api.setKeyboard(v))}
      />
      <div class="pair">
        <RangeSlider
          label={$ui.kbBrightness}
          min={0}
          max={100}
          value={kb.brightness}
          disabled={locked}
          onchange={(brightness) =>
            write(() => api.setKeyboard({ ...kb, brightness }))}
        />
        <div class="between">
          {$ui.effect}<Segments
            label={$ui.effect}
            options={{
              static: $ui.steady,
              breathing: $ui.breathing,
              wave: $ui.wave,
              off: $ui.off,
            }}
            value={kb.effect}
            disabled={locked}
            onchange={(effect) =>
              write(() => api.setKeyboard({ ...kb, effect }))}
          />
        </div>
      </div>
      <ToggleSwitch
        label={$ui.timeout}
        disabled={locked}
        checked={kb.timeout_30s}
        onchange={(timeout_30s) =>
          write(() => api.setKeyboard({ ...kb, timeout_30s }))}
      />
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
            disabled={locked && !snapshot.read_only}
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
