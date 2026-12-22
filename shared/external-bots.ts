export const externalBotPlatforms = ["grok", "muse", "dot"] as const;
export type ExternalBotPlatform = (typeof externalBotPlatforms)[number];

export type ExternalBotWakeStatus = "none" | "active" | "failed" | "disabled";

export interface ExternalBotPlatformMeta {
  id: ExternalBotPlatform;
  name: string;
  vendor: string;
  subtitle: string;
  supportsCloudComputer: boolean;
  supportsWebhookWake: boolean;
  supportsSignalHooks: boolean;
}

export const EXTERNAL_BOT_PLATFORMS: readonly ExternalBotPlatformMeta[] = [
  {
    id: "grok",
    name: "Grok Bot",
    vendor: "xAI",
    subtitle: "xAI · 自动关联云电脑",
    supportsCloudComputer: true,
    supportsWebhookWake: true,
    supportsSignalHooks: false,
  },
  {
    id: "muse",
    name: "Muse",
    vendor: "Meta",
    subtitle: "Meta · 实时监听助手",
    supportsCloudComputer: false,
    supportsWebhookWake: false,
    supportsSignalHooks: true,
  },
  {
    id: "dot",
    name: "Dot",
    vendor: "OpenAI",
    subtitle: "OpenAI · 定时巡检助手",
    supportsCloudComputer: false,
    supportsWebhookWake: false,
    supportsSignalHooks: false,
  },
] as const;

/** A signal-hook external bot (e.g. Muse) is considered live while heartbeats arrive within 2 minutes. */
export const EXTERNAL_SIGNAL_LIVE_MS = 120_000;

export function isExternalSignalLive(signalLastSeenAt: number | null | undefined, nowMs = Date.now()): boolean {
  return typeof signalLastSeenAt === "number" && Number.isFinite(signalLastSeenAt) && nowMs - signalLastSeenAt < EXTERNAL_SIGNAL_LIVE_MS;
}

export function externalBotPlatformMeta(platform: unknown): ExternalBotPlatformMeta | undefined {
  return EXTERNAL_BOT_PLATFORMS.find((item) => item.id === platform);
}

export function isExternalBotPlatform(value: unknown): value is ExternalBotPlatform {
  return typeof value === "string" && externalBotPlatforms.includes(value as ExternalBotPlatform);
}

export interface ExternalBotView {
  botId: string;
  platform: ExternalBotPlatform;
  linkedDeviceId: string | null;
  wakeStatus: ExternalBotWakeStatus;
  wakeError: string | null;
  lastWakeAt: number | null;
  checkinEveryMinutes: number | null;
  lastSeenAt: number | null;
  signalLastSeenAt: number | null;
}

export interface ExternalBotPairingStart {
  platform: ExternalBotPlatform;
  code: string;
  connectUrl: string;
  instruction: string;
  expiresAt: number;
}

export interface ExternalBotPairingStatus {
  code: string;
  platform: ExternalBotPlatform;
  status: "pending" | "paired" | "expired";
  botId?: string;
  botName?: string;
  linkedDeviceId?: string | null;
  wakeStatus?: ExternalBotWakeStatus;
  wakeError?: string | null;
  signalLastSeenAt?: number | null;
  checkinEveryMinutes?: number | null;
  expiresAt: number;
}
