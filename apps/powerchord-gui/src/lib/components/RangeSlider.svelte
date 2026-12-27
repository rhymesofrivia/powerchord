<script lang="ts">
  import { ui } from "../i18n";
  let {
    value,
    min,
    max,
    label,
    disabled,
    watts = false,
    unit,
    step,
    onchange,
  }: {
    value: number;
    min: number;
    max: number;
    label: string;
    disabled: boolean;
    watts?: boolean;
    unit?: string;
    step?: number;
    onchange: (v: number) => Promise<void>;
  } = $props();
  const suffix = $derived(unit ?? (watts ? " W" : "%"));
  const fmt = (v: number) => (suffix === "%" ? $ui.pct(v) : v + suffix);
  let draft = $state<number | null>(null);
  let shown = $derived(draft ?? value);
  let pointer: number | null = null,
    keyboard = false,
    saving = false;
  const ticks = $derived(Array.from(new Set(
    Array.from({ length: 5 }, (_, i) => Math.round(min + (max - min) * i / 4)),
  )));
  const percent = (v: number) => (100 * (v - min)) / Math.max(1, max - min);
  async function finish() {
    if (pointer !== null || keyboard || saving) return;
    saving = true;
    try {
      if (!disabled && draft !== null && draft !== value && draft >= min && draft <= max) await onchange(draft);
    } finally {
      draft = null;
      saving = false;
    }
  }
  function release(e: PointerEvent) {
    if (e.pointerId !== pointer) return;
    pointer = null;
    void finish();
  }
  function cancel() {
    pointer = null;
    keyboard = false;
    draft = null;
  }
</script>

<div class={[{ watts }]}>
  <div class="between">
    {label}<strong>{fmt(shown)}</strong>
  </div>
  <input
    type="range"
    aria-label={label}
    aria-valuetext={fmt(shown)}
    {min}
    {max}
    step={step ?? (watts ? 1 : min % 5 === 0 ? 5 : 1)}
    {disabled}
    value={shown}
    style:--fill={percent(shown) + "%"}
    onpointerdown={(e) => {
      if (e.button === 0) {
        pointer = e.pointerId;
        draft = value;
        e.currentTarget.setPointerCapture(pointer);
      }
    }}
    oninput={(e) => (draft = e.currentTarget.valueAsNumber)}
    onpointerup={release}
    onlostpointercapture={release}
    onpointercancel={cancel}
    onkeydown={(e) => {
      if (/^(Arrow|Home|End|Page)/.test(e.key)) {
        keyboard = true;
        draft ??= value;
      }
    }}
    onkeyup={() => {
      keyboard = false;
      void finish();
    }}
    onblur={() => {
      keyboard = false;
      void finish();
    }}
    onchange={() => void finish()}
  />
  {#if watts}
    <div class="ticks">
      {#each ticks as n}
        <button
          {disabled}
          style:left={percent(n) + "%"}
          class={[{ active: n === shown }]}
          onclick={() => {
            draft = n;
            void finish();
          }}
        >
          {n}{suffix}
        </button>
      {/each}
    </div>
  {/if}
</div>

<style>
  .watts {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 76px;
    column-gap: 26px;
    align-items: center;
  }
  .watts .between {
    display: contents;
    font-weight: 570;
  }
  .watts strong {
    grid-column: 2;
    grid-row: 2;
    display: block;
    text-align: center;
    padding: 5px 0;
    border: 1px solid var(--line);
    background: var(--surface);
    border-radius: 4px;
    box-shadow:
      inset 0 1px #ffffff0c,
      0 2px 3px #0002;
    color: var(--text);
    font-size: 15px;
  }
  .watts input {
    grid-column: 1;
    grid-row: 2;
    margin: 0;
  }
  .watts .ticks {
    grid-column: 1;
  }
  .watts input::-webkit-slider-thumb {
    width: 13px;
    height: 20px;
    border-radius: 3px;
    border: 2px solid var(--bg);
    background: var(--accent);
  }
  strong {
    color: var(--accent);
    font-size: 16px;
  }
  input {
    appearance: none;
    width: 100%;
    margin: 6px 0 0;
    display: block;
    height: 24px;
    background: linear-gradient(
        to right,
        var(--accent) var(--fill),
        var(--hover) var(--fill)
      )
      center/100% 5px no-repeat;
    touch-action: none;
  }
  input::-webkit-slider-thumb {
    appearance: none;
    width: 15px;
    height: 15px;
    background: var(--accent);
    border-radius: 50%;
    border: 2px solid var(--surface);
  }
  .ticks {
    position: relative;
    margin: 0 6.5px;
    height: 26px;
  }
  button {
    position: absolute;
    transform: translateX(-50%);
    font-size: 12px;
    white-space: nowrap;
    color: var(--muted);
    padding: 5px;
  }
  button:first-child {
    transform: translateX(-11px);
  }
  button:last-child {
    transform: translateX(calc(-100% + 11px));
  }
  button:first-child:before {
    left: 11px;
  }
  button:last-child:before {
    left: calc(100% - 11px);
  }
  button:before {
    content: "";
    position: absolute;
    top: 0;
    left: 50%;
    height: 4px;
    border-left: 1px solid currentColor;
  }
  .active {
    color: var(--accent);
  }
</style>
