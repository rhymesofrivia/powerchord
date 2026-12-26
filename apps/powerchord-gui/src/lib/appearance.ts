import type { ThemeId } from "./types";

// The two Nitro finishes share one daemon theme. Keep the choice on this desktop.
export type Appearance = ThemeId | "graphite";
export const appearances: { id: Appearance; label: string; swatch: string }[] =
  [
    { id: "graphite", label: "Grafit", swatch: "#82cabc" },
    { id: "slate-dark", label: "Gece mavisi", swatch: "#9aaeff" },
    { id: "nitro-clean", label: "Tutulma", swatch: "#ffad60" },
    { id: "daylight", label: "Gün ışığı", swatch: "#fff" },
  ];

export type Finish = "graphite" | "nitro-clean";
const key = "powerchord.nitroFinish";
export function readFinish(): Finish {
  try {
    if (localStorage.getItem(key) === "graphite") return "graphite";
  } catch {
    // WebKit storage can be unavailable in a temporary session.
  }
  return "nitro-clean";
}
export function rememberFinish(value: Finish) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // The in-memory selection still works for the rest of this session.
  }
}

const localKey = "powerchord.readOnlyAppearance";
export function readLocalAppearance(): Appearance | undefined {
  try {
    const saved = localStorage.getItem(localKey);
    return appearances.find(({ id }) => id === saved)?.id;
  } catch {
    return undefined;
  }
}

export function rememberLocalAppearance(value: Appearance) {
  try {
    localStorage.setItem(localKey, value);
  } catch {
    // The in-memory preference still applies when storage is unavailable.
  }
}
