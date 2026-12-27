<script lang="ts">
  import { ui } from "../i18n";
  import type { FanCurve, FanPoint } from "../types";

  interface Props {
    title: string;
    curve: FanCurve;
    currentTemp: number | null;
    asleep?: boolean;
    accentColor?: string;
    disabled?: boolean;
    onchange: (next: FanCurve) => Promise<void>;
  }

  let {
    title,
    curve,
    currentTemp,
    asleep = false,
    accentColor = "var(--accent)",
    disabled = false,
    onchange,
  }: Props = $props();

  const W = 440;
  const H = 220;
  const PAD_L = 42;
  const PAD_R = 21;
  const PAD_T = 37;
  const PAD_B = 34;
  const MIN_T = 30;
  const MAX_T = 95;

  let svgEl: SVGSVGElement | undefined = $state();
  let dragIndex: number | null = $state(null);
  let draftPoints: FanPoint[] = $state([]);

  let hover = $state<number | null>(null),
    focus = $state<number | null>(null);
  let selected = $derived(dragIndex ?? hover ?? focus);
  let editing = $state(false);
  let pointer: number | null = null;
  $effect(() => {
    if (!editing) draftPoints = curve.points.map((p) => ({ ...p }));
  });
  function xForTemp(t: number): number {
    return PAD_L + ((t - MIN_T) / (MAX_T - MIN_T)) * (W - PAD_L - PAD_R);
  }

  function yForSpeed(s: number): number {
    return PAD_T + (1 - s / 100) * (H - PAD_T - PAD_B);
  }

  function tempForX(x: number): number {
    const ratio = (x - PAD_L) / (W - PAD_L - PAD_R);
    return Math.round(
      Math.max(MIN_T, Math.min(MAX_T, MIN_T + ratio * (MAX_T - MIN_T))),
    );
  }

  function speedForY(y: number): number {
    const ratio = 1 - (y - PAD_T) / (H - PAD_T - PAD_B);
    return Math.round(Math.max(0, Math.min(100, ratio * 100)));
  }

  const polylinePoints = $derived(
    draftPoints
      .map((p) => `${xForTemp(p.temp_c)},${yForSpeed(p.speed_pct)}`)
      .join(" "),
  );

  const areaPath = $derived.by(() => {
    if (draftPoints.length === 0) return "";
    const first = draftPoints[0];
    const last = draftPoints[draftPoints.length - 1];
    const baseY = yForSpeed(0);
    const segs = draftPoints
      .map((p) => `L ${xForTemp(p.temp_c)} ${yForSpeed(p.speed_pct)}`)
      .join(" ");
    return `M ${xForTemp(first.temp_c)} ${baseY} ${segs} L ${xForTemp(last.temp_c)} ${baseY} Z`;
  });

  function pointerToSvg(ev: PointerEvent): { x: number; y: number } | null {
    if (!svgEl) return null;
    const rect = svgEl.getBoundingClientRect();
    return {
      x: ((ev.clientX - rect.left) / rect.width) * W,
      y: ((ev.clientY - rect.top) / rect.height) * H,
    };
  }

  function computeUpdatedPoints(
    idx: number,
    temp_c: number,
    speed_pct: number,
  ): FanPoint[] {
    const points: FanPoint[] = draftPoints.map((p, i) =>
      i === idx ? { temp_c, speed_pct } : { ...p },
    );
    if (idx > 0) {
      points[idx].temp_c = Math.max(
        points[idx - 1].temp_c + 2,
        points[idx].temp_c,
      );
    }
    if (idx < points.length - 1) {
      points[idx].temp_c = Math.min(
        points[idx + 1].temp_c - 2,
        points[idx].temp_c,
      );
    }

    for (let i = idx - 1; i >= 0; i--)
      points[i].speed_pct = Math.min(
        points[i].speed_pct,
        points[i + 1].speed_pct,
      );
    for (let i = idx + 1; i < points.length; i++)
      points[i].speed_pct = Math.max(
        points[i].speed_pct,
        points[i - 1].speed_pct,
      );
    return points;
  }

  let saving = false;
  async function finish() {
    if (!editing || saving || dragIndex !== null) return;
    saving = true;
    try {
      if (
        !disabled &&
        draftPoints.some(
          (p, i) =>
            p.speed_pct !== curve.points[i]?.speed_pct ||
            p.temp_c !== curve.points[i]?.temp_c,
        )
      )
        await onchange({
          ...curve,
          points: draftPoints.map((p) => ({ ...p })),
        });
    } finally {
      saving = false;
      editing = false;
    }
  }
  function cancel() {
    pointer = null;
    dragIndex = null;
    editing = false;
    hover = null;
  }
  function handlePointerDown(idx: number, ev: PointerEvent) {
    if (disabled || ev.button !== 0 || pointer !== null) return;
    editing = true;
    pointer = ev.pointerId;
    dragIndex = idx;
    (ev.currentTarget as Element).setPointerCapture?.(ev.pointerId);
  }

  function handlePointerMove(ev: PointerEvent) {
    if (disabled || pointer !== ev.pointerId || dragIndex === null) return;
    const pt = pointerToSvg(ev);
    if (!pt) return;
    // Update local draft only — avoid IPC/disk write storms on every pixel.
    draftPoints = computeUpdatedPoints(
      dragIndex,
      tempForX(pt.x),
      speedForY(pt.y),
    );
  }

  function handlePointerUp(e: PointerEvent) {
    if (pointer !== e.pointerId) return;
    pointer = null;
    dragIndex = null;
    void finish();
  }
  function handlePointKeydown(idx: number, ev: KeyboardEvent) {
    if (disabled) return;
    const pt = draftPoints[idx];
    if (!pt) return;
    let nextTemp = pt.temp_c;
    let nextSpeed = pt.speed_pct;
    if (ev.key === "ArrowUp") nextSpeed = Math.min(100, pt.speed_pct + 2);
    else if (ev.key === "ArrowDown") nextSpeed = Math.max(0, pt.speed_pct - 2);
    else if (ev.key === "ArrowRight") nextTemp = Math.min(MAX_T, pt.temp_c + 1);
    else if (ev.key === "ArrowLeft") nextTemp = Math.max(MIN_T, pt.temp_c - 1);
    else return;
    ev.preventDefault();

    editing = true;
    draftPoints = computeUpdatedPoints(idx, nextTemp, nextSpeed);
  }
  const tempTicks = [35, 50, 65, 80, 95];
  const speedTicks = [0, 25, 50, 75, 100];
  const pt = $derived(selected === null ? undefined : draftPoints[selected]);
</script>

<div>
  <div class="between">
    <b>{title}</b><span class="muted">
      {asleep ? $ui.sleep : currentTemp === null ? "—" : Math.round(currentTemp) + "°C"} · {$ui.hysteresis}
      {curve.hysteresis_c}°C
    </span>
  </div>
  <svg
    bind:this={svgEl}
    viewBox={`0 0 ${W} ${H}`}
    class="curve-svg"
    onpointermove={handlePointerMove}
    onpointerup={handlePointerUp}
    onpointercancel={cancel}
    role="group"
    aria-label={$ui.curveLabel(title)}
  >
    {#each speedTicks as sp}
      <line
        x1={PAD_L}
        x2={W - PAD_R}
        y1={yForSpeed(sp)}
        y2={yForSpeed(sp)}
        class="grid-line"
      />
      <text
        x={PAD_L - 8}
        y={yForSpeed(sp) + 4}
        text-anchor="end"
        class="axis-label"
      >
        {$ui.pct(sp)}
      </text>
    {/each}

    {#each tempTicks as tp}
      <line
        x1={xForTemp(tp)}
        x2={xForTemp(tp)}
        y1={PAD_T}
        y2={H - PAD_B}
        class="grid-line"
      />
      <text x={xForTemp(tp)} y={H - 12} text-anchor="middle" class="axis-label">
        {tp}°C
      </text>
    {/each}

    {#if currentTemp !== null}<line
        x1={xForTemp(Math.max(MIN_T, Math.min(MAX_T, currentTemp)))}
        x2={xForTemp(Math.max(MIN_T, Math.min(MAX_T, currentTemp)))}
        y1={PAD_T}
        y2={H - PAD_B}
        class="temp-marker"
      />
    {/if}{#if areaPath}
      <path d={areaPath} fill={accentColor} fill-opacity="0.12" />
    {/if}
    <polyline
      points={polylinePoints}
      fill="none"
      stroke={accentColor}
      stroke-width="2.5"
      stroke-linejoin="round"
    />

    {#each draftPoints as pt, i}
      <circle
        cx={xForTemp(pt.temp_c)}
        cy={yForSpeed(pt.speed_pct)}
        r={dragIndex === i ? 8 : 6.5}
        fill="var(--surface)"
        stroke={accentColor}
        stroke-width="2.5"
        class="handle"
        role="slider"
        tabindex={disabled ? -1 : 0}
        aria-disabled={disabled}
        aria-label={$ui.pointLabel(title, i + 1, pt.temp_c)}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={pt.speed_pct}
        aria-valuetext={$ui.pointValue(pt.temp_c, pt.speed_pct)}
        onpointerdown={(ev) => handlePointerDown(i, ev)}
        onpointerenter={() => (hover = i)}
        onpointerleave={() => (hover = null)}
        onfocus={() => (focus = i)}
        onblur={() => {
          focus = null;
          void finish();
        }}
        onkeyup={() => void finish()}
        onlostpointercapture={handlePointerUp}
        onkeydown={(ev) => handlePointKeydown(i, ev)}
      />
    {/each}

    {#if pt}
      <g
        transform={"translate(" +
          Math.min(W - 58, Math.max(58, xForTemp(pt.temp_c))) +
          " " +
          (yForSpeed(pt.speed_pct) - 23) +
          ")"}
        pointer-events="none"
      >
        <rect
          x="-51"
          y="-12"
          width="102"
          height="24"
          rx="5"
          fill={accentColor}
        />
        <text text-anchor="middle" y="5" fill="var(--ink)" font-size="14">
          {pt.temp_c}°C · {$ui.pct(pt.speed_pct)}
        </text>
      </g>
    {/if}
  </svg>
</div>

<style>
  .curve-svg {
    width: 100%;
    touch-action: none;
  }
  .grid-line {
    stroke: var(--line);
  }
  .axis-label {
    fill: var(--muted);
    font-size: 13px;
  }
  .temp-marker {
    stroke: var(--warn);
    stroke-dasharray: 4 3;
  }
  .handle {
    cursor: grab;
  }
  .handle:active {
    cursor: grabbing;
  }
</style>
