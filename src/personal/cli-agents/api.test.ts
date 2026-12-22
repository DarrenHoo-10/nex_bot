// The one line the page shows for a failed call: Core's wording when it sent
// some (a device's own refusal), else the standard text for the code.
import { afterEach, describe, expect, it, vi } from "vitest";
import * as previewEncoder from "./image-preview";
import { authorizeLocalCache, clearLocalCache, localCacheScope, readLocalCache, sentPreview } from "../local-content-cache";
import { CLI_ERROR_TEXT, CLI_OP_TIMEOUT_MS, CLI_TRANSLATION_POLICY_VERSION } from "../../../shared/cli-agents";
import { CliApiError, cliErrorText, cliRequestTimeoutMs, continueSession, fetchBranches, fetchItems, fetchTranslationPolicy, fetchTurnDetails, fetchSupervision, installHarness, saveSupervision, searchSessions, sendMessage, startSession, translateReply, uploadAttachment } from "./api";

const reply = (status: number, body: unknown) => vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify(body), { status })));

afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

it("installs on the selected device and rejects a mismatched result", async () => {
  const harness = { engine: "codex", installed: true, version: "1.2.3", canUpgrade: true, running: 0 };
  reply(200, harness);
  expect(await installHarness("vm", "codex")).toEqual(harness);
  expect(fetch).toHaveBeenCalledExactlyOnceWith("/api/cli-agents/harnesses/install", expect.objectContaining({
    method: "POST", body: JSON.stringify({ deviceId: "vm", engine: "codex" }),
  }));
  await expect(installHarness("vm", "agy")).rejects.toThrow("安装结果格式不对");
});

describe("send result", () => {
  const key = "dev:claude:abc";

  it("never falls back to a plain send when Core does not support regeneration", async () => {
    reply(404, { code: "not_found" });
    await expect(sendMessage(key, "编辑后的消息", { delivery: "send", clientMessageId: "c", requestId: "r", revisesMessageId: "u" })).rejects.toThrow();
    expect(fetch).toHaveBeenCalledExactlyOnceWith("/api/cli-agents/regenerate", expect.objectContaining({ method: "POST" }));
  });

  it("carries delivery and waiting from a session outside nex_bot's terminals", async () => {
    reply(200, { turn: 0, started: false, delivery: "unconfirmed", waiting: true });
    expect(await sendMessage(key, "hi")).toEqual({ turn: 0, started: false, delivery: "unconfirmed", waiting: true });
    reply(200, { turn: 0, started: false, delivery: "confirmed" });
    expect(await sendMessage(key, "hi")).toEqual({ turn: 0, started: false, delivery: "confirmed" });
  });

  it("distinguishes a native queue receipt from a started turn", async () => {
    const acknowledgment = { turn: 0, started: false, delivery: "unconfirmed", nativeQueued: true };
    reply(200, acknowledgment);
    expect(await sendMessage("dev:codex:abc", "hi")).toEqual(acknowledgment);
  });

  it("stays as it was for a terminal send, and ignores values it does not know", async () => {
    reply(200, { turn: 3, started: true });
    expect(await sendMessage(key, "hi")).toEqual({ turn: 3, started: true });
    reply(200, { turn: 1, delivery: "maybe", waiting: "yes" });
    expect(await sendMessage(key, "hi")).toEqual({ turn: 1 });
  });
});

describe("supervision settings", () => {
  it("reads all six switches, taking the global value over the default", async () => {
    reply(200, { defaults: { transientRetry: true, usageLimit: false, wakeup: false, triage: false, decide: false, wake: false }, global: { triage: true, wake: true }, workspaces: [], actions: [] });
    expect((await fetchSupervision()).settings).toEqual({ transientRetry: true, usageLimit: false, wakeup: false, triage: true, decide: false, wake: true });
  });

  it("falls back to the defaults of this page when Core sends none", async () => {
    reply(200, {});
    expect((await fetchSupervision()).settings).toEqual({ transientRetry: true, usageLimit: false, wakeup: false, triage: false, decide: false, wake: false });
  });

  it("saves only the switch that changed", async () => {
    const fetchMock = vi.fn(async () => new Response(JSON.stringify({ defaults: {}, global: { decide: true } }), { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    const view = await saveSupervision({ decide: true });
    expect(view.settings.decide).toBe(true);
    const calls = fetchMock.mock.calls as unknown as Array<[string, RequestInit]>;
    expect(calls[0][0]).toBe("/api/cli-agents/supervision");
    expect(calls[0][1]).toMatchObject({ method: "PUT", body: JSON.stringify({ settings: { decide: true } }) });
  });
});

describe("error wording", () => {
  const key = "dev:claude:abc";

  it("shows the device's own message for a refused send", async () => {
    reply(409, { error: "电脑上有人正在输入", code: "busy" });
    const error = await sendMessage(key, "hi").catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(CliApiError);
    expect(error).toMatchObject({ code: "busy", status: 409 });
    expect(cliErrorText(error)).toBe("电脑上有人正在输入");
  });

  it("falls back to the standard text when Core sent none", async () => {
    reply(409, { code: "busy" });
    const error = await sendMessage(key, "hi").catch((cause: unknown) => cause);
    expect(cliErrorText(error)).toBe(CLI_ERROR_TEXT.busy);
    expect(cliErrorText(new CliApiError("raw", "device_offline", 502))).toBe(CLI_ERROR_TEXT.device_offline);
    expect(cliErrorText(new CliApiError("raw", "busy", 409, "  "))).toBe(CLI_ERROR_TEXT.busy);
  });

  it("keeps the message of an error without a code", async () => {
    reply(500, { error: "服务异常" });
    const error = await sendMessage(key, "hi").catch((cause: unknown) => cause);
    expect(cliErrorText(error)).toBe("服务异常");
    expect(cliErrorText(new Error(""), "操作失败")).toBe("操作失败");
  });
});

describe("search, launch options and attachments", () => {
  const key = "dev:claude:abc";
  const capture = (body: unknown, status = 200) => {
    const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) => new Response(JSON.stringify(body), { status }));
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  };

  it("requests the conversation projection but accepts a classic page from an older Core", async () => {
    const user = { kind: "user", id: "u", ts: 1, text: "检查" };
    const projected = { ...user, turnId: "start:1", turnInfo: { state: "running", startedAt: 1, hasDetails: true, revision: "r1" } };
    const mock = capture({ view: "conversation", items: [projected], epoch: 3, more: true });
    expect(await fetchItems(key, "raw/1")).toMatchObject({ view: "conversation", items: [projected], epoch: 3, more: true });
    expect(mock.mock.calls[0][0]).toBe(`/api/cli-agents/items?key=${encodeURIComponent(key)}&view=conversation&before=raw%2F1`);
    capture({ items: [user], more: false });
    expect(await fetchItems(key)).toEqual({ items: [user], more: false });
  });

  it("preserves Core translation tags and rejects obsolete policies and malformed metadata", async () => {
    const tag = { verdict: "chinese", offerManual: false, decidedBy: "jev", decision: "skip",
      policyVersion: CLI_TRANSLATION_POLICY_VERSION, sourceHash: "a".repeat(64), confidence: 0.98 };
    const temporary = { ...tag, decidedBy: "rule", retryAt: Date.now() + 30_000 };
    capture({ items: [], more: false, translationEnabled: true, translationAuto: true, translationVerdicts: {
      valid: tag, temporary, old: { ...tag, policyVersion: 1 }, corrupt: { ...tag, sourceHash: "invalid" },
      invalidRetry: { ...temporary, retryAt: "later" }, invalidScore: { ...tag, confidence: 1.9 },
    } });
    const page = await fetchItems(key);
    expect(page.translationVerdicts).toEqual({ valid: tag, temporary });
    expect(page.translationAuto).toBe(true);
    capture({ selection: { connectionId: "c1", model: "m1" }, version: 1, available: true });
    expect(await fetchTranslationPolicy()).toEqual({ enabled: true, auto: false });
    capture({ selection: { connectionId: "c1", model: "m1" }, version: 1, available: true, auto: true });
    expect(await fetchTranslationPolicy()).toEqual({ enabled: true, auto: true });
  });

  it("scopes detail reads by turn and epoch, rejecting classic, wrong-turn and rewound pages", async () => {
    const signal = new AbortController().signal;
    const mock = capture({ view: "detail", epoch: 7, items: [], more: false });
    await fetchTurnDetails(key, "anchor:1", 7, "t/2", signal);
    const [path, init] = mock.mock.calls[0];
    expect(Object.fromEntries(new URL(path, "https://local").searchParams)).toEqual({ key, view: "detail", turnId: "anchor:1", epoch: "7", before: "t/2" });
    expect(init?.signal?.aborted).toBe(false);
    for (const other of [{}, { view: "detail", epoch: 6 }, { view: "detail", epoch: 7, turnId: "other" }]) {
      capture({ items: [], ...other });
      await expect(fetchTurnDetails(key, "anchor:1", 7, undefined, signal)).rejects.toBeInstanceOf(CliApiError);
    }
  });

  it("searches with the query encoded, passes the abort signal and keeps only well-formed hits", async () => {
    const fetchMock = capture({ hits: [{ key, snippet: "…部署 main…" }, { key: "not a key", snippet: "x" }, { key, snippet: 5 }, null] });
    const controller = new AbortController();
    expect(await searchSessions("部署 main", controller.signal)).toEqual([{ key, snippet: "…部署 main…" }]);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(`/api/cli-agents/search?q=${encodeURIComponent("部署 main")}`);
    expect(init?.signal?.aborted).toBe(false);
    capture({});
    await expect(searchSessions("x")).rejects.toBeInstanceOf(CliApiError);
  });

  it("lets an aborted search reject with the abort, not as a connection failure", async () => {
    vi.stubGlobal("fetch", vi.fn(async (_url: string, init?: RequestInit) => {
      if (init?.signal?.aborted) throw new DOMException("aborted", "AbortError");
      return new Response("{}");
    }));
    const controller = new AbortController();
    controller.abort();
    const error = await searchSessions("x", controller.signal).catch((cause: unknown) => cause);
    expect(error).not.toBeInstanceOf(CliApiError);
    expect((error as Error).name).toBe("AbortError");
  });

  it("sends model and effort only when picked", async () => {
    const fetchMock = capture({ key });
    await startSession("dev", "claude", "/w", { model: "opus", effort: "high" });
    await startSession("dev", "claude", "/w", { branch: "dev" });
    await startSession("dev", "claude", "/w", { worktreeBranch: "nexagent/a1", worktreeBaseBranch: "release", worktreeName: "发布重构", requestId: "req-12345678" });
    await startSession("dev", "claude", "/w");
    await continueSession(key, { effort: "low" });
    await continueSession(key);
    const bodies = fetchMock.mock.calls.map(([, init]) => JSON.parse(String(init?.body)));
    expect(bodies).toEqual([
      { deviceId: "dev", engine: "claude", cwd: "/w", model: "opus", effort: "high" },
      { deviceId: "dev", engine: "claude", cwd: "/w", branch: "dev" },
      { deviceId: "dev", engine: "claude", cwd: "/w", worktreeBranch: "nexagent/a1", worktreeBaseBranch: "release", worktreeName: "发布重构", requestId: "req-12345678" },
      { deviceId: "dev", engine: "claude", cwd: "/w" },
      { key, effort: "low" },
      { key },
    ]);
  });

  it("fetches local Git branches for a directory and validates the payload", async () => {
    const fetchMock = capture({ git: true, current: "main", dirty: true, branches: ["main", "dev"] });
    const controller = new AbortController();
    expect(await fetchBranches("dev", "/w/app", controller.signal)).toEqual({ git: true, current: "main", dirty: true, branches: ["main", "dev"] });
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(`/api/cli-agents/branches?deviceId=dev&cwd=${encodeURIComponent("/w/app")}`);
    expect(init?.signal?.aborted).toBe(false);
    capture({ git: "yes" });
    await expect(fetchBranches("dev", "/w/app")).rejects.toBeInstanceOf(CliApiError);
  });

  it("uploads a 1 MiB file inline and sends only metadata to Core for a larger file", async () => {
    const limit = 1024 * 1024;
    const objectKey = `nexbot/attachments/v1/${"a".repeat(64)}/12345678-0000-4000-8000-000000000001.enc`;
    const bucket = "https://fixture.oss-cn-beijing.aliyuncs.com";
    const objectUrl = bucket + "/" + objectKey;
    const fileKey = btoa("a".repeat(32));
    const mock = vi.fn(async (url: string, _init?: RequestInit) => {
      if (url.endsWith("/uploads/prepare")) return Response.json({
        mode: "oss", objectUrl, fileKey, ticket: "opaque", fields: { key: objectKey, policy: "signed" },
      });
      if (url === bucket + "/") return new Response(null, { status: 204 });
      return Response.json({ path: "/tmp/report.bin" });
    });
    vi.stubGlobal("fetch", mock);
    const small = new File([new Uint8Array(limit)], "small.bin");
    await uploadAttachment(key, small);
    expect(mock).toHaveBeenCalledExactlyOnceWith(expect.stringContaining("/attach?"), expect.objectContaining({ body: small }));
    mock.mockClear();
    const bytes = new Uint8Array(limit + 1).fill(42);
    const file = new File([bytes], "report.bin");
    expect(await uploadAttachment(key, file)).toEqual({ path: "/tmp/report.bin" });
    const calls = mock.mock.calls as unknown as [string, RequestInit][];
    expect(calls.map(([url]) => url)).toEqual(["/api/cli-agents/uploads/prepare", bucket + "/", "/api/cli-agents/uploads/complete"]);
    expect(JSON.parse(String(calls[0][1].body))).toEqual({ key, kind: "attach", name: file.name, size: file.size });
    expect(JSON.parse(String(calls[2][1].body))).toEqual({ key, ticket: "opaque", objectUrl });
    const upload = calls[1][1];
    expect(upload.credentials).toBe("omit");
    expect(upload.headers).toBeUndefined();
    const form = upload.body as FormData;
    expect([...form.keys()].at(-1)).toBe("file");
    expect(form.has("ticket") || form.has("fileKey")).toBe(false);
    const encrypted = new Uint8Array(await (form.get("file") as Blob).arrayBuffer());
    expect(encrypted.length).toBe(bytes.length + 56);
    const aes = await crypto.subtle.importKey("raw", new TextEncoder().encode("a".repeat(32)), "AES-GCM", false, ["decrypt"]);
    for (const record of [encrypted.slice(0, 4124), encrypted.slice(4124)]) {
      const decoded = await crypto.subtle.decrypt({ name: "AES-GCM", iv: record.slice(0, 12) }, aes, record.slice(12));
      expect(new Uint8Array(decoded).every(value => value === 42)).toBe(true);
    }
  });

  it("uses the original upload if Core has no OSS and never retries a failed direct upload through Core", async () => {
    const file = new File([new Uint8Array(1024 * 1024 + 1)], "report.bin");
    const mock = vi.fn().mockResolvedValueOnce(Response.json({ mode: "core" })).mockResolvedValueOnce(Response.json({ path: "/tmp/report.bin" }));
    vi.stubGlobal("fetch", mock);
    expect(await uploadAttachment(key, file)).toEqual({ path: "/tmp/report.bin" });
    expect(mock.mock.calls[1][1].body).toBe(file);
    mock.mockClear().mockResolvedValueOnce(Response.json({ mode: "oss", objectUrl: "https://other.invalid/file" }));
    await expect(uploadAttachment(key, file)).rejects.toThrow("附件上传地址无效");
    expect(mock).toHaveBeenCalledTimes(1);
  });

  it("uploads images to the Core media endpoint and receives a private path", async () => {
    const fetchMock = capture({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000000" });
    const file = new File([new Uint8Array([1, 2, 3])], "截图 1.png", { type: "image/png" });
    const preview = new Blob(["preview"], { type: "image/webp" });
    const encode = vi.spyOn(previewEncoder, "compressPickedImage").mockResolvedValue(preview);
    const sync = { cursor: 1, coreId: "core", bootId: "boot", privacyEpoch: 1 };
    authorizeLocalCache(sync, "image-fixture");
    try {
      const { path } = await uploadAttachment(key, file);
      expect(path).toBe("/api/cli-agents/images/12345678-0000-4000-8000-000000000000");
      const scope = localCacheScope(), url = path + "?preview=1";
      expect(sentPreview(scope, url)).toBe(preview);
      expect(await readLocalCache(scope, "image:" + url, true)).toBe(preview);
      authorizeLocalCache({ ...sync, privacyEpoch: 2 }, "image-fixture");
      expect(sentPreview(scope, url)).toBeUndefined();
      expect(sentPreview(localCacheScope(), url)).toBeUndefined();
    } finally { clearLocalCache(); }
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(`/api/cli-agents/images?key=${encodeURIComponent(key)}&name=${encodeURIComponent("截图 1.png")}`);
    expect(encode).toHaveBeenCalledWith(file);
    expect(init).toMatchObject({ method: "POST", headers: { "Content-Type": "image/webp" } });
    expect(init?.body).toBe(preview);
  });

  it("uploads videos raw to the Core media endpoint without image compression", async () => {
    const fetchMock = capture({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000002" });
    const file = new File([new Uint8Array([0, 0, 0, 16, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d])], "demo.mp4", { type: "video/mp4" });
    const encode = vi.spyOn(previewEncoder, "compressPickedImage");
    expect(await uploadAttachment(key, file)).toEqual({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000002" });
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(`/api/cli-agents/images?key=${encodeURIComponent(key)}&name=demo.mp4`);
    expect(encode).not.toHaveBeenCalled();
    expect(init?.body).toBe(file);
  });

  it("refuses a file over 8 MB before uploading, and a reply without a path", async () => {
    const fetchMock = capture({ path: "" });
    const big = new File([new Uint8Array(8 * 1024 * 1024 + 1)], "big.bin");
    await expect(uploadAttachment(key, big)).rejects.toMatchObject({ code: "too_large" });
    expect(fetchMock).not.toHaveBeenCalled();
    await expect(uploadAttachment(key, new File(["x"], "a.txt"))).rejects.toBeInstanceOf(CliApiError);
    reply(400, { error: "电脑端版本过旧，升级后可用", code: "invalid" });
    const outdated = await uploadAttachment(key, new File(["x"], "a.txt")).catch((cause: unknown) => cause);
    expect(cliErrorText(outdated)).toBe("电脑端版本过旧，升级后可用");
  });
});

describe("request timeouts", () => {
  const key = "dev:claude:abc";

  it("assigns route-appropriate timeout ceilings matching Core op budgets", () => {
    expect(cliRequestTimeoutMs("/harnesses/install")).toBeGreaterThan(CLI_OP_TIMEOUT_MS.harness_install + 1000);
    expect(cliRequestTimeoutMs("/harnesses/upgrade")).toBe(330_000);
    expect(cliRequestTimeoutMs("/harnesses/upgrade")).toBeGreaterThan(CLI_OP_TIMEOUT_MS.harness_upgrade + 1000);
    expect(cliRequestTimeoutMs("/send")).toBeGreaterThan(CLI_OP_TIMEOUT_MS.start + CLI_OP_TIMEOUT_MS.send + CLI_OP_TIMEOUT_MS.stop_session + 3000);
    expect(cliRequestTimeoutMs("/models?engine=agy")).toBeGreaterThan(CLI_OP_TIMEOUT_MS.models + 1000);
    expect(cliRequestTimeoutMs("/accounts/probe")).toBeGreaterThan(CLI_OP_TIMEOUT_MS.account_probe + 1000);
    expect(cliRequestTimeoutMs("/regenerate")).toBe(90_000);
    expect(cliRequestTimeoutMs("/steer-waiting")).toBe(90_000);
    expect(cliRequestTimeoutMs("/queue/steer")).toBe(90_000);
    expect(cliRequestTimeoutMs("/dirs")).toBe(90_000);
    expect(cliRequestTimeoutMs("/start")).toBe(90_000);
    expect(cliRequestTimeoutMs("/translate")).toBe(60_000);
    expect(cliRequestTimeoutMs("/continue")).toBe(90_000);
    expect(cliRequestTimeoutMs("/interrupt")).toBe(25_000);
    expect(cliRequestTimeoutMs("/attach?key=a&name=b")).toBe(120_000);
    expect(cliRequestTimeoutMs("/images?key=a&name=b")).toBe(120_000);
    expect(cliRequestTimeoutMs("/queue?key=a")).toBe(15_000);
    expect(cliRequestTimeoutMs("/notes")).toBe(30_000);
  });

  it("bounds a hung send and a hung receipt lookup without retrying the write", async () => {
    vi.useFakeTimers();
    try {
      vi.stubGlobal("fetch", vi.fn((_url: string, init?: RequestInit) => new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true });
      })));
      const pending = sendMessage(key, "hi", { delivery: "queue", clientMessageId: "c1", requestId: "r1" });
      const settled = pending.catch((cause: unknown) => cause);
      await vi.advanceTimersByTimeAsync(cliRequestTimeoutMs("/send") + cliRequestTimeoutMs("/send-receipt"));
      expect(fetch).toHaveBeenCalledTimes(2);
      expect(fetch).toHaveBeenLastCalledWith(expect.stringContaining("/send-receipt?"), expect.not.objectContaining({ method: "POST" }));
      const error = await settled;
      expect(error).toBeInstanceOf(CliApiError);
      expect(error).toMatchObject({ status: 408, code: "unknown", retry: { key, text: "hi", options: { clientMessageId: "c1", requestId: "r1", delivery: "queue" } } });
      expect(cliErrorText(error)).toBe("发送失败，请重试");
    } finally {
      vi.useRealTimers();
    }
  });

  it("recovers an accepted message from the outbox after losing the POST response", async () => {
    const mock = vi.fn().mockResolvedValueOnce(new Response(null, { status: 504 }))
      .mockResolvedValueOnce(new Response(JSON.stringify({ messageId: "m1", status: "confirmed", queued: false, version: 3 })));
    vi.stubGlobal("fetch", mock);
    const result = await sendMessage(key, "once", { delivery: "send", clientMessageId: "c1", requestId: "r1" });
    expect(result).toMatchObject({ status: "confirmed", messageId: "m1" });
    expect(mock).toHaveBeenCalledTimes(2);
    const [url, init] = mock.mock.calls[1];
    expect(init.body).toBeUndefined();
    expect(Object.fromEntries(new URL(url, "https://local").searchParams)).toEqual({ key, requestId: "r1", clientMessageId: "c1" });
  });

  it("bounds signal-owned GETs and preserves manual cancellation even when fetch ignores abort", async () => {
    vi.useFakeTimers();
    try {
      const mock = vi.fn((_url: string, _init?: RequestInit) => new Promise<Response>(() => {}));
      vi.stubGlobal("fetch", mock);
      const owner = new AbortController();
      const hung = searchSessions("text", owner.signal).catch(error => error);
      await vi.advanceTimersByTimeAsync(cliRequestTimeoutMs("/search"));
      expect(await hung).toMatchObject({ status: 408 });
      expect(mock.mock.calls[0][1]?.signal?.aborted).toBe(true);
      expect(owner.signal.aborted).toBe(false);
      const stopped = searchSessions("text", owner.signal).catch(error => error);
      owner.abort();
      expect(await stopped).toBe(owner.signal.reason);
      expect(mock.mock.calls[1][1]?.signal?.aborted).toBe(true);
      expect(vi.getTimerCount()).toBe(0);
    } finally { vi.useRealTimers(); }
  });

  it("also aborts when headers arrive but the response body stalls", async () => {
    vi.useFakeTimers();
    try {
      vi.stubGlobal("fetch", vi.fn(async (_url: string, init?: RequestInit) => ({
        ok: true,
        status: 200,
        text: () => new Promise<string>((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true });
        }),
      }) as unknown as Response));
      const pending = startSession("dev", "claude", "/w");
      const settled = pending.catch((cause: unknown) => cause);
      await vi.advanceTimersByTimeAsync(60_000);
      const error = await settled;
      expect(error).toBeInstanceOf(CliApiError);
      expect(error).toMatchObject({ status: 408 });
      expect(cliErrorText(error)).toBe("服务响应超时，请稍后重试");
    } finally {
      vi.useRealTimers();
    }
  });

  it("preserves caller AbortError on POST requests while still bounding stalled translations", async () => {
    vi.useFakeTimers();
    try {
      vi.stubGlobal("fetch", vi.fn((_url: string, init?: RequestInit) => new Promise<Response>((_resolve, reject) => {
        if (init?.signal?.aborted) {
          reject(new DOMException("aborted", "AbortError"));
          return;
        }
        init?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true });
      })));
      const caller = new AbortController();
      const cancelled = translateReply(key, "item-1", "Hello world", caller.signal, { manual: true }).catch((cause: unknown) => cause);
      caller.abort();
      const abortErr = await cancelled;
      expect(abortErr).not.toBeInstanceOf(CliApiError);
      expect((abortErr as Error).name).toBe("AbortError");

      const slowCaller = new AbortController();
      const timedOut = translateReply(key, "item-2", "Hello world", slowCaller.signal, { manual: true }).catch((cause: unknown) => cause);
      await vi.advanceTimersByTimeAsync(60_000);
      const timeoutErr = await timedOut;
      expect(timeoutErr).toBeInstanceOf(CliApiError);
      expect(timeoutErr).toMatchObject({ status: 408 });
    } finally {
      vi.useRealTimers();
    }
  });
});
