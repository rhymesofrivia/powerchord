<script lang="ts">
  import { onMount } from "svelte";
  let {
    rpm,
    size = 56,
  }: { rpm: number; pct: number; size?: number } = $props();

  let rotor: SVGSVGElement;
  let animation: Animation | undefined = $state.raw();
  let paused = $state(true);
  onMount(() => {
    const motion = matchMedia("(prefers-reduced-motion: reduce)");
    // Rotate the SVG as a layer so the blades can be drawn once and composited.
    const spin = rotor.animate(
      [{ transform: "rotate(0deg)" }, { transform: "rotate(360deg)" }],
      { duration: 2200, iterations: Infinity },
    );
    spin.pause();
    animation = spin;
    let visible = true;
    const viewport = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      sync();
    });
    viewport.observe(rotor);
    function sync() {
      paused = motion.matches || document.hidden || !document.hasFocus() || !visible;
    }
    sync();
    document.addEventListener("visibilitychange", sync);
    window.addEventListener("focus", sync);
    window.addEventListener("blur", sync);
    motion.addEventListener("change", sync);
    return () => {
      viewport.disconnect();
      document.removeEventListener("visibilitychange", sync);
      window.removeEventListener("focus", sync);
      window.removeEventListener("blur", sync);
      motion.removeEventListener("change", sync);
      spin.cancel();
    };
  });
  $effect(() => {
    if (!animation) return;
    if (paused || rpm <= 0) {
      animation.pause();
    } else {
      // Slow the visual rotation to avoid aliasing and preserve the angle as RPM changes.
      animation.updatePlaybackRate(rpm / 3200);
      animation.play();
    }
  });
</script>

<svg
  class="rotor"
  bind:this={rotor}
  width={size}
  height={size}
  viewBox="0 0 100 100"
  aria-hidden="true"
>
  <g fill="currentColor">
    {#each Array(7) as _, i}
      <path
        transform={"rotate(" + (i * 360) / 7 + " 50 50)"}
        d="M42 40Q28 19 45 6Q51 2 64 5Q69 6 65 11Q53 23 51 37Z"
      />
    {/each}
    <circle
      cx="50"
      cy="50"
      r="8"
      fill="none"
      stroke="currentColor"
      stroke-width="5"
    />
  </g>
</svg>

<style>
  .rotor {
    color: var(--tone, var(--accent));
    opacity: 0.92;
    transform-origin: center;
  }
</style>
