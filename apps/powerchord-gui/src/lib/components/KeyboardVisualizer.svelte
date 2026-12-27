<script lang="ts">
  import { hexColor, pickedColor } from "../keyboard";
  import { ui } from "../i18n";
  import type { KeyboardConfig } from "../types";
  let {
    kb,
    disabled,
    onchange,
  }: {
    kb: KeyboardConfig;
    disabled: boolean;
    onchange: (v: KeyboardConfig) => void;
  } = $props();
  const names = $derived($ui.zones);
  const rows = [
    "Esc F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 Ins Del Prt Home End PgUp PgDn",
    "é 1 2 3 4 5 6 7 8 9 0 * - Sil:2 Num / × −",
    "Tab:1.5 Q W E R T Y U I O P Ğ Ü ,:1.5 7 8 9 +",
    "Caps:1.8 A S D F G H J K L Ş İ Enter:2.2 4 5 6 skip",
    "Shift:2.3 Z X C V B N M Ö Ç . Shift:1.7 ↑ 1 2 3 Ent",
    "Ctrl Fn Alt _:7 AltGr Ctrl ← ↓ → 0:2 . skip",
  ];
  const keys = rows.flatMap((row, y) => {
    const parts = row.split(" ").map((k) => k.split(":"));
    const scale = 760 / parts.reduce((a, [, w]) => a + Number(w || 1), 0);
    let x = 0;
    return parts.map(([name, w]) => {
      const width = Number(w || 1) * scale;
      const left = x;
      x += width;
      return {
        name,
        x: left + 2,
        y: y * 34 + 2,
        width: width - 4,
        height: name === "+" || name === "Ent" ? 64 : 30,
        zone: Math.floor((left + width / 2) / 190),
      };
    });
  });
  let active = $state(0);
  let inputs: HTMLInputElement[] = [];
  function color(i: number, value: string) {
    const zones: KeyboardConfig["zones"] = [...kb.zones];
    zones[i] = value;
    active = i;
    onchange({ ...kb, zones });
  }
</script>

<div class="keyboard">
  <svg viewBox="0 0 760 204" aria-hidden="true">
    {#each keys.filter((key) => key.name !== "skip") as k}
      <g
        style:color={hexColor(kb.zones[k.zone])}
        opacity={kb.effect === "off" ? 0.24 : 0.35 + kb.brightness * 0.0065}
      >
        <rect
          x={k.x}
          y={k.y}
          width={k.width}
          height={k.height}
          rx="4"
          stroke="currentColor"
          fill="currentColor"
          fill-opacity={["W", "A", "S", "D"].includes(k.name) ? 0.38 : 0.1}
        />
        <text
          x={k.x + k.width / 2}
          y={k.y + k.height / 2 + 4}
          text-anchor="middle"
          font-size="11"
          fill="currentColor"
        >
          {k.name === "_" ? "" : k.name === "Sil" ? $ui.backspace : k.name}
        </text>
      </g>
    {/each}
  </svg>
  {#each names as name, i}
    <button
      class="zone"
      {disabled}
      style:left={25 * i + "%"}
      aria-label={$ui.changeColor(name)}
      onclick={() => {
        active = i;
        inputs[i].click();
      }}
    ></button>
  {/each}
</div>
<div class="pickers">
  {#each names as name, i}
    <label class={["flex", { chosen: active === i }]}>
      <input
        type="color"
        bind:this={inputs[i]}
        value={hexColor(kb.zones[i])}
        {disabled}
        onfocus={() => (active = i)}
        onchange={(e) => color(i, pickedColor(e.currentTarget, kb.zones[i]))}
      />{name}
    </label>
  {/each}
</div>
<div class="between">
  <small>{names[active]} · {hexColor(kb.zones[active]) ?? "—"}</small>
  <button
    class="action"
    {disabled}
    onclick={() => {
      const c = kb.zones[active];
      onchange({ ...kb, zones: [c, c, c, c] });
    }}
  >
    {$ui.allZones}
  </button>
</div>

<style>
  .keyboard {
    position: relative;
    background: #101216;
    border-radius: 8px;
    padding: 8px;
    margin-top: 16px;
  }
  svg {
    width: 100%;
    max-height: 240px;
  }
  .zone {
    position: absolute;
    top: 0;
    height: 100%;
    width: 25%;
  }
  .zone:hover:enabled {
    background: #ffffff0d;
    outline: 1px solid var(--accent);
  }
  .pickers {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    margin: 10px 0;
  }
  label {
    justify-content: center;
    font-size: 13px;
    color: var(--muted);
    cursor: pointer;
    padding: 5px 0;
    border-bottom: 2px solid transparent;
  }
  .chosen {
    color: var(--text);
    border-color: var(--accent);
  }
  input {
    width: 27px;
    height: 26px;
    background: none;
    padding: 0;
    border: none;
  }
</style>
