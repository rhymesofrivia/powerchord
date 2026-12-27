<script lang="ts">
  import { ui, locale, selectLocale } from "./lib/i18n";
  import {
    readFinish,
    readLocalAppearance,
    rememberLocalAppearance,
    rememberFinish,
    type Appearance,
  } from "./lib/appearance";
  import { onMount, tick } from "svelte";
  import { api } from "./lib/api";
  import type { GuiStateResponse, SystemSnapshot, ChordId, TemperatureSample } from "./lib/types";
  import { batteryInfo, profileWatts, temperature, TEMPERATURE_HISTORY_MS } from "./lib/hardware";
  import { gpuName, power } from "./lib/display";
  import Icon from "./lib/components/Icon.svelte";
  import OverviewTab from "./lib/components/OverviewTab.svelte";
  import PerformanceTab from "./lib/components/PerformanceTab.svelte";
  import BatteryGpuTab from "./lib/components/BatteryGpuTab.svelte";
  import DeviceKeyboardTab from "./lib/components/DeviceKeyboardTab.svelte";
  const tabs = $derived({
    overview: $ui.overview,
    performance: $ui.performance,
    battery: $ui.batteryTab,
    device: $ui.device,
  });
  const ids = ["overview", "performance", "battery", "device"] as const;
  const modes: ChordId[] = ["low", "medium", "max-llm", "max"];
  let tab = $state<keyof typeof tabs>("overview");
  let snapshot = $state.raw<SystemSnapshot>();
  let t = $derived(snapshot?.telemetry);
  let busy = $state(false),
    offline = $state(false);
  let error = $state<{ kind: "unconfirmed" | "keyboard" | "other"; reason?: string }>();
  let history = $state.raw<TemperatureSample[]>([]);
  let revision = 0,
    reading = false;
  let finish = $state(readFinish());
  let localAppearance = $state(readLocalAppearance());
  const battery = $derived(snapshot && batteryInfo(snapshot, $ui));
  const appearance = $derived(
    snapshot?.read_only && localAppearance ? localAppearance :
    snapshot?.config.theme === "nitro-clean" ? finish : snapshot?.config.theme,
  );
  $effect(() => {
    if (appearance) document.documentElement.dataset.theme = appearance;
  });
  $effect(() => {
    document.documentElement.lang = $locale;
    void api.setTrayLanguage($locale === "en").catch(() => {
      // The GUI can run without a native tray (including browser previews).
    });
  });
  function chooseAppearance(value: Appearance) {
    if (!snapshot || value === appearance) return;
    if (busy || offline) return;
    if (snapshot.read_only) {
      localAppearance = value;
      rememberLocalAppearance(value);
      return;
    }
    if (locked) return;
    const theme = value === "graphite" ? "nitro-clean" : value;
    const selectFinish = () => {
      if (value === "graphite" || value === "nitro-clean") {
        finish = value;
        rememberFinish(value);
      }
    };
    if (theme === snapshot.config.theme) {
      selectFinish();
      return;
    }
    void write(async () => {
      const res = await api.setTheme(theme);
      if (res.snapshot.config.theme === theme) selectFinish();
      return res;
    });
  }

  function apply({ snapshot: next }: GuiStateResponse) {
    snapshot = next;
    offline = false;
  }
  async function poll() {
    if (document.hidden || reading) return;
    reading = true;
    const before = revision;
    try {
      const response = await api.getState();
      if (document.hidden || before !== revision || busy) return;
      apply(response);
      const sample = response.snapshot.telemetry;
      const at = Math.floor(performance.now() / 1000) * 1000;
      history = [
        ...history.filter((point) => point.at < at && at - point.at < TEMPERATURE_HISTORY_MS),
        {
          at,
          cpu: temperature(sample, "cpu"),
          gpu: temperature(sample, "gpu"),
        },
      ];
    } catch {
      if (before === revision && !busy) offline = true;
    } finally {
      reading = false;
    }
  }
  async function write(action: () => Promise<GuiStateResponse>, setting?: "keyboard") {
    if (!snapshot || busy || offline || snapshot.read_only) return;
    const focused = document.activeElement;
    busy = true;
    revision++;
    error = undefined;
    try {
      apply(await action());
    } catch (cause) {
      if (cause && typeof cause === "object" && "kind" in cause && cause.kind === "connection") {
        offline = true;
        error = { kind: "unconfirmed" };
      } else {
        const reason =
          cause && typeof cause === "object" && "message" in cause && typeof cause.message === "string"
            ? cause.message : typeof cause === "string" ? cause : "";
        error = { kind: setting === "keyboard" ? "keyboard" : "other", reason };
      }
    } finally {
      revision++;
      busy = false;
      // WebKit may drop keyboard focus while controls are disabled during an IPC write.
      await tick();
      if (
        document.activeElement === document.body &&
        focused instanceof HTMLElement &&
        focused.isConnected
      ) {
        focused.focus({ preventScroll: true });
      }
    }
  }
  onMount(() => {
    let timer: ReturnType<typeof setInterval> | undefined;
    function syncPolling() {
      clearInterval(timer);
      if (!document.hidden) {
        void poll();
        // GTK Wayland can leave a minimized WebView marked visible. Keep unfocused
        // windows up to date at a lower rate, including when they are still on screen.
        timer = setInterval(poll, document.hasFocus() ? 1000 : 5000);
      }
    }
    syncPolling();
    document.addEventListener("visibilitychange", syncPolling);
    window.addEventListener("focus", syncPolling);
    window.addEventListener("blur", syncPolling);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", syncPolling);
      window.removeEventListener("focus", syncPolling);
      window.removeEventListener("blur", syncPolling);
    };
  });
  function navigate(e: KeyboardEvent, i: number) {
    const next: Record<string, number> = {
      Home: 0,
      End: 3,
      ArrowDown: i + 1,
      ArrowUp: i - 1,
      ArrowRight: i + 1,
      ArrowLeft: i - 1,
    };
    if (!(e.key in next)) return;
    e.preventDefault();
    tab = ids[(next[e.key] + ids.length) % ids.length];
    document.getElementById(tab)?.focus();
  }
  async function openBattery() {
    tab = "battery";
    await tick();
    document.getElementById("section-content")?.focus();
  }
  let locked = $derived(busy || offline || !!snapshot?.read_only);
</script>

<div class="shell">
  <header>
    <div class="brand flex">
      <span class="symbol" aria-hidden="true"></span>
      <span>Power<span class="accent">Chord</span></span>
    </div>
    {#if snapshot}
      <div role="tablist" aria-label={$ui.sections}>
        {#each ids as id, i}
          <button
            {id}
            role="tab"
            aria-selected={id === tab}
            aria-controls={id === tab ? "section-content" : undefined}
            tabindex={id === tab ? 0 : -1}
            onclick={() => (tab = id)}
            onkeydown={(e) => navigate(e, i)}
          >
            {tabs[id]}
          </button>
        {/each}
      </div>
      <div class="identity flex">
        <Icon name="display" size={19} />
        <div>
          <div
            class="model"
            title={snapshot.device.vendor + " " + snapshot.device.model}
          >
            {snapshot.device.vendor}
            {snapshot.device.model}
          </div>
          <span
            class={[
              "status",
              { warn: offline || snapshot.read_only || snapshot.is_mock },
            ]}
          >
            {offline
              ? $ui.offline
              : snapshot.read_only
                ? $ui.readOnly
                : snapshot.is_mock
                  ? $ui.simulation
                  : $ui.active}
          </span>
        </div>
      </div>
    {/if}
  </header>
  <aside>
    {#if snapshot && t}
      <div role="group" aria-label={$ui.powerProfile}>
        <h2>{$ui.powerProfile}</h2>
        {#each modes as id}
          {const profile = $derived(snapshot.config.profiles[id])}
          {const watts = $derived(profileWatts(snapshot, profile))}
          <button
            class="profile flex"
            disabled={locked}
            aria-pressed={snapshot.active_chord === id}
            onclick={() => {
              if (snapshot?.active_chord !== id)
                void write(() => api.setChord(id));
            }}
          >
            <Icon name={id === "max-llm" ? "llm" : id} size={22} />
            <span>
              {$ui.profiles[id]}<small>
                {$ui.target} {#if watts}{watts} W · {/if}{profile.display_refresh_hz} Hz
              </small>
            </span>
          </button>
        {/each}
      </div>
      <footer>
        <button
          class="readout"
          aria-label={$ui.openBattery}
          onclick={openBattery}
        >
          <span class="between">
            <span class="flex"><Icon name="battery" />{$ui.battery}</span><b>
              {battery?.pct}
            </b>
          </span>
          <span class="charge">
            <span style:width={(battery?.pct === "—" ? 0 : t.battery_pct) + "%"}></span>
          </span>
          <span class="between">
            <small>{battery?.ac === false ? $ui.onBattery : $ui.source}</small>{battery?.remaining}
          </span>
        </button>
        {#if snapshot.capabilities.has_dgpu}
          <button
            class="readout"
            aria-label={$ui.openGpu}
            onclick={openBattery}
          >
            <span class="between">
              <span class="flex"><Icon name="gpu" />GPU</span>{gpuName(
                snapshot.device.dgpu_model,
              ).replace("NVIDIA ", "")}
            </span>
            <span class="between">
              <small>
                {t.dgpu_power_state === "d3-cold" ? $ui.sleep : $ui.active}
              </small>{power(t, $ui)}
            </span>
          </button>
        {/if}
      </footer>
    {/if}
    <label class="language between">
      {$ui.language}
      <select value={$locale} onchange={(e) => selectLocale(e.currentTarget.value)}>
        <option value="tr" lang="tr">Türkçe</option>
        <option value="en" lang="en">English</option>
      </select>
    </label>
  </aside>
  {#if snapshot}
    {#key tab}
      <div id="section-content" class="content" role="tabpanel" aria-labelledby={tab} tabindex="0">
        {#if offline || error}<div role="alert" class="between notice">
            {#if offline}
              <div>
                {$ui.disconnected}
                {#if error?.kind === "unconfirmed"}<small>{$ui.unconfirmedChange}</small>{/if}
              </div>
              <button onclick={poll}>{$ui.retryNow}</button>
            {:else}
              <div>
                {error?.kind === "unconfirmed" ? $ui.unconfirmedChange
                  : error?.kind === "keyboard" ? $ui.keyboardFailed : $ui.failed}
                {#if error?.kind === "keyboard" && error.reason}<small>{error.reason}</small>{/if}
              </div>
              <button
                onclick={() => (error = undefined)}
              >
                {$ui.close}
              </button>{/if}
          </div>{/if}
        {#if tab === "overview"}
          <OverviewTab {snapshot} {history} inspect={openBattery} />
        {:else if tab === "performance"}
          {#key snapshot.active_chord}<PerformanceTab
              {snapshot}
              {locked}
              {write}
            />{/key}
        {:else if tab === "battery"}
          <BatteryGpuTab {snapshot} {locked} {write} />
        {:else}
          <DeviceKeyboardTab
            {snapshot}
            {locked}
            {write}
            appearance={appearance ?? snapshot.config.theme}
            {chooseAppearance}
            appearanceLocked={busy || offline}
          />
        {/if}
      </div>
    {/key}
  {:else}<div class="content">
      <div role="status">{offline ? $ui.retry : $ui.connecting}</div>
      {#if offline}<button onclick={poll}>{$ui.retryNow}</button>{/if}
    </div>{/if}
</div>

<style>
  .shell {
    display: grid;
    width: 100vw;
    height: 100vh;
    overflow: hidden;
    grid-template-columns: clamp(210px, 20vw, 250px) minmax(0, 1fr);
    grid-template-rows: 66px minmax(0, 1fr);
  }
  header {
    grid-column: 1 / -1;
    display: grid;
    grid-template-columns: clamp(210px, 20vw, 250px) 1fr auto;
    align-items: center;
    background: var(--header, var(--nav));
    border-bottom: 1px solid var(--line);
    box-shadow: 0 2px 7px #0002;
    z-index: 1;
  }
  .symbol {
    width: 34px;
    height: 34px;
    background: var(--accent);
    mask: url("./mark.svg") center/contain no-repeat;
  }
  .accent {
    color: var(--accent);
  }
  .brand {
    font-size: 20px;
    letter-spacing: -0.6px;
    font-weight: 670;
    padding-left: 20px;
    color: var(--metal, var(--text));
  }
  [role="tablist"] {
    display: flex;
    height: 100%;
    gap: clamp(16px, 3vw, 50px);
    padding-left: 28px;
  }
  [role="tab"] {
    color: var(--muted);
    font-weight: 550;
    position: relative;
    border-radius: 0;
    white-space: nowrap;
    padding-inline: 3px;
  }
  [role="tab"]:hover:enabled {
    color: var(--text);
    background: transparent;
  }
  [role="tab"][aria-selected="true"] {
    color: var(--text);
  }
  [role="tab"][aria-selected="true"]:after {
    content: "";
    position: absolute;
    left: 0;
    right: 0;
    bottom: -1px;
    height: 2px;
    background: var(--metal, var(--accent));
  }
  [role="tab"]:focus-visible {
    outline-offset: -3px;
  }
  .identity {
    font-size: 12px;
    margin: 0 22px;
    color: var(--muted);
  }
  .model {
    max-width: 175px;
    text-overflow: ellipsis;
    white-space: nowrap;
    overflow: hidden;
    color: var(--text);
  }
  .status {
    font-size: 11px;
  }
  .status:before {
    content: "";
    display: inline-block;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    margin-right: 6px;
    background: var(--good);
  }
  .warn:before {
    background: var(--warn);
  }
  aside {
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    min-height: 0;
    gap: 10px;
    background: var(--sidebar, var(--nav));
    padding: 16px 13px;
    border-right: 1px solid var(--line);
  }
  .language {
    padding: 0 10px;
    font-size: 13px;
  }
  .language select {
    font: inherit;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 4px;
    padding: 5px;
  }
  aside h2 {
    margin: 0 14px 9px;
    color: var(--muted);
    font-size: 13px;
  }
  .profile {
    position: relative;
    gap: 15px;
    text-align: left;
    width: 100%;
    padding: 13px 14px;
    font-weight: 570;
    font-size: 15px;
    border-radius: 4px;
    margin-bottom: 3px;
    color: var(--text);
  }
  .profile small {
    margin: 1px 0 0;
    font-weight: 440;
    font-size: 12px;
  }
  .profile :global(svg),
  .readout :global(svg) {
    color: var(--metal, var(--accent));
  }
  .profile[aria-pressed="true"] {
    background: var(--active-nav, var(--wash));
    color: var(--accent);
    box-shadow: inset 3px 0 var(--accent);
  }
  footer {
    margin-top: auto;
    display: grid;
    gap: 10px;
  }
  .readout {
    display: grid;
    width: 100%;
    gap: 10px;
    text-align: left;
    padding: 13px 14px;
    border-top: 1px solid var(--line);
    border-radius: 0;
    font-size: 12px;
  }
  .readout .flex {
    font-weight: 580;
    font-size: 14px;
  }
  .readout small {
    font-size: 12px;
    margin: 0;
  }
  .charge {
    height: 4px;
    background: var(--line);
    overflow: hidden;
    border-radius: 2px;
  }
  .charge span {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .content {
    overflow: auto;
    scrollbar-gutter: stable;
    padding: 20px 30px;
    background:
      var(--finish, none),
      linear-gradient(transparent, var(--bg) 255px),
      var(--scene, none) right top/90% 440px no-repeat,
      radial-gradient(ellipse 95% 340px at 0% -70px, var(--tint), transparent),
      var(--bg);
  }
  .content:focus-visible {
    outline-offset: -2px;
  }
  .content > .notice {
    overflow-wrap: anywhere;
    margin-bottom: 12px;
  }
  @media (max-width: 1060px) {
    [role="tablist"] {
      padding-left: 16px;
      gap: 16px;
    }
    [role="tab"] {
      font-size: 13px;
    }
    .identity {
      margin: 0 12px;
      gap: 6px;
    }
    .model {
      max-width: 148px;
      font-size: 11px;
    }
    .content {
      padding: 16px 20px;
    }
    .profile {
      font-size: 14px;
      gap: 10px;
      padding-inline: 10px;
    }
    .readout {
      padding: 11px;
    }
  }
  @media (max-height: 675px) {
    aside {
      padding-block: 10px;
    }
    .profile {
      padding-block: 9px;
    }
    .readout {
      gap: 6px;
    }
  }
</style>
