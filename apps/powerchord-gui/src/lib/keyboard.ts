import type { DeviceCapabilities, GuiStateResponse, RgbEffect } from "./types";

type KeyboardCapabilities = Pick<DeviceCapabilities,
  "has_four_zone_rgb" | "has_keyboard_effects" | "has_keyboard_timeout">;

export function keyboardControls(c: KeyboardCapabilities, effect: RgbEffect) {
  const zones = c.has_four_zone_rgb;
  const animated = c.has_keyboard_effects ?? zones;
  const modes: RgbEffect[] = [];
  if (zones) modes.push("static");
  if (animated) modes.push("breathing", "wave");
  if (zones) modes.push("off");

  // Every change, even a timeout toggle, resubmits the entire keyboard config.
  const supported = modes.includes(effect);
  return {
    modes,
    supported,
    brightness: supported && effect !== "off",
    timeout: supported && (c.has_keyboard_timeout ?? zones),
  };
}

export function hexColor(raw: string) {
  const match = /^#?([0-9a-f]{6})$/i.exec(raw);
  return match ? "#" + match[1].toLowerCase() : undefined;
}

// Native color inputs change before IPC resolves. Restore the saved swatch until
// a new snapshot confirms the preference, including when the request fails.
export function pickedColor(input: HTMLInputElement, saved: string) {
  const value = input.value;
  input.value = hexColor(saved) ?? "#000000";
  return value;
}

export function keyboardResponse(response: GuiStateResponse, wasMock: boolean) {
  const { snapshot } = response;
  // A disconnected daemon can fall back to the embedded simulator mid-write.
  if (!wasMock && snapshot.is_mock) throw new Error();
  const control = snapshot.controls?.controls.find(c => c.id === "keyboard");
  if (control && ["failed", "rejected", "unsupported", "read-only", "mismatch"].includes(control.status)) {
    throw new Error(control.reason ?? "");
  }
  return response;
}
