import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { quotaHarnessAccounts } from "../../../shared/cli-stats.ts";
import { CoreStore } from "../store.ts";
import { quotaDeviceGroups } from "./quota-snapshots.ts";
import { CliAgentRoutes } from "./routes.ts";
import { TokenDanceClient, tokendanceConfigFromEnv } from "./tokendance-client.ts";
const closers = [];
afterEach(async () => {
    vi.restoreAllMocks();
    for (const close of closers.splice(0).reverse())
        await close();
});
describe("tokendanceConfigFromEnv", () => {
    it("reads ZeroTier connectHost and collector publicBaseUrl separately", () => {
        const cfg = tokendanceConfigFromEnv({
            NEX_TOKENDANCE_API_BASE_URL: "https://www.nexorai.com.cn/token-dance/",
            NEX_TOKENDANCE_CONNECT_HOST: "10.73.236.243",
            NEX_TOKENDANCE_PUBLIC_BASE_URL: "https://www.nexorai.com.cn/token-dance/",
            NEX_TOKENDANCE_INTERNAL_SECRET: "secret-value",
        });
        expect(cfg).toEqual({
            baseUrl: "https://www.nexorai.com.cn/token-dance",
            connectHost: "10.73.236.243",
            publicBaseUrl: "https://www.nexorai.com.cn/token-dance",
            internalSecret: "secret-value",
        });
    });
});
describe("TokenDanceClient", () => {
    it("routes S2S requests via connectHost while keeping publicBaseUrl for collector bootstrap", async () => {
        let seenHost = "";
        let seenPath = "";
        const server = http.createServer((req, res) => {
            seenHost = req.headers.host ?? "";
            seenPath = req.url ?? "";
            res.writeHead(200, { "Content-Type": "application/json" });
            res.end(JSON.stringify({
                userId: "u1",
                sessionToken: "sess-tok",
                grantToken: "grant-tok",
                expiresAt: "2026-12-01T00:00:00Z",
            }));
        });
        await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
        closers.push(() => new Promise((resolve) => server.close(() => resolve())));
        const addr = server.address();
        if (!addr || typeof addr === "string")
            throw new Error("unexpected address");
        const client = new TokenDanceClient({
            baseUrl: `http://tokendance.internal.test:${addr.port}/token-dance`,
            connectHost: "127.0.0.1",
            publicBaseUrl: "https://www.nexorai.com.cn/token-dance",
            internalSecret: "test-secret",
        });
        const boot = await client.bootstrapCollector({ nexUserId: "nex-1" }, "WinBox");
        expect(seenHost).toBe(`tokendance.internal.test:${addr.port}`);
        expect(seenPath).toBe("/token-dance/api/internal/nex/collector-bootstrap");
        expect(boot.apiBaseUrl).toBe("https://www.nexorai.com.cn/token-dance");
        expect(boot.sessionBearer).toBe("sess-tok");
        expect(boot.deviceGrantToken).toBe("grant-tok");
    });
    it("degrades gracefully when /api/internal/nex/activity returns 404", async () => {
        vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ message: "not found" }), { status: 404 }));
        const client = new TokenDanceClient({
            baseUrl: "https://example.invalid/token-dance",
            internalSecret: "test-secret",
        });
        const res = await client.getActivity({ nexUserId: "nex-1" }, { range: "30d" }, []);
        expect(res.configured).toBe(true);
        expect(res.supported).toBe(false);
        expect(res.items).toEqual([]);
    });
    it.each([200, 503])("distinguishes an empty trend from a failed trend (%i) without discarding the summary", async (status) => {
        vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => {
            const path = new URL(String(url)).pathname;
            if (path.endsWith("/trends/tokens"))
                return Response.json({ points: [] }, { status });
            return Response.json(path.endsWith("/summary") ? { metrics: { totalTokens: 100_000 } } : {});
        });
        const client = new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" });
        const result = await client.getOverview({ nexUserId: "nex-1" }, { range: "30d" }, []);
        expect(result.summary?.totalTokens).toBe(100_000);
        expect(result.trendUnavailable).toBe(status !== 200);
        expect(result.trendPoints).toEqual([]);
    });
    it("reuses today's summary only until Shanghai midnight even inside the GET cache TTL", async () => {
        const now = vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-12-01T15:59:58Z"));
        let summaries = 0;
        const summaryQueries = [];
        vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => {
            const parsed = new URL(String(url));
            if (!parsed.pathname.endsWith("/summary"))
                return Response.json({});
            summaryQueries.push(parsed.search);
            return Response.json({ metrics: { totalTokens: ++summaries === 1 ? 100_000 : 0 } });
        });
        const client = new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" });
        const today = () => client.getOverview({ nexUserId: "nex-1" }, { range: "today" }, []);
        expect((await today()).summary?.totalTokens).toBe(100_000);
        expect((await today()).summary?.totalTokens).toBe(100_000);
        now.mockReturnValue(Date.parse("2026-12-01T16:00:01Z"));
        expect((await today()).summary?.totalTokens).toBe(0);
        expect(summaries).toBe(2);
        expect(summaryQueries).toEqual([
            "?range=custom&from=2026-12-01&to=2026-12-01",
            "?range=custom&from=2026-12-02&to=2026-12-02",
        ]);
    });
    it("drops reset windows and stops presenting old samples as ready", async () => {
        const now = Date.parse("2026-12-01T02:00:00Z");
        vi.spyOn(Date, "now").mockReturnValue(now);
        const active = { usedPercent: 57, windowMinutes: 10080, resetsAt: (now + 60_000) / 1000, pace: "ok", burnRatePerHour: 2 };
        const reset = { usedPercent: 40, windowMinutes: 300, resetsAt: now, pace: "ok" };
        const quotas = [
            { harnessId: "codex", status: "ready", observedAt: now, windows: [reset, active] },
            { harnessId: "antigravity", status: "ready", observedAt: now - 30 * 60_000, windows: [active] },
            { harnessId: "zcode", status: "ready", observedAt: now - 3 * 24 * 60 * 60_000, windows: [active] },
            { harnessId: "claude-code", status: "ready", observedAt: now, windows: [reset] },
        ];
        vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ devices: [{ installationId: "ins-test", quotas }] }), { status: 200 }));
        const client = new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" });
        const result = await client.getQuotas({ nexUserId: "nex-1" }, {}, []);
        expect(result.devices[0]?.agents).toMatchObject([
            { status: "ready", windows: [{ usedPercent: 57, pace: "ok", cyclePace: "behind", burnRatePerHour: null }] },
            { status: "stale", windows: [{ usedPercent: 57, pace: "idle", burnRatePerHour: null }] },
            { status: "expired", windows: [] },
            { status: "expired", windows: [] },
        ]);
        expect(result.devices[0]?.agents[1]?.windows[0]?.cyclePace).toBeUndefined();
    });
    it("uses the whole latest verified personal Codex reading across sources, including in a device filter", async () => {
        const now = Date.parse("2026-12-01T02:00:00Z");
        vi.spyOn(Date, "now").mockReturnValue(now);
        const account = "a".repeat(64);
        const reading = (installationId, plan, observedAt, keys, used) => ({
            installationId, quotas: [{ harnessId: "codex", plan, status: "ready", observedAt, windows: keys.map((key) => ({
                        windowKey: key, windowMinutes: key.endsWith("weekly") ? 10080 : 300, usedPercent: used,
                        resetsAt: now + 6.99 * 86400_000, pace: "exhaust", burnRatePerHour: 4.2, projectedExhaustAt: now + 23 * 3600_000,
                    })) }],
        });
        const week = `codex-personal-v1:${account}:weekly`;
        const reports = [
            reading("mac", "pro", now - 3600_000, [week, `codex-personal-v1:${account}:five_hour`], 1),
            reading("win", "pro", now, [week], 6),
            reading("legacy", "pro", now, ["weekly"], 90),
            reading("team", "team", now, [week], 50),
            reading("other", "pro", now, [week.replace(account, "b".repeat(64))], 42),
        ];
        const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ devices: reports })));
        const client = new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" });
        const owner = { nexUserId: "owner" };
        const all = await client.getQuotas(owner, {}, []);
        expect(all.devices.map(g => g.installationId)).toEqual(["win", "legacy", "team", "other"]);
        const merged = all.devices[0].agents[0];
        expect(merged.sources?.map(s => s.installationId)).toEqual(["win", "mac"]);
        expect(merged.windows).toHaveLength(1);
        expect(merged.windows[0]).toMatchObject({ label: "weekly", usedPercent: 6, pace: "ok", projectedExhaustAt: null, resetsAt: reports[1].quotas[0].windows[0].resetsAt });
        expect(merged.windows[0]?.cyclePace).toBeUndefined();
        expect(JSON.stringify(all)).not.toContain(account);
        const filtered = await client.getQuotas(owner, { installationId: "mac" }, []);
        expect(filtered.devices.map(d => d.installationId)).toEqual(["mac"]);
        expect(filtered.devices[0]?.agents).toEqual([merged]);
        expect((await client.getQuotas(owner, { deviceId: "all" }, [])).devices).toEqual(all.devices);
        expect((await client.getQuotas(owner, { deviceId: "unlinked" }, [])).devices).toEqual([]);
        expect(fetch).toHaveBeenCalledTimes(1);
    });
    it("does not resurrect an already reset latest window or turn a missing measurement into zero", async () => {
        const now = Date.parse("2026-12-01T02:00:00Z");
        vi.spyOn(Date, "now").mockReturnValue(now);
        const win = { windowKey: `codex-personal-v1:${"a".repeat(64)}:weekly`, windowMinutes: 10080, usedPercent: 20 };
        const devices = [
            { installationId: "old", quotas: [{ harnessId: "codex", status: "ready", plan: "plus", observedAt: now - 600_000, windows: [{ ...win, resetsAt: now + 300_000 }] }] },
            { installationId: "new", quotas: [{ harnessId: "codex", status: "ready", plan: "plus", observedAt: now, windows: [{ ...win, resetsAt: now }] },
                    { harnessId: "antigravity", status: "ready", observedAt: now, windows: [{ ...win, usedPercent: null }] }] },
        ];
        vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ devices })));
        const client = new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" });
        const result = await client.getQuotas({ nexUserId: "owner" }, {}, []);
        expect(result.devices).toHaveLength(1);
        expect(result.devices[0]?.agents).toMatchObject([
            { harnessId: "antigravity", status: "unavailable", windows: [] },
            { harnessId: "codex", status: "expired", windows: [] },
        ]);
        const unread = quotaHarnessAccounts(result.devices).find(g => g.harnessId === "antigravity");
        expect(unread?.accounts).toHaveLength(0);
        expect(unread?.latestUnread?.status).toBe("unavailable");
    });
    it("groups accounts by harness across devices and keeps model groups, providers and members distinct", () => {
        const now = Date.parse("2026-12-02T00:00:00Z");
        const w = (marker, id, provider, usedPercent) => ({
            windowKey: `${marker}:${id.repeat(64)}:${provider.toLowerCase().replace(/\W/g, "_")}:weekly`,
            windowMinutes: 10080, provider, usedPercent, resetsAt: now + 86400_000,
        });
        const sample = (harnessId, plan, windows, observedAt = now) => ({ harnessId, plan, status: "ready", windows, observedAt });
        const gemini = w("antigravity-user-v1", "a", "Gemini", 4);
        const glm = w("zcode-key-v1", "b", "GLM", 12);
        const claude = w("claude-member-v1", "c", "Claude", 4);
        const team = w("codex-member-v1", "d", "OpenAI", 4);
        const reports = [
            { installationId: "win", quotas: [
                    sample("antigravity", "", [gemini, w("antigravity-user-v1", "a", "Claude and GPT", 0)]),
                    sample("zcode", "GLM Pro / Z.ai Max", [glm, w("zcode-key-v1", "e", "Z.ai", 84)]),
                    sample("claude-code", "pro", [claude]), sample("codex", "team", [team]),
                ] },
            { installationId: "mac", quotas: [
                    sample("agy", "", [gemini], now - 120_000), sample("zcode", "GLM Pro", [{ ...glm, usedPercent: 17 }], now + 1000),
                    sample("claude-code", "pro", [claude], now - 120_000), sample("codex", "team", [w("codex-member-v1", "f", "OpenAI", 4)]),
                ] },
            { installationId: "other", quotas: [
                    sample("antigravity", "", [w("antigravity-user-v1", "b", "Gemini", 4)]),
                    sample("claude-code", "pro", [{ ...claude, windowKey: "weekly" }]), sample("codex", "", []),
                ] },
            { installationId: "retired", quotas: [sample("antigravity", "", [gemini], now - 4 * 86400_000)] },
        ];
        const project = (inputs, owner = "owner") => quotaHarnessAccounts(quotaDeviceGroups(inputs, [], undefined, now, owner));
        const groups = project(reports);
        expect(groups.map(g => [g.harnessId, g.accounts.length])).toEqual([
            ["antigravity", 2], ["claude-code", 2], ["codex", 2], ["zcode", 2],
        ]);
        const agy = groups[0].accounts.find(a => a.sources.length === 2);
        expect(agy.sources.map(s => s.installationId)).toEqual(["win", "mac"]);
        expect(agy.agent.windows.map(v => v.provider)).toEqual(["Gemini", "Claude and GPT"]);
        expect(groups[1].accounts.filter(a => a.agent.accountId)).toHaveLength(1);
        expect(groups[2].accounts.every(a => a.agent.accountId)).toBe(true);
        const zcode = groups[3].accounts;
        expect(zcode.find(a => a.agent.plan === "GLM Pro")?.agent.windows.map(v => v.usedPercent)).toEqual([17]);
        expect(zcode.find(a => a.agent.plan === "Z.ai Max")?.agent.windows.map(v => v.usedPercent)).toEqual([84]);
        const ids = (input) => input.flatMap(g => g.accounts.map(a => a.id));
        expect(ids(project([...reports].reverse()))).toEqual(ids(groups));
        expect(ids(project(reports, "another-owner"))).not.toContain(agy.id);
        expect(JSON.stringify(groups)).not.toContain("antigravity-user-v1");
    });
    it("propagates collectorError onto merged and core-only devices in overview responses", async () => {
        vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => {
            const pathname = new URL(String(url)).pathname;
            if (pathname.endsWith("/devices")) {
                return Response.json({
                    devices: [{ installationId: "ins_win_12345678", deviceName: "WinBox", osType: "windows" }],
                });
            }
            if (pathname.endsWith("/summary"))
                return Response.json({ metrics: { totalTokens: 0 } });
            return Response.json({});
        });
        const client = new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" });
        const overview = await client.getOverview({ nexUserId: "nex-1" }, { range: "30d" }, [
            {
                id: "dev-win",
                name: "WinBox",
                platform: "windows",
                online: true,
                tokendanceInstallationId: "ins_win_12345678",
                collectorOwner: "nexbot",
                collectorError: "register_conflict",
            },
            {
                id: "dev-mac",
                name: "Mac Mini",
                platform: "macos",
                online: true,
                collectorOwner: "none",
                collectorError: "lock_held",
            },
        ]);
        expect(overview.devices).toEqual([
            expect.objectContaining({
                installationId: "ins_win_12345678",
                deviceId: "dev-win",
                collectorError: "register_conflict",
            }),
            expect.objectContaining({
                installationId: "dev-mac",
                deviceId: "dev-mac",
                deviceName: "Mac Mini",
                collectorError: "lock_held",
            }),
        ]);
    });
});
describe("CliAgentRoutes stats account diagnostics", () => {
    it("distinguishes unconfigured TokenDance from an unlinked NexorAI workspace account", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-stats-routes-"));
        closers.push(() => rmSync(dir, { recursive: true, force: true }));
        const store = new CoreStore(dir, randomBytes(32), "synthetic-stats-token");
        closers.push(() => store.close());
        const unconfiguredRoutes = new CliAgentRoutes({}, store, {
            tokendance: new TokenDanceClient(undefined),
        });
        const configuredRoutes = new CliAgentRoutes({}, store, {
            tokendance: new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" }),
        });
        for (const pathname of [
            "/api/cli-agents/stats/overview",
            "/api/cli-agents/stats/models",
            "/api/cli-agents/stats/skills",
            "/api/cli-agents/stats/quotas",
            "/api/cli-agents/stats/activity",
        ]) {
            const unconfigured = await unconfiguredRoutes.handle({
                method: "GET",
                pathname,
                search: new URLSearchParams(),
                sessionId: "owner-session",
                owner: true,
            });
            expect(unconfigured?.status).toBe(200);
            expect(unconfigured?.body).toMatchObject({ configured: false });
            expect(unconfigured?.body?.error).toBeUndefined();
            const unlinked = await configuredRoutes.handle({
                method: "GET",
                pathname,
                search: new URLSearchParams(),
                sessionId: "owner-session",
                owner: true,
            });
            expect(unlinked?.status).toBe(200);
            expect(unlinked?.body).toMatchObject({
                configured: true,
                error: "当前工作区尚未关联 NexorAI 账号",
            });
        }
    });
});
