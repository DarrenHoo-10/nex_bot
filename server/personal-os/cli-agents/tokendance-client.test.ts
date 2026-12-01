import http from "node:http";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TokenDanceClient, tokendanceConfigFromEnv } from "./tokendance-client.ts";

const closers: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  vi.restoreAllMocks();
  for (const close of closers.splice(0).reverse()) await close();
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
      res.end(
        JSON.stringify({
          userId: "u1",
          sessionToken: "sess-tok",
          grantToken: "grant-tok",
          expiresAt: "2026-12-01T00:00:00Z",
        }),
      );
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    closers.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
    const addr = server.address();
    if (!addr || typeof addr === "string") throw new Error("unexpected address");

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
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ message: "not found" }), { status: 404 }),
    );
    const client = new TokenDanceClient({
      baseUrl: "https://example.invalid/token-dance",
      internalSecret: "test-secret",
    });
    const res = await client.getActivity({ nexUserId: "nex-1" }, { range: "30d" }, []);
    expect(res.configured).toBe(true);
    expect(res.supported).toBe(false);
    expect(res.items).toEqual([]);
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
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ devices: [{ installationId: "ins-test", quotas }] }), { status: 200 }),
    );
    const client = new TokenDanceClient({ baseUrl: "https://example.invalid", internalSecret: "test-secret" });
    const result = await client.getQuotas({ nexUserId: "nex-1" }, {}, []);
    expect(result.devices[0]?.agents).toMatchObject([
      { status: "ready", windows: [{ usedPercent: 57, pace: "ok", burnRatePerHour: 2 }] },
      { status: "stale", windows: [{ usedPercent: 57, pace: "idle", burnRatePerHour: null }] },
      { status: "expired", windows: [] },
      { status: "expired", windows: [] },
    ]);
  });
});
