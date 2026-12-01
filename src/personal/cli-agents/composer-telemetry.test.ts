import { expect, it } from "vitest";
import type { CliStatsQuotaAgent, CliStatsQuotaWindow } from "../../../shared/cli-stats";
import { buildQuotaProviders } from "./composer-telemetry";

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
