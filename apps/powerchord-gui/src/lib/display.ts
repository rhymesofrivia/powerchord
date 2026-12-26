import type {
  TelemetrySnapshot,
  SystemSnapshot,
  GuiStateResponse,
} from "./types";
export const priorities = {
  power: "Maksimum Tasarruf",
  balance_power: "Dengeli Pil",
  balance_performance: "Dengeli Performans",
  performance: "Tam Performans",
};
export const gpuName = (name: string) =>
  name.replace("GeForce ", "").replace(" Laptop GPU", "");
export const power = (t: TelemetrySnapshot) =>
  (t.dgpu_power_state === "d3-cold" ? 0 : t.dgpu_power_w).toFixed(1) + " W";
export interface SettingsProps {
  snapshot: SystemSnapshot;
  locked: boolean;
  write: (action: () => Promise<GuiStateResponse>) => Promise<void>;
}
export const profiles = {
  low: "Düşük",
  medium: "Orta",
  "max-llm": "Verimli Yüksek",
  max: "Unleashed",
};
