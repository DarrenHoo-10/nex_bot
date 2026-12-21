export const externalBotPlatforms = ["grok", "muse"] as const;
export type ExternalBotPlatform = (typeof externalBotPlatforms)[number];

export type ExternalBotWakeStatus = "none" | "active" | "failed" | "disabled";

export interface ExternalBotPlatformMeta {
  id: ExternalBotPlatform;
  name: string;
  vendor: string;
  subtitle: string;
  supportsCloudComputer: boolean;
  supportsWebhookWake: boolean;
}

export const EXTERNAL_BOT_PLATFORMS: readonly ExternalBotPlatformMeta[] = [
  {
    id: "grok",
    name: "Grok Bot",
    vendor: "xAI",
    subtitle: "xAI · 自动关联云电脑",
    supportsCloudComputer: true,
    supportsWebhookWake: true,
  },
  {
    id: "muse",
    name: "Muse",
    vendor: "Meta",
    subtitle: "Meta · 个人云端助手",
    supportsCloudComputer: false,
    supportsWebhookWake: false,
  },
] as const;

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
  expiresAt: number;
}
