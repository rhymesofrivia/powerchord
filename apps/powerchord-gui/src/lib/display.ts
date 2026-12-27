import type {
  TelemetrySnapshot,
  SystemSnapshot,
  GuiStateResponse,
} from "./types";
export const gpuName = (name: string) =>
  name.replace("GeForce ", "").replace(" Laptop GPU", "");
export const power = (t: TelemetrySnapshot, m: { decimal: (n: number) => string }) =>
  m.decimal(t.dgpu_power_state === "d3-cold" ? 0 : t.dgpu_power_w) + " W";
export interface SettingsProps {
  snapshot: SystemSnapshot;
  locked: boolean;
  write: (action: () => Promise<GuiStateResponse>, setting?: "keyboard") => Promise<void>;
}
