import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import type { CliStatsOverviewResponse, CliStatsQuotaAgent, CliStatsQuotaWindow } from "../../../shared/cli-stats";
import { buildQuotaAccounts, composeTelemetry, selectedQuota, type ComposerTelemetryData } from "./composer-telemetry";
import { ContextTelemetryPopover } from "./ComposerTelemetry";

it("shows the weekly quota once and rounds both context TPS readings to the same integer", () => {
  const weekly = { label: "周额度", windowMinutes: 10080, usedPercent: 23, remainingPercent: 77, resetsIn: "6d21h", pace: "idle" as const };
  const telemetry: ComposerTelemetryData = {
    accounts: [{ id: "codex", label: "Codex", harnessId: "codex", sources: "Desktop", onDevice: true, live: true,
      sampledAt: 0, weekly, statusLabel: "充裕", statusTone: "ok", windows: [weekly] }],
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

it("shows the active session's cache hits even without quotas and never substitutes workspace usage", () => {
  const overview = { configured: true, summary: { cacheHitRate: { value: 0.964 } } } as CliStatsOverviewResponse;
  const workspace = { overview, quotas: null, refresh() {} };
  const session = { engine: "zcode", deviceId: "mac", online: true, state: "running" } as const;
  const usage = { used: 83_985, window: 272_000, cacheHitRate: 0.875 };
  const telemetry = composeTelemetry(workspace, undefined, { ...session, context: usage });
  const popup = renderToStaticMarkup(createElement(ContextTelemetryPopover, { usage, telemetry }));
  expect(popup).toContain("31%");
  expect(popup).toContain("87.5%");
  expect(popup).not.toContain("96.4%");
  expect(composeTelemetry(workspace, undefined, session)?.cacheHitRate).toBeNull();
  const rate = (cacheHitRate: number) => composeTelemetry(undefined, undefined, {
    ...session, context: { used: 420, cacheHitRate },
  })?.cacheHitRate;
  expect(rate(0)).toBe(0);
  expect(rate(1)).toBe(100);
  expect(rate(1.1)).toBeUndefined();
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

it("keeps Antigravity groups together and shows older samples with the same quota summary", () => {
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
  const accounts = buildQuotaAccounts(data, "test", Date.parse("2026-12-01T02:00:00Z"));
  expect(accounts.find(row => row.harnessId === "antigravity")?.fiveHour?.usedPercent).toBe(60);
  expect(accounts.find(row => row.harnessId === "claude-code")?.fiveHour?.usedPercent).toBe(30);
  expect(accounts.find(row => row.harnessId === "codex")).toMatchObject({
    live: false, fiveHour: { remainingPercent: 60 }, statusLabel: "充裕", windows: [{ remainingPercent: 60 }],
  });
});

it("lists all accounts but only associates a device using a verified source", () => {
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
  const local = buildQuotaAccounts(quotas, "win", now);
  expect(local.find(p => p.harnessId === "codex")).toMatchObject({ statusTone: "ok", weekly: { remainingPercent: 96 } });
  const agy = local.find(p => p.harnessId === "antigravity");
  expect(agy?.windows.map(w => w.label)).toEqual(["周额度 · Gemini Models", "周额度 · Claude and GPT models", "每日额度 · Gemini Models"]);
  expect(agy?.weekly).toBeUndefined();
  const mac = buildQuotaAccounts(quotas, "mac", now);
  expect(mac).toHaveLength(2);
  expect(mac.filter(p => p.onDevice).map(p => p.harnessId)).toEqual(["codex"]);
  const other = buildQuotaAccounts(quotas, "unrelated", now);
  expect(other).toHaveLength(2);
  expect(other.every(row => !row.onDevice)).toBe(true);
  const older = buildQuotaAccounts(quotas, "win", now + 30 * 60_000);
  expect(older.every(row => !row.live)).toBe(true);
  expect(older.find(row => row.harnessId === "codex")?.weekly?.remainingPercent).toBe(96);
});

it("keeps two accounts for the same engine separate and selects the local one first", () => {
  const devices = ["mac", "win"].map((id, i) => ({
    installationId: id, deviceId: id, osType: id, agents: [{
      accountId: id + "-account", harnessId: "codex", observedAt: new Date().toISOString(), status: "ready",
      windows: [{ label: "weekly", windowMinutes: 10080, usedPercent: i ? 45 : 10, pace: "ok" as const }],
    }],
  }));
  const workspace = { quotas: { configured: true, devices }, overview: null, refresh() {} };
  const session = { engine: "codex", deviceId: "win", online: true, state: "idle" } as const;
  const data = composeTelemetry(workspace, undefined, session)!;
  expect(data.accounts).toHaveLength(2);
  const mac = data.accounts.find(a => !a.onDevice)!;
  expect(selectedQuota(data)?.weekly?.remainingPercent).toBe(55);
  expect(selectedQuota(data, mac.id)?.weekly?.remainingPercent).toBe(90);
  const failed = composeTelemetry({ ...workspace, quotaError: true }, undefined, session)!;
  expect(failed.quotaMessage).toBe("刷新失败");
  expect(selectedQuota(failed)?.live).toBe(false);
  expect(selectedQuota(failed)?.weekly?.remainingPercent).toBe(55);
  const denied = composeTelemetry({ ...workspace, quotaDenied: true, refreshQuotas() {} }, undefined, session)!;
  expect(denied.accounts).toEqual([]);
  expect(denied.quotaMessage).toBe("无权查看额度");
  expect(denied.refreshQuotas).toBeUndefined();
  const empty = { ...workspace, quotas: null };
  expect(composeTelemetry({ ...empty, quotaLoading: true }, undefined, session)?.quotaMessage).toBeUndefined();
  expect(composeTelemetry({ ...empty, quotaError: true }, undefined, session)?.quotaMessage).toContain("读取失败");
  expect(composeTelemetry(empty, undefined, session)?.quotaMessage).toBeUndefined();
  const unconfigured = { ...empty, quotas: { configured: false, devices: [] } };
  expect(composeTelemetry(unconfigured, undefined, session)?.quotaMessage).toBeUndefined();
});

it("keeps unavailable and reset accounts selectable without reviving reset percentages", () => {
  const now = Date.now();
  const data = { configured: true, devices: [{
    installationId: "one", osType: "windows", agents: [
      { harnessId: "codex", observedAt: new Date(now).toISOString(), status: "ready",
        windows: [{ label: "weekly", windowMinutes: 10080, usedPercent: 21, resetsAt: now - 1, pace: "ok" as const }] },
      { harnessId: "claude-code", observedAt: new Date(now).toISOString(), status: "unavailable", windows: [] },
      { harnessId: "zcode", accountId: "known", observedAt: new Date(now).toISOString(), status: "auth_required", windows: [] },
    ],
  }] };
  const accounts = buildQuotaAccounts(data, "one", now);
  expect(accounts.map(a => a.statusLabel)).toEqual(["快照已过期", "需要登录"]);
  expect(accounts.every(a => !a.live && !a.windows.length)).toBe(true);
});
