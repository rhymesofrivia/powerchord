<script lang="ts">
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
  <h1>Klavye & Cihaz</h1>
  {#if c.has_four_zone_rgb}
    <section class="box">
      <h2>Klavye aydınlatması</h2>
      <KeyboardVisualizer
        {kb}
        disabled={locked}
        onchange={(v) => write(() => api.setKeyboard(v))}
      />
      <div class="pair">
        <RangeSlider
          label="Klavye parlaklığı"
          min={0}
          max={100}
          value={kb.brightness}
          disabled={locked}
          onchange={(brightness) =>
            write(() => api.setKeyboard({ ...kb, brightness }))}
        />
        <div class="between">
          Efekt<Segments
            label="Efekt"
            options={{
              static: "Sabit",
              breathing: "Nefes",
              wave: "Dalga",
              off: "Kapalı",
            }}
            value={kb.effect}
            disabled={locked}
            onchange={(effect) =>
              write(() => api.setKeyboard({ ...kb, effect }))}
          />
        </div>
      </div>
      <ToggleSwitch
        label="30 saniye kullanılmadığında ışığı söndür"
        disabled={locked}
        checked={kb.timeout_30s}
        onchange={(timeout_30s) =>
          write(() => api.setKeyboard({ ...kb, timeout_30s }))}
      />
    </section>
  {/if}
  <section class="box">
    <h2>Donanım ve görünüm</h2>
    {#if c.has_usb_off_charging}
      <div class="row">
        <div>
          Kapalıyken USB şarjı<small>
            Pil seçilen seviyeye düştüğünde şarjı durdurur.
          </small>
        </div>
        <Segments
          label="Kapalıyken USB şarjı"
          disabled={locked}
          value={config.usb_off_charging}
          options={{
            off: "Kapalı",
            limit10: "%10",
            limit20: "%20",
            limit30: "%30",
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
        label="Açılış sesi"
        checked={config.boot_sound}
        disabled={locked}
        onchange={(v) => write(() => api.setBootSound(v))}
      />{/if}
    <div class="row">
      Tema
      <div class="segments" role="group" aria-label="Tema">
        {#each appearances as theme}
          <button
            class="flex"
            disabled={locked && !snapshot.read_only}
            aria-pressed={appearance === theme.id}
            onclick={() => chooseAppearance(theme.id)}
          >
            <span style:background={theme.swatch}></span>{theme.label}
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
