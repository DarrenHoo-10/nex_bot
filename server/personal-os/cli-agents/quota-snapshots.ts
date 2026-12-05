import { createHash } from "node:crypto";
import { isFreshQuotaSample, quotaHarnessId, type CliStatsQuotaAgent, type CliStatsQuotaDeviceGroup, type CliStatsQuotaWindow } from "../../../shared/cli-stats.ts";
import type { CoreDeviceEntry } from "./tokendance-client.ts";

interface ReportedWindow {
  windowKey?: string;
  label?: string;
  provider?: string;
  usedPercent: number;
  windowMinutes: number;
  resetsAt?: number;
}

interface ReportedAgent {
  harnessId: string;
  observedAt: string | number;
  planName?: string | null;
  plan?: string | null;
  status: string;
  windows?: ReportedWindow[];
}

export interface ReportedQuotaDevice {
  installationId: string;
  deviceName?: string | null;
  osType?: string;
  quotas?: ReportedAgent[];
  agents?: ReportedAgent[];
}

const MINUTE = 60_000;
const MAX_AGE = 3 * 24 * 60 * MINUTE;
const CLOCK_SKEW = 5 * MINUTE;
const ACCOUNT_KEY = /^(codex-personal-v1|codex-member-v1|antigravity-user-v1|claude-member-v1|zcode-key-v1):([a-f0-9]{64}):(?:[\w-]*:)?[\w-]+$/;
const ACCOUNT_NAMESPACE: Record<string, string> = {
  antigravity: "antigravity-user-v1", "claude-code": "claude-member-v1", zcode: "zcode-key-v1",
};

function epochMs(raw?: number): number | undefined {
  if (!raw || !Number.isFinite(raw) || raw <= 0) return undefined;
  const ms = raw > 1e12 ? raw : raw * 1000;
  return Number.isFinite(new Date(ms).getTime()) ? ms : undefined;
}

function cyclePace(win: ReportedWindow, reset: number | undefined, now: number): CliStatsQuotaWindow["cyclePace"] {
  if (!reset) return undefined;
  const elapsed = 1 - (reset - now) / (win.windowMinutes * MINUTE);
  if (elapsed < 0.05 || elapsed >= 1) return undefined;
  const diff = win.usedPercent - elapsed * 100;
  return diff > 5 ? "ahead" : diff < -5 ? "behind" : undefined;
}

function snapshot(agent: ReportedAgent, observed: number, now: number): CliStatsQuotaAgent {
  const age = now - observed;
  const stale = !isFreshQuotaSample(observed, now);
  const fresh = !stale && (agent.status === "ready" || agent.status === "ok");
  const reported = (agent.windows ?? []).filter(w => Number.isInteger(w.windowMinutes) && w.windowMinutes > 0
    && Number.isFinite(w.usedPercent) && w.usedPercent >= 0 && w.usedPercent <= 100);
  const windows: CliStatsQuotaWindow[] = [];
  for (const w of reported) {
    const reset = epochMs(w.resetsAt);
    if (age >= MAX_AGE || (reset !== undefined && reset <= now)) continue;
    const defaultLabel = w.windowMinutes === 300 ? "five_hour" : w.windowMinutes === 10080 ? "weekly" : `${w.windowMinutes}m`;
    const label = w.label || w.windowKey;
    windows.push({
      label: label && !label.includes("-v1:") ? label : defaultLabel,
      provider: w.provider, windowMinutes: w.windowMinutes, usedPercent: w.usedPercent, resetsAt: reset,
      // Older clients still require pace. Reserve exhaustion for a measured full window.
      pace: !fresh ? "idle" : w.usedPercent === 100 ? "exhaust" : "ok",
      cyclePace: fresh ? cyclePace(w, reset, now) : undefined,
      burnRatePerHour: null, projectedExhaustAt: null,
    });
  }
  let status = agent.status;
  if (reported.length && !windows.length) status = "expired";
  else if (windows.length && stale) status = "stale";
  else if (!windows.length && (status === "ready" || status === "ok")) status = "unavailable";
  return {
    harnessId: agent.harnessId, plan: agent.planName ?? agent.plan ?? undefined, status, windows,
    observedAt: Number.isFinite(observed) ? new Date(observed).toISOString() : "",
  };
}

function accountReports(agent: ReportedAgent): { agent: ReportedAgent; identity?: string }[] {
  if (!agent.windows?.length) return [{ agent }];
  const plan = agent.planName ?? agent.plan ?? "";
  let namespace = ACCOUNT_NAMESPACE[agent.harnessId];
  if (agent.harnessId === "codex") {
    if (/^(free|go|plus|pro|prolite|promax)$/i.test(plan)) namespace = "codex-personal-v1";
    if (/^(team|business|enterprise|edu)$/i.test(plan)) namespace = "codex-member-v1";
  }
  // One ZCode installation can report both its GLM and Z.ai accounts in a single snapshot.
  const parts = new Map<string, { identity?: string; provider?: string; windows: ReportedWindow[] }>();
  for (const window of agent.windows) {
    const match = ACCOUNT_KEY.exec(window.windowKey ?? "");
    const identity = match && match[1] === namespace ? `${match[1]}:${match[2]}` : undefined;
    const provider = agent.harnessId === "zcode" ? window.provider : undefined;
    const key = JSON.stringify([identity, provider]);
    const part = parts.get(key);
    if (part) part.windows.push(window);
    else parts.set(key, { identity, provider, windows: [window] });
  }
  return [...parts.values()].map(({ identity, provider, windows }) => {
    const name = provider && plan.includes(" / ")
      ? plan.split(" / ").find(p => p === provider || p.startsWith(provider + " ")) ?? provider : plan;
    return { identity, agent: { ...agent, windows, planName: name || undefined } };
  });
}

export function quotaDeviceGroups(
  reports: ReportedQuotaDevice[], coreDevices: CoreDeviceEntry[], installationId: string | undefined, now: number, ownerId: string,
): CliStatsQuotaDeviceGroup[] {
  const core = new Map(coreDevices.map(d => [d.tokendanceInstallationId, d]));
  const groups: CliStatsQuotaDeviceGroup[] = [];
  type Sample = { agent: ReportedAgent; group: CliStatsQuotaDeviceGroup; observed: number };
  const accounts = new Map<string, Sample[]>();
  for (const report of reports) {
    const device = core.get(report.installationId);
    const group: CliStatsQuotaDeviceGroup = {
      installationId: report.installationId, deviceId: device?.id, deviceName: device?.name ?? report.deviceName ?? undefined,
      osType: report.osType || device?.platform || "unknown", online: device?.online, agents: [],
    };
    groups.push(group);
    for (const raw of report.quotas ?? report.agents ?? []) {
      const observed = typeof raw.observedAt === "number" ? epochMs(raw.observedAt) ?? NaN : Date.parse(raw.observedAt);
      for (const { agent, identity } of accountReports({ ...raw, harnessId: quotaHarnessId(raw.harnessId) })) {
        if (identity) {
          const sample = { agent, group, observed };
          const samples = accounts.get(identity);
          if (samples) samples.push(sample);
          else accounts.set(identity, [sample]);
          continue;
        }
        group.agents.push(snapshot(agent, observed, now));
      }
    }
  }
  const sampleTime = (s: Sample) => Number.isFinite(s.observed) && s.observed <= now + CLOCK_SKEW ? s.observed : -Infinity;
  for (const [identity, samples] of accounts) {
    samples.sort((a, b) => sampleTime(b) - sampleTime(a) || a.group.installationId.localeCompare(b.group.installationId));
    const newest = samples[0]!;
    const recent = samples.filter(s => sampleTime(s) > now - MAX_AGE);
    const sources = recent.length ? recent : [newest];
    const target = installationId ? sources.find(s => s.group.installationId === installationId) : newest;
    if (!target) continue;
    // Select the entire newest report before removing reset windows. Never resurrect an old 5h window.
    const row = snapshot(newest.agent, newest.observed, now);
    row.accountId = createHash("sha256").update(JSON.stringify([ownerId, identity])).digest("hex").slice(0, 24);
    row.sources = [...new Map(sources.map(({ group: { installationId, deviceId, deviceName } }) =>
      [installationId, { installationId, deviceId, deviceName }])).values()];
    target.group.agents.push(row);
  }
  return groups.filter(g => (!installationId || g.installationId === installationId) && g.agents.length > 0);
}
