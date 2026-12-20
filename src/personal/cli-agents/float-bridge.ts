import type { CliSessionKey } from "../../../shared/cli-agents";

export type FloatMode = "orb" | "bar" | "list" | "chat";
export interface FloatRect { x: number; y: number; width: number; height: number }
export type FloatLayout = { body: FloatRect; preview?: FloatRect; right: boolean; edge?: boolean };
export type FloatEdge = "nw" | "ne" | "sw" | "se";
export type FloatEvent =
  | { type: "init"; key?: CliSessionKey; dark: boolean; permanent: boolean; toggle: boolean; voice: boolean }
  | { type: "theme"; dark: boolean }
  | { type: "dock"; permanent: boolean }
  | { type: "open"; key?: CliSessionKey }
  | { type: "toggle" | "voice" | "list" }
  | ({ type: "layout" } & FloatLayout);

export interface FloatBridge {
  listen(callback: (event: FloatEvent) => void): () => void;
  layout(view: { mode: FloatMode; preview: boolean; wide: boolean; barWidth: number; tucked?: boolean }): void;
  start(edge?: FloatEdge): void;
  move(): void;
  end(): void;
  menu(): void;
  main(): void;
  expired(version?: { loginGeneration?: number; tokenVersion?: number }): void;
}
