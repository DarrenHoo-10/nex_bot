import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import type { CliStatsQuotaAgent, CliStatsQuotaWindow } from "../../../shared/cli-stats";
import { buildQuotaProviders, type ComposerTelemetryData } from "./composer-telemetry";
import { ContextTelemetryPopover } from "./ComposerTelemetry";

it("shows the weekly quota once and rounds both context TPS readings to the same integer", () => {
  const weekly = { label: "周额度", windowMinutes: 10080, usedPercent: 23, remainingPercent: 77, resetsIn: "6d21h", pace: "idle" as const };
  const telemetry: ComposerTelemetryData = {
    weekly, providers: [{ id: "codex", label: "Codex", harnessId: "codex", statusLabel: "充裕", statusTone: "ok", windows: [weekly] }],
    avgTps: null, recentTps: null, ttftMs: null, cacheHitRate: null,
  };
  const render = (data: ComposerTelemetryData) => renderToStaticMarkup(createElement(ContextTelemetryPopover, { usage: undefined, telemetry: data }));
  const quotaOnly = render(telemetry);
  expect(quotaOnly).toContain("周额度");
  expect(quotaOnly.replace(/<[^>]*>/g, "").match(/77%/g)).toHaveLength(1);
  expect(quotaOnly).not.toContain("na-ctx-rows");
  const text = render({ ...telemetry, avgTps: 99.5 }).replace(/<[^>]*>/g, "");
  expect(text.match(/100 tok\/s/g)).toHaveLength(2);
});

it("keeps Antigravity groups with Antigravity and hides stale quota from the composer", () => {
  const window: CliStatsQuotaWindow = { label: "five_hour", windowMinutes: 300, usedPercent: 60, pace: "idle" };
  const agent = (harnessId: string, status: string, provider: string, usedPercent: number): CliStatsQuotaAgent => ({
    harnessId, status, observedAt: "2026-12-01T02:00:00Z", windows: [{ ...window, provider, usedPercent }],
  });
  const data = {
    configured: true,
    devices: [{
      installationId: "test", deviceId: "test", osType: "macos",
      agents: [agent("antigravity", "ready", "Claude and GPT models", 60),
        agent("claude-code", "ready", "Claude", 30),
        agent("codex", "stale", "OpenAI", 40)],
    }],
  };
  const providers = buildQuotaProviders(data, "test", Date.parse("2026-12-01T02:00:00Z"));
  expect(providers.find(row => row.id === "gemini")?.fiveHour?.usedPercent).toBe(60);
  expect(providers.find(row => row.id === "claude")?.fiveHour?.usedPercent).toBe(30);
  expect(providers.some(row => row.id === "codex")).toBe(false);
});
