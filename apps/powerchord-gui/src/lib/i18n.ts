import { derived, writable } from "svelte/store";

export type Locale = "tr" | "en";
const key = "powerchord.locale";

export function readLocale(): Locale {
  try {
    return window.localStorage.getItem(key) === "en" ? "en" : "tr";
  } catch {
    return "tr";
  }
}

export const locale = writable<Locale>(readLocale());

export function selectLocale(value: string) {
  if (value !== "en" && value !== "tr") return;
  locale.set(value);
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // Keep the session usable if WebKit storage is unavailable.
  }
}

function messages(language: Locale) {
  const en = language === "en";
  const text = (tr: string, english: string) => en ? english : tr;
  const number = new Intl.NumberFormat(language, { useGrouping: false });
  const decimal = new Intl.NumberFormat(language, {
    minimumFractionDigits: 1, maximumFractionDigits: 1, useGrouping: false,
  });
  const pct = (n: number) => {
    if (!Number.isFinite(n)) return "—";
    return en ? number.format(n) + "%" : "%" + number.format(n);
  };
  return {
    number: number.format,
    decimal: decimal.format,
    pct,
    language: text("Dil", "Language"),
    overview: text("Özet", "Overview"),
    performance: text("Performans & Fan", "Performance & Fans"),
    batteryTab: text("Pil & GPU", "Battery & GPU"),
    device: text("Klavye & Cihaz", "Keyboard & Device"),
    sections: text("Bölümler", "Sections"),
    offline: text("Bağlantı kesildi", "Disconnected"),
    readOnly: text("Salt okunur", "Read-only"),
    simulation: text("Simülasyon", "Simulation"),
    active: text("Aktif", "Active"),
    powerProfile: text("Güç profili", "Power profile"),
    target: text("Hedef", "Target"),
    openBattery: text("Pil ayarlarını aç", "Open battery settings"),
    battery: text("Pil", "Battery"),
    onBattery: text("Pilde", "On battery"),
    source: text("Güç kaynağı", "Power source"),
    openGpu: text("GPU durumunu aç", "Open GPU status"),
    sleep: text("Uykuda", "Asleep"),
    disconnected: text("PowerChord servisiyle bağlantı kesildi. Son değerler güncel değil.", "PowerChord daemon disconnected. The readings shown are stale."),
    failed: text("Değişiklik uygulanamadı. Lütfen tekrar deneyin.", "Could not apply the change. Please try again."),
    close: text("Kapat", "Dismiss"),
    retry: text("PowerChord servisine bağlanılamadı. Yeniden deneniyor…", "Could not connect to the PowerChord daemon. Retrying…"),
    retryNow: text("Tekrar dene", "Retry now"),
    unconfirmedChange: text("Değişiklik doğrulanamadı.", "The change could not be confirmed."),
    connecting: text("PowerChord servisine bağlanılıyor…", "Connecting to the PowerChord daemon…"),
    summary: text("Sistem özeti", "System overview"),
    history: text("Son 60 sn · Sıcaklık", "Last 60 s · Temperature"),
    external: text("Harici ekran, ekran kartını uyanık tutuyor.", "An external display is keeping the GPU awake."),
    inspect: text("İncele", "Inspect"),
    usage: text("Kullanım", "Usage"),
    draw: text("Güç tüketimi", "Power draw"),
    priority: text("Güç önceliği", "Power preference"),
    on: text("Açık", "On"),
    off: text("Kapalı", "Off"),
    cpuFan: text("CPU fanı", "CPU fan"),
    gpuFan: text("GPU fanı", "GPU fan"),
    systemFan: text("Sistem fanı", "System fan"),
    batteryPower: text("Pil ve güç", "Battery & power"),
    panel: text("Dahili ekran", "Built-in display"),
    processes: text("GPU süreçleri", "GPU processes"),
    automation: text("Pil ve otomasyon", "Battery & automation"),
    unknownLimit: text("Mevcut sınır okunamadı", "Could not read the current limit"),
    full: text("Tam", "Full"),
    design: text("Tasarım", "Design"),
    lowBattery: text("Pilde otomatik Düşük mod", "Use Low mode on battery"),
    autoGame: text("Oyun algılandığında profil değiştir", "Switch profiles when a game is detected"),
    gameProfile: text("Oyun profili", "Gaming profile"),
    autoLlm: text("Yerel LLM algılandığında profil değiştir", "Switch profiles when a local LLM is detected"),
    llmProfile: text("Yerel LLM profili", "Local LLM profile"),
    outputs: text("Doğrudan bağlı çıkışlar", "Directly connected outputs"),
    apps: text("Harici ekran kartını kullanan uygulamalar", "Apps using the discrete GPU"),
    noApps: text("Şu anda ekran kartını kullanan uygulama yok.", "No apps are currently using the GPU."),
    app: text("Uygulama", "App"),
    role: text("Rol", "Role"),
    action: text("İşlem", "Action"),
    release: text("Serbest bırak", "Release"),
    protected: text("Korunuyor", "Protected"),
    hdmi: text("HDMI bağlantısı", "HDMI connection"),
    discord: text("Discord GPU kullanımı", "Discord GPU usage"),
    ac: text("Güç adaptörü bağlı", "Power adapter connected"),
    workload: text("İş yükü", "Workload"),
    idle: text("Boşta", "Idle"),
    moderate: text("Orta", "Moderate"),
    gaming: text("Oyun", "Gaming"),
    llm: text("Yerel LLM", "Local LLM"),
    powerLimit: text("güç sınırı", "power limit"),
    reset: text("Varsayılana dön", "Restore default"),
    cpuPower: text("İşlemci ve güç hedefleri", "CPU & power targets"),
    deep: text("Derin donanım tasarrufu", "Deep power saving"),
    refresh: text("Yenileme hızı", "Refresh rate"),
    current: text("Etkin", "Current"),
    singleRate: text("Tek hız", "Single rate"),
    switchBrightness: text("Geçişte parlaklığı ayarla", "Adjust brightness on profile change"),
    brightness: text("Ekran parlaklığı", "Display brightness"),
    fanMode: text("Fan modu", "Fan mode"),
    fanControl: text("Fan kontrolü", "Fan control"),
    autoFans: text("Fanlar otomatik modda.", "Fans are in automatic mode."),
    unconfirmed: text("Fan ayarı doğrulanamadı.", "Could not verify the fan setting."),
    minimumHint: text("Minimum hızı belirle. Sıcaklık arttığında eğri daha yüksek hız isteyebilir. Özel eğriye dönünce önceki ayarlar geri gelir.", "Set the minimum speed. The curve may request a higher speed as temperatures rise. Switching back to the custom curve restores your previous settings."),
    cpuMin: text("CPU alt sınırı", "CPU minimum"),
    gpuMin: text("GPU alt sınırı", "GPU minimum"),
    cancel: text("Vazgeç", "Cancel"),
    applyLimits: text("Sınırları uygula", "Apply limits"),
    edit: text("Düzenle", "Edit"),
    cpuCurve: text("CPU eğrisi", "CPU curve"),
    gpuCurve: text("GPU eğrisi", "GPU curve"),
    sessionOnly: text("Önceki eğri yalnızca bu oturumda geri yüklenebilir.", "The previous curve can only be restored during this session."),
    hysteresis: text("Histerezis", "Hysteresis"),
    lighting: text("Klavye aydınlatması", "Keyboard lighting"),
    keyboardPreference: text(
      "Kayıtlı tercihler gösteriliyor. Aydınlatmanın donanımda uygulandığı doğrulanamıyor.",
      "Showing saved preferences. Firmware does not confirm the lighting change.",
    ),
    keyboardSimulation: text("Simülasyon donanımı değiştirmez.", "Simulation does not change hardware."),
    keyboardFailed: text("Klavye ayarı uygulanamadı.", "Could not apply the keyboard setting."),
    unavailableEffect: text(
      "Kayıtlı efekt desteklenmiyor. Kullanılabilir bir efekt seçin.",
      "The saved effect is unsupported. Select an available effect.",
    ),
    waveHint: text(
      "Dalga, sabit bir hazır ayar kullanır. Bölge renkleri bu efekti etkilemez.",
      "Wave uses a fixed preset. Zone colors do not affect it.",
    ),
    breathingHint: text(
      "Nefes efekti tüm klavyede ilk bölgenin rengini kullanır.",
      "Breathing uses the first zone’s color across the keyboard.",
    ),
    firstColor: text("İlk bölgenin rengi", "First zone color"),
    kbBrightness: text("Klavye parlaklığı", "Keyboard brightness"),
    effect: text("Efekt", "Effect"),
    steady: text("Sabit", "Static"),
    breathing: text("Nefes", "Breathing"),
    wave: text("Dalga", "Wave"),
    timeout: text("30 saniye kullanılmadığında ışığı söndür", "Turn off lighting after 30 seconds of inactivity"),
    appearance: text("Donanım ve görünüm", "Hardware & appearance"),
    usb: text("Kapalıyken USB şarjı", "USB charging while off"),
    usbHint: text("Pil seçilen seviyeye düştüğünde şarjı durdurur.", "Stops charging when the battery drops to the selected level."),
    boot: text("Açılış sesi", "Startup sound"),
    theme: text("Tema", "Theme"),
    allZones: text("Tüm bölgelere uygula", "Apply to all zones"),
    profiles: {
      low: text("Düşük", "Low"),
      medium: text("Orta", "Medium"),
      "max-llm": text("Yüksek", "High"),
      max: "Unleashed",
    },
    profile: (name: string) => name + text(" profili", " profile"),
    priorities: {
      power: text("Maksimum Tasarruf", "Maximum savings"),
      balance_power: text("Dengeli Pil", "Balanced power"),
      balance_performance: text("Dengeli Performans", "Balanced performance"),
      performance: text("Tam Performans", "Full performance"),
    },
    themes: {
      graphite: text("Grafit", "Graphite"),
      "slate-dark": text("Gece mavisi", "Midnight blue"),
      "nitro-clean": text("Tutulma", "Eclipse"),
      daylight: text("Gün ışığı", "Daylight"),
    },
    fanModes: {
      auto: text("Otomatik", "Auto"),
      max: text("Tam hız", "Full speed"),
      manual: text("Manuel", "Manual"),
      custom: text("Özel eğri", "Custom curve"),
    },
    backspace: text("Sil", "Back"),
    zones: en ? ["Left / WASD", "Center left", "Center right", "Right / Numpad"]
      : ["Sol / WASD", "Orta sol", "Orta sağ", "Sağ / Numpad"],
    changeColor: (name: string) => en ? "Change color for " + name : name + " rengini değiştir",
    curveLabel: (title: string) => title + text(" sıcaklık fan hızı eğrisi", " fan speed by temperature"),
    pointLabel: (title: string, i: number, temp: number) =>
      title + text(" nokta ", " point ") + i + " (" + temp + "°C)",
    pointValue: (temp: number, speed: number) =>
      en ? pct(speed) + " at " + temp + "°C" : temp + "°C için " + pct(speed),
    connected: (ports: string) => en ? "GPU kept awake by " + ports
      : ports + " bağlantısı ekran kartını uyanık tutuyor.",
    appCount: (n: number) => n + text(" uygulama", n === 1 ? " app" : " apps"),
    savings: (on: boolean) => on ? text("Derin tasarruf açık", "Deep power saving on")
      : text("Derin tasarruf kapalı", "Deep power saving off"),
    unknown: text("Bilinmiyor", "Unknown"),
    applied: text("Uygulanan", "Applied"),
    observed: text("Okunan", "Measured"),
    statuses: {
      "firmware-default": text("Üretici ayarı", "Firmware default"),
      applied: text("Uygulandı", "Applied"),
      deferred: text("Bekliyor", "Pending"),
      unsupported: text("Güç sınırı ayarlanamıyor", "Power limit unavailable"),
      rejected: text("Hedef reddedildi", "Target rejected"),
      mismatch: text("Hedefle eşleşmiyor", "Target mismatch"),
      failed: text("Uygulanamadı", "Could not apply"),
      unverified: text("Doğrulanamadı", "Unverified"),
      "read-only": text("Salt okunur", "Read-only"),
      "observed-only": text("Yalnızca ölçüm", "Monitoring only"),
    },
    threshold: text("%80 pil koruma sınırı", "80% charge limit"),
    vendorLimit: text("Üretici pil koruması", "Manufacturer battery protection"),
    unknownSource: text("Kaynak bilinmiyor", "Unknown source"),
    plugged: text("Fişte", "Plugged in"),
    hours: text(" sa", " h"),
    protection: (limit: number | null, enabled: boolean | null) =>
      (limit === null ? text("Pil koruması", "Battery protection") : pct(limit) + text(" sınırı", " limit")) +
      (enabled === null ? text(" belirsiz", " unknown") : enabled ? text(" açık", " on") : text(" kapalı", " off")),
    description: (raw: string) => en ? descriptions.get(raw) ?? raw : raw,
  };
}

// Only known display strings. Preserve arbitrary driver and daemon diagnostics verbatim.
const descriptions = new Map([
  ["Kullanıcı uygulaması (/dev/nvidia*)", "User application (/dev/nvidia*)"],
  ["Sistem / masaüstü bileşeni", "System / desktop component"],
  ["NVML GPU süreci", "NVML GPU process"],
  ["Donanım hızlandırma / WebGL bağlamı", "Hardware acceleration / WebGL context"],
  ["Vulkan 3D Oyun Yükü", "Vulkan 3D game"],
  ["CUDA Yerel LLM Çıkarımı", "Local LLM inference on CUDA"],
  ["Aktif oyun iş yükü RTX 4060 kullanıyor", "A game is using the RTX 4060"],
  ["Yerel LLM çıkarımı RTX 4060 üzerinde çalışıyor", "Local LLM inference is running on the RTX 4060"],
  ["Aktif mod politikası dGPU'yu hazır (D0) tutuyor", "The active profile keeps the GPU ready (D0)"],
  ["Pilde yüksek güç modu açık: fan sesi ve pil tüketimi artacaktır.", "High power mode is on while on battery. Expect more fan noise and faster battery drain."],
  ["discord-phoenix (PID 1939) RTX 4060'ı uyanık tutuyor; pil ömrü kısalabilir.", "discord-phoenix (PID 1939) is keeping the RTX 4060 awake. Battery life may be shorter."],
  [
    "Sınırlı görünüm: etkin yerel oturumunuz olmadığı için süreç bilgileri gizlendi, ayarlar değiştirilemez.",
    "Limited view: process details are hidden and settings are read-only because you do not have an active local session.",
  ],
]);

export const dictionaries = { tr: messages("tr"), en: messages("en") };
export const ui = derived(locale, (value) => dictionaries[value]);
