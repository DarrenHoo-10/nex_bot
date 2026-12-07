import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import type { CliStatsQuotaAgent, CliStatsQuotaWindow } from "../../../shared/cli-stats";
import { buildQuotaProviders, composeTelemetry, type ComposerTelemetryData } from "./composer-telemetry";
import { ContextTelemetryPopover } from "./ComposerTelemetry";

it("shows the weekly quota once and rounds both context TPS readings to the same integer", () => {
  const weekly = { label: "周额度", windowMinutes: 10080, usedPercent: 23, remainingPercent: 77, resetsIn: "6d21h", pace: "idle" as const };
  const telemetry: ComposerTelemetryData = {
    weekly, providers: [{ id: "codex", label: "Codex", harnessId: "codex", statusLabel: "充裕", statusTone: "ok", windows: [weekly] }],
    liveTps: null, ttftMs: null, cacheHitRate: null,
  };
  const render = (data: ComposerTelemetryData) => renderToStaticMarkup(createElement(ContextTelemetryPopover, { usage: undefined, telemetry: data }));
  const quotaOnly = render(telemetry);
  expect(quotaOnly).toContain("周额度");
  expect(quotaOnly.replace(/<[^>]*>/g, "").match(/77%/g)).toHaveLength(1);
  expect(quotaOnly).not.toContain("6d21h");
  expect(quotaOnly).not.toContain("na-ctx-rows");
  expect(quotaOnly).not.toContain("tok/s");
  expect(quotaOnly).not.toContain("na-tube-foot");
  const text = render({ ...telemetry, liveTps: 99.5 }).replace(/<[^>]*>/g, "");
  expect(text.match(/100 tok\/s/g)).toHaveLength(2);
});

it("shows only the current stream's speed and clears it when output or the session stops", () => {
  const running = { engine: "codex", deviceId: "device", online: true, state: "running" } as const;
  const local = { ttftMs: 100, liveTps: 60 };
  const telemetry = { ttftMs: 200, medianTps: 80, liveTps: 35, streaming: true };
  const read = (session: Parameters<typeof composeTelemetry>[2]) => composeTelemetry(undefined, local, session)?.liveTps;
  expect(read(running)).toBe(60);
  expect(read({ ...running, telemetry })).toBe(35);
  expect(read({ ...running, telemetry: { ...telemetry, liveTps: undefined } })).toBeNull();
  expect(read({ ...running, telemetry: { ...telemetry, streaming: false } })).toBeNull();
  expect(read({ ...running, telemetry: { medianTps: 80 } })).toBeNull();
  for (const state of ["idle", "waiting", "stopped"] as const) {
    expect(read({ ...running, state, telemetry })).toBeNull();
  }
  expect(read({ ...running, online: false, telemetry })).toBeNull();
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

it("keeps both Antigravity model groups visible and only borrows quota from a verified source", () => {
  const now = Date.parse("2026-12-01T02:00:00Z");
  const win = { label: "weekly", windowMinutes: 10080, usedPercent: 4, pace: "exhaust" as const };
  const agent = { harnessId: "codex", status: "ready", observedAt: new Date(now).toISOString(), windows: [win] };
  const quotas = { configured: true, devices: [
    { installationId: "win", deviceId: "win", osType: "windows", agents: [
      { ...agent, sources: [{ installationId: "win" }, { installationId: "mac" }] },
      { ...agent, harnessId: "antigravity", windows: [
        { ...win, provider: "Gemini Models" }, { ...win, provider: "Claude and GPT models" },
        { ...win, provider: "Gemini Models", label: "daily", windowMinutes: 1440 },
      ] },
    ] },
  ] };
  const local = buildQuotaProviders(quotas, "win", now);
  expect(local.find(p => p.id === "codex")).toMatchObject({ statusTone: "ok", weekly: { remainingPercent: 96 } });
  const agy = local.find(p => p.id === "gemini");
  expect(agy?.windows.map(w => w.label)).toEqual(["周额度 · Gemini Models", "周额度 · Claude and GPT models", "每日额度 · Gemini Models"]);
  expect(agy?.weekly).toBeUndefined();
  expect(buildQuotaProviders(quotas, "mac", now).map(p => p.id)).toEqual(["codex"]);
  expect(buildQuotaProviders(quotas, "unrelated", now)).toEqual([]);
  expect(buildQuotaProviders(quotas, "win", now + 30 * 60_000)).toEqual([]);
});
