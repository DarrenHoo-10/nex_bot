import { describe, expect, it } from "vitest";
import type { CliStatsOverviewResponse } from "../../../shared/cli-stats";
import { buildQuotaAccounts } from "./composer-telemetry";
import type { FloatPreferences } from "./float-bridge";
import { floatAccount, floatTokens, remainingLabel } from "./float-usage";

const prefs: FloatPreferences = { enabled: true, usage: true, snap: true, scope: "local", period: "week", account: "", deviceId: "win" };
function overview(n: number, installationId = "collector") {
  return { configured: true, deviceId: "win", installationId, summary: { totalTokens: n } } as CliStatsOverviewResponse;
}

describe("floating usage", () => {
  it.each([[0, "0"], [987, "987"], [1_000, "1K"], [12_400, "12.4K"], [999_500, "999.5K"],
    [999_999, "999.9K"], [1_000_000, "1M"], [2_300_000, "2.3M"], [999_999_999, "999.9M"],
    [1_000_000_000, "1B"], [3_600_000_000, "3.6B"]] as const)("compacts %i to %s", (n, label) => {
    expect(floatTokens(overview(n), prefs)).toBe(label);
  });
  it("does not relabel an unfiltered sum as local or turn missing data into zero", () => {
    expect(floatTokens(null, prefs)).toBe("—");
    expect(floatTokens(overview(0, ""), prefs)).toBe("—");
    expect(floatTokens(overview(12_400, "all"), prefs)).toBe("—");
    expect(floatTokens(overview(12_400, "all"), { ...prefs, scope: "all" })).toBe("12.4K");
    expect(floatTokens(overview(10), { ...prefs, deviceId: "different" })).toBe("—");
    expect(floatTokens({ ...overview(10), error: "unavailable" }, prefs)).toBe("—");
    expect([undefined, 0, 0.4, 4.8, 25, 100].map(remainingLabel)).toEqual(["—", "0%", "<1%", "5%", "25%", "100%"]);
  });
  it("uses an unambiguous account with the selected window and never silently replaces a pinned one", () => {
    const now = Date.now();
    const devices = ["mac", "win"].map(deviceId => ({
      installationId: deviceId, deviceId, osType: deviceId, agents: [{
        harnessId: "codex", accountId: deviceId, status: "ready", observedAt: new Date(now).toISOString(),
        windows: [{ label: "week", windowMinutes: 10080, usedPercent: 35, pace: "ok" as const }],
      }],
    }));
    const accounts = buildQuotaAccounts({ configured: true, devices }, "win", now);
    expect(floatAccount(accounts, prefs)?.accountId).toBe("win");
    expect(floatAccount(accounts, { ...prefs, period: "fiveHour" })).toBeUndefined();
    expect(floatAccount(accounts.map(a => ({ ...a, onDevice: true })), prefs)).toBeUndefined();
    expect(floatAccount(accounts, { ...prefs, account: "missing" })).toBeUndefined();
    const mac = accounts.find(item => item.accountId === "mac")!;
    expect(floatAccount(accounts, { ...prefs, account: mac.id })).toBe(mac);
    expect(floatAccount(buildQuotaAccounts({ configured: true, devices }, "win", now + 31 * 60_000), prefs)?.live).toBe(false);
  });
});
