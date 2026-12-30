// Agent mode hub: capability gating, session list, item cache, operations,
// terminal stream routing. Everything runs against a disposable Core in a temp
// directory and simulated devices; nothing touches a real account or device.
import { CARD_GUIDANCE } from "../../../shared/task-asks.ts";
import { DAY_MS } from "../../../shared/cli-timeline.ts";
import { CLI_OSS_MEDIA_TYPE, CLI_OSS_UPLOAD_THRESHOLD } from "../../../shared/cli-oss.ts";
import { OssAttachmentObjects } from "../attachment-objects.ts";
import { sealCliFile } from "../cli-oss.ts";
import { downloadCliFile, downloadCliMedia } from "../cli-agents-node/attachment-download.ts";
import { CliAgentRoutes } from "./routes.ts";
import { readTimeline, timelineRange } from "./timeline.ts";
import { createServer } from "node:http";
import { mkdtempSync, rmSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { createHash, randomBytes } from "node:crypto";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createPersonalApp, type AppOptions } from "../index.ts";
import { CoreStore } from "../store.ts";
import { CliAgentHub, type CliLink, type StreamSink } from "./hub.ts";
import { CliTranslation } from "./translation.ts";
import { flushDeciderLog } from "../../decider/log.ts";
import { TERM_INPUT, TERM_OUTPUT, decodeTermFrame, encodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { CLI_ERROR_TEXT, CORE_ITEM_CACHE, parseCoreCliMessage, type CoreCliMessage } from "../../../shared/cli-agents.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup(); });

const OWNER = "synthetic-cli-owner";
const CAP = { version: 1, engines: ["claude", "codex"], terminal: { name: "herdr-core", version: "0.1.21", ready: true } };

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until<T>(read: () => T | undefined | null | false, what = "condition", ms = 4000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const value = read();
    if (value) return value;
    if (Date.now() > end) throw new Error("Timed out waiting for " + what);
    await wait(10);
  }
}

function tempDir() {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-cli-hub-"));
  cleanups.push(() => {
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-cli-hub-")) throw Error("Unsafe cleanup");
    rmSync(root, { recursive: true, force: true });
  });
  return root;
}

async function fixture(tuning: NonNullable<AppOptions["cliAgents"]> = { graceMs: 0 }) {
  const root = tempDir();
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: OWNER, identity: false, memoryRuntime: false, hostDevice: false, cliAgents: tuning });
  cleanups.push(() => app.close());
  const call = async (route: string, data?: unknown, token = OWNER) => {
    const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, ...(data ? { method: "POST", body: JSON.stringify(data) } : {}) });
    return { status: response.status, data: await response.json() as Record<string, any> };
  };
  return { app, root, call };
}
type Fixture = Awaited<ReturnType<typeof fixture>>;

const wire = (nativeId: string, extra: Record<string, unknown> = {}) => ({
  engine: "claude", nativeId, configDir: "C:/cfg", cwd: "C:/proj", title: "title " + nativeId, state: "idle", lastActivityAt: 1000, ...extra,
});
const item = (n: number, text = "hello " + n) => ({ kind: "assistant" as const, id: "i" + String(n).padStart(4, "0"), ts: 1000 + n, text });

interface Device {
  id: string;
  token: string;
  ws: WebSocket;
  msgs: Array<Record<string, any>>;
  bins: Uint8Array[];
  seq: number;
  closed: Promise<{ code: number }>;
  /** Answers cli.op messages; undefined means stay silent. Default: ok with an empty result. */
  onOp: (message: Record<string, any>) => Record<string, any> | undefined;
  send(message: unknown): void;
  sessions(upserts: unknown[], extra?: { full?: boolean; removes?: string[]; seq?: number }): void;
  ops(op?: string): Array<Record<string, any>>;
  kill(): void;
}

const defaultOp = (message: Record<string, any>) => {
  if (message.op === "read") return { ok: true, result: { items: [], more: false } };
  if (message.op === "send") return { ok: true, result: { turn: 1, started: false } };
  return { ok: true, result: {} };
};

/** Pairs a device and connects it the way the client executor does. `cap: null` leaves cliAgents out of the hello. */
async function connectDevice(f: Fixture, name: string, options: { cap?: unknown; pair?: { deviceId: string; token: string }; call?: Fixture["call"] } = {}): Promise<Device> {
  const call = options.call ?? f.call;
  const pair = options.pair ?? (await call("devices", { name })).data as { deviceId: string; token: string };
  const origin = f.app.origin.replace("http:", "ws:");
  return await dial(origin, pair, options.cap === undefined ? CAP : options.cap, name);
}

async function dial(origin: string, pair: { deviceId: string; token: string }, cap: unknown, name: string): Promise<Device> {
  const ws = new WebSocket(origin + "/dcp/v1/connect", { headers: { Authorization: "Bearer " + pair.token } });
  cleanups.push(() => { ws.terminate(); });
  const device: Device = {
    id: String(pair.deviceId), token: pair.token, ws, msgs: [], bins: [], seq: 0,
    closed: new Promise((resolve) => ws.on("close", (code) => resolve({ code }))),
    onOp: defaultOp,
    send: (message) => ws.send(JSON.stringify(message)),
    sessions(upserts, extra = {}) {
      device.send({ type: "cli.sessions", full: extra.full ?? false, upserts, removes: extra.removes ?? [], seq: extra.seq ?? ++device.seq });
    },
    ops: (op) => device.msgs.filter((m) => m.type === "cli.op" && (!op || m.op === op)),
    kill: () => ws.terminate(),
  };
  ws.on("message", (raw, isBinary) => {
    if (isBinary) { device.bins.push(new Uint8Array(raw as Buffer)); return; }
    const message = JSON.parse(raw.toString());
    device.msgs.push(message);
    if (message.type === "cli.op") {
      const reply = device.onOp(message);
      if (reply) device.send({ type: "cli.reply", opId: message.opId, ...reply });
    }
  });
  const failed = new Promise<never>((_, reject) => ws.on("error", reject));
  ws.on("open", () => ws.send(JSON.stringify({
    type: "hello", policyVersion: 1, read: true, exec: true, computer: false, platform: "macos",
    identity: { hostname: name, supported: ["device.info"] }, ...(cap === null ? {} : { cliAgents: cap }),
  })));
  await Promise.race([until(() => device.msgs.find((m) => m.type === "bound"), "bound"), failed]);
  return device;
}

const keyOf = (device: Device, nativeId: string, engine = "claude") => `${device.id}:${engine}:${nativeId}`;

/** A browser stream as the hub sees it, with a controllable socket. */
function makeSink(sessionId = "sink-session") {
  const log: Array<Record<string, any>> = [];
  const frames: Uint8Array[] = [];
  const dones: Array<() => void> = [];
  let autoDone = true;
  const sink: StreamSink = {
    sessionId,
    opened: (req, sid, cols, rows, observe) => log.push({ type: "opened", req, sid, cols, rows, observe }),
    size: (sid, cols, rows) => log.push({ type: "size", sid, cols, rows }),
    closed: (sid, reason) => log.push({ type: "closed", sid, reason }),
    error: (code, req, message) => log.push({ type: "error", code, req, message }),
    data: (frame, done) => { frames.push(frame); if (autoDone) done(); else dones.push(done); },
  };
  return { sink, log, frames, dones, hold: () => { autoDone = false; } };
}

/** A device that takes the terminal open and answers it. */
async function openTerminal(f: Fixture, device: Device, sink: ReturnType<typeof makeSink>, nativeId: string, observe: boolean) {
  f.app.cliHub.openStream(sink.sink, keyOf(device, nativeId), "r1", 80, 24, observe);
  const open = await until(() => device.msgs.find((m) => m.type === "cli.term.open"), "cli.term.open");
  device.send({ type: "cli.term.opened", sid: open.sid, cols: 80, rows: 24, observe });
  await until(() => sink.log.find((e) => e.type === "opened"), "opened");
  return { deviceSid: open.sid as number, browserSid: sink.log.find((e) => e.type === "opened")!.sid as number };
}

describe("capability gating", () => {
  it("serves only devices that declared cliAgents and closes undeclared cli traffic with 1008", async () => {
    const f = await fixture();
    const capable = await connectDevice(f, "capable");
    const plain = await connectDevice(f, "plain", { cap: null });
    const invalid = await connectDevice(f, "invalid-cap", { cap: { version: 2, engines: ["claude"] } });
    expect(f.app.store.get("SELECT capabilities_json FROM devices WHERE id=?", capable.id)?.capabilities_json).toContain("cli.agents");
    expect(f.app.store.get("SELECT capabilities_json FROM devices WHERE id=?", plain.id)?.capabilities_json).not.toContain("cli.agents");
    expect(f.app.store.get("SELECT capabilities_json FROM devices WHERE id=?", invalid.id)?.capabilities_json).not.toContain("cli.agents");

    capable.sessions([wire("s1")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "session listed");
    const listed = (await f.call("cli-agents")).data;
    expect(listed.devices.map((d: any) => d.id)).toEqual([capable.id]);
    expect(listed.devices[0]).toMatchObject({ online: true, cliAgents: { version: 1 } });

    plain.sessions([wire("p1")], { full: true });
    expect((await plain.closed).code).toBe(1008);
    invalid.ws.send(encodeTermFrame(TERM_OUTPUT, 1, new Uint8Array([1])));
    expect((await invalid.closed).code).toBe(1008);
    expect(f.app.cliHub.list().sessions.map((s) => s.nativeId)).toEqual(["s1"]);
  });

  it("refuses ops to a device that is offline and to non-owner callers", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "gone");
    device.kill();
    await device.closed;
    await until(() => !f.app.cliHub.list().devices.some((d) => d.online), "device offline");
    const result = await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj" });
    expect(result.status).toBe(409);
    expect(result.data.code).toBe("device_offline");
    const invalid = await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "relative/dir" });
    expect(invalid.status).toBe(400);
    expect(invalid.data.code).toBe("invalid");
  });
});

describe("session list", () => {
  it("applies full snapshots and deltas, and only emits real changes", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "list");
    const deltas: Array<{ upserts: any[]; removes: string[] }> = [];
    f.app.cliHub.onList((delta) => deltas.push(delta));

    device.sessions([wire("a"), wire("b")], { full: true });
    await until(() => deltas.length === 1, "first snapshot");
    expect(deltas[0].upserts.map((s) => s.nativeId).sort()).toEqual(["a", "b"]);
    expect(f.app.cliHub.list().sessions.every((s) => s.online && !s.hidden)).toBe(true);

    device.sessions([wire("a", { state: "running" })]);
    await until(() => deltas.length === 2, "delta");
    expect(deltas[1].upserts.map((s) => [s.nativeId, s.state])).toEqual([["a", "running"]]);

    // An identical row is not a change and must not wake the clients.
    device.sessions([wire("a", { state: "running" })]);
    device.sessions([], { removes: ["claude:b"] });
    await until(() => deltas.length === 3, "remove");
    expect(deltas[2]).toMatchObject({ upserts: [], removes: [keyOf(device, "b")] });

    // A stale seq is ignored, a full snapshot resets and drops what it omits.
    device.sessions([wire("zzz")], { seq: 1 });
    device.sessions([wire("c")], { full: true, seq: 1 });
    await until(() => deltas.length === 4, "full replace");
    expect(deltas[3].removes).toEqual([keyOf(device, "a")]);
    expect(deltas[3].upserts.map((s) => s.nativeId)).toEqual(["c"]);
    expect(f.app.cliHub.list().sessions.map((s) => s.nativeId)).toEqual(["c"]);
  });

  it("keeps the hidden flag across snapshots and marks sessions offline with the device", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "hide");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");
    expect((await f.call("cli-agents/hide", { key, hidden: true })).status).toBe(200);
    device.sessions([wire("a", { title: "renamed" })], { full: true });
    await until(() => f.app.cliHub.session(key)?.title === "renamed", "renamed");
    expect(f.app.cliHub.session(key)?.hidden).toBe(true);
    expect((await f.call("cli-agents/hide", { key: device.id + ":claude:nope", hidden: true })).status).toBe(404);

    device.kill();
    await until(() => f.app.cliHub.session(key)?.online === false, "offline flag");
    expect(f.app.cliHub.list().devices[0]).toMatchObject({ id: device.id, online: false });
  });

  it("publishes the terminal effort and pushes effort-only changes without assuming high for older executors", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "effort");
    const key = keyOf(device, "worker");
    const changes: (string | undefined)[] = [];
    f.app.cliHub.onList(delta => {
      for (const row of delta.upserts) if (row.key === key) changes.push(row.effort);
    });
    const row = wire("worker", { liveIn: "nexbot", terminal: "t1", model: "cpa/fixture" });
    device.sessions([{ ...row, effort: "xhigh" }], { full: true });
    await until(() => changes.length === 1, "worker listed");
    expect((await f.call("cli-agents")).data.sessions[0]).toMatchObject({ model: "cpa/fixture", effort: "xhigh" });
    device.sessions([{ ...row, effort: "medium" }]);
    await until(() => changes.length === 2, "effort changed");
    device.sessions([row]);
    await until(() => changes.length === 3, "effort cleared");
    expect(changes).toEqual(["xhigh", "medium", undefined]);
  });

  it("shows how a session takes messages, follows the device's rows, and forgets it on removal and disconnect", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "via");
    const deltas: Array<{ upserts: any[]; removes: string[] }> = [];
    f.app.cliHub.onList((delta) => deltas.push(delta));
    device.sessions([wire("a", { sendVia: "inbox" }), wire("b", { sendVia: "daemon" }), wire("c", { sendVia: "terminal" }), wire("d")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 4, "listed");
    const via = () => Object.fromEntries(f.app.cliHub.list().sessions.map((s) => [s.nativeId, s.sendVia]));
    expect(via()).toEqual({ a: "inbox", b: "daemon", c: "terminal", d: undefined });
    expect((await f.call("cli-agents")).data.sessions.find((s: any) => s.nativeId === "a")).toMatchObject({ sendVia: "inbox" });

    // a change of route alone is a change worth sending to the clients
    const before = deltas.length;
    device.sessions([wire("a", { sendVia: "terminal" })]);
    await until(() => deltas.length === before + 1, "route change");
    expect(deltas.at(-1)!.upserts[0]).toMatchObject({ nativeId: "a", sendVia: "terminal" });
    device.sessions([wire("a")]);
    await until(() => f.app.cliHub.session(keyOf(device, "a"))?.sendVia === undefined, "route dropped");

    device.sessions([], { removes: ["claude:b"] });
    await until(() => !f.app.cliHub.session(keyOf(device, "b")), "removed");
    device.sessions([wire("b")]);
    await until(() => f.app.cliHub.session(keyOf(device, "b")), "listed again");
    expect(f.app.cliHub.session(keyOf(device, "b"))?.sendVia).toBeUndefined();

    device.kill();
    await until(() => f.app.cliHub.session(keyOf(device, "c"))?.online === false, "offline");
    expect(f.app.cliHub.session(keyOf(device, "c"))?.sendVia).toBeUndefined();
  });

  it("carries repoRoot and forkOf into the views, announces a change of either and forgets them with the connection", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "placed");
    const deltas: Array<{ upserts: any[]; removes: string[] }> = [];
    f.app.cliHub.onList((delta) => deltas.push(delta));
    device.sessions([wire("p", { repoRoot: "D:\\proj" }), wire("c", { repoRoot: "D:\\proj", forkOf: "p" }), wire("n")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 3, "listed");
    const place = () => Object.fromEntries(f.app.cliHub.list().sessions.map((s) => [s.nativeId, [s.repoRoot, s.forkOf]]));
    expect(place()).toEqual({ p: ["D:\\proj", undefined], c: ["D:\\proj", "p"], n: [undefined, undefined] });
    expect((await f.call("cli-agents")).data.sessions.find((s: any) => s.nativeId === "c")).toMatchObject({ repoRoot: "D:\\proj", forkOf: "p" });

    const before = deltas.length;
    device.sessions([wire("n", { repoRoot: "D:\\other" })]);
    await until(() => deltas.length === before + 1, "repoRoot change");
    expect(deltas.at(-1)!.upserts[0]).toMatchObject({ nativeId: "n", repoRoot: "D:\\other" });
    device.sessions([wire("n")]);
    await until(() => f.app.cliHub.session(keyOf(device, "n"))?.repoRoot === undefined, "repoRoot dropped");

    // a malformed value never reaches the list: the device message is rejected as a whole
    device.sessions([wire("bad", { forkOf: "a:b" })]);
    await wait(100);
    expect(f.app.cliHub.session(keyOf(device, "bad"))).toBeNull();

    device.kill();
    await until(() => f.app.cliHub.session(keyOf(device, "c"))?.online === false, "offline");
    expect(f.app.cliHub.session(keyOf(device, "c"))?.forkOf).toBeUndefined();
    expect(f.app.cliHub.session(keyOf(device, "c"))?.repoRoot).toBeUndefined();
  });

  it("re-asks a reconnecting device for its state with cli.resync", async () => {
    const f = await fixture();
    const first = await connectDevice(f, "resync");
    await until(() => first.msgs.find((m) => m.type === "cli.resync"), "first resync");
    first.kill();
    await first.closed;
    const second = await connectDevice(f, "resync", { pair: { deviceId: first.id, token: first.token } });
    await until(() => second.msgs.find((m) => m.type === "cli.resync"), "second resync");
  });
});

describe("assistant translation", () => {
  it("saves only a model selection in the current workspace and rejects stale or unavailable choices", async () => {
    const f = await fixture(), other = await fixture();
    const route = "cli-agents/translation-settings";
    const connectionId = f.app.store.saveConnection({
      name: "MiniMax fixture", provider: "openai", endpoint: "http://127.0.0.1:5000/v1",
      apiKey: "synthetic-secret", defaultModel: "fixture-model",
    });
    f.app.store.saveModelVisibility({ connectionId, models: ["fixture-model"], version: 0 });
    expect((await f.call(route)).data).toEqual({ selection: null, available: false, version: 0 });
    const selection = { connectionId, model: "fixture-model" };
    expect((await f.call(route, { selection, version: 0 }, "bad-token")).status).toBe(401);
    expect((await f.call(route, { selection: { ...selection, model: "disabled-model" }, version: 0 })).status).toBe(400);
    const saved = await f.call(route, { selection, version: 0 });
    expect(saved).toEqual({ status: 200, data: { selection, available: true, version: 1 } });
    expect((await f.call(route)).data).toEqual(saved.data);
    expect((await other.call(route)).data).toEqual({ selection: null, available: false, version: 0 });
    expect((await f.call(route, { selection: null, version: 0 })).status).toBe(400);

    f.app.store.saveModelVisibility({ connectionId, models: [], version: 1 });
    expect((await f.call(route)).data).toEqual({ selection, available: false, version: 1 });
    expect((await f.call(route, { selection: null, version: 1 })).data).toEqual({ selection: null, available: false, version: 2 });
  });

  it("translates completed cached replies through the authenticated Core route and rejects corrupt output", async () => {
    vi.stubEnv("TYPESAFE_API_KEY", "");
    cleanups.push(() => { vi.unstubAllEnvs(); });
    const requests: Array<{ prompt: string; model: string; effort?: string; key?: string; path?: string }> = [];
    let corrupt = false;
    const provider = createServer(async (request, response) => {
      const chunks: Buffer[] = [];
      for await (const chunk of request) chunks.push(chunk);
      const data = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      const anthropic = request.url === "/anthropic/v1/messages";
      const content = anthropic ? data.messages[0].content[0].text : data.messages[0].content;
      const prompt = String(content).split("<source>\n")[1]!.split("\n</source>")[0]!;
      requests.push({
        prompt, model: data.model, effort: data.reasoning_effort ?? data.output_config?.effort,
        key: request.headers.authorization ?? String(request.headers["x-api-key"]), path: request.url,
      });
      const markers = prompt.match(/\[\[NEX_\d+\]\]/g) ?? [];
      const translation = corrupt ? "缺失占位符" : `仅在迁移成功后运行 ${markers[0]}。否则，回滚。`;
      response.setHeader("Content-Type", "application/json");
      response.end(JSON.stringify(anthropic
        ? { stop_reason: "end_turn", content: [{ type: "thinking", thinking: "private reasoning" }, { type: "text", text: translation }] }
        : { choices: [{ finish_reason: "stop", message: { content: translation, reasoning_content: "private reasoning" } }] }));

    });
    await new Promise<void>(resolve => provider.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>(resolve => { provider.close(() => resolve()); provider.closeAllConnections(); }));
    const f = await fixture();
    const endpoint = `http://127.0.0.1:${(provider.address() as { port: number }).port}`;
    const minimax = f.app.store.saveConnection({
      name: "MiniMax fixture", provider: "openai", endpoint: endpoint + "/v1", apiKey: "minimax-fixture-key", defaultModel: "other-model",
    });
    const claude = f.app.store.saveConnection({
      name: "Anthropic fixture", provider: "anthropic", endpoint: endpoint + "/anthropic", apiKey: "claude-fixture-key", defaultModel: "claude-fixture",
    });
    const device = await connectDevice(f, "translation");
    const key = keyOf(device, "a");
    device.sessions([wire("a", { state: "running" })], { full: true });
    await until(() => f.app.cliHub.session(key)?.state === "running", "running");
    const source = "Only run `pnpm test` if the migration succeeds. Otherwise, roll back.\n\n```sh\necho secret test command\n```";
    const assistant = item(1, source);
    const translated = "仅在迁移成功后运行 `pnpm test`。否则，回滚。\n\n```sh\necho secret test command\n```";
    const itemsRoute = `cli-agents/items?key=${encodeURIComponent(key)}`;
    expect((await f.call(itemsRoute)).data.translationEnabled).toBeUndefined();
    expect((await f.call(itemsRoute)).data.translationAuto).toBeUndefined();
    const savedSettings = await f.call("cli-agents/translation-settings", { version: 0, selection: { connectionId: minimax, model: "MiniMax-M3.1-Flash" } });
    expect(savedSettings.status).toBe(200);
    expect(savedSettings.data.auto).toBe(false);
    const page = await f.call(itemsRoute);
    expect(page.data.translationEnabled).toBe(true);
    expect(page.data.translationAuto).toBe(false);
    device.send({ type: "cli.items", ref: "claude:a", items: [assistant] });
    await until(() => f.app.store.get("SELECT body FROM cli_agent_items WHERE session_key=? AND item_id=?", key, assistant.id), "cached");
    const body = { key, itemId: assistant.id, source };
    const manualBody = { ...body, manual: true };
    expect((await f.call("cli-agents/translate", body, "bad-token")).status).toBe(401);
    expect((await f.call("cli-agents/translate", body)).data.translation).toBeNull();
    expect(requests).toHaveLength(0);

    const ended = { kind: "turn", id: "ended", ts: 1002, phase: "ended" };
    device.send({ type: "cli.items", ref: "claude:a", items: [ended] });
    await until(() => f.app.store.get("SELECT body FROM cli_agent_items WHERE session_key=? AND item_id=?", key, ended.id), "turn ended");
    // By default automatic translation is gated off; non-manual calls return null without touching the provider.
    expect((await f.call("cli-agents/translate", body)).data.translation).toBeNull();
    expect(requests).toHaveLength(0);
    const results = await Promise.all([f.call("cli-agents/translate", manualBody), f.call("cli-agents/translate", manualBody)]);
    expect(results.map(result => result.data.translation)).toEqual([translated, translated]);
    expect((await f.call("cli-agents/translate", manualBody)).data.translation).toBe(translated);
    expect(requests).toEqual([{
      prompt: "Only run [[NEX_0]] if the migration succeeds. Otherwise, roll back.",
      model: "MiniMax-M3.1-Flash", effort: "low", key: "Bearer minimax-fixture-key", path: "/v1/chat/completions",
    }]);
    expect((await f.call("cli-agents/translate", { ...manualBody, source: "a spoofed version" })).data.translation).toBeNull();
    expect(requests).toHaveLength(1);

    expect((await f.call("cli-agents/translation-settings", {
      version: 1, selection: { connectionId: claude, model: "claude-fixture" },
    })).status).toBe(200);
    expect((await f.call("cli-agents/translate", manualBody)).data.translation).toBe(translated);
    expect(requests.at(-1)).toMatchObject({ model: "claude-fixture", key: "claude-fixture-key", path: "/anthropic/v1/messages" });
    expect(requests).toHaveLength(2);

    corrupt = true;
    const next = item(3, "Keep `src/cache.ts` as it is.");
    device.send({ type: "cli.items", ref: "claude:a", items: [next, { ...ended, id: "ended2", ts: 1004 }] });
    await until(() => f.app.store.get("SELECT body FROM cli_agent_items WHERE session_key=? AND item_id='ended2'", key), "second turn ended");
    expect(await f.call("cli-agents/translate", { key, itemId: next.id, source: next.text, manual: true })).toEqual({ status: 422, data: { error: "翻译失败" } });
    expect(requests.at(-1)?.prompt).not.toContain("src/cache.ts");
    expect((await f.call("cli-agents/translation-settings", { version: 2, selection: null })).status).toBe(200);
    expect((await f.call(itemsRoute)).data.translationEnabled).toBe(false);
    expect((await f.call("cli-agents/translate", manualBody)).data.translation).toBeNull();
  });

  it("judges only eligible prose and keeps the session usable while Jev is pending", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "jev translation");
    const key = keyOf(device, "a");
    device.sessions([wire("a", { state: "running" })], { full: true });
    await until(() => f.app.cliHub.session(key)?.state === "running", "running");
    const connectionId = f.app.store.saveConnection({
      name: "Translation fixture", provider: "openai", endpoint: "https://translation.example/v1",
      apiKey: "translation-fixture-key", defaultModel: "fixture-model",
    });
    expect((await f.call("cli-agents/translation-settings", { version: 0, selection: { connectionId, model: "fixture-model" } })).status).toBe(200);
    vi.stubEnv("NEX_CLI_AUTO_TRANSLATION", "1");
    vi.stubEnv("TYPESAFE_API_KEY", "jev-fixture-key");
    vi.stubEnv("NEX_TRANSLATION_JEV_CORE_ID", String(f.app.store.get("SELECT core_id FROM workspaces")?.core_id));
    vi.stubEnv("NEX_TRANSLATION_JEV_PROXY", "");
    cleanups.push(() => { vi.unstubAllEnvs(); });
    expect((await f.call(`cli-agents/items?key=${encodeURIComponent(key)}`)).data.translationAuto).toBe(true);

    const originalFetch = globalThis.fetch;
    const judgeRequests: Array<{ model: string; state: { paragraphs: Record<string, string> } }> = [];
    const prompts: string[] = [];
    const respondToJudge: Array<(response: Response) => void> = [];
    const fetch = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      if (String(input) === "https://api.typesafe.ai/v1/systemone") {
        expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer jev-fixture-key");
        judgeRequests.push(JSON.parse(String(init?.body)));
        return await new Promise<Response>(resolve => { respondToJudge.push(resolve); });
      }
      if (String(input) === "https://translation.example/v1/chat/completions") {
        const { messages } = JSON.parse(String(init?.body));
        prompts.push(messages[0].content.split("<source>\n")[1].split("\n</source>")[0]);
        const content = prompts.at(-1) === "Perhaps a heading" ? "可能是个标题。" : "修复完成。测试通过。见 [[NEX_0]]。";
        return Response.json({ choices: [{ finish_reason: "stop", message: { content } }] });
      }
      return originalFetch(input, init);
    });
    cleanups.push(() => flushDeciderLog(f.app.store.dir));
    cleanups.push(() => { fetch.mockRestore(); });

    const technical = item(0, "本机检查已结束。\n\n### Hook failed（P1）\n\n已检查 PowerShell 配置。");
    const chinese = item(1, "全中文段落。\n\n```sh\necho sensitive fixture\n```\n\ngit push origin main");
    const paragraphs = [
      "修复完成。Tests pass. See `src/cache.ts`.", "已修复 React 页面。", "Perhaps a heading",
      "```sh\necho sensitive fixture\n```", "2026-11-25 10:00 private log line", "| internal header |\n| --- |\n| private row |",
    ];
    const mixed = item(2, paragraphs.join("\n\n"));
    device.send({ type: "cli.items", ref: "claude:a", items: [technical, chinese, mixed] });
    await until(() => f.app.store.get("SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?", key, mixed.id), "cached original");
    const translate = (reply: typeof mixed) => f.call("cli-agents/translate", { key, itemId: reply.id, source: reply.text });
    expect((await translate(mixed)).data.translation).toBeNull();
    expect(judgeRequests).toHaveLength(0);

    const ended = { kind: "turn", id: "ended-jev", ts: 1003, phase: "ended" };
    device.send({ type: "cli.items", ref: "claude:a", items: [ended] });
    await until(() => f.app.store.get("SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?", key, ended.id), "turn ended");
    expect((await translate(chinese)).data.translation).toBeNull();
    expect(judgeRequests).toHaveLength(0);

    const translation = translate(mixed);
    cleanups.push(async () => {
      for (const respond of respondToJudge) respond(Response.error());
      await translation.catch(() => undefined);
    });
    await until(() => judgeRequests.length === 1, "Jev request started");
    expect(judgeRequests[0]).toMatchObject({ model: "jev-1.14.0", state: { paragraphs: {
      p1: "修复完成。Tests pass. See .", p2: "已修复 React 页面。", p3: "Perhaps a heading",
    } } });
    expect(Object.keys(judgeRequests[0]!.state.paragraphs)).toHaveLength(3);
    expect(prompts).toHaveLength(0);
    device.onOp = message => message.op === "read"
      ? { ok: true, result: { items: [technical, chinese, mixed, ended], more: false } }
      : defaultOp(message);
    const page = await f.call(`cli-agents/items?key=${encodeURIComponent(key)}`);
    expect(page.data.items).toContainEqual(expect.objectContaining({ id: mixed.id, text: mixed.text }));
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.session(key)?.state === "idle", "ready for the next turn");
    expect((await f.call("cli-agents/send", { key, text: "Next prompt" })).status).toBe(200);

    const score = (noul: number) => ({ type: "noul", noul });
    respondToJudge[0]!(Response.json({ answers: { message: score(0.94), p1: score(0.7), p2: score(0.1) } }));
    const fallback = (await translation).data;
    expect(fallback.translation).toBe([...paragraphs.slice(0, 2), "可能是个标题。", ...paragraphs.slice(3)].join("\n\n"));
    expect(fallback).toMatchObject({ decidedBy: "rule", decision: "translate", retryAt: expect.any(Number) });
    expect((await translate(mixed)).data).toEqual(fallback);
    expect(judgeRequests).toHaveLength(1);
    expect(prompts).toEqual(["Perhaps a heading"]);
    f.app.store.run("UPDATE cli_agent_translation_verdicts SET retry_at=1 WHERE session_key=? AND item_id=?", key, mixed.id);
    const retry = translate(mixed);
    await until(() => judgeRequests.length === 2, "Jev retry started");
    respondToJudge[1]!(Response.json({ answers: { message: score(0.92), p1: score(0.7), p2: score(0.1), p3: score(0.69) } }));
    const judged = (await retry).data;
    expect(judged.translation).toBe(["修复完成。测试通过。见 `src/cache.ts`。", ...paragraphs.slice(1)].join("\n\n"));
    expect(judged).toMatchObject({ decidedBy: "jev", decision: "translate", confidence: 0.92, policyVersion: 2 });
    expect(judged.retryAt).toBeUndefined();
    expect(prompts).toEqual(["Perhaps a heading", "修复完成。Tests pass. See [[NEX_0]]."]);

    const hash = createHash("sha256").update(technical.text).digest("hex");
    f.app.store.run(`INSERT INTO cli_agent_translation_verdicts(session_key,item_id,source_hash,verdict,offer_manual,decided_by,updated_at)
      VALUES(?,?,?,'chinese',0,'rule',1)`, key, technical.id, hash);
    const skipped = translate(technical);
    await until(() => judgeRequests.length === 3, "technical message judgment");
    expect(judgeRequests[2]!.state.paragraphs).toEqual({ p1: "Hook failed（P1）", p2: "已检查 PowerShell 配置。" });
    respondToJudge[2]!(Response.json({ answers: { message: score(0.02), p1: score(0.95), p2: score(0.01) } }));
    expect((await skipped).data).toMatchObject({ decision: "skip", decidedBy: "jev", translation: null, offerManual: false });
    expect(prompts).toHaveLength(2);
    const fresh = new CliTranslation(f.app.store);
    expect(fresh.verdictsForItems(key, [{ ...technical, text: mixed.text }])).toEqual({});
    expect(fresh.saveSettings({ version: 1, selection: { connectionId, model: "fixture-model" } }).version).toBe(2);
    expect(await fresh.translate(technical.text, { sessionKey: key, itemId: technical.id })).toBeNull();
    expect(await fresh.translate(mixed.text, { sessionKey: key, itemId: mixed.id })).toBe(judged.translation);
    expect(prompts[2]).toBe("修复完成。Tests pass. See [[NEX_0]].");
    expect(judgeRequests).toHaveLength(3);

    let current = true;
    const stale = fresh.translateDetailed("Please review the changed source.", {
      sessionKey: key, itemId: technical.id, stillCurrent: () => current,
    });
    await until(() => judgeRequests.length === 4, "edited source judgment");
    current = false;
    respondToJudge[3]!(Response.json({ answers: { message: score(1), p1: score(1) } }));
    expect(await stale).toEqual({ translation: null });
    expect(fresh.verdictsForItems(key, [technical])[technical.id]).toMatchObject({ sourceHash: hash, decision: "skip", decidedBy: "jev" });
    expect(prompts).toHaveLength(3);
    device.send({ type: "cli.items", ref: "claude:a", items: [], removeIds: [technical.id] });
    await until(() => !f.app.cliHub.cachedReply(key, technical.id), "explicitly removed reply");
    expect(fresh.verdictsForItems(key, [technical])).toEqual({});
  });

  it("persists encrypted translations in SQLite and supports streaming settlement and manual trigger", async () => {
    vi.stubEnv("NEX_CLI_AUTO_TRANSLATION", "1");
    vi.stubEnv("TYPESAFE_API_KEY", "");
    cleanups.push(() => { vi.unstubAllEnvs(); });
    let upstreamCalls = 0;
    const provider = createServer(async (request, response) => {
      upstreamCalls++;
      const chunks: Buffer[] = [];
      for await (const chunk of request) chunks.push(chunk);
      const data = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      const content = String(data.messages[0].content).split("<source>\n")[1]!.split("\n</source>")[0]!;
      response.setHeader("Content-Type", "application/json");
      response.end(JSON.stringify({ choices: [{ finish_reason: "stop", message: { content: `中文译文：${content}` } }] }));
    });
    await new Promise<void>(resolve => provider.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>(resolve => { provider.close(() => resolve()); provider.closeAllConnections(); }));

    const f = await fixture();
    const endpoint = `http://127.0.0.1:${(provider.address() as { port: number }).port}/v1`;
    const connectionId = f.app.store.saveConnection({
      name: "Persist fixture", provider: "openai", endpoint, apiKey: "persist-key", defaultModel: "fixture-model",
    });
    expect((await f.call("cli-agents/translation-settings", { version: 0, selection: { connectionId, model: "fixture-model" } })).status).toBe(200);

    const device = await connectDevice(f, "persist-translation");
    const key = keyOf(device, "a");
    device.sessions([wire("a", { state: "running" })], { full: true });
    await until(() => f.app.cliHub.session(key)?.state === "running", "running");

    const earlier = item(1, "Checking the auth module first.");
    const tool = { kind: "tool" as const, id: "t1", ts: 1002, name: "Read", input: "auth.ts", status: "running" as const };
    const debouncedTail = item(3, "Pausing after streaming a paragraph.");
    device.send({ type: "cli.items", ref: "claude:a", items: [earlier, tool, debouncedTail] });
    await until(() => f.app.store.get("SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?", key, debouncedTail.id), "cached debounced tail");

    // Earlier block followed by a tool call auto-translates even while running.
    const settledRes = await f.call("cli-agents/translate", { key, itemId: earlier.id, source: earlier.text });
    expect(settledRes.data.translation).toBe(`中文译文：${earlier.text}`);
    expect(upstreamCalls).toBe(1);

    // Persisted row in SQLite is encrypted and survives a fresh CliTranslation instance (Core restart).
    const storedRow = f.app.store.get("SELECT ciphertext FROM cli_agent_translations WHERE session_key=? AND item_id=?", key, earlier.id);
    expect(typeof storedRow?.ciphertext).toBe("string");
    expect(String(storedRow?.ciphertext)).not.toContain("中文译文");
    const freshTranslator = new CliTranslation(f.app.store);
    expect(await freshTranslator.translate(earlier.text, { sessionKey: key, itemId: earlier.id })).toBe(`中文译文：${earlier.text}`);
    expect(upstreamCalls).toBe(1);

    // Live tail while running skips bare auto-translate, translates when settled debounce fires, and rejects spoofed text.
    expect((await f.call("cli-agents/translate", { key, itemId: debouncedTail.id, source: debouncedTail.text })).data.translation).toBeNull();
    expect((await f.call("cli-agents/translate", { key, itemId: debouncedTail.id, source: "stale text", settled: true })).data.translation).toBeNull();
    expect(upstreamCalls).toBe(1);
    const settledTailRes = await f.call("cli-agents/translate", { key, itemId: debouncedTail.id, source: debouncedTail.text, settled: true });
    expect(settledTailRes.data.translation).toBe(`中文译文：${debouncedTail.text}`);
    expect(upstreamCalls).toBe(2);

    // Manual trigger also translates an in-flight block immediately and persists across restarts.
    const streaming = item(4, "Still streaming the final explanation.");
    device.send({ type: "cli.items", ref: "claude:a", items: [streaming] });
    await until(() => f.app.store.get("SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?", key, streaming.id), "cached streaming");
    expect((await f.call("cli-agents/translate", { key, itemId: streaming.id, source: streaming.text })).data.translation).toBeNull();
    expect(upstreamCalls).toBe(2);
    const manualRes = await f.call("cli-agents/translate", { key, itemId: streaming.id, source: streaming.text, manual: true });
    expect(manualRes.data.translation).toBe(`中文译文：${streaming.text}`);
    expect(upstreamCalls).toBe(3);

    // After restart, an auto lookup reuses the persisted manual translation without calling the model again.
    expect(await new CliTranslation(f.app.store).translate(streaming.text, { sessionKey: key, itemId: streaming.id })).toBe(`中文译文：${streaming.text}`);
    expect(upstreamCalls).toBe(3);

    // Waiting state (paused for user approval/question) auto-translates the trailing block too.
    const waitingReply = item(5, "Should I run the database migration now?");
    device.send({ type: "cli.items", ref: "claude:a", items: [waitingReply] });
    device.sessions([wire("a", { state: "waiting" })], { full: true });
    await until(
      () => f.app.cliHub.session(key)?.state === "waiting" &&
        f.app.store.get("SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?", key, waitingReply.id),
      "waiting",
    );
    const waitingRes = await f.call("cli-agents/translate", { key, itemId: waitingReply.id, source: waitingReply.text });
    expect(waitingRes.data.translation).toBe(`中文译文：${waitingReply.text}`);
    expect(upstreamCalls).toBe(4);

    const technical = "已检查。\n\nHook failed";
    const translator = new CliTranslation(f.app.store);
    expect(await translator.translate(technical, { manual: true })).toContain("中文译文");
    expect(await translator.translate(technical)).toBeNull();
    expect(upstreamCalls).toBe(5);

    // Clearing translation settings wipes persisted translations, while persisted verdicts remain for /items.
    expect((await f.call("cli-agents/translation-settings", { version: 1, selection: null })).status).toBe(200);
    expect(Number(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_translations")?.n ?? 0)).toBe(0);
    expect(Number(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_translation_verdicts")?.n ?? 0)).toBeGreaterThan(0);

    // Persisted chinese verdict (from fallback rule) is returned in /items and skips re-running translation after model changes.
    expect((await f.call("cli-agents/translation-settings", { version: 2, selection: { connectionId, model: "fixture-model" } })).status).toBe(200);
    const chineseReply = item(6, "已完成排查并修复了 TokenDance 采集器的配额上报，修改在 collector-sidecar.test.ts 中。");
    device.send({ type: "cli.items", ref: "claude:a", items: [chineseReply] });
    await until(() => f.app.store.get("SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?", key, chineseReply.id), "cached chinese reply");
    const zhRes = await f.call("cli-agents/translate", { key, itemId: chineseReply.id, source: chineseReply.text });
    expect(zhRes.data).toMatchObject({ translation: null, verdict: "chinese", offerManual: false, decidedBy: "rule" });
    device.onOp = message => message.op === "read"
      ? { ok: true, result: { items: [chineseReply], more: false } }
      : defaultOp(message);
    const itemsPage = await f.call(`cli-agents/items?key=${encodeURIComponent(key)}`);
    expect(itemsPage.data.translationVerdicts?.[chineseReply.id]).toMatchObject({
      decision: "skip", verdict: "chinese", offerManual: false, decidedBy: "rule", policyVersion: 2,
      sourceHash: expect.stringMatching(/^[a-f0-9]{64}$/), retryAt: expect.any(Number),
    });
  });
});

describe("transcript cache", () => {
  it("keeps the newest items only and stores them encrypted", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "items");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const total = CORE_ITEM_CACHE + 50;
    for (let start = 0; start < total; start += 100) {
      device.send({ type: "cli.items", ref: "claude:a", items: Array.from({ length: Math.min(100, total - start) }, (_, i) => item(start + i, "secret-body-" + (start + i))) });
    }
    const key = keyOf(device, "a");
    await until(() => Number(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_items WHERE session_key=?", key)?.n) === CORE_ITEM_CACHE && f.app.store.get("SELECT item_id FROM cli_agent_items WHERE session_key=? AND item_id=?", key, item(total - 1).id), "cap");
    expect(f.app.store.get("SELECT MIN(item_id) m FROM cli_agent_items WHERE session_key=?", key)?.m).toBe(item(total - CORE_ITEM_CACHE).id);
    const bodies = f.app.store.all("SELECT body FROM cli_agent_items WHERE session_key=?", key).map((row) => String(row.body));
    expect(bodies.some((body) => body.includes("secret-body"))).toBe(false);
    expect(bodies.some((body) => body.includes("assistant"))).toBe(false);

    // reset replaces everything; items for an unknown session are dropped
    device.send({ type: "cli.items", ref: "claude:a", reset: true, items: [item(1, "fresh")] });
    device.send({ type: "cli.items", ref: "claude:ghost", items: [item(2)] });
    await until(() => Number(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_items WHERE session_key=?", key)?.n) === 1, "reset");
    expect(Number(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_items")?.n)).toBe(1);
  });

  it("requests full conversation turns and lazily reads only the chosen turn's execution log", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "feed", { cap: { ...CAP, features: ["conversation"] } });
    device.sessions([wire("a")], { full: true });
    const hub = f.app.cliHub, key = keyOf(device, "a"), url = `cli-agents/items?key=${encodeURIComponent(key)}`;
    await until(() => hub.session(key)?.online);
    const turnInfo = { state: "ended", startedAt: 1, endedAt: 60, hasDetails: true, revision: "r1" };
    const prompt = { id: "question", kind: "user", text: "private question", ts: 1, seq: 1, turnId: "start", turnInfo };
    const final = { ...item(7, "full result"), replyPhase: "final", ts: 59, seq: 56, turnId: "start" };
    const tool = { id: "process", kind: "tool", name: "Read", input: "source.ts", status: "ok", output: "detail only", ts: 2, seq: 2 };
    device.onOp = message => message.op === "read" ? { ok: true, result: {
      view: message.args.view, epoch: 4, more: false, items: message.args.view === "detail" ? [tool] : [prompt, final],
    } } : defaultOp(message);
    expect((await f.call(url + "&view=conversation")).data).toMatchObject({ view: "conversation", epoch: 4, items: [prompt, final] });
    expect(device.ops("read").map(m => m.args)).toEqual([{ ref: "claude:a", view: "conversation", limit: 20 }]);
    expect(hub.cachedReply(key, final.id)?.text).toBe("full result");
    expect(hub.translationSource(key, final.id, "full result")).toBe("full result");
    expect((await f.call(url + "&view=detail")).status).toBe(400);
    expect((await f.call(url + "&view=detail&turnId=start&epoch=3")).status).toBe(404);
    expect(device.ops("read")).toHaveLength(1);
    const detail = url + "&view=detail&turnId=start&epoch=4";
    expect((await f.call(detail)).data).toMatchObject({ view: "detail", items: [tool] });
    expect(device.ops("read")[1].args).toMatchObject({ turnId: "start", view: "detail", limit: 50, epochFloor: 4 });
    expect(hub.cachedPage(key).items).toEqual([]);
    const activity = { todos: [{ title: "check", state: "进行中" }], jobs: [], agents: [] };
    device.onOp = () => ({ ok: true, result: { items: [], epoch: 4, more: false, activity } });
    expect((await f.call(url + "&view=activity")).data).toEqual({ view: "activity", ...activity });
    expect(device.ops("read").at(-1)?.args).toEqual({ ref: "claude:a", activity: true, epochFloor: 4 });
    const bodies = f.app.store.all("SELECT body FROM cli_agent_conversation WHERE session_key=?", key);
    expect(bodies).toHaveLength(2);
    expect(JSON.stringify(bodies)).not.toMatch(/private question|full result|detail only/);
    device.kill();
    await until(() => !hub.session(key)?.online);
    expect((await f.call(url + "&view=conversation")).data.items).toEqual([prompt, final]);
    expect((await f.call(detail)).data.items).toEqual([tool]);
    expect((await f.call(url + "&view=detail&turnId=other&epoch=4")).status).not.toBe(200);
  });

  it("caches complete snapshots, keeps prior turns across live updates and clears both views on rewind", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "checkpoint", { cap: { ...CAP, features: ["conversation"] } });
    const hub = f.app.cliHub, key = keyOf(device, "a");
    device.sessions([wire("a")], { full: true });
    await until(() => hub.session(key)?.online);
    const prompt = (id: string, seq: number) => ({ id, ts: seq, seq, kind: "user", text: "hello", turnId: id,
      turnInfo: { state: "running", startedAt: seq, revision: id, hasDetails: true } });
    const push = (data: Record<string, unknown>) => hub.fromDevice(device.id, { type: "cli.items", ref: "claude:a", epoch: 3, view: "conversation", ...data });
    push({ reset: true, items: [prompt("old", 1)] });
    push({ reset: true, continues: true, items: [prompt("a", 2)] });
    expect(hub.recentItems(key).map(i => i.id)).toEqual(["old"]);
    push({ items: [{ ...item(3), seq: 3, turnId: "a" }] });
    expect(hub.recentItems(key).map(i => i.id)).toEqual([item(3).id, "a"]);
    push({ items: [prompt("b", 4)] });
    push({ items: [{ ...prompt("b", 4), text: "newer" }] });
    expect(hub.recentItems(key).map(i => i.id)).toEqual(["b", item(3).id, "a"]);
    hub.fromDevice(device.id, { type: "cli.items", ref: "claude:a", epoch: 4, reset: true, items: [item(9)] });
    push({ reset: true, items: [prompt("old", 1)] });
    expect(hub.cachedReply(key, item(3).id)).toBeUndefined();
    expect(hub.recentItems(key)).toEqual([item(9)]);
  });

  it("never issues an unscoped log read to a legacy executor", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "legacy-feed");
    device.sessions([wire("a")], { full: true });
    const key = keyOf(device, "a");
    await until(() => f.app.cliHub.session(key)?.online);
    await expect(f.app.cliHub.items("t", key, undefined, { view: "detail", turnId: "u" })).rejects.toMatchObject({ code: "invalid" });
    expect(device.ops("read")).toHaveLength(0);
    await f.app.cliHub.items("t", key, undefined, { view: "conversation" });
    expect(device.ops("read")[0].args).toEqual({ ref: "claude:a", limit: 40 });
  });

  it("retries an oversized older page with the same cursor and a smaller limit", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "large-history");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a"), before = item(20).id;
    const reads: { before: string; limit: number }[] = [];
    device.onOp = (message) => {
      if (message.op !== "read") return defaultOp(message);
      reads.push({ before: message.args.before, limit: message.args.limit });
      return message.args.limit > 10
        ? { ok: false, error: { code: "too_large", message: "内容太长" } }
        : { ok: true, result: { items: [item(19, "older")], more: true } };
    };
    const response = await f.call("cli-agents/items?" + new URLSearchParams({ key, before }));
    expect(reads).toEqual([{ before, limit: 40 }, { before, limit: 20 }, { before, limit: 10 }]);
    expect(response).toMatchObject({ status: 200, data: { items: [item(19, "older")], more: true } });
  });

  it("answers a history read from the device online and from the cache offline", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "history");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");
    device.onOp = (message) => message.op === "read" ? { ok: true, result: { items: [item(1, "one"), item(2, "two")], more: true } } : defaultOp(message);
    const online = await f.call(`cli-agents/items?key=${encodeURIComponent(key)}`);
    expect(online.status).toBe(200);
    expect(online.data).toMatchObject({ more: true, items: [{ text: "one" }, { text: "two" }] });

    device.kill();
    await device.closed;
    await until(() => !f.app.cliHub.session(key)?.online, "offline");
    const cached = await f.call(`cli-agents/items?key=${encodeURIComponent(key)}`);
    expect(cached.data).toMatchObject({ more: false, items: [{ text: "one" }, { text: "two" }] });
    const older = await f.call("cli-agents/items?" + new URLSearchParams({ key, before: item(1).id }));
    expect(older.data).toMatchObject({ code: "device_offline", error: "会话所在电脑离线，暂时无法加载更早的记录" });
  });

  it("orders cached items strictly by seq, drops stale epochs, applies removeIds atomically, and keeps older items on same-epoch spanReset", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "seq-cache");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");

    // Deliberately inverted timestamps: s2 has an EARLIER ts than s1, s3 has seq % 1000 >= 500 (like Claude/Codex)
    const s1 = { ...item(1, "first"), ts: 9000, seq: 1600 };
    const s2 = { ...item(2, "second"), ts: 1000, seq: 2000 };
    const live = { ...item(3, "live-overlay"), ts: 9500, seq: 2500 };
    device.send({ type: "cli.items", ref: "claude:a", epoch: 2, reset: true, items: [s1, s2, live] });
    await until(() => f.app.cliHub.cachedPage(key).items.length === 3, "initial epoch 2");
    expect(f.app.cliHub.cachedPage(key).items.map((x) => x.id)).toEqual([s1.id, s2.id, live.id]);
    expect(f.app.cliHub.cachedPage(key).epoch).toBe(2);

    // Stale epoch (1 < 2) must be dropped without touching the cache
    device.send({ type: "cli.items", ref: "claude:a", epoch: 1, reset: true, items: [{ ...item(99, "stale"), seq: 99_000 }] });
    await wait(50);
    expect(f.app.cliHub.cachedPage(key).items.map((x) => x.id)).toEqual([s1.id, s2.id, live.id]);

    // Atomic removeIds replaces live overlay with persisted s3 at the same epoch
    const s3 = { ...item(4, "persisted"), ts: 9600, seq: 3000 };
    device.send({ type: "cli.items", ref: "claude:a", epoch: 2, removeIds: [live.id], items: [s3] });
    await until(() => f.app.cliHub.cachedPage(key).items.some((x) => x.id === s3.id), "converged");
    expect(f.app.cliHub.cachedPage(key).items.map((x) => x.id)).toEqual([s1.id, s2.id, s3.id]);

    // Same-epoch spanReset covering [2000..3000] must preserve older item s1 (seq 1600, %1000 >= 500!) AND newer live s4 (seq 4000)
    const s4 = { ...item(5, "newer-live"), ts: 9700, seq: 4000 };
    device.send({ type: "cli.items", ref: "claude:a", epoch: 2, items: [s4] });
    await until(() => f.app.cliHub.cachedPage(key).items.length === 4, "s4 added");
    const s3Updated = { ...item(4, "persisted-v2"), ts: 9600, seq: 3000 };
    device.send({ type: "cli.items", ref: "claude:a", epoch: 2, reset: true, items: [s2, s3Updated] });
    await until(() => {
      const found = f.app.cliHub.cachedPage(key).items.find((x) => x.id === s3.id);
      return found?.kind === "assistant" && found.text === "persisted-v2";
    }, "spanReset applied");
    expect(f.app.cliHub.cachedPage(key).items.map((x) => x.id)).toEqual([s1.id, s2.id, s3.id, s4.id]);
  });
});

describe("operations", () => {
  it("dispatches only the selected engine, publishes the verified capability and refuses legacy executors", async () => {
    const f = await fixture();
    const cap = { ...CAP, engines: ["claude"], features: ["harnesses", "harnessInstall"] };
    const device = await connectDevice(f, "install", { cap });
    const old = await connectDevice(f, "install-old", { cap: { ...cap, features: ["harnesses"] } });
    const harness = { engine: "codex", installed: true, version: "1.2.3", canUpgrade: true, running: 0 };
    device.onOp = (message) => message.op === "harness_install"
      ? { ok: true, result: { harness, capability: { ...cap, engines: ["claude", "codex"] } } }
      : defaultOp(message);
    const route = "cli-agents/harnesses/install";
    expect((await f.call(route, { deviceId: old.id, engine: "codex" })).status).toBe(400);
    expect(old.ops("harness_install")).toHaveLength(0);
    expect((await f.call(route, { deviceId: device.id, engine: "zcode" })).status).toBe(400);
    expect(await f.call(route, { deviceId: device.id, engine: "codex", url: "https://invalid.example" })).toEqual({ status: 200, data: harness });
    expect(device.ops("harness_install").map(({ args }) => args)).toEqual([{ engine: "codex" }]);
    expect(f.app.cliHub.list().devices.find((d) => d.id === device.id)?.cliAgents?.engines).toContain("codex");
  });

  it.each([
    { engine: "claude", features: ["harnesses"], deadlineMs: 120_000 },
    { engine: "agy", features: ["harnesses", "harnessUpgrade5m"], deadlineMs: 300_000 },
  ])("sends a single $engine upgrade with a compatible $deadlineMs ms deadline", async ({ engine, features, deadlineMs }) => {
    const f = await fixture();
    const device = await connectDevice(f, "upgrade", { cap: { ...CAP, engines: [engine], features } });
    device.onOp = (message) => message.op === "harness_upgrade"
      ? { ok: true, result: { engine, ok: true, upgraded: false } }
      : defaultOp(message);

    const response = await f.call("cli-agents/harnesses/upgrade", { deviceId: device.id, engine });
    expect(response).toMatchObject({ status: 200, data: { engine, ok: true, upgraded: false } });
    const upgrades = device.ops("harness_upgrade");
    expect(upgrades).toHaveLength(1);
    expect(parseCoreCliMessage(upgrades[0])).toMatchObject({ args: { engine }, deadlineMs });
  });

  it("passes an account's key to its computer and keeps it out of every record", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "keys", { cap: { ...CAP, features: ["accounts", "accountApi", "accountShell"] } });
    const key = "sk-synthetic-000000000abcd";
    const view = {
      id: "acc_1", engine: "claude", name: "GLM", builtIn: false, isDefault: false, sharedHome: false, continuationKey: "k", dirLabel: "",
      status: "ok", api: { baseUrl: "https://glm.example.com", keyHint: "abcd", model: "glm-5" }, team: true,
    };
    device.onOp = (message) => message.op === "account_upsert" ? { ok: true, result: { account: view } }
      : message.op === "account_shell_import" ? { ok: true, result: { accounts: [view] } } : defaultOp(message);
    const input = { engine: "claude", name: "GLM", team: true, api: { baseUrl: "https://glm.example.com", key, model: "glm-5" } };
    expect(await f.call("cli-agents/accounts/upsert", { deviceId: device.id, ...input })).toMatchObject({ status: 200, data: { account: view } });
    expect(device.ops("account_upsert")[0].args).toEqual(input);
    expect(JSON.stringify([
      f.app.store.all("SELECT args_json FROM cli_agent_ops"), f.app.store.all("SELECT details_json FROM audit_records"),
    ])).not.toContain(key);

    expect((await f.call("cli-agents/accounts/shell-import", { deviceId: device.id, ids: ["a"] })).status).toBe(200);
    expect((await f.call(`cli-agents/accounts?deviceId=${device.id}`)).data).toEqual({ accounts: [{ ...view, deviceId: device.id }], api: true, shell: true, pool: false });
  });

  it("passes an account pool's access code to its computer and keeps it out of every record", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "pool-keys", { cap: { ...CAP, features: ["accounts", "accountApi", "agyPool"] } });
    const accessCode = "pool-onetime-code-synthetic-9999";
    const view = {
      id: "acc_pool_1", engine: "agy", name: "pool.example.test", builtIn: false, isDefault: false, sharedHome: false, continuationKey: "k", dirLabel: "",
      status: "ok", agyPool: { gatewayUrl: "https://pool.example.test" }, team: true,
    };
    device.onOp = (message) => message.op === "account_upsert" ? { ok: true, result: { account: view } } : defaultOp(message);
    const input = { engine: "agy", name: "pool.example.test", team: true, agyPool: { gatewayUrl: "https://pool.example.test", accessCode } };
    expect(await f.call("cli-agents/accounts/upsert", { deviceId: device.id, ...input })).toMatchObject({ status: 200, data: { account: view } });
    expect(device.ops("account_upsert")[0].args).toEqual(input);
    const opRows = f.app.store.all("SELECT args_json FROM cli_agent_ops");
    const auditRows = f.app.store.all("SELECT details_json FROM audit_records");
    expect(JSON.stringify([opRows, auditRows])).not.toContain(accessCode);
    const recorded = JSON.parse(String(opRows[0]?.args_json ?? "{}"));
    expect(recorded).toMatchObject({ agyPool: { accessCode: "redacted" } });
    expect(recorded.agyPool).not.toHaveProperty("gatewayUrl");
    device.send({ type: "cli.accounts", accounts: [view] });
    await until(() => f.app.cliHub.accounts(device.id).some((account) => account.agyPool), "pool account metadata");
    expect(f.app.store.all("SELECT name FROM pragma_table_info('cli_agent_accounts')").map((row) => row.name)).not.toContain("pool_json");
    expect((await f.call(`cli-agents/accounts?deviceId=${device.id}`)).data).toMatchObject({ api: true, shell: false, pool: true });
    f.app.cliHub.deviceOffline(device.id);
    expect(f.app.cliHub.accounts(device.id)).toMatchObject([{ id: "acc_pool_1", engine: "agy", name: "pool.example.test" }]);
    expect(f.app.cliHub.accounts(device.id)[0]?.agyPool).toBeUndefined();
    expect((await f.call(`cli-agents/accounts?deviceId=${device.id}`)).data).toMatchObject({ api: false, shell: false, pool: false });
  });

  it("refuses an endpoint and key for a computer whose NexBot would drop them", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "old", { cap: { ...CAP, features: ["accounts"] } });
    const answer = await f.call("cli-agents/accounts/upsert", { deviceId: device.id, engine: "claude", name: "GLM", api: { baseUrl: "https://glm.example.com", key: "sk-1" } });
    expect(answer.status).not.toBe(200);
    expect(device.ops("account_upsert")).toHaveLength(0);
  });

  it("ignores malformed cached api_json when loading accounts", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "corrupt-api", { cap: { ...CAP, features: ["accounts", "accountApi"] } });
    device.send({
      type: "cli.accounts",
      accounts: [{
        id: "acc_1", engine: "claude", name: "GLM", builtIn: false, isDefault: false, sharedHome: false,
        continuationKey: "k", dirLabel: "", status: "ok", api: { baseUrl: "https://glm.example.com", keyHint: "abcd" },
      }],
    });
    await until(() => f.app.cliHub.accounts(device.id).length === 1, "account stored");
    f.app.store.run("UPDATE cli_agent_accounts SET api_json=? WHERE device_id=? AND account_id=?", "{bad-json", device.id, "acc_1");
    expect(f.app.cliHub.accounts(device.id)).toMatchObject([{ id: "acc_1", name: "GLM" }]);
    expect(f.app.cliHub.accounts(device.id)[0]?.api).toBeUndefined();
  });

  it("returns the device result and maps a device error to its code", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "ops");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");

    device.onOp = (message) => message.op === "send" ? { ok: true, result: { turn: 1, started: true } } : defaultOp(message);
    const ok = await f.call("cli-agents/send", { key, text: "private prompt text" });
    expect(ok).toMatchObject({ status: 200, data: { turn: 1, started: true } });
    const op = device.ops("send")[0];
    expect(op).toMatchObject({ args: { ref: "claude:a", text: "private prompt text" } });
    expect(op.deadlineMs).toBeGreaterThan(0);

    // The record keeps the length, never the text.
    const rows = f.app.store.all("SELECT args_json,status FROM cli_agent_ops");
    expect(rows).toHaveLength(1);
    expect(rows[0].status).toBe("succeeded");
    expect(String(rows[0].args_json)).not.toContain("private prompt text");
    expect(JSON.parse(String(rows[0].args_json))).toEqual({ ref: "claude:a", length: 19 });
    expect(JSON.stringify(f.app.store.all("SELECT details_json FROM audit_records"))).not.toContain("private prompt text");

    device.onOp = (message) => message.op === "send" ? { ok: false, error: { code: "open_elsewhere" } } : defaultOp(message);
    const refused = await f.call("cli-agents/send", { key, text: "again" });
    expect(refused.status).toBe(409);
    expect(refused.data.code).toBe("open_elsewhere");
    expect(f.app.store.all("SELECT status,error_code FROM cli_agent_ops ORDER BY created_at,rowid").map((r) => [r.status, r.error_code])).toEqual([["succeeded", null], ["failed", "open_elsewhere"]]);

    expect((await f.call("cli-agents/send", { key, text: "x".repeat(32 * 1024 + 1) })).status).toBe(413);
    expect((await f.call("cli-agents/send", { key, text: "你".repeat(11000) })).status).toBe(413);
    expect((await f.call("cli-agents/send", { key: "bad key", text: "x" })).status).toBe(400);
  });

  it.each(["discuss", "skip"] as const)("forwards %s once for a Pi dialog even if the session already appears idle", async decision => {
    const f = await fixture();
    const device = await connectDevice(f, "pi-dialog", { cap: { ...CAP, engines: ["pi"] } });
    const ref = "pi:dialog", key = keyOf(device, "dialog", "pi");
    device.sessions([wire("dialog", { engine: "pi", liveIn: "background", sendVia: "rpc" })], { full: true });
    await until(() => f.app.cliHub.session(key));
    device.onOp = m => {
      if (m.op === "answer") return { ok: true, result: { outcome: m.args.id === "guard" ? "ok" : "denied_without_reason" } };
      if (m.op === "steer") return { ok: true, result: { accepted: true } };
      return defaultOp(m);
    };
    const request = { type: "cli.request", ref, kind: "question", tool: "Pi", summary: "Choose", expiresAt: Date.now() + 60_000 };
    device.send({ ...request, id: "dialog", questions: [{ question: "Choose", options: [{ label: "A" }] }] });
    await until(() => f.app.cliHub.requests(key).some(r => r.id === "dialog"));
    expect((await f.call("cli-agents/answer", { id: "dialog", decision })).status).toBe(200);
    expect(device.ops("answer")[0].args).toEqual({ id: "dialog", decision: "deny", message: CARD_GUIDANCE[decision] });
    expect(device.ops("steer")[0].args).toEqual({ ref, text: CARD_GUIDANCE[decision] });
    device.send({ ...request, id: "guard", kind: "permission", tool: "bash", always: true });
    await until(() => f.app.cliHub.requests(key).some(r => r.id === "guard"));
    expect((await f.call("cli-agents/answer", { id: "guard", decision: "discuss" })).status).toBe(200);
    expect(device.ops("steer")).toHaveLength(1);
    expect(device.ops("send")).toHaveLength(0);
  });

  it("starts Pi with no terminal and keeps its provider-qualified model", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "pi", { cap: { ...CAP, engines: ["pi"], features: ["launchOptions", "permissions"], terminal: { ...CAP.terminal, ready: false } } });
    device.onOp = m => m.op === "start" ? { ok: true, result: { ref: "pi:s", cwd: "C:/work" } } : defaultOp(m);
    const result = await f.call("cli-agents/start", { deviceId: device.id, engine: "pi", cwd: "C:/work", model: "cf/@cf/a" });
    expect(result).toMatchObject({ status: 200, data: { key: keyOf(device, "s", "pi") } });
    expect(device.ops("start")[0].args.model).toBe("cf/@cf/a");
  });

  it("starts a session and reports interrupt results", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "start");
    device.onOp = (message) => {
      if (message.op === "start") return { ok: true, result: { ref: "codex:new1", terminal: "term-1" } };
      if (message.op === "interrupt") return { ok: true, result: { outcome: "interrupted" } };
      return defaultOp(message);
    };
    const started = await f.call("cli-agents/start", { deviceId: device.id, engine: "codex", cwd: "C:/work" });
    expect(started).toMatchObject({ status: 200, data: { key: keyOf(device, "new1", "codex") } });
    const interrupted = await f.call("cli-agents/interrupt", { key: keyOf(device, "new1", "codex") });
    expect(interrupted).toMatchObject({ status: 200, data: { outcome: "interrupted" } });
    const retired = await f.call("cli-agents/open-local", { key: keyOf(device, "new1", "codex") });
    expect(retired).toMatchObject({ status: 410, data: { code: "unsupported" } });
    expect(f.app.store.all("SELECT op FROM cli_agent_ops ORDER BY rowid").map((r) => r.op)).toEqual(["start", "interrupt"]);
  });

  it("forks through a device that lists the engine, and refuses an older executor instead of opening a blank session", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "fork", { cap: { ...CAP, forkEngines: ["claude"] } });
    device.onOp = (message) => (message.op === "start" ? { ok: true, result: { ref: "claude:child", terminal: "term-1" } } : defaultOp(message));
    device.sessions([wire("parent"), wire("other", { engine: "codex" })], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 2, "listed");
    const parent = keyOf(device, "parent");

    const forked = await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", forkFrom: parent });
    expect(forked).toMatchObject({ status: 200, data: { key: keyOf(device, "child") } });
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", forkFrom: "claude:parent" });
    expect(JSON.parse(String(f.app.store.get("SELECT args_json FROM cli_agent_ops WHERE op='start'")?.args_json))).toMatchObject({ forkFrom: "claude:parent" });

    // not a key, another device's or another engine's session, a session Core does not know, a fork inside a new worktree
    const bad = async (extra: Record<string, unknown>, data: Record<string, unknown> = {}) => (await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", ...data, forkFrom: parent, ...extra })).status;
    expect(await bad({ forkFrom: "nope" })).toBe(400);
    expect(await bad({ forkFrom: keyOf(device, "other", "codex") })).toBe(400);
    expect(await bad({ forkFrom: `someone-else:claude:parent` })).toBe(400);
    expect(await bad({ forkFrom: keyOf(device, "ghost") })).toBe(404);
    expect(await bad({}, { worktreeBranch: "feat/x", requestId: "abcdefgh1234" })).toBe(400);
    expect(device.ops("start")).toHaveLength(1);

    // an executor that does not list the engine would ignore forkFrom and start a blank session
    const codex = await f.call("cli-agents/start", { deviceId: device.id, engine: "codex", cwd: "C:/proj", forkFrom: keyOf(device, "other", "codex") });
    expect(codex.status).toBe(400);
    expect(String(codex.data.error)).toContain("版本过旧");
    const old = await connectDevice(f, "old");
    old.sessions([wire("p2")], { full: true });
    await until(() => f.app.cliHub.session(keyOf(old, "p2")), "old listed");
    const refused = await f.call("cli-agents/start", { deviceId: old.id, engine: "claude", cwd: "C:/proj", forkFrom: keyOf(old, "p2") });
    expect(refused.status).toBe(400);
    expect(String(refused.data.error)).toContain("版本过旧");
    expect(old.ops("start")).toHaveLength(0);
    // a plain start still works there
    old.onOp = (message) => (message.op === "start" ? { ok: true, result: { ref: "claude:plain", terminal: "t" } } : defaultOp(message));
    expect((await f.call("cli-agents/start", { deviceId: old.id, engine: "claude", cwd: "C:/proj" })).status).toBe(200);
  });

  it("ends a mutating op that times out as unknown, and a read as a cached page", async () => {
    const f = await fixture({ graceMs: 0, opTimeoutMs: 150 });
    const device = await connectDevice(f, "slow");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");
    device.onOp = (message) => message.op === "send" || message.op === "read" ? undefined : defaultOp(message);
    const sent = await f.call("cli-agents/send", { key, text: "hello" });
    expect(sent.status).toBe(409);
    expect(sent.data.code).toBe("unknown");
    expect(f.app.store.get("SELECT status,error_code FROM cli_agent_ops")).toMatchObject({ status: "unknown", error_code: "unknown" });
    // The session is free again for a deliberate retry.
    device.onOp = defaultOp;
    expect((await f.call("cli-agents/send", { key, text: "retry" })).status).toBe(200);
    expect(device.ops("send")).toHaveLength(2);

    device.onOp = (message) => message.op === "read" ? undefined : defaultOp(message);
    const read = await f.call(`cli-agents/items?key=${encodeURIComponent(key)}`);
    expect(read).toMatchObject({ status: 200, data: { items: [], more: false } });
  });

  it("passes delivery and waiting from the device to the caller", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "delivery");
    device.sessions([wire("a", { sendVia: "inbox" })], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");

    device.onOp = (message) => message.op === "send" ? { ok: true, result: { turn: 0, started: false, delivery: "unconfirmed", waiting: true } } : defaultOp(message);
    const unconfirmed = await f.call("cli-agents/send", { key, text: "hello" });
    expect(unconfirmed).toMatchObject({ status: 200, data: { turn: 0, started: false, delivery: "unconfirmed", waiting: true } });

    device.onOp = (message) => message.op === "send" ? { ok: true, result: { turn: 0, started: false, delivery: "confirmed" } } : defaultOp(message);
    const confirmed = await f.call("cli-agents/send", { key, text: "hello" });
    expect(confirmed.data.delivery).toBe("confirmed");
    expect(confirmed.data.waiting).toBeUndefined();

    // an answer with a value outside the contract is a malformed result, not a guess
    device.onOp = (message) => message.op === "send" ? { ok: true, result: { turn: 0, started: false, delivery: "whatever" } } : defaultOp(message);
    const odd = await f.call("cli-agents/send", { key, text: "hello" });
    expect(odd).toMatchObject({ status: 409, data: { code: "unknown" } });
  });

  it("does not settle unconfirmed Codex input until a valid late receipt arrives", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "codex-receipt");
    device.sessions([wire("a", { engine: "codex", liveIn: "nexbot", sendVia: "terminal", terminal: "t" })], { full: true });
    const hub = f.app.cliHub, key = keyOf(device, "a", "codex");
    await until(() => hub.session(key)?.online);
    const settled = vi.fn();
    const off = hub.onOpSettled(settled);
    const unconfirmed = { turn: 1, started: false, delivery: "unconfirmed" };
    device.onOp = () => ({ ok: true, result: unconfirmed });
    await expect(hub.send("t", key, "once")).rejects.toMatchObject({ code: "unknown" });
    const opId = device.ops("send")[0].opId;
    const status = () => f.app.store.get("SELECT status FROM cli_agent_ops WHERE id=?", opId)?.status;
    expect(status()).toBe("unknown");
    hub.fromDevice(device.id, { type: "cli.reply", opId, ok: false, error: { code: "unknown" } });
    hub.fromDevice(device.id, { type: "cli.reply", opId, ok: true, result: {} });
    hub.fromDevice(device.id, { type: "cli.reply", opId, ok: true, result: unconfirmed });
    expect(status()).toBe("unknown");
    expect(settled).not.toHaveBeenCalled();
    hub.fromDevice(device.id, { type: "cli.reply", opId, ok: true, result: { ...unconfirmed, delivery: "confirmed" } });
    expect(status()).toBe("succeeded");
    expect(settled).toHaveBeenCalledTimes(1);
    expect(device.ops("send")).toHaveLength(1);
    device.onOp = () => ({ ok: true, result: { ...unconfirmed, nativeQueued: true } });
    await expect(hub.send("t", key, "queued")).resolves.toMatchObject({ nativeQueued: true });
    device.onOp = () => ({ ok: false, error: { code: "unknown" } });
    await expect(hub.op("t", device.id, key, "steer", { ref: "codex:a", text: "guide" })).rejects.toMatchObject({ code: "unknown" });
    expect(f.app.store.get("SELECT status FROM cli_agent_ops WHERE op='steer'")?.status).toBe("unknown");
    off();
  });

  it("rejects a second mutating op on a busy session", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "busy");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");
    device.onOp = (message) => message.op === "send" ? undefined : defaultOp(message);
    const first = f.call("cli-agents/send", { key, text: "one" });
    await until(() => device.ops("send").length === 1, "first send at device");
    const second = await f.call("cli-agents/send", { key, text: "two" });
    expect(second).toMatchObject({ status: 409, data: { code: "busy" } });
    const op = device.ops("send")[0];
    device.send({ type: "cli.reply", opId: op.opId, ok: true, result: { turn: 2, started: false } });
    expect((await first).status).toBe(200);
  });

  it("passes the device's own refusal wording through, and falls back to the standard text without one", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "words");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");

    device.onOp = (message) => message.op === "send" ? { ok: false, error: { code: "busy", message: "电脑上有人正在输入" } } : defaultOp(message);
    const typing = await f.call("cli-agents/send", { key, text: "hello" });
    expect(typing).toMatchObject({ status: 409, data: { code: "busy", error: "电脑上有人正在输入" } });

    device.onOp = (message) => message.op === "send" ? { ok: false, error: { code: "busy" } } : defaultOp(message);
    const bare = await f.call("cli-agents/send", { key, text: "hello" });
    expect(bare).toMatchObject({ status: 409, data: { code: "busy", error: CLI_ERROR_TEXT.busy } });

    // a long device message stays short
    device.onOp = (message) => message.op === "send" ? { ok: false, error: { code: "busy", message: "忙".repeat(900) } } : defaultOp(message);
    const long = await f.call("cli-agents/send", { key, text: "hello" });
    expect(long.status).toBe(409);
    expect(String(long.data.error).length).toBeLessThanOrEqual(200);
  });

  it("never resends a mutating op after the device reconnects, and settles it from a late answer", async () => {
    const f = await fixture({ graceMs: 0, opTimeoutMs: 5000 });
    const device = await connectDevice(f, "flaky");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");
    device.onOp = (message) => message.op === "send" ? undefined : defaultOp(message);
    const pending = f.call("cli-agents/send", { key, text: "do it once" });
    const op = await until(() => device.ops("send")[0], "send at device");
    device.kill();
    const result = await pending;
    expect(result).toMatchObject({ status: 409, data: { code: "unknown" } });
    expect(f.app.store.get("SELECT status FROM cli_agent_ops WHERE id=?", op.opId)?.status).toBe("unknown");

    const again = await connectDevice(f, "flaky", { pair: { deviceId: device.id, token: device.token } });
    again.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.session(key)?.online, "back online");
    await wait(150);
    expect(again.ops("send")).toHaveLength(0);
    expect(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_ops")?.n).toBe(1);

    // The device did act: its late answer settles the record, and nothing else happens.
    again.send({ type: "cli.reply", opId: op.opId, ok: true, result: { turn: 1, started: true } });
    await until(() => f.app.store.get("SELECT status FROM cli_agent_ops WHERE id=?", op.opId)?.status === "succeeded", "late reply settled");
    expect(again.ops("send")).toHaveLength(0);
  });

  it("fails a read as device_offline when the link drops, without recording it", async () => {
    const f = await fixture({ graceMs: 0, opTimeoutMs: 5000 });
    const device = await connectDevice(f, "drop");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    device.onOp = (message) => message.op === "read" ? undefined : defaultOp(message);
    const read = f.app.cliHub.op("t", device.id, keyOf(device, "a"), "read", { ref: "claude:a" });
    await until(() => device.ops("read").length === 1, "read at device");
    device.kill();
    await expect(read).rejects.toMatchObject({ code: "device_offline" });
    expect(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_ops")?.n).toBe(0);
  });

  it("resumes Codex watch and read at the cached epoch and refreshes a missing final tail only for active viewers", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "resume");
    const ref = "codex:a", key = keyOf(device, "a", "codex"), hub = f.app.cliHub;
    device.sessions([wire("a", { engine: "codex" })], { full: true });
    await until(() => hub.session(key)?.online);
    hub.fromDevice(device.id, { type: "cli.items", ref, reset: true, epoch: 2, items: [{ ...item(1), seq: 1 }] });
    const off = hub.subscribe(key, () => undefined);
    await until(() => device.ops("watch").length === 1);
    expect(device.ops("watch")[0].args).toMatchObject({ ref, epochFloor: 2 });
    const end = { type: "cli.turn", ref, turn: 1, reason: "end", endedAt: 1500 };
    hub.fromDevice(device.id, end);
    hub.fromDevice(device.id, end);
    await until(() => device.ops("watch").length === 2);
    expect(device.ops("watch")[1].args).toMatchObject({ ref, epochFloor: 2 });
    hub.fromDevice(device.id, { type: "cli.items", ref, epoch: 2, items: [{ ...item(2, "final"), seq: 2, ts: 1500 }] });
    device.onOp = () => ({ ok: true, result: { items: [item(3, "stale")], more: false, epoch: 1 } });
    expect(await hub.items("t", key)).toMatchObject({ epoch: 2, items: [{ text: "hello 1" }, { text: "final" }] });
    expect(device.ops("read")[0].args).toMatchObject({ ref, epochFloor: 2 });
    device.onOp = () => ({ ok: true, result: { items: [{ ...item(4), seq: 1 }], more: false, epoch: 3 } });
    await hub.items("t", key);
    hub.fromDevice(device.id, { type: "cli.items", ref, epoch: 2, items: [{ ...item(3), seq: 3 }] });
    expect(hub.cachedPage(key)).toMatchObject({ epoch: 3, items: [{ id: item(4).id }] });
    device.onOp = defaultOp;
    off();
    hub.fromDevice(device.id, { ...end, turn: 2, endedAt: 2000 });
    await until(() => device.ops("unwatch").length === 1);
    expect(device.ops("watch")).toHaveLength(2);
  });

  it("sends watch for the first subscriber, unwatch for the last, and watch again after a reconnect", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "watch");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const key = keyOf(device, "a");
    const seen: any[] = [];
    const off1 = f.app.cliHub.subscribe(key, (m) => seen.push(m));
    const off2 = f.app.cliHub.subscribe(key, () => undefined);
    await until(() => device.ops("watch").length === 1, "watch");
    device.send({ type: "cli.items", ref: "claude:a", items: [item(1)] });
    await until(() => seen.length === 1, "live item");
    expect(seen[0]).toMatchObject({ type: "items", key, items: [{ id: item(1).id }] });
    off1();
    await wait(50);
    expect(device.ops("unwatch")).toHaveLength(0);

    device.kill();
    await device.closed;
    const again = await connectDevice(f, "watch", { pair: { deviceId: device.id, token: device.token } });
    await until(() => again.ops("watch").length === 1, "watch after reconnect");
    off2();
    await until(() => again.ops("unwatch").length === 1, "unwatch");
  });
});

describe("terminal streams", () => {
  it("closes streams with device_offline when the device goes away, and refuses to open on an offline one", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "term");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const sink = makeSink();
    const { browserSid } = await openTerminal(f, device, sink, "a", false);
    expect(f.app.cliHub.streamCount()).toBe(1);
    expect(f.app.store.get("SELECT COUNT(*) n FROM audit_records WHERE action='cli.term.control'")?.n).toBe(1);
    device.kill();
    await until(() => sink.log.find((e) => e.type === "closed"), "closed");
    expect(sink.log.find((e) => e.type === "closed")).toMatchObject({ sid: browserSid, reason: "device_offline" });
    expect(f.app.cliHub.streamCount()).toBe(0);

    f.app.cliHub.openStream(sink.sink, keyOf(device, "a"), "r2", 80, 24, false);
    expect(sink.log.at(-1)).toMatchObject({ type: "error", code: "device_offline", req: "r2" });
  });

  it("re-addresses output and input frames with the right sid, and forwards credit within what was delivered", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "frames");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const sink = makeSink();
    const { deviceSid, browserSid } = await openTerminal(f, device, sink, "a", false);

    device.ws.send(encodeTermFrame(TERM_OUTPUT, deviceSid, new Uint8Array(10_000).fill(65)));
    await until(() => sink.frames.length === 1, "output frame");
    expect(decodeTermFrame(sink.frames[0])).toMatchObject({ type: TERM_OUTPUT, sid: browserSid });
    expect(decodeTermFrame(sink.frames[0])!.payload.length).toBe(10_000);

    f.app.cliHub.streamInput(sink.sink, browserSid, new Uint8Array([104, 105]));
    const input = await until(() => device.bins.find((b) => b[0] === TERM_INPUT), "input frame");
    expect(decodeTermFrame(input)).toMatchObject({ type: TERM_INPUT, sid: deviceSid });
    expect(Array.from(decodeTermFrame(input)!.payload)).toEqual([104, 105]);

    f.app.cliHub.streamResize(sink.sink, browserSid, 100, 30);
    await until(() => device.msgs.find((m) => m.type === "cli.term.resize"), "resize");

    // Credit beyond what was delivered is clamped; nothing is credited twice.
    f.app.cliHub.streamCredit(sink.sink, browserSid, 4096);
    f.app.cliHub.streamCredit(sink.sink, browserSid, 1_000_000);
    f.app.cliHub.streamCredit(sink.sink, browserSid, 1_000_000);
    await until(() => device.msgs.filter((m) => m.type === "cli.term.credit").length === 2, "credits");
    await wait(50);
    const credits = device.msgs.filter((m) => m.type === "cli.term.credit");
    expect(credits.map((c) => c.bytes)).toEqual([4096, 10_000 - 4096]);
    expect(credits.every((c) => c.sid === deviceSid)).toBe(true);

    // Another browser cannot drive this stream.
    const other = makeSink("other");
    f.app.cliHub.streamInput(other.sink, browserSid, new Uint8Array([1]));
    await wait(30);
    expect(device.bins.filter((b) => b[0] === TERM_INPUT)).toHaveLength(1);

    f.app.cliHub.streamClose(sink.sink, browserSid);
    await until(() => device.msgs.find((m) => m.type === "cli.term.close"), "close at device");
    expect(sink.log.some((e) => e.type === "closed")).toBe(false);
  });

  it("passes the device's close reason through and closes open streams as closed on shutdown", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "reasons");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const first = makeSink();
    const a = await openTerminal(f, device, first, "a", false);
    device.send({ type: "cli.term.closed", sid: a.deviceSid, reason: "exited", exitCode: 0 });
    await until(() => first.log.find((e) => e.type === "closed"), "closed");
    expect(first.log.find((e) => e.type === "closed")).toMatchObject({ sid: a.browserSid, reason: "exited" });
    expect(f.app.cliHub.streamCount()).toBe(0);

    const second = makeSink();
    f.app.cliHub.openStream(second.sink, keyOf(device, "a"), "r2", 80, 24, true);
    await until(() => device.msgs.filter((m) => m.type === "cli.term.open").length === 2, "second open");
    f.app.cliHub.close();
    expect(second.log.at(-1)).toMatchObject({ type: "closed", reason: "closed" });
  });

  it("keeps observe streams read-only", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "observe");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const sink = makeSink();
    const { browserSid } = await openTerminal(f, device, sink, "a", true);
    expect(f.app.store.get("SELECT COUNT(*) n FROM audit_records WHERE action='cli.term.control'")?.n).toBe(0);
    f.app.cliHub.streamInput(sink.sink, browserSid, new Uint8Array([1]));
    f.app.cliHub.streamResize(sink.sink, browserSid, 10, 10);
    expect(sink.log.at(-1)).toMatchObject({ type: "error", code: "read_only" });
    await wait(30);
    expect(device.bins.filter((b) => b[0] === TERM_INPUT)).toHaveLength(0);
    expect(device.msgs.some((m) => m.type === "cli.term.resize")).toBe(false);
  });

  it("drops a stream whose browser does not drain, and tells the device", async () => {
    const f = await fixture({ graceMs: 0, streamBufferMax: 50_000 });
    const device = await connectDevice(f, "overflow");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const sink = makeSink();
    sink.hold();
    const { deviceSid, browserSid } = await openTerminal(f, device, sink, "a", false);
    for (let i = 0; i < 3; i++) device.ws.send(encodeTermFrame(TERM_OUTPUT, deviceSid, new Uint8Array(30_000)));
    await until(() => sink.log.find((e) => e.type === "closed"), "overflow close");
    expect(sink.log.find((e) => e.type === "closed")).toMatchObject({ sid: browserSid, reason: "overflow" });
    expect(sink.frames).toHaveLength(1);
    await until(() => device.msgs.find((m) => m.type === "cli.term.close" && m.sid === deviceSid), "close sent to device");
    expect(f.app.cliHub.streamCount()).toBe(0);
  });

  it("keeps draining streams under the cap and reports device terminal errors", async () => {
    const f = await fixture({ graceMs: 0, streamBufferMax: 50_000 });
    const device = await connectDevice(f, "drain");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const sink = makeSink();
    const { deviceSid } = await openTerminal(f, device, sink, "a", false);
    for (let i = 0; i < 10; i++) device.ws.send(encodeTermFrame(TERM_OUTPUT, deviceSid, new Uint8Array(30_000)));
    await until(() => sink.frames.length === 10, "all frames");
    expect(sink.log.some((e) => e.type === "closed")).toBe(false);

    const second = makeSink();
    f.app.cliHub.openStream(second.sink, keyOf(device, "a"), "r9", 80, 24, false);
    const open = await until(() => device.msgs.filter((m) => m.type === "cli.term.open")[1], "second open");
    device.send({ type: "cli.term.error", sid: open.sid, code: "not_found" });
    await until(() => second.log.find((e) => e.type === "error"), "open error");
    expect(second.log[0]).toMatchObject({ code: "not_found", req: "r9" });
    expect(f.app.cliHub.streamCount()).toBe(1);
  });

  it("gives up on a terminal open the device never answers", async () => {
    const f = await fixture({ graceMs: 0, streamOpenMs: 100 });
    const device = await connectDevice(f, "mute");
    device.sessions([wire("a")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 1, "listed");
    const sink = makeSink();
    f.app.cliHub.openStream(sink.sink, keyOf(device, "a"), "r1", 80, 24, false);
    await until(() => sink.log.find((e) => e.type === "error"), "open timeout");
    expect(sink.log[0]).toMatchObject({ code: "unknown", req: "r1" });
    await until(() => device.msgs.find((m) => m.type === "cli.term.close"), "close at device");
    expect(f.app.cliHub.streamCount()).toBe(0);
  });

  it("limits the streams one browser can hold", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "many");
    const sink = makeSink();
    for (let i = 0; i < 8; i++) f.app.cliHub.openStream(sink.sink, keyOf(device, "a"), "r" + i, 80, 24, true);
    expect(sink.log).toHaveLength(0);
    f.app.cliHub.openStream(sink.sink, keyOf(device, "a"), "r8", 80, 24, true);
    expect(sink.log.at(-1)).toMatchObject({ type: "error", code: "busy", req: "r8" });
    f.app.cliHub.closeSink(sink.sink);
    expect(f.app.cliHub.streamCount()).toBe(0);
  });
});

describe("summary", () => {
  /** A hub on its own store with a link that goes nowhere: only the counting is under test. */
  function standalone() {
    const root = tempDir();
    const store = new CoreStore(root, randomBytes(32), OWNER);
    cleanups.push(() => store.close());
    const sent: CoreCliMessage[] = [];
    const link: CliLink = { sendCli: (_id, message) => { sent.push(message); }, sendCliBinary: () => undefined };
    let changes = 0;
    const hub = new CliAgentHub(store, link, () => { changes++; });
    cleanups.push(() => hub.close());
    return { hub, changes: () => changes, sent };
  }

  it("records state transitions, closes spans offline and resumes the same state after reconnect", () => {
    const { hub } = standalone();
    const cap = { version: 1 as const, engines: ["claude" as const], terminal: { name: "herdr-core" as const, version: "1", ready: true } };
    hub.deviceOnline("dev1", cap);
    const send = (state: string, seq: number) => hub.fromDevice("dev1", { type: "cli.sessions", full: true, seq, removes: [], upserts: [wire("a", {state})] });
    send("running", 1);
    send("running", 2);
    send("waiting", 3);
    hub.deviceOffline("dev1");
    expect(hub.store.all("SELECT state FROM cli_agent_spans WHERE ended_at IS NOT NULL ORDER BY id").map(s => s.state)).toEqual(["running","waiting"]);
    hub.deviceOnline("dev1", cap);
    send("waiting", 1);
    expect(hub.store.get("SELECT count(*) AS n FROM cli_agent_spans WHERE ended_at IS NULL")?.n).toBe(1);
    hub.fromDevice("dev1", { type: "cli.sessions", full: true, seq: 2, upserts: [], removes: [] });
    expect(hub.store.all("SELECT * FROM cli_agent_spans")).toHaveLength(0);
  });

  it("closes interrupted spans on restart, prunes expired history and restricts timeline reads", async () => {
    const { hub } = standalone(), at = Date.now();
    hub.deviceOnline("dev1", { version:1, engines:["claude"], terminal:{name:"herdr-core",version:"1",ready:true} });
    hub.fromDevice("dev1",{ type:"cli.sessions",seq:1,full:true,upserts:[wire("a",{state:"running",lastActivityAt:at-3000})],removes:[] });
    hub.store.run("UPDATE cli_agent_spans SET started_at=?",at-5000);
    const old = at-9*DAY_MS;
    hub.store.run("INSERT INTO cli_agent_spans(session_key,state,started_at,ended_at) VALUES(?,?,?,?)","dev1:claude:a","running",old,old+100);
    hub.store.run("INSERT INTO cli_agent_turns VALUES(?,?,?,?,?,?,?)","dev1:claude:a","old",old,old+100,"end",hub.store.encrypt("{}"),old);
    hub.close();
    const restarted = new CliAgentHub(hub.store,hub.link,()=>{});
    try {
      expect(hub.store.all("SELECT ended_at FROM cli_agent_spans")).toEqual([{ended_at:at-3000}]);
      expect(hub.store.all("SELECT * FROM cli_agent_turns")).toHaveLength(0);
      const routes = new CliAgentRoutes(restarted,hub.store);
      const request = { method:"GET",pathname:"/api/cli-agents/timeline",owner:false,sessionId:"fixture",search:new URLSearchParams({from:"1",to:"2"}) };
      expect((await routes.handle(request))?.status).toBe(403);
      for (const [method,path] of [["GET","summary-settings"],["PUT","summary-settings"],["GET","session-summary"],["POST","harnesses/install"]])
        expect((await routes.handle({...request,method,pathname:"/api/cli-agents/"+path}))?.status).toBe(403);
      expect((await routes.handle({...request,owner:true}))?.status).toBe(200);
      expect((await routes.handle({...request,owner:true,search:new URLSearchParams()}))?.status).toBe(400);
    } finally { restarted.close(); }
  });

  it("corrects device time, keeps excerpts encrypted and aggregates Shanghai days without excerpts", () => {
    const { hub } = standalone(), at = Date.now(), deviceNow = at - 60_000;
    const clock = vi.spyOn(Date, "now").mockReturnValue(at);
    try {
      hub.deviceOnline("dev1", { version: 1, engines: ["claude"], terminal: { name: "herdr-core", version: "1", ready: true }, turnLedger: 1 });
      hub.fromDevice("dev1", { type: "cli.sessions", full: true, seq: 1, upserts: [wire("a")], removes: [] });
      const turn = { turnId: "t1", startedAt: deviceNow-200, endedAt: deviceNow-100, prompt: "private excerpt", reply: "",
        outcome: "end", plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [] };
      const send = (t: typeof turn) => hub.fromDevice("dev1", { type: "cli.turns", ref: "claude:a", deviceNow, turns: [t] });
      send(turn); send(turn); send({ ...turn, turnId: "old", startedAt: 1 });
      const rows = hub.store.all("SELECT * FROM cli_agent_turns");
      expect(rows).toHaveLength(1);
      expect(rows[0].digest_json).not.toContain(turn.prompt);
      expect(rows[0].started_at).toBe(at-200);
      expect(readTimeline(hub, at-1000, at)).toMatchObject({ level: "hours", sessions: [{ turns: [{ prompt: turn.prompt }] }] });
      hub.store.run("INSERT INTO cli_agent_spans(session_key,state,started_at,ended_at) VALUES(?,?,?,?)","dev1:claude:a","waiting",at-180,at-150);
      hub.store.insert("cli_agent_requests",{id:"fixture",session_key:"dev1:claude:a",kind:"permission",tool:"Bash",summary_json:hub.store.encrypt(JSON.stringify({summary:"确认请求"})),
        status:"pending",created_at:at-175,expires_at:at+1000});
      const hours = readTimeline(hub, at-1000,at);
      expect(hours).toMatchObject({sessions:[{turns:[{kind:"run",e:at-180},{kind:"wait",prompt:"确认请求"},{kind:"run",s:at-150}]}]});
      const days = readTimeline(hub, at-3*DAY_MS, at);
      expect(days).toMatchObject({ level: "days", sessions: [{ days: [{ activeMs: 100 }] }] });
      expect(JSON.stringify(days)).not.toContain(turn.prompt);
      hub.store.run("INSERT INTO cli_agent_spans(session_key,state,started_at,ended_at) VALUES(?,?,?,?)","dev1:claude:a","running",at-250,at-50);
      const partial = readTimeline(hub,at-300,at);
      if (partial.level !== "hours") throw new Error("expected hours");
      const [leading,run,wait,resumed,trailing] = partial.sessions[0].turns;
      expect([leading.s, leading.e, leading.prompt]).toEqual([at-250,at-200,undefined]);
      expect([run.prompt,wait.kind,resumed.prompt]).toEqual([turn.prompt,"wait",turn.prompt]);
      expect([trailing.s,trailing.e,trailing.prompt]).toEqual([at-100,at-50,undefined]);
      expect(timelineRange(new URLSearchParams({ from: "1", to: String(8*DAY_MS) }))).toBeNull();
    } finally { clock.mockRestore(); }
  });

  it("wakes clients only when the waiting or running count moves", () => {
    const { hub, changes } = standalone();
    const cap = { version: 1 as const, engines: ["claude" as const], terminal: null };
    hub.deviceOnline("dev1", cap as any);
    const base = changes();
    const send = (seq: number, upserts: unknown[], full = false) => hub.fromDevice("dev1", { type: "cli.sessions", full, upserts, removes: [], seq });

    send(1, [wire("a", { state: "running" }), wire("b")], true);
    expect(hub.summary()).toEqual({ waiting: 0, running: 1, paused: false });
    expect(changes()).toBe(base + 1);

    // A busy session rewriting its title or activity time is not a count change.
    send(2, [wire("a", { state: "running", title: "other", lastActivityAt: 5000 })]);
    send(3, [wire("b", { title: "idle but retitled" })]);
    expect(changes()).toBe(base + 1);

    send(4, [wire("a", { state: "waiting", waitingFor: "approval" })]);
    expect(hub.summary()).toEqual({ waiting: 1, running: 0, paused: false });
    expect(changes()).toBe(base + 2);

    // Hidden sessions drop out of the counts.
    expect(hub.hide("dev1:claude:a", true)).toBe(true);
    expect(hub.summary()).toEqual({ waiting: 0, running: 0, paused: false });
    expect(changes()).toBe(base + 3);

    // idle -> idle-like state changes that keep the counts do not fire either.
    send(5, [wire("b", { state: "idle", title: "again" })]);
    expect(changes()).toBe(base + 3);

    hub.hide("dev1:claude:a", false);
    expect(changes()).toBe(base + 4);
    hub.deviceOffline("dev1");
    expect(hub.summary()).toEqual({ waiting: 0, running: 0, paused: false });
    expect(changes()).toBe(base + 5);
  });

  it("counts invalid device payloads without failing", () => {
    const { hub } = standalone();
    hub.deviceOnline("dev1", { version: 1, engines: ["claude"], terminal: null } as any);
    hub.fromDevice("dev1", { type: "cli.sessions", full: "yes" });
    hub.fromDevice("dev1", { type: "cli.unknown" });
    hub.fromDevice("other-device", { type: "cli.sessions", full: true, upserts: [], removes: [], seq: 1 });
    expect(hub.invalidMessages).toBe(2);
    expect(hub.list().sessions).toEqual([]);
  });
});

describe("search, launch options and attachments", () => {
  const FULL = { ...CAP, features: ["search", "launchOptions", "attach"] };

  function directFixture(f: Fixture) {
    const objects = new Map<string, Buffer>();
    const reads: string[] = [];
    const etag = '"fixture-1"';
    const storage = new OssAttachmentObjects({
      bucket: "fixture", endpoint: "oss-cn-beijing.aliyuncs.com", accessKeyId: "test-id", accessKeySecret: "test-secret",
    }, async (url, init) => {
      const key = new URL(String(url)).pathname.slice(1);
      const headers = new Headers(init?.headers);
      if (init?.method === "PUT") {
        objects.set(key, Buffer.from(init.body as Uint8Array));
        return new Response(null, { headers: { etag } });
      }
      const data = objects.get(key);
      if (!data) return new Response(null, { status: 404 });
      const range = headers.get("range");
      reads.push(range || "full");
      if (range === "bytes=0-4123") {
        return new Response(new Uint8Array(data.subarray(0, 4124)), {
          status: 206, headers: { etag, "Content-Range": `bytes 0-4123/${data.length}` },
        });
      }
      return new Response(new Uint8Array(data), { headers: { etag } });
    });
    f.app.store.attachmentObjects = storage;
    const upload = async (key: string, kind: "attach" | "images", bytes: Buffer) => {
      const { data, status } = await f.call("cli-agents/uploads/prepare", { key, kind, name: "fixture.bin", size: bytes.length });
      expect(status).toBe(200);
      expect(data.mode).toBe("oss");
      const encrypted = sealCliFile(bytes, Buffer.from(data.fileKey, "base64"));
      const policy = JSON.parse(Buffer.from(data.fields.policy, "base64").toString());
      expect(policy.conditions).toEqual(expect.arrayContaining([
        { bucket: "fixture" }, { key: data.fields.key }, { "x-oss-object-acl": "private" },
        { "x-oss-forbid-overwrite": "true" }, ["content-length-range", encrypted.length, encrypted.length],
      ]));
      expect(JSON.stringify(data)).not.toContain("test-secret");
      objects.set(data.fields.key, encrypted);
      return { key, ticket: data.ticket, objectUrl: data.objectUrl };
    };
    const deviceFetch: typeof fetch = async (url, init) => {
      if (String(url).startsWith(f.app.origin + "/")) return fetch(url, init);
      expect(init?.redirect).toBe("error");
      expect(init?.credentials).toBe("omit");
      expect(new Headers(init?.headers).get("if-match")).toBe(etag);
      const object = objects.get(new URL(String(url)).pathname.slice(1))!;
      return new Response(new Uint8Array(object), { headers: { etag } });
    };
    return { reads, objects, upload, deviceFetch };
  }

  it.each([true, false])("delivers an encrypted file once, using device OSS support when available (%s)", async supported => {
    const f = await fixture(), storage = directFixture(f);
    const device = await connectDevice(f, "oss-file", { cap: { ...FULL, features: supported ? [...FULL.features, "ossAttach"] : FULL.features } });
    const key = keyOf(device, "file");
    device.sessions([wire("file"), wire("other")], { full: true });
    await until(() => f.app.cliHub.session(key));
    device.onOp = message => message.op === "attach" ? { ok: true, result: { path: "/tmp/fixture.bin" } } : defaultOp(message);
    const bytes = randomBytes(CLI_OSS_UPLOAD_THRESHOLD + 1);
    const receipt = await storage.upload(key, "attach", bytes);
    const complete = "cli-agents/uploads/complete";
    expect((await f.call(complete, { ...receipt, key: keyOf(device, "other") })).status).toBe(400);
    expect((await f.call(complete, { ...receipt, objectUrl: "https://other.invalid/file" })).status).toBe(400);
    expect(storage.reads).toEqual([]);
    expect(await f.call(complete, receipt)).toMatchObject({ status: 200, data: { path: "/tmp/fixture.bin" } });
    expect((await f.call(complete, receipt)).data.code).toBe("conflict");
    expect(device.ops("attach")).toHaveLength(1);
    const args = device.ops("attach")[0].args;
    if (supported) {
      expect(args.data).toBeUndefined();
      expect(storage.reads).toEqual(["bytes=0-4123"]);
      const data = await downloadCliFile(args.download, bytes.length, new AbortController().signal, storage.deviceFetch);
      expect(data.equals(bytes)).toBe(true);
    } else {
      expect(storage.reads).toEqual(["bytes=0-4123", "full"]);
      expect(Buffer.from(args.data, "base64").equals(bytes)).toBe(true);
    }
    expect(f.app.store.get("SELECT count(*) AS n FROM pending_attachment_deletions")?.n).toBe(1);
    expect(f.app.store.all("SELECT op FROM cli_agent_ops WHERE op='attach'")).toEqual([]);
  });

  it("authorizes direct media only after publication, preserving the legacy read and rejecting altered bodies", async () => {
    const f = await fixture(), storage = directFixture(f);
    const device = await connectDevice(f, "oss-media");
    const key = keyOf(device, "image");
    device.sessions([wire("image")], { full: true });
    await until(() => f.app.cliHub.session(key));
    const bytes = Buffer.alloc(CLI_OSS_UPLOAD_THRESHOLD + 1);
    bytes.set([137, 80, 78, 71, 13, 10, 26, 10]);
    const receipt = await storage.upload(key, "images", bytes);
    const completed = await f.call("cli-agents/uploads/complete", receipt);
    expect(completed.status).toBe(200);
    expect(f.app.store.all("SELECT * FROM pending_attachment_deletions")).toEqual([]);
    const text = `![file.png](${completed.data.path})`;
    const sent = await f.call("cli-agents/send", { key, text, delivery: "send", requestId: "oss-request", clientMessageId: "oss-message" });
    expect(sent.status).toBe(200);
    const prompt = String(device.ops("send").at(-1)?.args.text);
    expect(prompt).not.toContain("aliyuncs.com");
    const link = new URL(prompt.match(/\]\((https?:\/\/[^)]+)\)/)![1]);
    const unsigned = new URL(link.pathname, f.app.origin);
    expect((await fetch(unsigned, { headers: { Accept: CLI_OSS_MEDIA_TYPE } })).status).toBe(401);
    const media = await downloadCliMedia(link, storage.deviceFetch);
    expect(media.mimeType).toBe("image/png");
    expect(media.bytes.equals(bytes)).toBe(true);
    expect(storage.reads).toEqual(["bytes=0-4123"]);
    expect(Buffer.from(await (await fetch(link)).arrayBuffer()).equals(bytes)).toBe(true);
    const object = storage.objects.get(new URL(receipt.objectUrl).pathname.slice(1))!;
    object[object.length - 1] ^= 1;
    await expect(downloadCliMedia(link, storage.deviceFetch)).rejects.toThrow();
  });

  it("stores chat images privately in OSS, sends only a limited link, and keeps that link out of the transcript", async () => {
    const f = await fixture(), objects = new Map<string, string>();
    f.app.store.attachmentObjects = {
      async put(key, value) { objects.set(key, value); },
      async get(key) { return objects.get(key)!; },
    };
    const device = await connectDevice(f, "image fixture");
    device.sessions([wire("image-session")], { full: true });
    await until(() => f.app.cliHub.session(keyOf(device, "image-session")));
    const key = keyOf(device, "image-session");
    const bytes = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aEtcAAAAASUVORK5CYII=", "base64");
    const uploaded = await fetch(f.app.origin + "/api/cli-agents/images?key=" + encodeURIComponent(key), {
      method: "POST", headers: { Authorization: "Bearer " + OWNER, "Content-Type": "image/png" }, body: new Uint8Array(bytes),
    });
    expect(uploaded.status).toBe(200);
    const { path: imagePath } = await uploaded.json() as { path: string };
    expect(imagePath).toMatch(/^\/api\/cli-agents\/images\/[0-9a-f-]+$/);
    expect(device.ops("attach")).toHaveLength(0);
    expect([...objects.keys()]).toEqual([expect.stringContaining("nexbot/attachments/v1/")]);
    expect([...objects.values()][0]).not.toContain(bytes.toString("base64"));
    expect(f.app.store.get("SELECT ciphertext,published FROM cli_agent_images")).toEqual({ ciphertext: "", published: 0 });
    const preview = f.app.origin + imagePath, auth = { Authorization: "Bearer " + OWNER };
    expect((await fetch(preview)).status).toBe(401);
    expect((await fetch(preview, { headers: auth })).status).toBe(404);
    const text = `看看图片\n\n![fixture.png](${imagePath})`;
    expect((await f.call("cli-agents/send", { key, text, delivery: "send", clientMessageId: "image-message", requestId: "image-send" })).status).toBe(200);
    const outgoing: string = device.ops("send").at(-1)?.args.text;
    const link = /\]\((https?:\/\/[^)]+)\)/.exec(outgoing)?.[1] ?? "";
    expect(link).toContain(preview + "?ticket=");
    expect((await fetch(link.replace(/.$/, link.endsWith("0") ? "1" : "0"))).status).toBe(401);
    expect(Buffer.from(await (await fetch(link)).arrayBuffer())).toEqual(bytes);
    expect(Buffer.from(await (await fetch(preview, { headers: auth })).arrayBuffer())).toEqual(bytes);
    const compact = await fetch(preview + "?preview=1", { headers: auth });
    expect(compact.headers.get("Content-Type")).toBe("image/webp");
    expect(Buffer.from(await compact.arrayBuffer()).toString("ascii", 8, 12)).toBe("WEBP");
    device.onOp = (op) => op.op === "read" ? {
      ok: true, result: { items: [{ kind: "user", id: "image-message", ts: 123, text: outgoing }], more: false },
    } : defaultOp(op);
    const transcript = await f.call("cli-agents/items?key=" + encodeURIComponent(key));
    expect(transcript.data.items[0].text).toBe(text);
  });

  it("stores private NexAgent videos, streams byte ranges for playback, and supports downloads", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "video fixture");
    device.sessions([wire("video-session")], { full: true });
    await until(() => f.app.cliHub.session(keyOf(device, "video-session")));
    const key = keyOf(device, "video-session");
    const mp4 = Buffer.concat([
      Buffer.from([0x00, 0x00, 0x00, 0x18]),
      Buffer.from("ftypisom", "ascii"),
      Buffer.from([0x00, 0x00, 0x02, 0x00]),
      Buffer.from("isommp41", "ascii"),
      Buffer.from("mdat1234567890", "ascii"),
    ]);
    const uploaded = await fetch(f.app.origin + "/api/cli-agents/images?key=" + encodeURIComponent(key), {
      method: "POST",
      headers: { Authorization: "Bearer " + OWNER, "Content-Type": "video/mp4" },
      body: new Uint8Array(mp4),
    });
    expect(uploaded.status).toBe(200);
    const { path: videoPath } = await uploaded.json() as { path: string };
    expect(videoPath).toMatch(/^\/api\/cli-agents\/images\/[0-9a-f-]+$/);
    const text = `看看录屏\n\n![demo.mp4](${videoPath})`;
    expect((await f.call("cli-agents/send", { key, text, delivery: "send", clientMessageId: "video-message", requestId: "video-send" })).status).toBe(200);
    const auth = { Authorization: "Bearer " + OWNER };
    const ranged = await fetch(f.app.origin + videoPath + "?preview=1", { headers: { ...auth, Range: "bytes=0-15" } });
    expect(ranged.status).toBe(206);
    expect(ranged.headers.get("Content-Type")).toBe("video/mp4");
    expect(ranged.headers.get("Accept-Ranges")).toBe("bytes");
    expect(ranged.headers.get("Content-Range")).toBe(`bytes 0-15/${mp4.length}`);
    expect(Buffer.from(await ranged.arrayBuffer())).toEqual(mp4.subarray(0, 16));
    const download = await fetch(f.app.origin + videoPath + "?download=1&name=demo.mp4", { headers: auth });
    expect(download.status).toBe(200);
    expect(download.headers.get("Content-Disposition")).toContain("attachment;");
    expect(Buffer.from(await download.arrayBuffer())).toEqual(mp4);
  });

  it("publishes a history image on first view and serves subsequent devices while the source is offline", async () => {
    const f = await fixture(), objects = new Map<string, string>();
    f.app.store.attachmentObjects = {
      async put(key, value) { objects.set(key, value); },
      async get(key) { return objects.get(key)!; },
    };
    const device = await connectDevice(f, "history image source");
    const key = keyOf(device, "history");
    device.sessions([wire("history")], { full: true });
    await until(() => f.app.cliHub.session(key));
    const locator = "history:42:" + "a".repeat(64);
    const bytes = Buffer.from("UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAfQ//73v/+BiOh/AAA=", "base64");
    device.onOp = op => {
      if (op.op === "read") return { ok: true, result: { items: [{ kind: "user", ts: 1, id: "msg", text: "", images: [locator] }], more: false } };
      if (op.op === "history_image") return { ok: true, result: { data: bytes.toString("base64") } };
      return defaultOp(op);
    };
    const page = await f.call("cli-agents/items?key=" + encodeURIComponent(key));
    const url = f.app.origin + page.data.items[0].images[0] + "?preview=1";
    expect(objects.size).toBe(0);
    expect((await fetch(url)).status).toBe(401);
    expect(device.ops("history_image")).toHaveLength(0);
    const get = async () => Buffer.from(await (await fetch(url, { headers: { Authorization: "Bearer " + OWNER } })).arrayBuffer());
    expect(await Promise.all([get(), get()])).toEqual([bytes, bytes]);
    expect(device.ops("history_image")).toHaveLength(1);
    expect(device.ops("history_image")[0].args).toEqual({ ref: "claude:history", itemId: "msg", locator });
    expect(objects.size).toBe(1);
    device.kill();
    await device.closed;
    expect(await get()).toEqual(bytes);
  });

  it("searches the online computers that can, keys the hits, drops unknown sessions and survives a failing computer", async () => {
    const f = await fixture();
    const a = await connectDevice(f, "search-a", { cap: FULL });
    const b = await connectDevice(f, "search-b", { cap: FULL });
    const old = await connectDevice(f, "search-old");
    a.sessions([wire("older", { lastActivityAt: 1000 }), wire("newer", { lastActivityAt: 5000 })], { full: true });
    b.sessions([wire("b1", { lastActivityAt: 3000 })], { full: true });
    old.sessions([wire("o1")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 4, "listed");
    a.onOp = (message) => message.op === "search"
      ? { ok: true, result: { hits: [{ ref: "claude:older", snippet: "old hit" }, { ref: "claude:newer", snippet: "new hit" }, { ref: "claude:ghost", snippet: "unknown" }] } }
      : defaultOp(message);
    b.onOp = (message) => message.op === "search" ? { ok: false, error: { code: "unknown" } } : defaultOp(message);

    const found = await f.call(`cli-agents/search?q=${encodeURIComponent("部署 main")}`);
    expect(found.status).toBe(200);
    expect(found.data.hits).toEqual([
      { key: keyOf(a, "newer"), snippet: "new hit" },
      { key: keyOf(a, "older"), snippet: "old hit" },
    ]);
    expect(a.ops("search").at(-1)!.args).toEqual({ query: "部署 main" });
    expect(b.ops("search")).toHaveLength(1);
    // an executor without the feature is never asked
    expect(old.ops("search")).toHaveLength(0);
    // a search is not a change: nothing is recorded
    expect(f.app.store.all("SELECT op FROM cli_agent_ops")).toEqual([]);

    expect((await f.call("cli-agents/search?q=")).status).toBe(400);
    expect((await f.call("cli-agents/search?q=%20%20")).status).toBe(400);
    expect((await f.call(`cli-agents/search?q=${"x".repeat(201)}`)).status).toBe(400);
  });

  it("advertises supported session commands without opening a terminal or waiting for skill discovery", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "commands", { cap: { ...FULL, features: [...FULL.features, "compact", "models", "skills"] } });
    const terminal = { liveIn: "nexbot", sendVia: "terminal" };
    device.sessions([wire("managed", { ...terminal, terminal: "t1" }), wire("external", { liveIn: "terminal", sendVia: "inbox" }),
      wire("stopped", { ...terminal, terminal: "t2", state: "stopped" })], { full: true });
    await until(() => !!f.app.cliHub.session(keyOf(device, "managed")), "listed");
    const managed = f.app.cliHub.session(keyOf(device, "managed"));
    expect(managed?.commands?.map(row => row.name).sort()).toEqual(["compact", "effort", "model"]);
    expect(f.app.cliHub.session(keyOf(device, "external"))?.commands).toBeUndefined();
    expect(f.app.cliHub.session(keyOf(device, "stopped"))?.commands).toBeUndefined();
    expect(device.ops("skills")).toHaveLength(0);
    expect(device.ops("send")).toHaveLength(0);
  });

  it("lists a computer's CLI models, and refuses an executor that cannot", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "models", { cap: { ...FULL, features: [...FULL.features, "models"] } });
    const old = await connectDevice(f, "models-old", { cap: FULL });
    const catalog = { current: "auto/claude-opus-5-5[1m]", models: [{ id: "auto/claude-opus-5-5[1m]", label: "Opus 5.5 · gateway", efforts: ["low", "high"] }, { id: "bad name", label: "x" }] };
    device.onOp = (message) => message.op === "models" ? { ok: true, result: catalog } : defaultOp(message);
    const listed = await f.call(`cli-agents/models?deviceId=${device.id}&engine=claude`);
    expect(listed).toMatchObject({ status: 200, data: { current: "auto/claude-opus-5-5[1m]", models: [{ id: "auto/claude-opus-5-5[1m]", label: "Opus 5.5 · gateway", efforts: ["low", "high"] }] } });
    expect(device.ops("models").at(-1)!.args).toEqual({ engine: "claude" });
    expect((await f.call(`cli-agents/models?deviceId=${old.id}&engine=claude`)).status).toBe(400);
    expect(old.ops("models")).toHaveLength(0);
    expect((await f.call(`cli-agents/models?deviceId=${device.id}&engine=gpt`)).status).toBe(400);
    // a model gateways name with a slash is a launch option too
    device.onOp = (message) => message.op === "start" ? { ok: true, result: { ref: "claude:new9", terminal: "t" } } : defaultOp(message);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", model: "auto/claude-opus-5-5[1m]" })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", model: "auto/claude-opus-5-5[1m]" });
  });

  it("normalizes legacy automatic mode to ask and never drops ask on older executors", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "perm", { cap: { ...FULL, features: [...FULL.features, "permissions"] } });
    const old = await connectDevice(f, "perm-old", { cap: FULL });
    device.sessions([wire("p1")], { full: true });
    await until(() => f.app.cliHub.list().sessions.some((s) => s.nativeId === "p1"), "listed");
    for (const target of [device, old]) target.onOp = (message) => message.op === "start" || message.op === "continue" ? { ok: true, result: { ref: "claude:p1", terminal: "t" } } : defaultOp(message);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", permissions: "ask" })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", permissions: "ask" });
    expect((await f.call("cli-agents/continue", { key: keyOf(device, "p1"), permissions: "full" })).status).toBe(200);
    expect(device.ops("continue").at(-1)!.args).toEqual({ ref: "claude:p1", permissions: "full" });
    // nothing chosen: the executor applies its own default (full for a new session)
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj" })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj" });
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", permissions: "auto" })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args.permissions).toBe("ask");
    for (const permissions of ["ask", "auto"]) {
      expect((await f.call("cli-agents/start", { deviceId: old.id, engine: "claude", cwd: "C:/proj", permissions })).status).toBe(400);
    }
    expect(old.ops("start")).toHaveLength(0);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", permissions: "root" })).status).toBe(400);
  });

  it("passes a CLI's other permission modes only to an executor that takes them, and refuses a mode the CLI lacks", async () => {
    const f = await fixture();
    const modes = await connectDevice(f, "perm-modes", { cap: { ...FULL, features: [...FULL.features, "permissions", "permissionModes"] } });
    const basic = await connectDevice(f, "perm-basic", { cap: { ...FULL, features: [...FULL.features, "permissions"] } });
    modes.sessions([wire("m1")], { full: true });
    await until(() => f.app.cliHub.list().sessions.some((s) => s.nativeId === "m1"), "listed");
    for (const target of [modes, basic]) target.onOp = (message) => message.op === "start" || message.op === "continue" ? { ok: true, result: { ref: "claude:m1", terminal: "t" } } : defaultOp(message);
    expect((await f.call("cli-agents/start", { deviceId: modes.id, engine: "claude", cwd: "C:/proj", permissions: "plan" })).status).toBe(200);
    expect(modes.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", permissions: "plan" });
    expect((await f.call("cli-agents/continue", { key: keyOf(modes, "m1"), permissions: "edits" })).status).toBe(200);
    expect(modes.ops("continue").at(-1)!.args).toEqual({ ref: "claude:m1", permissions: "edits" });
    // an executor with only full and ask keeps the CLI's own settings rather than a mode it cannot apply
    expect((await f.call("cli-agents/start", { deviceId: basic.id, engine: "claude", cwd: "C:/proj", permissions: "plan" })).status).toBe(200);
    expect(basic.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj" });
    expect((await f.call("cli-agents/start", { deviceId: modes.id, engine: "codex", cwd: "C:/proj", permissions: "edits" })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: modes.id, engine: "codex", cwd: "C:/proj", permissions: "readonly" })).status).toBe(200);
  });

  it("remembers each session's started or continued permission mode on the session view across restarts", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "perm-echo", { cap: { ...FULL, forkEngines: ["claude"], features: [...FULL.features, "permissions", "permissionModes"] } });
    const deltas: Array<{ key: string; permissions?: string }> = [];
    const unsubscribe = f.app.cliHub.onList((delta) => {
      for (const s of delta.upserts) deltas.push({ key: s.key, permissions: s.permissions });
    });
    try {
      device.onOp = (message) => message.op === "start" || message.op === "continue"
        ? { ok: true, result: { ref: "claude:e1", terminal: "t" } }
        : defaultOp(message);
      expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", permissions: "plan" })).status).toBe(200);
      device.sessions([wire("e1")], { full: true });
      await until(() => f.app.cliHub.session(keyOf(device, "e1")) !== null, "listed");
      expect(f.app.cliHub.session(keyOf(device, "e1"))?.permissions).toBe("plan");

      // continuing without a new permission keeps and re-sends the started permission
      expect((await f.call("cli-agents/continue", { key: keyOf(device, "e1") })).status).toBe(200);
      expect(device.ops("continue").at(-1)!.args).toEqual({ ref: "claude:e1", permissions: "plan" });
      expect(f.app.cliHub.session(keyOf(device, "e1"))?.permissions).toBe("plan");

      // continuing with a new permission updates the view and emits a list delta
      expect((await f.call("cli-agents/continue", { key: keyOf(device, "e1"), permissions: "ask" })).status).toBe(200);
      expect(f.app.cliHub.session(keyOf(device, "e1"))?.permissions).toBe("ask");
      expect(deltas.at(-1)).toEqual({ key: keyOf(device, "e1"), permissions: "ask" });

      // forking without a new permission inherits the parent session's permission mode
      device.onOp = (message) => message.op === "start"
        ? { ok: true, result: { ref: "claude:e2", terminal: "t2" } }
        : defaultOp(message);
      expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", forkFrom: keyOf(device, "e1") })).status).toBe(200);
      expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", forkFrom: "claude:e1", permissions: "ask" });

      // hydrating a fresh hub from the same SQLite store restores the latest permission mode
      const rehydrated = new CliAgentHub(f.app.store, f.app.cliHub.link, () => undefined);
      try {
        expect(rehydrated.session(keyOf(device, "e1"))?.permissions).toBe("ask");
      } finally {
        rehydrated.close();
      }
    } finally {
      unsubscribe();
    }
  });

  it("remembers each session's chosen effort across disconnects, restarts, continues, forks, and claude settings sends", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "effort-persist", { cap: { ...FULL, engines: ["claude", "agy"], forkEngines: ["claude"], features: [...FULL.features, "launchOptions", "claudeSettings"] } });
    const deltas: Array<{ key: string; effort?: string }> = [];
    const unsubscribe = f.app.cliHub.onList((delta) => {
      for (const s of delta.upserts) deltas.push({ key: s.key, effort: s.effort });
    });
    try {
      const agyId = "22222222-2222-4222-8222-222222222222";
      const agyKey = keyOf(device, agyId, "agy");
      device.onOp = (message) => message.op === "start" || message.op === "continue"
        ? { ok: true, result: { ref: `agy:${agyId}` } }
        : defaultOp(message);
      expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "agy", cwd: "C:/proj", effort: "xhigh" })).status).toBe(200);
      // Even when the device row omits wire.effort (like agy/zcode), Core keeps and publishes the chosen effort.
      device.sessions([wire(agyId, { engine: "agy", liveIn: "background", sendVia: "acp" })], { full: true });
      await until(() => f.app.cliHub.session(agyKey) !== null, "agy listed");
      expect(f.app.cliHub.session(agyKey)?.effort).toBe("xhigh");

      // Continuing without a new effort inherits the persisted effort.
      expect((await f.call("cli-agents/continue", { key: agyKey })).status).toBe(200);
      expect(device.ops("continue").at(-1)!.args).toEqual({ ref: `agy:${agyId}`, effort: "xhigh" });

      // Continuing with a new effort updates the view and emits a list delta.
      expect((await f.call("cli-agents/continue", { key: agyKey, effort: "medium" })).status).toBe(200);
      expect(f.app.cliHub.session(agyKey)?.effort).toBe("medium");
      expect(deltas.at(-1)).toEqual({ key: agyKey, effort: "medium" });

      // Transient discovery removal keeps persisted effort when the session reappears (matching sessionPermissions).
      const agyRow = wire(agyId, { engine: "agy", liveIn: "background", sendVia: "acp" });
      device.sessions([], { removes: [`agy:${agyId}`] });
      await until(() => f.app.cliHub.session(agyKey) === null, "agy transiently removed");
      device.sessions([agyRow]);
      await until(() => f.app.cliHub.session(agyKey) !== null, "agy rediscovered");
      expect(f.app.cliHub.session(agyKey)?.effort).toBe("medium");

      // Claude sessions inherit effort on fork and record claudeSettings.effort from send.
      const claudeKey = keyOf(device, "ce1");
      device.onOp = (message) => message.op === "start"
        ? { ok: true, result: { ref: message.args.forkFrom ? "claude:ce2" : "claude:ce1", terminal: "t" } }
        : message.op === "send"
          ? { ok: true, result: { turn: 1, started: true } }
          : defaultOp(message);
      expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", effort: "max" })).status).toBe(200);
      device.sessions([wire("ce1", { liveIn: "nexbot", terminal: "t" })]);
      await until(() => f.app.cliHub.session(claudeKey) !== null, "claude listed");
      expect(f.app.cliHub.session(claudeKey)?.effort).toBe("max");

      expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", forkFrom: claudeKey })).status).toBe(200);
      expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", forkFrom: "claude:ce1", effort: "max" });

      expect((await f.call("cli-agents/send", { key: claudeKey, text: "next", delivery: "send", clientMessageId: "m1", requestId: "r1", claudeSettings: { effort: "xhigh" } })).status).toBe(200);
      expect(f.app.cliHub.session(claudeKey)?.effort).toBe("xhigh");

      // Disconnecting the device does not erase Core's persisted effort.
      device.kill();
      await until(() => f.app.cliHub.session(agyKey)?.online === false, "offline");
      expect(f.app.cliHub.session(agyKey)?.effort).toBe("medium");
      expect(f.app.cliHub.session(claudeKey)?.effort).toBe("xhigh");

      // Hydrating a fresh hub from the same SQLite store restores both persisted efforts.
      const rehydrated = new CliAgentHub(f.app.store, f.app.cliHub.link, () => undefined);
      try {
        expect(rehydrated.session(agyKey)?.effort).toBe("medium");
        expect(rehydrated.session(claudeKey)?.effort).toBe("xhigh");
      } finally {
        rehydrated.close();
      }
    } finally {
      unsubscribe();
    }
  });

  it("overrides the previous permission on desktop Antigravity takeover and keeps later manual changes", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "agy-desktop", { cap: { ...FULL, engines: ["agy"], features: [...FULL.features, "permissions", "permissionModes"] } });
    const nativeId = "11111111-1111-4111-8111-111111111111";
    const key = keyOf(device, nativeId, "agy");
    const ref = `agy:${nativeId}`;
    const desktop = wire(nativeId, { engine: "agy", configDir: "C:\\Users\\Owner\\.gemini\\antigravity", state: "stopped" });
    const managed = { ...desktop, state: "idle", liveIn: "background", sendVia: "acp" };
    device.onOp = message => message.op === "continue" ? { ok: true, result: { ref } } : defaultOp(message);
    device.sessions([managed], { full: true });
    await until(() => f.app.cliHub.session(key)?.sendVia === "acp");
    await f.app.cliHub.continueSession(OWNER, key, { permissions: "ask" });
    expect(f.app.cliHub.session(key)?.permissions).toBe("ask");

    device.sessions([desktop]);
    await until(() => f.app.cliHub.session(key)?.state === "stopped");
    const launch = { model: "gemini-4-neon", effort: "high" };
    expect((await f.call("cli-agents/continue", { key, ...launch })).status).toBe(200);
    expect(device.ops("continue").at(-1)?.args).toEqual({ ref, ...launch, permissions: "full" });
    expect(f.app.cliHub.session(key)?.permissions).toBe("full");

    device.sessions([managed]);
    await until(() => f.app.cliHub.session(key)?.sendVia === "acp");
    await f.app.cliHub.continueSession(OWNER, key, { permissions: "edits" });
    await f.app.cliHub.continueSession(OWNER, key, { model: "gemini-fixture" });
    expect(device.ops("continue").at(-1)?.args.permissions).toBe("edits");
    await f.app.cliHub.send(OWNER, key, "next");
    expect(device.ops("continue")).toHaveLength(4);
  });

  it("recovers a detached managed Windows Codex only before a human send and waits for the exact terminal", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "win-codex", { cap: { ...FULL, features: [...FULL.features, "permissions", "accounts"] } });
    const hub = f.app.cliHub;
    const key = keyOf(device, "lost", "codex");
    const ref = "codex:lost";
    const row = wire("lost", { engine: "codex", accountId: "acc1" });
    f.app.store.run("UPDATE devices SET platform='windows' WHERE id=?", device.id);
    device.sessions([row], { full: true });
    await until(() => hub.session(key)?.state === "idle");
    device.onOp = message => message.op === "continue"
      ? { ok: false, error: { code: "open_elsewhere" } }
      : { ok: false, error: { code: "not_in_terminal" } };
    await expect(hub.send(OWNER, key, "unmanaged")).rejects.toMatchObject({ code: "not_in_terminal" });
    f.app.store.insert("cli_agent_ops", {
      id: "managed-start", device_id: device.id, session_key: key, op: "start",
      args_json: JSON.stringify({ engine: "codex", cwd: row.cwd, permissions: "ask", accountId: "acc1" }),
      status: "succeeded", created_by: OWNER, created_at: 1, finished_at: 2,
    });
    await expect(hub.send("bot:fixture", key, "automatic")).rejects.toMatchObject({ code: "not_in_terminal" });
    await expect(hub.send(OWNER, key, "/compact")).rejects.toMatchObject({ code: "not_in_terminal" });
    expect(device.ops("continue")).toHaveLength(0);
    await expect(hub.send(OWNER, key, "blocked")).rejects.toMatchObject({ code: "open_elsewhere" });
    expect(device.ops("continue").at(-1)?.args).toEqual({ ref, permissions: "ask", accountId: "acc1" });
    device.onOp = () => ({ ok: false, error: { code: "unknown" } });
    await expect(hub.send(OWNER, key, "resume uncertain")).rejects.toMatchObject({ code: "hc_unavailable" });
    device.onOp = () => ({ ok: true, result: { ref, terminal: "unconfirmed" } });
    await expect(hub.send(OWNER, key, "no route")).rejects.toMatchObject({ code: "stopped" });
    const before = device.ops("send").length;
    expect(before).toBe(3);
    device.onOp = message => {
      if (message.op === "continue") {
        device.sessions([{ ...row, liveIn: "nexbot", terminal: "new", sendVia: "terminal" }]);
        return { ok: true, result: { ref, terminal: "new" } };
      }
      return defaultOp(message);
    };
    await hub.send(OWNER, key, "deliver once");
    expect(device.ops("send").slice(before).map(message => message.args)).toEqual([{ ref, text: "deliver once" }]);
    await hub.send(OWNER, key, "already attached");
    expect(device.ops("continue")).toHaveLength(4);
  });

  it("confirms full access before a direct desktop AGY send, without sending if takeover fails", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "agy-direct", { cap: { ...FULL, engines: ["agy"], features: [...FULL.features, "permissions"] } });
    const key = keyOf(device, "live", "agy");
    device.sessions([wire("live", { engine: "agy", liveIn: "desktop" })], { full: true });
    await until(() => f.app.cliHub.session(key));
    device.onOp = message => message.op === "continue" ? { ok: false, error: { code: "busy" } } : defaultOp(message);
    await expect(f.app.cliHub.send(OWNER, key, "blocked")).rejects.toMatchObject({ code: "busy" });
    expect(device.ops("send")).toHaveLength(0);
    expect(f.app.cliHub.session(key)?.permissions).toBeUndefined();

    device.onOp = message => message.op === "continue" ? { ok: true, result: { ref: "agy:live" } } : defaultOp(message);
    const sent = await f.call("cli-agents/send", { key, text: "first", delivery: "send", clientMessageId: "first", requestId: "first" });
    expect(sent.status).toBe(200);
    expect(device.ops("continue").at(-1)?.args).toEqual({ ref: "agy:live", permissions: "full" });
    expect(device.ops("send").map(message => message.args)).toEqual([{ ref: "agy:live", text: "first" }]);
    expect(f.app.cliHub.session(key)?.permissions).toBe("full");

    // The legacy send route can still trigger an implicit resume if the App lock could not be read.
    const unknown = keyOf(device, "unknown", "agy");
    device.sessions([wire("unknown", { engine: "agy", configDir: "/Users/owner/.gemini/antigravity", state: "stopped", writerUnknown: true })]);
    await until(() => f.app.cliHub.session(unknown)?.writerUnknown);
    device.onOp = message => message.op === "continue" ? { ok: true, result: { ref: message.args.ref } } : defaultOp(message);
    await f.app.cliHub.send(OWNER, unknown, "resume");
    expect(device.ops("continue").at(-1)?.args).toEqual({ ref: "agy:unknown", permissions: "full" });
  });

  it("does not silently take over a desktop session on a device without permission support", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "agy-old", { cap: { ...FULL, engines: ["agy"] } });
    const key = keyOf(device, "app", "agy");
    device.sessions([wire("app", { engine: "agy", liveIn: "desktop" })], { full: true });
    await until(() => f.app.cliHub.session(key));
    await expect(f.app.cliHub.send(OWNER, key, "hello")).rejects.toMatchObject({ code: "invalid" });
    expect(device.ops("continue")).toHaveLength(0);
    expect(device.ops("send")).toHaveLength(0);
  });

  it("does not grant desktop takeover permissions to automation or unrelated AGY CLI profiles", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "agy-scoped", { cap: { ...FULL, engines: ["agy"], features: [...FULL.features, "permissions"] } });
    device.sessions([
      wire("app", { engine: "agy", liveIn: "desktop" }),
      wire("cli", { engine: "agy", state: "stopped", configDir: "/home/user/.gemini/antigravity-cli" }),
    ], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 2);
    device.onOp = message => message.op === "continue" ? { ok: true, result: { ref: message.args.ref } } : defaultOp(message);
    await f.app.cliHub.continueSession("bot:fixture", keyOf(device, "app", "agy"));
    await f.app.cliHub.send("bot:fixture", keyOf(device, "app", "agy"), "hello");
    await f.app.cliHub.continueSession(OWNER, keyOf(device, "cli", "agy"));
    expect(device.ops("continue").map(message => message.args)).toEqual([{ ref: "agy:app" }, { ref: "agy:cli", permissions: "full" }]);
  });

  it("gives the user full access when a session without a recorded mode is resumed, and keeps a recorded one", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "unrecorded", { cap: { ...FULL, features: [...FULL.features, "permissions"] } });
    device.sessions([
      wire("outside", { state: "stopped" }), wire("automated", { state: "stopped" }), wire("chosen", { state: "stopped" }),
      wire("live", { liveIn: "nexbot", terminal: "t" }), wire("busy", { state: "running", liveIn: "terminal" }),
    ], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 5);
    device.onOp = message => message.op === "continue" ? { ok: true, result: { ref: message.args.ref, terminal: "t" } } : defaultOp(message);
    const resumed = async (actor: string, id: string, launch = {}) => {
      await f.app.cliHub.continueSession(actor, keyOf(device, id), launch);
      return device.ops("continue").at(-1)!.args.permissions;
    };
    expect(await resumed(OWNER, "outside")).toBe("full");
    expect(f.app.cliHub.session(keyOf(device, "outside"))?.permissions).toBe("full");
    expect(await resumed("bot:fixture", "automated")).toBeUndefined();
    await resumed(OWNER, "chosen", { permissions: "ask" });
    expect(await resumed(OWNER, "chosen")).toBe("ask");
    expect(await resumed(OWNER, "live")).toBeUndefined();
    expect(await resumed(OWNER, "busy")).toBeUndefined();
  });

  it.each(["snapshot", "delta"])("restores Antigravity full access after a %s temporarily drops the session", async (inventory) => {
    const f = await fixture();
    const device = await connectDevice(f, "agy-permissions", { cap: { ...FULL, engines: ["agy"], features: [...FULL.features, "permissions"] } });
    const nativeId = "11111111-1111-4111-8111-111111111111";
    const key = keyOf(device, nativeId, "agy");
    const ref = `agy:${nativeId}`;
    const session = wire(nativeId, { engine: "agy", state: "stopped" });
    device.onOp = (message) => message.op === "continue" ? { ok: true, result: { ref } } : defaultOp(message);
    device.sessions([session], { full: true });
    await until(() => f.app.cliHub.session(key), "Antigravity listed");
    expect((await f.call("cli-agents/continue", { key, permissions: "full" })).status).toBe(200);

    device.sessions([], inventory === "snapshot" ? { full: true } : { removes: [ref] });
    await until(() => f.app.cliHub.session(key) === null, "Antigravity removed from the list");
    device.sessions([session]);
    const rediscovered = await until(() => f.app.cliHub.session(key), "Antigravity listed again");
    expect(rediscovered.permissions).toBe("full");
    expect((await f.call("cli-agents/continue", { key })).status).toBe(200);
    expect(device.ops("continue").at(-1)!.args).toEqual({ ref, permissions: "full" });
  });

  it("passes each session's context usage to the page, and a change of usage alone", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "context", { cap: FULL });
    device.sessions([wire("c1", { context: { used: 5100, window: 200000 } }), wire("c2")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 2, "listed");
    const byKey = () => new Map(f.app.cliHub.list().sessions.map((session) => [session.nativeId, session]));
    expect(byKey().get("c1")?.context).toEqual({ used: 5100, window: 200000 });
    expect(byKey().get("c2")?.context).toBeUndefined();
    // the next turn: only the usage moved, and it still reaches the page
    device.sessions([wire("c1", { context: { used: 90000, window: 200000 } })]);
    await until(() => byKey().get("c1")?.context?.used === 90000, "usage updated");
    device.sessions([wire("c1", { context: { used: 90000, window: 200000, cacheHitRate: 0 } })]);
    await until(() => byKey().get("c1")?.context?.cacheHitRate === 0, "cache rate updated independently");
    const context = { used: 90000, window: 200000, cacheHitRate: 0, totalTokens: 380000 };
    device.sessions([wire("c1", { context })]);
    await until(() => byKey().get("c1")?.context?.totalTokens === 380000, "session total updated independently");
    expect(byKey().get("c1")?.context).toEqual(context);
    expect(byKey().get("c2")?.context).toBeUndefined();
  });

  it("has a computer look for its CLIs again and shows what it found, and refuses an executor that cannot", async () => {
    const f = await fixture();
    const cap = { ...FULL, engines: ["claude"], features: [...FULL.features, "probe"] };
    const device = await connectDevice(f, "probe", { cap });
    const old = await connectDevice(f, "probe-old", { cap: FULL });
    device.onOp = (message) => message.op === "probe" ? { ok: true, result: { capability: { ...cap, engines: ["claude", "codex"] } } } : defaultOp(message);
    const probed = await f.call("cli-agents/probe", { deviceId: device.id });
    expect(probed).toMatchObject({ status: 200, data: { device: { id: device.id, online: true, cliAgents: { engines: ["claude", "codex"] } } } });
    expect(device.ops("probe")).toHaveLength(1);
    expect(f.app.cliHub.list().devices.find((entry) => entry.id === device.id)?.cliAgents?.engines).toEqual(["claude", "codex"]);
    expect((await f.call("cli-agents/probe", { deviceId: "not a device" })).status).toBe(400);
    expect((await f.call("cli-agents/probe", { deviceId: old.id })).status).toBe(400);
    expect(old.ops("probe")).toHaveLength(0);
  });

  it("lists a computer's folders and starts in a folder it creates, and refuses an executor that cannot", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "dirs", { cap: { ...FULL, features: [...FULL.features, "dirs"] } });
    const old = await connectDevice(f, "dirs-old", { cap: FULL });
    const folder = { path: "C:\\proj", parent: "C:\\", exists: true, git: true, entries: [{ name: "src", path: "C:\\proj\\src" }, { name: "bad", path: "relative" }] };
    device.onOp = (message) => message.op === "dirs" ? { ok: true, result: folder }
      : message.op === "start" ? { ok: true, result: { ref: "claude:new7", terminal: "t" } } : defaultOp(message);
    const listed = await f.call(`cli-agents/dirs?deviceId=${device.id}&path=${encodeURIComponent("C:\\proj")}`);
    expect(listed).toMatchObject({ status: 200, data: { path: "C:\\proj", git: true, entries: [{ name: "src", path: "C:\\proj\\src" }] } });
    expect(device.ops("dirs").at(-1)!.args).toEqual({ path: "C:\\proj" });
    expect((await f.call(`cli-agents/dirs?deviceId=${device.id}`)).status).toBe(200);
    expect(device.ops("dirs").at(-1)!.args).toEqual({ path: "" });
    expect((await f.call(`cli-agents/dirs?deviceId=${device.id}&path=relative`)).status).toBe(400);
    expect((await f.call(`cli-agents/dirs?deviceId=${old.id}&path=${encodeURIComponent("C:\\proj")}`)).status).toBe(400);
    expect(old.ops("dirs")).toHaveLength(0);

    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/new/app", createDir: true })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/new/app", createDir: true });
    // a new folder has no repository to make a worktree of; an old executor would ignore the flag
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/new/app", createDir: true, worktreeBranch: "nexagent/x", requestId: "r-1" })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: old.id, engine: "claude", cwd: "C:/new/app", createDir: true })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/new/app", createDir: "yes" })).status).toBe(400);
  });

  it("passes model and effort to a computer that can take them and refuses an older one", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "launch", { cap: FULL });
    const old = await connectDevice(f, "launch-old");
    device.sessions([wire("c1", { engine: "codex" })], { full: true });
    old.sessions([wire("o1")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 2, "listed");
    device.onOp = (message) => {
      if (message.op === "start") return { ok: true, result: { ref: "claude:new1", terminal: "t" } };
      if (message.op === "continue") return { ok: true, result: { ref: message.args.ref, terminal: "t2" } };
      return defaultOp(message);
    };

    const started = await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", model: "opus", effort: "xhigh" });
    expect(started).toMatchObject({ status: 200, data: { key: keyOf(device, "new1") } });
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", model: "opus", effort: "xhigh" });
    const continued = await f.call("cli-agents/continue", { key: keyOf(device, "c1", "codex"), effort: "ultra" });
    expect(continued.status).toBe(200);
    expect(device.ops("continue").at(-1)!.args).toEqual({ ref: "codex:c1", effort: "ultra" });
    // empty values are "not chosen", today's launch
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", model: "", effort: null })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj" });

    // an effort the engine lacks, a model that is not a plain name
    const before = device.ops().length;
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", effort: "ultra" })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", model: "--yolo" })).status).toBe(400);
    expect((await f.call("cli-agents/continue", { key: keyOf(device, "c1", "codex"), effort: "turbo" })).status).toBe(400);
    expect(device.ops()).toHaveLength(before);

    const refused = await f.call("cli-agents/start", { deviceId: old.id, engine: "claude", cwd: "C:/proj", model: "opus" });
    expect(refused).toMatchObject({ status: 400, data: { code: "invalid", error: "电脑端版本过旧，升级后可用" } });
    const refusedContinue = await f.call("cli-agents/continue", { key: keyOf(old, "o1"), effort: "low" });
    expect(refusedContinue.data.error).toBe("电脑端版本过旧，升级后可用");
    expect(old.ops("start")).toHaveLength(0);
    expect(old.ops("continue")).toHaveLength(0);
  });

  it("uploads an attachment as the raw body, forwards it as base64 and refuses what is too big or too old", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "attach", { cap: FULL });
    const old = await connectDevice(f, "attach-old");
    device.sessions([wire("a")], { full: true });
    old.sessions([wire("o")], { full: true });
    await until(() => f.app.cliHub.list().sessions.length === 2, "listed");
    device.onOp = (message) => message.op === "attach" ? { ok: true, result: { path: "/tmp/nexbot-attachments/claude-a/1234abcd-shot.png" } } : defaultOp(message);
    const upload = (key: string, name: string, body: Uint8Array | string, headers: Record<string, string> = {}) =>
      fetch(`${f.app.origin}/api/cli-agents/attach?key=${encodeURIComponent(key)}&name=${encodeURIComponent(name)}`, { method: "POST", headers: { Authorization: "Bearer " + OWNER, "Content-Type": "image/png", ...headers }, body })
        .then(async (response) => ({ status: response.status, data: await response.json() as Record<string, any> }));

    const bytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0, 1, 2, 255]);
    const ok = await upload(keyOf(device, "a"), "截图 1.png", bytes);
    expect(ok).toEqual({ status: 200, data: { path: "/tmp/nexbot-attachments/claude-a/1234abcd-shot.png" } });
    const op = device.ops("attach").at(-1)!;
    expect(op.args).toEqual({ ref: "claude:a", name: "截图 1.png", data: Buffer.from(bytes).toString("base64") });
    // the file is neither in the op record nor in the audit trail; the audit keeps its size
    expect(f.app.store.all("SELECT op FROM cli_agent_ops WHERE op='attach'")).toEqual([]);
    const audit = f.app.store.all("SELECT details_json FROM audit_records WHERE action='cli.attach'").map((row) => String(row.details_json));
    expect(audit).toHaveLength(1);
    expect(JSON.parse(audit[0])).toMatchObject({ size: 8 });
    expect(audit[0]).not.toContain("截图");

    const tooBig = await upload(keyOf(device, "a"), "big.bin", new Uint8Array(8 * 1024 * 1024 + 1));
    expect(tooBig).toMatchObject({ status: 413, data: { code: "too_large" } });
    const outdated = await upload(keyOf(old, "o"), "a.png", bytes);
    expect(outdated).toMatchObject({ status: 400, data: { code: "invalid", error: "电脑端版本过旧，升级后可用" } });
    expect(old.ops("attach")).toHaveLength(0);
    expect((await upload("bad key", "a.png", bytes)).status).toBe(400);
    expect((await upload(keyOf(device, "a"), "", bytes)).status).toBe(400);
    expect((await upload(keyOf(device, "a"), "a.png", bytes, { "Sec-Fetch-Site": "cross-site" })).status).toBe(403);
    expect(device.ops("attach")).toHaveLength(1);
  });

  it("deduplicates worktree start retries by requestId instead of launching a second session", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "wt-dedup", { cap: FULL });
    let starts = 0;
    device.onOp = (message) => {
      if (message.op !== "start") return defaultOp(message);
      starts += 1;
      return { ok: true, result: { ref: `agy:sess-${starts}`, cwd: "C:/wt/nexagent-abc" } };
    };
    const body = { deviceId: device.id, engine: "agy", cwd: "C:/proj", worktreeBranch: "nexagent/abc", requestId: "req-same-1" };
    const [first, second] = await Promise.all([f.call("cli-agents/start", body), f.call("cli-agents/start", body)]);
    expect(first).toMatchObject({ status: 200, data: { key: keyOf(device, "sess-1", "agy"), cwd: "C:/wt/nexagent-abc" } });
    expect(second).toEqual(first);
    const third = await f.call("cli-agents/start", body);
    expect(third).toEqual(first);
    expect(device.ops("start")).toHaveLength(1);
    const conflict = await f.call("cli-agents/start", { ...body, worktreeBranch: "nexagent/other" });
    expect(conflict.status).toBe(409);
  });

  it("lists Git branches, forwards in-place branch and worktreeBaseBranch, and enforces gitBranch capability", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "git-branch", { cap: { ...FULL, features: [...FULL.features, "dirs", "gitBranch"] } });
    const old = await connectDevice(f, "git-branch-old", { cap: { ...FULL, features: [...FULL.features, "dirs"] } });
    device.onOp = (message) => {
      if (message.op === "branches") return { ok: true, result: { git: true, current: "main", dirty: true, branches: ["main", "dev", "bad name"] } };
      if (message.op === "start") return { ok: true, result: { ref: "claude:new-br", terminal: "t" } };
      return defaultOp(message);
    };

    const listed = await f.call(`cli-agents/branches?deviceId=${device.id}&cwd=${encodeURIComponent("C:\\proj")}`);
    expect(listed).toEqual({ status: 200, data: { git: true, current: "main", dirty: true, branches: ["main", "dev"], repoRoot: "C:\\proj", namedWorktrees: [] } });
    expect(device.ops("branches").at(-1)!.args).toEqual({ cwd: "C:\\proj" });
    expect((await f.call(`cli-agents/branches?deviceId=${device.id}&cwd=relative`)).status).toBe(400);
    expect((await f.call(`cli-agents/branches?deviceId=${old.id}&cwd=${encodeURIComponent("C:\\proj")}`)).status).toBe(400);
    expect(old.ops("branches")).toHaveLength(0);

    // in-place branch switch
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", branch: "dev" })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args).toEqual({ engine: "claude", cwd: "C:/proj", branch: "dev" });

    // worktree off an explicit base branch
    expect((await f.call("cli-agents/start", {
      deviceId: device.id, engine: "claude", cwd: "C:/proj",
      worktreeBranch: "nexagent/feat1", worktreeBaseBranch: "dev", requestId: "req-base-1",
    })).status).toBe(200);
    expect(device.ops("start").at(-1)!.args).toEqual({
      engine: "claude", cwd: "C:/proj",
      worktree: { branch: "nexagent/feat1", requestId: "req-base-1", baseBranch: "dev" },
    });

    // invalid combinations and older executors without gitBranch
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", branch: "dev", createDir: true })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", branch: "dev", worktreeBranch: "nexagent/x", requestId: "req-bad-1" })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", worktreeBaseBranch: "dev" })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", branch: "bad branch" })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: old.id, engine: "claude", cwd: "C:/proj", branch: "dev" })).status).toBe(400);
    expect((await f.call("cli-agents/start", { deviceId: old.id, engine: "claude", cwd: "C:/proj", worktreeBranch: "nexagent/x", worktreeBaseBranch: "dev", requestId: "req-old-1" })).status).toBe(400);
    expect(old.ops("start")).toHaveLength(0);
  });

  it("hides and restores multiple sessions in one batch and broadcasts a single list delta", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "batch-hide");
    const a = keyOf(device, "a"), b = keyOf(device, "b"), c = keyOf(device, "c");
    device.sessions([wire("a"), wire("b"), wire("c")], { full: true });
    await until(() => f.app.cliHub.session(c) !== null, "sessions loaded");

    const deltas: Array<{ upserts: string[]; removes: string[] }> = [];
    const unsubscribe = f.app.cliHub.onList((delta) => {
      deltas.push({ upserts: delta.upserts.map((s) => s.key), removes: [...delta.removes] });
    });
    cleanups.push(unsubscribe);

    const hidden = await f.call("cli-agents/hide", { keys: [a, b, a], hidden: true });
    expect(hidden).toEqual({ status: 200, data: { ok: true, count: 2 } });
    expect(f.app.cliHub.session(a)?.hidden).toBe(true);
    expect(f.app.cliHub.session(b)?.hidden).toBe(true);
    expect(f.app.cliHub.session(c)?.hidden).toBe(false);
    expect(deltas).toHaveLength(1);
    expect(deltas[0].upserts.sort()).toEqual([a, b].sort());

    const shown = await f.call("cli-agents/hide", { keys: [a, b], hidden: false });
    expect(shown).toEqual({ status: 200, data: { ok: true, count: 2 } });
    expect(f.app.cliHub.session(a)?.hidden).toBe(false);
    expect(f.app.cliHub.session(b)?.hidden).toBe(false);
    expect(deltas).toHaveLength(2);

    expect((await f.call("cli-agents/hide", { keys: [], hidden: true })).status).toBe(400);
    expect((await f.call("cli-agents/hide", { keys: ["bad"], hidden: true })).status).toBe(400);
    expect((await f.call("cli-agents/hide", { keys: [keyOf(device, "missing")], hidden: true })).status).toBe(404);
  });

  it("persists workspace-wide automation pause, records audit, pushes summary updates, and rejects non-human actors for human-only ops", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "pause-dev", {
      cap: { ...CAP, features: ["launchOptions", "permissions", "permissionModes"], forkEngines: ["claude"] },
    });
    const sessionKey = keyOf(device, "s1");
    device.sessions([wire("s1")], { full: true });
    await until(() => f.app.cliHub.session(sessionKey) !== null, "session loaded");
    const putPause = async (paused: unknown) => {
      const response = await fetch(f.app.origin + "/api/cli-agents/pause", {
        method: "PUT",
        headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" },
        body: JSON.stringify({ paused }),
      });
      return { status: response.status, data: await response.json() as Record<string, any> };
    };

    const summaries: Array<{ waiting: number; running: number; paused: boolean }> = [];
    const offSummary = f.app.cliHub.onSummary((summary) => summaries.push(summary));
    cleanups.push(offSummary);

    expect(await f.call("cli-agents/pause")).toEqual({ status: 200, data: { paused: false } });
    expect((await f.call("cli-agents")).data.paused).toBe(false);
    expect((await f.call("state")).data.cliAgents.paused).toBe(false);
    expect((await putPause("yes")).status).toBe(400);

    expect(await putPause(true)).toEqual({ status: 200, data: { paused: true } });
    expect(await f.call("cli-agents/pause")).toEqual({ status: 200, data: { paused: true } });
    expect((await f.call("cli-agents")).data.paused).toBe(true);
    expect((await f.call("state")).data.cliAgents.paused).toBe(true);
    expect(summaries.at(-1)?.paused).toBe(true);
    // Pause storage in cli_agent_supervision must never leak into supervision.overview().workspaces.
    expect((await f.call("cli-agents/supervision")).data.workspaces).toEqual([]);

    // Rehydrating a fresh hub from the same store preserves the paused switch without any migration.
    const restarted = new CliAgentHub(f.app.store, f.app.cliHub.link, () => undefined);
    cleanups.push(() => restarted.close());
    expect(restarted.automationPaused()).toBe(true);
    expect(restarted.summary().paused).toBe(true);

    for (const actor of ["bot:sample", "bot-links", "team:r1:worker", "supervisor"]) {
      await expect(f.app.cliHub.send(actor, sessionKey, "暂停期间不应投递")).rejects.toMatchObject({ code: "paused" });
    }
    expect(device.ops("send")).toHaveLength(0);
    // Human send works unaffected while paused and receives no provenance header.
    const humanSend = await f.call("cli-agents/send", { key: sessionKey, text: "人类直发消息" });
    expect(humanSend.status).toBe(200);
    expect(device.ops("send").at(-1)?.args).toMatchObject({ ref: "claude:s1", text: "人类直发消息" });

    // Resuming emits cli.resume audit and summary push.
    expect(await putPause(false)).toEqual({ status: 200, data: { paused: false } });
    expect(summaries.at(-1)?.paused).toBe(false);
    const audits = f.app.store.all("SELECT action FROM audit_records WHERE action IN ('cli.pause','cli.resume') ORDER BY rowid");
    expect(audits.map((row) => row.action)).toEqual(["cli.pause", "cli.resume"]);

    // Non-human actors cannot toggle pause or elevate existing sessions to full permissions.
    for (const actor of ["bot:b1", "team:r1:lead", "supervisor", "system", "bot-links", ""]) {
      expect(() => f.app.cliHub.setAutomationPaused(actor, true)).toThrow("只有用户本人可以切换全部暂停");
      await expect(f.app.cliHub.continueSession(actor, sessionKey, { permissions: "full" })).rejects.toThrow("只有用户本人可以把会话权限改成完全访问");
      await expect(f.app.cliHub.start(actor, device.id, "claude", "C:/proj", "claude:s1", { permissions: "full" })).rejects.toThrow("只有用户本人可以把会话权限改成完全访问");
    }
  });

  it("injects auto-context using start cwd even before cli.sessions lands, bounds wait to 1500ms, and logs sanitized timeout reason", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "auto-ctx-dev");
    device.onOp = (message) => {
      if (message.op === "start") return { ok: true, result: { ref: "claude:fresh-1", terminal: "t1", cwd: "C:/work/nex_bot" } };
      if (message.op === "send") return { ok: true, result: { turn: 1, started: true } };
      return defaultOp(message);
    };
    const seenCwds: string[] = [];
    f.app.cliHub.setAutoContextProvider(async (cwd) => {
      seenCwds.push(cwd);
      return "## NexBot 自动召回记忆（nex_bot）\n- [decision]（2026-12-20 id v1）：先备份再发布";
    });
    // Start returns ref without sending cli.sessions yet -> sessionRow is missing, start cwd fallback still injects.
    const started = await f.app.cliHub.start("owner", device.id, "claude", "C:/work/nex_bot");
    expect(f.app.cliHub.session(started.key)).toBeNull();
    await f.app.cliHub.send("owner", started.key, "检查部署流程");
    expect(seenCwds).toEqual(["C:/work/nex_bot"]);
    const firstSendText = String(device.ops("send").at(-1)?.args?.text ?? "");
    expect(firstSendText).toContain("<nexbot-memory-context>");
    expect(firstSendText).toContain("先备份再发布");
    expect(firstSendText).toContain("检查部署流程");

    // Hanging provider is bounded to 1500ms, sends original text, and logs one sanitized line.
    device.onOp = (message) => {
      if (message.op === "start") return { ok: true, result: { ref: "claude:fresh-2", terminal: "t2", cwd: "C:/work/nex_bot" } };
      if (message.op === "send") return { ok: true, result: { turn: 1, started: true } };
      return defaultOp(message);
    };
    f.app.cliHub.setAutoContextProvider((_cwd, _prompt, signal) => new Promise((resolve) => {
      signal.addEventListener("abort", () => resolve(""), { once: true });
    }));
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      const slow = await f.app.cliHub.start("owner", device.id, "claude", "C:/work/nex_bot");
      const t0 = Date.now();
      await f.app.cliHub.send("owner", slow.key, "PRIVATE-USER-PROMPT-42");
      expect(Date.now() - t0).toBeLessThan(2500);
      expect(device.ops("send").at(-1)?.args?.text).toBe("PRIVATE-USER-PROMPT-42");
      const logged = warn.mock.calls.map((args) => args.join(" ")).join("\n");
      expect(logged).toContain("[memory-auto-context] timeout");
      expect(logged).not.toContain("PRIVATE-USER-PROMPT-42");
    } finally {
      warn.mockRestore();
    }
  });

  it("tracks per-session current-link sync freshness across reconnect and notifies onSessionsSynced even when rows are unchanged", async () => {
    const f = await fixture();
    const device = await connectDevice(f, "sync-fresh-dev");
    const key = keyOf(device, "s1");
    const syncedDevices: string[] = [];
    const seenSyncedInList: boolean[] = [];
    cleanups.push(f.app.cliHub.onSessionsSynced((deviceId) => syncedDevices.push(deviceId)));
    cleanups.push(f.app.cliHub.onList((delta) => {
      if (delta.upserts.some((u) => u.key === key)) {
        seenSyncedInList.push(f.app.cliHub.isSessionsSynced(device.id));
      }
    }));

    device.sessions([wire("s1", { state: "idle" })], { full: true });
    await until(() => syncedDevices.length === 1, "initial full sync notified");
    expect(f.app.cliHub.isSessionSyncedOnCurrentLink(key)).toBe(true);
    expect(seenSyncedInList.at(-1)).toBe(true);

    device.kill();
    await until(() => !f.app.cliHub.isDeviceOnline(device.id), "offline");
    expect(f.app.cliHub.isSessionSyncedOnCurrentLink(key)).toBe(false);

    // Reconnect: before the device sends fresh `cli.sessions`, cached DB row is online but NOT fresh on the current link.
    const reconnected = await dial(
      f.app.origin.replace("http:", "ws:"),
      { deviceId: device.id, token: device.token },
      CAP,
      "sync-fresh-dev",
    );
    expect(f.app.cliHub.session(key)?.online).toBe(true);
    expect(f.app.cliHub.isSessionSyncedOnCurrentLink(key)).toBe(false);

    // Sending an identical `full: true` snapshot (zero DB column diff) still marks session fresh and triggers `onSessionsSynced`.
    reconnected.sessions([wire("s1", { state: "idle" })], { full: true });
    await until(() => syncedDevices.length === 2, "reconnect full sync notified without column diff");
    expect(f.app.cliHub.isSessionSyncedOnCurrentLink(key)).toBe(true);
  });
});
