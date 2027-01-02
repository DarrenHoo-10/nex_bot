import type { CliSessionKey } from "../../../shared/cli-agents";

export type FloatMode = "orb" | "list" | "chat";
export interface FloatRect { x: number; y: number; width: number; height: number }
export type FloatLayout = { body: FloatRect; card?: FloatRect; preview?: FloatRect; right: boolean; edge?: boolean };
export type FloatEdge = "nw" | "ne" | "sw" | "se";
export interface FloatPreferences {
  enabled: boolean;
  snap: boolean;
  usage: boolean;
  period: "week" | "fiveHour";
  scope: "local" | "all";
  account: string;
  deviceId?: string;
}
export interface FloatSettingsBridge {
  read(): Promise<FloatPreferences>;
  update(patch: Partial<Omit<FloatPreferences, "deviceId">> & { resetPosition?: boolean }): Promise<FloatPreferences>;
  listen(callback: (value: FloatPreferences) => void): () => void;
}
export type FloatEvent =
  | { type: "init"; key?: CliSessionKey; dark: boolean; preferences: FloatPreferences; toggle: boolean; voice: boolean }
  | { type: "theme"; dark: boolean }
  | { type: "preferences"; preferences: FloatPreferences }
  | { type: "open"; key?: CliSessionKey }
  | { type: "toggle" | "voice" }
  | ({ type: "layout" } & FloatLayout);

export interface FloatBridge {
  listen(callback: (event: FloatEvent) => void): () => void;
  layout(view: { mode: FloatMode; preview: boolean; wide: boolean; cardHeight: number }): void;
  start(edge?: FloatEdge): void;
  move(): void;
  end(): void;
  main(key?: CliSessionKey): void;
  expired(version?: { loginGeneration?: number; tokenVersion?: number }): void;
}
