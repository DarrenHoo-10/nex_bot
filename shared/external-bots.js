export const externalBotPlatforms = ["grok", "muse", "dot"];
export const EXTERNAL_BOT_PLATFORMS = [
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
];
/** A signal-hook external bot (e.g. Muse) is considered live while heartbeats arrive within 2 minutes. */
export const EXTERNAL_SIGNAL_LIVE_MS = 120_000;
export function isExternalSignalLive(signalLastSeenAt, nowMs = Date.now()) {
    return typeof signalLastSeenAt === "number" && Number.isFinite(signalLastSeenAt) && nowMs - signalLastSeenAt < EXTERNAL_SIGNAL_LIVE_MS;
}
export function externalBotPlatformMeta(platform) {
    return EXTERNAL_BOT_PLATFORMS.find((item) => item.id === platform);
}
export function isExternalBotPlatform(value) {
    return typeof value === "string" && externalBotPlatforms.includes(value);
}
