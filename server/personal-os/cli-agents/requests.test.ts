// Agent mode pending requests (design section 8): a device reports a
// permission or question, browsers see it, an answer goes back through Core and
// is audited without its text. Disposable Core in a temp directory and a
// simulated device; no real account, device or CLI is involved.
import { mkdtempSync, rmSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { randomBytes, randomUUID } from "node:crypto";
import { startFakeModel } from "../../runtime/pi/p0/fake-model.ts";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "../index.ts";
import type { ServerMessage } from "../../../shared/cli-agents.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup(); });

const OWNER = "synthetic-cli-requests-owner";
const CAP = { version: 1, engines: ["claude", "codex", "agy", "zcode"], terminal: { name: "herdr-core", version: "0.1.21", ready: true } };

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

async function startFixtureCore(root: string, key: Buffer) {
  for (let attempt = 1; ; attempt++) {
    const app = await createPersonalApp({ dir: root, key, token: OWNER, identity: false, memoryRuntime: false, hostDevice: false, cliAgents: { graceMs: 0 } });
    try {
      // Windows can assign a port blocked by Fetch. Probe before pairing so no business call is retried.
      const probe = await fetch(app.origin + "/health", { signal: AbortSignal.timeout(5000) });
      await probe.arrayBuffer();
      if (!probe.ok) throw new Error(`Fixture health check failed (${probe.status})`);
      return app;
    } catch (error) {
      await app.close();
      if (attempt >= 8 || !(error instanceof Error && error.cause instanceof Error && error.cause.message === "bad port")) throw error;
    }
  }
}

async function fixture(persist?: { root: string; key: Buffer }) {
  const root = persist?.root ?? mkdtempSync(path.join(os.tmpdir(), "nex-cli-req-"));
  const key = persist?.key ?? randomBytes(32);
  if (!persist) {
    cleanups.push(() => {
      if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-cli-req-")) throw Error("Unsafe cleanup");
      rmSync(root, { recursive: true, force: true });
    });
  }
  const app = await startFixtureCore(root, key);
  let closed = false;
  const close = async () => {
    if (closed) return;
    closed = true;
    await app.close();
  };
  cleanups.push(close);
  const call = async (route: string, data?: unknown, method = data ? "POST" : "GET") => {
    const response = await fetch(app.origin + "/api/" + route, { method, headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" }, ...(data ? { body: JSON.stringify(data) } : {}) });
    return { status: response.status, data: await response.json() as Record<string, any> };
  };
  return { app, root, key, close, call };
}
type Fixture = Awaited<ReturnType<typeof fixture>>;

const wire = (nativeId: string, extra: Record<string, unknown> = {}) => ({
  engine: "claude", nativeId, configDir: "C:/cfg", cwd: "C:/proj", title: "title " + nativeId, state: "idle", lastActivityAt: 1000, ...extra,
});

interface Device {
  id: string;
  msgs: Array<Record<string, any>>;
  onOp: (message: Record<string, any>) => Record<string, any> | undefined;
  send(message: unknown): void;
  sessions(upserts: unknown[], extra?: { full?: boolean; removes?: string[] }): void;
  ops(op?: string): Array<Record<string, any>>;
  kill(): void;
  reconnect(): Promise<Device>;
}
let seq = 0;

async function connectDevice(f: Fixture, name: string, existing?: { deviceId: string; token: string }): Promise<Device> {
  const pair = existing ?? (await f.call("devices", { name })).data as { deviceId: string; token: string };
  const ws = new WebSocket(f.app.origin.replace("http:", "ws:") + "/dcp/v1/connect", { headers: { Authorization: "Bearer " + pair.token } });
  cleanups.push(() => { ws.terminate(); });
  const device: Device = {
    id: String(pair.deviceId), msgs: [],
    onOp: () => ({ ok: true, result: {} }),
    send: (message) => ws.send(JSON.stringify(message)),
    sessions: (upserts, extra = {}) => device.send({ type: "cli.sessions", full: extra.full ?? false, upserts, removes: extra.removes ?? [], seq: ++seq }),
    ops: (op) => device.msgs.filter((m) => m.type === "cli.op" && (!op || m.op === op)),
    kill: () => ws.terminate(),
    reconnect: () => connectDevice(f, name, pair),
  };
  ws.on("message", (raw, isBinary) => {
    if (isBinary) return;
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
    identity: { hostname: name, supported: ["device.info"] }, cliAgents: CAP,
  })));
  await Promise.race([until(() => device.msgs.find((m) => m.type === "bound"), "bound"), failed]);
  return device;
}

const keyOf = (device: Device, nativeId: string) => `${device.id}:claude:${nativeId}`;
const permission = (id: string, nativeId = "s1", extra: Record<string, unknown> = {}) => ({
  type: "cli.request", ref: "claude:" + nativeId, id, kind: "permission", tool: "Bash", summary: "run the secret build script", expiresAt: Date.now() + 60_000, ...extra,
});
const question = (id: string, nativeId = "s1") => ({
  type: "cli.request", ref: "claude:" + nativeId, id, kind: "question", tool: "AskUserQuestion", summary: "which color",
  questions: [{ question: "Which color?", options: [{ label: "red" }, { label: "blue" }] }], expiresAt: Date.now() + 60_000,
});

async function ready() {
  const f = await fixture();
  const device = await connectDevice(f, "requests-device");
  device.sessions([wire("s1")], { full: true });
  await until(() => f.app.cliHub.session(keyOf(device, "s1")), "session");
  const heard: ServerMessage[] = [];
  const off = f.app.cliHub.onRequests((message) => heard.push(message));
  cleanups.push(off);
  return { f, device, heard, key: keyOf(device, "s1") };
}

const approvalRoute = "cli-agents/auto-approval";
async function enableReviewer(f: Fixture) {
  const fake = await startFakeModel();
  cleanups.push(() => fake.close());
  const connectionId = f.app.store.saveConnection({
    name: "Reviewer", provider: "openai", endpoint: `${fake.origin}/v1`, apiKey: "synthetic-reviewer", defaultModel: "other",
  });
  f.app.store.saveModelVisibility({ connectionId, models: ["review", "other"], version: 0 });
  const settings = { enabled: true, selection: { connectionId, model: "review" }, script: "只允许读取当前项目。", version: 0 };
  expect((await f.call(approvalRoute, settings, "PUT")).status).toBe(200);
  return { fake, settings: { ...settings, version: 1 } };
}

const verdict = (decision: string, reason: string) => ({ kind: "openai-text" as const, text: JSON.stringify({ decision, reason }) });

describe("workspace approval reviewer", () => {
  it("uses the chosen model and replacement rules, claims before other reviewers and never remembers a grant", async () => {
    const { f, device, heard } = await ready();
    const initial = (await f.call(approvalRoute)).data;
    expect(initial).toMatchObject({ enabled: false, version: 0, script: "", selection: null });
    const { fake, settings } = await enableReviewer(f);
    expect((await f.call(approvalRoute, { ...settings, version: 0 }, "PUT")).status).toBe(409);
    expect((await f.call(approvalRoute, { ...settings, selection: { ...settings.selection, model: "hidden" } }, "PUT")).status).toBe(400);
    expect(f.app.store.get("SELECT script FROM auto_approval_settings")?.script).not.toContain(settings.script);
    const seen: string[] = [];
    cleanups.push(f.app.cliHub.onRequestCreated(req => seen.push(req.id)));
    fake.scripts.push(verdict("allow", "只读"), verdict("deny", "禁止修改"));
    const first = permission("once", "s1", { summary: "ls", options: ["allow", "deny"], always: true });
    device.send(first); device.send(first);
    await until(() => device.ops("answer").length === 1, "allowed once");
    device.send(permission("deny", "s1", { summary: "touch a" }));
    await until(() => f.app.store.all("SELECT id FROM auto_approval_log").length === 2, "both logged");
    expect(device.ops("answer").map(op => op.args)).toEqual([{ id: "once", decision: "allow" }, { id: "deny", decision: "deny", message: "禁止修改" }]);
    expect(fake.requests).toHaveLength(2);
    const payload = JSON.parse(fake.requests[0].body);
    expect(payload.model).toBe("review");
    expect(payload.messages[0].content).toContain(settings.script);
    expect(payload.messages[0].content).not.toContain(initial.defaultScript);
    expect(payload.tools).toBeUndefined();
    expect(seen).toEqual([]);
    expect(heard.some(m => m.type === "requests" && m.requests.length)).toBe(false);
    expect(JSON.stringify(f.app.store.all("SELECT * FROM auto_approval_log"))).not.toContain("禁止修改");
    expect((await f.call(`${approvalRoute}/history`)).data).toMatchObject([{ decision: "deny", reason: "禁止修改" }, { decision: "allow", version: 1 }]);
    expect(f.app.store.all("SELECT * FROM auto_approval_usage WHERE status='succeeded'")).toHaveLength(2);
  });

  it("hands questions, private inputs, incomplete grants and invalid or uncertain replies to the owner", async () => {
    const { f, device, key } = await ready();
    const { fake } = await enableReviewer(f);
    fake.scripts.push(verdict("ask", "需要明确授权"), { kind: "openai-text", text: '{"decision":"allow","always":true,"reason":"ok"}' });
    device.send(permission("ask"));
    await until(() => f.app.cliHub.requests(key).some(r => r.reviewReason === "需要明确授权"));
    device.send(permission("invalid"));
    device.send(question("q"));
    device.send(permission("private", "s1", { detail: JSON.stringify({ env: [{ name: "API_KEY", value: "synthetic-private" }] }) }));
    device.send(permission("clipped", "s1", { detail: "x".repeat(4000) }));
    device.sessions([wire("s2", { engine: "codex" })]);
    device.send(permission("missing-scope", "s2", { ref: "codex:s2", tool: "permissions", summary: "needs access", detail: "目录：/work" }));
    await until(() => f.app.cliHub.requests().length === 6, "manual cards");
    expect(fake.requests).toHaveLength(2);
    expect(JSON.stringify(fake.requests)).not.toContain("synthetic-private");
    expect(device.ops("answer")).toEqual([]);
  });

  it.each(["codex", "agy", "zcode"])("reviews a complete %s request through the same provider", async engine => {
    const { f, device } = await ready();
    const { fake } = await enableReviewer(f);
    fake.scripts.push(verdict("allow", "符合规则"));
    device.sessions([wire("s2", { engine })]);
    device.send(permission("native", "s2", { ref: `${engine}:s2`, tool: "shell", summary: "ls", always: true, detail: '{"command":"ls"}' }));
    await until(() => device.ops("answer").length === 1);
    expect(device.ops("answer")[0].args).toEqual({ id: "native", decision: "allow" });
    expect(JSON.parse(JSON.parse(fake.requests[0].body).messages[1].content).context.engine).toBe(engine);
  });

  it("never silently falls back from a hidden model, and permits disabling while unavailable", async () => {
    const { f, device, key } = await ready();
    const { fake, settings } = await enableReviewer(f);
    f.app.store.saveModelVisibility({ connectionId: settings.selection.connectionId, models: ["other"], version: 1 });
    expect((await f.call(approvalRoute)).data).toMatchObject({ enabled: true, available: false });
    device.send(permission("hidden"));
    await until(() => f.app.cliHub.requests(key).some(r => r.reviewReason === "审批模型不可用"));
    expect(fake.requests).toEqual([]);
    expect(device.ops("answer")).toEqual([]);
    expect((await f.call(approvalRoute, { ...settings, enabled: false }, "PUT")).status).toBe(200);
    const before = (await f.call(approvalRoute)).data;
    const restored = await f.call(approvalRoute, { ...before, selection: null, script: before.defaultScript }, "PUT");
    expect(restored.data).toMatchObject({ available: true, enabled: false, script: "", selection: null });
  });

  it.each(["disable", "pause", "resolved"])("discards an in-flight decision after %s", async event => {
    const { f, device, key } = await ready();
    const { fake, settings } = await enableReviewer(f);
    let release!: () => void;
    const waitFor = new Promise<void>(resolve => { release = resolve; });
    cleanups.push(release);
    fake.scripts.push({ ...verdict("allow", "只读"), waitFor });
    device.send(permission("late"));
    await until(() => fake.requests.length === 1);
    expect(f.app.cliHub.requests(key)).toHaveLength(0);
    expect(f.app.cliHub.requests(key, { includeHidden: true })).toHaveLength(1);
    if (event === "disable") expect((await f.call(approvalRoute, { ...settings, enabled: false }, "PUT")).status).toBe(200);
    else if (event === "pause") f.app.cliHub.setAutomationPaused(OWNER, true);
    else device.send({ type: "cli.request.resolved", id: "late", by: "terminal" });
    await until(() => f.app.store.get("SELECT status FROM auto_approval_usage")?.status === "unknown", "review cancelled");
    release();
    expect(f.app.cliHub.requests(key)).toHaveLength(event === "resolved" ? 0 : 1);
    expect(device.ops("answer")).toEqual([]);
  });

  it("reviews ordinary Bot tools using the same settings but leaves personal confirmations untouched", async () => {
    const f = await fixture();
    const agent = await startFakeModel();
    cleanups.push(() => agent.close());
    f.app.store.saveConfig({ provider: "openai", endpoint: `${agent.origin}/v1`, model: "agent", apiKey: "synthetic-agent" });
    const botId = f.app.store.createBot("审批测试");
    f.app.agents.updateApprovalMode({ id: botId, mode: "standard", version: 1 });
    const { fake } = await enableReviewer(f);
    f.app.store.run("INSERT INTO bot_skills(id,bot_id,title,content) VALUES(?,?,?,?)", "skill-a", botId, "技能 A", "内容 A");
    fake.scripts.push(verdict("deny", "禁止删除"));
    agent.scripts.push(
      { kind: "openai-tool", calls: [{ id: "del", name: "broker", args: JSON.stringify({ action: "skill.delete", skillId: "skill-a", expectedVersion: 1 }) }] },
      { kind: "openai-text", text: "已保留技能" },
    );
    const turn = await f.call("agents/input", { botId, text: "删除技能 A", clientId: randomUUID() });
    expect(turn.status).toBe(202);
    await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", turn.data.taskId)?.status === "succeeded", "Bot resumed", 10000);
    expect(f.app.store.get("SELECT status FROM approvals")?.status).toBe("rejected");
    expect(f.app.store.get("SELECT details_json FROM audit_records WHERE action='approval.decide'")?.details_json).toContain("auto-approval");
    const secret = f.app.vault.putDirect({ requester: "user", actor: "user:1", scene: "测试条目", form: { fields: [{ key: "api_key", label: "key", type: "password" }] }, values: { api_key: "synthetic-only" } });
    agent.scripts.push({ kind: "openai-tool", calls: [{ id: "private", name: "broker", args: JSON.stringify({ action: "secret.delete", secretId: secret.id, expectedVersion: 1 }) }] });
    await f.call("agents/input", { botId, text: "删除测试条目", clientId: randomUUID() });
    await until(() => f.app.store.get("SELECT id FROM approvals WHERE status='pending'"), "personal confirmation", 10000);
    expect((await f.call("state")).data.approvals).toMatchObject([{ tool_name: "secret.delete" }]);
    expect(fake.requests).toHaveLength(1);
  }, 30000);
});

describe("pending requests", () => {
  it("stores a request, pushes it to list and session subscribers and lists it over HTTP", async () => {
    const { f, device, heard, key } = await ready();
    const session: ServerMessage[] = [];
    cleanups.push(f.app.cliHub.subscribe(key, (message) => session.push(message)));
    device.send(permission("r1", "s1", { options: ["allow", "deny"] }));
    await until(() => f.app.cliHub.requests(key).length === 1, "request stored");
    const pushed = heard.find((m) => m.type === "requests") as Extract<ServerMessage, { type: "requests" }>;
    expect(pushed.key).toBe(key);
    expect(pushed.requests[0]).toMatchObject({ id: "r1", key, kind: "permission", tool: "Bash", summary: "run the secret build script", options: ["allow", "deny"] });
    expect(session.some((m) => m.type === "requests" && m.requests.length === 1)).toBe(true);

    const list = await f.call("cli-agents");
    expect(list.data.requests).toHaveLength(1);
    expect((await f.call("cli-agents/requests?key=" + encodeURIComponent(key))).data.requests).toHaveLength(1);
    expect((await f.call("cli-agents/requests?key=" + encodeURIComponent(keyOf(device, "other")))).data.requests).toHaveLength(0);
    expect((await f.call("cli-agents/requests?key=bad")).status).toBe(400);
    // the request text is encrypted at rest
    expect(JSON.stringify(f.app.store.all("SELECT * FROM cli_agent_requests"))).not.toContain("secret build script");
  });

  it("counts a session with a pending request as waiting, and stops when it closes", async () => {
    const { f, device, key } = await ready();
    expect(f.app.cliHub.summary()).toEqual({ waiting: 0, running: 0, paused: false });
    device.send(permission("r1"));
    await until(() => f.app.cliHub.summary().waiting === 1, "waiting");
    device.send({ type: "cli.request.resolved", id: "r1", by: "terminal" });
    await until(() => f.app.cliHub.summary().waiting === 0, "no longer waiting");
    expect(f.app.cliHub.requests(key)).toHaveLength(0);
  });

  it("tells subscribers who closed a request", async () => {
    const { f, device, heard } = await ready();
    for (const by of ["terminal", "timeout", "gone"] as const) {
      device.send(permission("r-" + by));
      await until(() => f.app.cliHub.requests().some((r) => r.id === "r-" + by), "stored " + by);
      device.send({ type: "cli.request.resolved", id: "r-" + by, by });
      await until(() => heard.some((m) => m.type === "request.resolved" && m.id === "r-" + by && m.by === by), "resolved " + by);
    }
    expect(f.app.cliHub.requests()).toHaveLength(0);
  });

  it("ignores a repeat, a request id owned by another session, and a request that is already expired", async () => {
    const { f, device, key } = await ready();
    device.sessions([wire("s2")]);
    await until(() => f.app.cliHub.session(keyOf(device, "s2")), "second session");
    device.send(permission("r1"));
    device.send(permission("r1"));
    device.send(permission("r1", "s2"));
    device.send(permission("old", "s1", { expiresAt: Date.now() - 1000 }));
    device.send(permission("r2"));
    await until(() => f.app.cliHub.requests(key).length === 2, "two requests");
    expect(f.app.cliHub.requests(key).map((r) => r.id)).toEqual(["r1", "r2"]);
    expect(f.app.cliHub.requests(keyOf(device, "s2"))).toHaveLength(0);
  });

  it("closes requests past their expiry as timeout", async () => {
    const { f, device, heard, key } = await ready();
    device.send(permission("r1", "s1", { expiresAt: Date.now() + 10_000 }));
    await until(() => f.app.cliHub.requests(key).length === 1, "stored");
    expect(f.app.cliHub.expireRequests(Date.now())).toBe(0);
    expect(f.app.cliHub.expireRequests(Date.now() + 20_000)).toBe(1);
    expect(heard.some((m) => m.type === "request.resolved" && m.id === "r1" && m.by === "timeout")).toBe(true);
    expect(f.app.cliHub.requests(key)).toHaveLength(0);
    expect((await f.call("cli-agents/answer", { id: "r1", decision: "allow" })).status).toBe(404);
  });

  it("closes requests as gone when the session disappears", async () => {
    const { f, device, heard, key } = await ready();
    device.send(permission("r1"));
    await until(() => f.app.cliHub.requests(key).length === 1, "stored");
    device.sessions([], { removes: ["claude:s1"] });
    await until(() => heard.some((m) => m.type === "request.resolved" && m.id === "r1" && m.by === "gone"), "gone");
    expect(f.app.cliHub.requests()).toHaveLength(0);
  });
});

describe("answering", () => {
  it("sends the decision to the device, audits it without the answer text and closes the request", async () => {
    const { f, device, heard, key } = await ready();
    device.send(question("q1"));
    await until(() => f.app.cliHub.requests(key).length === 1, "stored");
    const answered = await f.call("cli-agents/answer", { id: "q1", decision: "allow", answers: { "Which color?": "periwinkle-private" }, message: "private note" });
    expect(answered.status).toBe(200);
    expect(answered.data.outcome).toBe("ok");
    const op = device.ops("answer")[0];
    expect(op.args).toMatchObject({ id: "q1", decision: "allow", answers: { "Which color?": "periwinkle-private" }, message: "private note" });
    expect(heard.some((m) => m.type === "request.resolved" && m.id === "q1" && m.by === "nexbot")).toBe(true);
    expect(f.app.cliHub.requests(key)).toHaveLength(0);
    expect(f.app.store.get("SELECT COUNT(*) n FROM audit_records WHERE action='cli.answer'")?.n).toBe(1);
    for (const table of ["audit_records", "cli_agent_ops"]) {
      const dump = JSON.stringify(f.app.store.all(`SELECT * FROM ${table}`));
      expect(dump).not.toContain("periwinkle-private");
      expect(dump).not.toContain("private note");
    }
    // answered once: a second answer finds nothing to answer
    expect((await f.call("cli-agents/answer", { id: "q1", decision: "allow", answers: { "Which color?": "red" } })).status).toBe(404);
    expect(device.ops("answer")).toHaveLength(1);
  });

  it.each(["claude", "zcode"])("uses %s rejection feedback for discuss and skip without submitting choices", async engine => {
    const { f, device, heard } = await ready();
    const ref = engine + ":feedback";
    device.sessions([wire("feedback", { engine })]);
    device.send({ ...permission("p"), ref, always: true });
    device.send({ ...question("q"), ref });
    await until(() => f.app.cliHub.requests().length === 2);
    for (const [id, decision, message] of [
      ["p", "discuss", "用户想先讨论，暂不执行，请等待用户的下一条消息。"],
      ["q", "skip", "用户跳过了本次提问，请按你的最佳判断继续。"],
    ] as const) {
      expect((await f.call("cli-agents/answer", { id, decision })).status).toBe(200);
      expect(device.ops("answer").at(-1)?.args).toEqual({ id, decision: "deny", message });
      expect(heard.some(m => m.type === "request.resolved" && m.id === id && m.by === "nexbot")).toBe(true);
      const row = f.app.store.get("SELECT status,decision_json FROM cli_agent_requests WHERE id=?", id)!;
      expect(row.status).toBe("answered");
      expect(JSON.parse(f.app.store.decrypt(String(row.decision_json)))).toEqual({ decision });
      expect((await f.call("cli-agents/answer", { id, decision })).status).toBe(404);
      const audit = f.app.store.all("SELECT details_json FROM audit_records WHERE action='cli.answer' AND entity_id=?", id);
      expect(audit).toHaveLength(1);
      expect(JSON.parse(String(audit[0].details_json))).toEqual({ decision, sessionId: expect.any(String) });
    }
    expect(f.app.cliHub.requests()).toHaveLength(0);
    expect(device.ops().filter(m => m.op === "send" || m.op === "steer")).toHaveLength(0);
  });

  it.each(["codex", "agy"])("declines before steering %s, falling back to a new message only after the turn ends", async engine => {
    const { f, device } = await ready();
    const ref = engine + ":followup";
    device.sessions([wire("followup", { engine, state: "waiting" })]);
    device.send({ ...question("q"), ref });
    await until(() => f.app.cliHub.requests().length === 1);
    device.onOp = ({ op }) => {
      if (op === "steer") return { ok: false, error: { code: "turn_changed" } };
      if (op === "send") return { ok: true, result: { started: true, turn: 2 } };
      return { ok: true, result: {} };
    };
    expect((await f.call("cli-agents/answer", { id: "q", decision: "skip" })).status).toBe(200);
    const ops = device.ops().filter(m => ["answer", "steer", "send"].includes(m.op));
    expect(ops.map(m => m.op)).toEqual(["answer", "steer", "send"]);
    expect(ops[0].args.decision).toBe("deny");
    expect(ops[0].args.answers).toBeUndefined();
    expect(ops[1].args).toEqual({ ref, text: "用户跳过了本次提问，请按你的最佳判断继续。" });
    expect(ops[2].args).toEqual(ops[1].args);
  });

  it.each(["ok", "queued", "unknown", "missing"])("answers a Codex card once and recovers its exact receipt after a repeat: %s", async outcome => {
    const { f, device } = await ready();
    const id = "codex-ask:async:call_1", ref = "codex:async";
    device.sessions([wire("async", { engine: "codex", state: "waiting" })]);
    const card = { ...question(id), ref, tool: "request_user_input_async" };
    device.send(card);
    await until(() => f.app.cliHub.requests().some(r => r.id === id));
    const payload = { id, decision: "allow", answers: { "Which color?": "blue" } };
    device.onOp = () => ({ ok: false, error: { code: "read_only", message: "Codex 输入框可能有草稿" } });
    expect((await f.call("cli-agents/answer", payload)).data).toMatchObject({
      code: "read_only", error: "回答未发送。请先保存草稿，确认 Codex 输入框为空后重试。",
    });
    expect(f.app.cliHub.requests().some(r => r.id === id)).toBe(true);
    device.onOp = () => outcome === "unknown" ? { ok: false, error: { code: "unknown" } } : { ok: true, result: outcome === "missing" ? {} : { outcome } };
    const first = await f.call("cli-agents/answer", payload);
    device.send(card);
    const repeat = await f.call("cli-agents/answer", payload);
    const uncertain = outcome === "unknown" || outcome === "missing";
    expect(repeat.data).toMatchObject(uncertain ? { code: "unknown" } : { outcome });
    expect(repeat.status).toBe(first.status);
    expect((await f.call("cli-agents/answer", { ...payload, answers: { "Which color?": "red" } })).data.code).toBe("conflict");
    if (uncertain) {
      device.send({ type: "cli.reply", opId: device.ops("answer")[1].opId, ok: true, result: { outcome: "queued" } });
      await until(() => f.app.store.get("SELECT status FROM cli_agent_ops WHERE id=?", device.ops("answer")[1].opId)?.status === "succeeded");
      expect((await f.call("cli-agents/answer", payload)).data.outcome).toBe("queued");
    }
    expect(device.ops("answer")).toHaveLength(2);
    expect(device.ops("send")).toHaveLength(0);
    expect(device.ops("steer")).toHaveLength(0);
    expect(f.app.cliHub.requests().some(r => r.id === id)).toBe(false);
  });

  it.each(["draft", "cancelled", "expired", "not_found", "turn_changed", "unknown", "cancel-before-drop"])("reconciles a disconnected Codex answer without a second write: %s", async mode => {
    const { f, device, heard } = await ready();
    const id = "codex-ask:async:lost", ref = "codex:async";
    const session = wire("async", { engine: "codex", state: "waiting" });
    const request = { ...question(id), ref, tool: "request_user_input_async" };
    device.sessions([session]);
    device.send(request);
    const original = await until(() => f.app.cliHub.requests().find(r => r.id === id));
    device.onOp = () => undefined;
    const payload = { id, decision: "allow", answers: { "Which color?": "blue" }, message: "" };
    const pending = f.call("cli-agents/answer", payload);
    const op = await until(() => device.ops("answer")[0]);
    if (mode === "cancel-before-drop") {
      device.send({ type: "cli.request.resolved", id, by: "terminal" });
      device.send(permission("cancel-barrier"));
      await until(() => f.app.cliHub.requests().some(r => r.id === "cancel-barrier"));
    }
    device.kill();
    expect((await pending).data.code).toBe("unknown");
    const next = await device.reconnect();
    next.sessions([session], { full: true });
    next.send(request);
    if (mode === "cancelled") next.send({ type: "cli.request.resolved", id, by: "terminal" });
    if (mode === "expired") f.app.store.run("UPDATE cli_agent_requests SET expires_at=? WHERE id=?", Date.now() - 1, id);
    const rejection = { type: "cli.reply", opId: op.opId, ok: false, error: {
      code: ["not_found", "turn_changed", "unknown"].includes(mode) ? mode : "read_only",
    } };
    next.send(rejection);
    // A following request on the same socket fences the replay without sleeping.
    next.send(permission("barrier"));
    await until(() => f.app.cliHub.requests().some(r => r.id === "barrier"));
    const again = f.app.cliHub.requests().find(r => r.id === id);
    expect(next.ops("answer")).toHaveLength(0);
    if (mode === "draft") {
      expect(again?.createdAt).toBeGreaterThan(original.createdAt);
      expect(again?.expiresAt).toBe(original.expiresAt);
      expect(heard.some(m => m.type === "requests" && m.requests.some(r => r.id === id && r.createdAt > original.createdAt))).toBe(true);
      next.onOp = () => ({ ok: true, result: { outcome: "ok" } });
      expect((await f.call("cli-agents/answer", payload)).data.outcome).toBe("ok");
      next.send(rejection);
      expect((await f.call("cli-agents/answer", payload)).data.outcome).toBe("ok");
      expect(next.ops("answer")).toHaveLength(1);
    } else {
      expect(again).toBeUndefined();
      expect((await f.call("cli-agents/answer", payload)).data.code).toBe(mode === "unknown" ? "unknown" : "not_found");
      expect(next.ops("answer")).toHaveLength(0);
    }
  });

  it("normalizes optional Codex answers and keeps denied questions closed", async () => {
    const { f, device } = await ready();
    device.sessions([wire("async", { engine: "codex", state: "waiting" })]);
    device.onOp = () => ({ ok: true, result: { outcome: "ok" } });
    for (const decision of ["allow", "deny"]) {
      const id = "codex-ask:async:" + decision;
      device.send({ ...question(id), ref: "codex:async", tool: "request_user_input_async", questions: [{ question: "Optional", options: [], optional: true }] });
      await until(() => f.app.cliHub.requests().some(r => r.id === id));
      expect((await f.call("cli-agents/answer", { id, decision, message: "" })).data.outcome).toBe("ok");
      const retry = await f.call("cli-agents/answer", { id, decision: "allow" });
      expect(retry.data).toMatchObject(decision === "allow" ? { outcome: "ok" } : { code: "not_found" });
    }
    expect(device.ops("answer")).toHaveLength(2);
  });

  it("does not treat an in-flight repeat as a terminal failure or dispatch it twice", async () => {
    const { f, device } = await ready();
    const id = "codex-ask:async:in-flight";
    device.sessions([wire("async", { engine: "codex", state: "waiting" })]);
    device.send({ ...question(id), ref: "codex:async", tool: "request_user_input_async" });
    await until(() => f.app.cliHub.requests().some(r => r.id === id));
    device.onOp = () => undefined;
    const answer = () => f.app.cliHub.answer("owner", id, "allow", { "Which color?": "blue" });
    const pending = answer();
    const op = await until(() => device.ops("answer")[0]);
    await expect(answer()).rejects.toMatchObject({ code: "busy" });
    device.send({ type: "cli.reply", opId: op.opId, ok: true, result: { outcome: "ok" } });
    await expect(pending).resolves.toMatchObject({ outcome: "ok" });
    await expect(answer()).resolves.toMatchObject({ outcome: "ok" });
    expect(device.ops("answer")).toHaveLength(1);
  });

  it("does not reopen an async card cancelled while its input check was pending", async () => {
    const { f, device } = await ready();
    const id = "codex-ask:async:cancel";
    device.sessions([wire("async", { engine: "codex", state: "waiting" })]);
    device.send({ ...question(id), ref: "codex:async", tool: "request_user_input_async" });
    await until(() => f.app.cliHub.requests().some(r => r.id === id));
    device.onOp = () => {
      device.send({ type: "cli.request.resolved", id, by: "terminal" });
      return { ok: false, error: { code: "read_only", message: "Codex 输入框可能有草稿" } };
    };
    const payload = { id, decision: "allow", answers: { "Which color?": "blue" } };
    const refused = await f.call("cli-agents/answer", payload);
    expect(refused.data.code).toBe("read_only");
    expect(refused.data.error).not.toContain("重试");
    expect((await f.call("cli-agents/answer", payload)).data.code).toBe("not_found");
    expect(device.ops("answer")).toHaveLength(1);
  });

  it("does not send skipped async guidance into another turn after a layout refusal", async () => {
    const { f, device } = await ready();
    device.sessions([wire("async", { engine: "codex", state: "running" })]);
    device.send({ ...question("async-q"), ref: "codex:async", tool: "request_user_input_async" });
    await until(() => f.app.cliHub.requests().length === 1);
    device.onOp = ({ op }) => {
      if (op === "steer") return { ok: false, error: { code: "read_only", message: "未识别到 Codex 空输入框" } };
      if (op === "send") return { ok: true, result: { started: false, turn: 0, nativeQueued: true, delivery: "unconfirmed" } };
      return { ok: true, result: { outcome: "ok" } };
    };
    const response = await f.call("cli-agents/answer", { id: "async-q", decision: "skip" });
    expect(response.data.code).toBe("unknown");
    expect(device.ops("steer")).toHaveLength(1);
    expect(device.ops("send")).toHaveLength(0);
  });

  it("does not reopen a Codex approval that expired on the terminal during submission", async () => {
    const { f, device } = await ready();
    device.sessions([wire("closed", { engine: "codex", state: "waiting" })]);
    device.send({ ...permission("stale"), ref: "codex:closed", tool: "shell" });
    await until(() => f.app.cliHub.requests().length === 1);
    device.onOp = () => ({ ok: false, error: { code: "not_found", message: "request is closed" } });
    expect((await f.call("cli-agents/answer", { id: "stale", decision: "allow" })).status).toBe(404);
    expect(f.app.cliHub.requests()).toHaveLength(0);
  });

  it("uses the terminal fallback even for a Claude permission with a hook-like tool name", async () => {
    const { f, device } = await ready();
    device.send(permission("screen"));
    await until(() => f.app.cliHub.requests().length === 1);
    device.onOp = ({ op }) => ({ ok: true, result: op === "answer" ? { outcome: "denied_without_reason" } : { started: true, turn: 1 } });
    expect((await f.call("cli-agents/answer", { id: "screen", decision: "discuss" })).status).toBe(200);
    expect(device.ops("send").map(m => m.args)).toEqual([{ ref: "claude:s1", text: "用户想先讨论，暂不执行，请等待用户的下一条消息。" }]);
  });

  it.each(["unknown", "unconfirmed"])("keeps a declined card closed and never resends an uncertain steer (%s)", async outcome => {
    const { f, device } = await ready();
    device.sessions([wire("active", { engine: "codex", state: "running" })]);
    device.send({ ...permission("p"), ref: "codex:active" });
    await until(() => f.app.cliHub.requests().length === 1);
    device.onOp = ({ op }) => {
      if (op === "answer") return { ok: true, result: {} };
      return outcome === "unknown"
        ? { ok: false, error: { code: "unknown" } }
        : { ok: true, result: { accepted: true, delivery: "unconfirmed" } };
    };
    expect((await f.call("cli-agents/answer", { id: "p", decision: "discuss" })).status).toBe(409);
    expect(device.ops("steer")).toHaveLength(1);
    expect(device.ops("send")).toHaveLength(0);
    expect(f.app.cliHub.requests()).toHaveLength(0);
    expect((await f.call("cli-agents/answer", { id: "p", decision: "allow" })).status).toBe(404);
    expect(f.app.store.get("SELECT entity_id FROM audit_records WHERE action='cli.answer.guidance_failed'")?.entity_id).toBe("p");
  });

  it("refuses automatic actors, skipping permissions, answers and standing grants on card exits", async () => {
    const { f, device } = await ready();
    device.send(permission("p", "s1", { always: true }));
    device.send(question("q"));
    await until(() => f.app.cliHub.requests().length === 2);
    await expect(f.app.cliHub.answer("bot:b1", "p", "discuss")).rejects.toMatchObject({ code: "invalid" });
    await expect(f.app.cliHub.answer("supervisor", "q", "skip")).rejects.toMatchObject({ code: "invalid" });
    for (const body of [
      { id: "p", decision: "skip" }, { id: "p", decision: "discuss", always: true },
      { id: "q", decision: "skip", answers: { "Which color?": "red" } }, { id: "q", decision: "discuss", message: "override" },
    ]) expect((await f.call("cli-agents/answer", body)).status).toBe(400);
    expect(device.ops("answer")).toHaveLength(0);
    expect(f.app.cliHub.requests()).toHaveLength(2);
  });

  it("waits for the Codex input unblocked by a startup menu before sending the discussion note", async () => {
    const { f, device, heard } = await ready();
    const hub = f.app.cliHub, ref = "codex:boot", key = `${device.id}:${ref}`;
    device.sessions([wire("boot", { engine: "codex", liveIn: "nexbot", terminal: "t2" })]);
    await until(() => hub.session(key));
    device.onOp = () => undefined;
    const first = hub.send("owner", key, "initial input");
    const sending = await until(() => device.ops("send")[0]);
    device.send({ ...question("menu"), ref, tool: "TerminalPrompt" });
    await until(() => hub.requests(key).length === 1);
    const discussion = f.call("cli-agents/answer", { id: "menu", decision: "discuss" });
    const answering = await until(() => device.ops("answer")[0]);
    expect(answering.args.decision).toBe("deny");
    device.send({ type: "cli.reply", opId: answering.opId, ok: true, result: { outcome: "denied_without_reason" } });
    await until(() => heard.some(m => m.type === "request.resolved" && m.id === "menu"));
    expect(device.ops("send")).toHaveLength(1);
    device.onOp = () => ({ ok: true, result: { started: true, turn: 2 } });
    device.send({ type: "cli.reply", opId: sending.opId, ok: true, result: { started: true, turn: 1 } });
    await first;
    expect((await discussion).status).toBe(200);
    expect(device.ops("send").map(m => m.args.text)).toEqual(["initial input", "用户想先讨论，暂不执行，请等待用户的下一条消息。"]);
  });

  it.each(["send", "answer"])("lets a terminal choice unblock Codex while keeping both operations exclusive until settled (%s first)", async first => {
    const { f, device } = await ready();
    const hub = f.app.cliHub, ref = "codex:s2", key = `${device.id}:${ref}`;
    device.sessions([wire("s2", { engine: "codex", liveIn: "nexbot", terminal: "t2" })]);
    await until(() => hub.session(key), "Codex session");
    device.onOp = () => undefined;
    const send = () => hub.op("owner", device.id, key, "send", { ref, text: "hello" });
    const pending = send();
    const sending = await until(() => device.ops("send")[0], "input waiting for startup");
    device.send({ ...question("menu"), ref, tool: "TerminalPrompt" });
    device.send({ ...question("unrelated"), ref });
    await until(() => hub.requests(key).length === 2, "both questions");
    await expect(hub.answer("owner", "unrelated", "deny")).rejects.toMatchObject({ code: "busy" });
    const choice = hub.answer("owner", "menu", "allow", { "Which color?": "blue" });
    const answering = await until(() => device.ops("answer")[0], "terminal answer");
    expect(answering.args.id).toBe("menu");
    const finishSend = async () => {
      device.send({ type: "cli.reply", opId: sending.opId, ok: true, result: { turn: 1, started: true } });
      await pending;
    };
    const finishAnswer = async () => {
      device.send({ type: "cli.reply", opId: answering.opId, ok: true, result: { outcome: "ok" } });
      await choice;
    };
    await (first === "send" ? finishSend() : finishAnswer());
    expect(hub.busy(key)).toBe(true);
    await expect(send()).rejects.toMatchObject({ code: "busy" });
    await (first === "send" ? finishAnswer() : finishSend());
    expect(hub.busy(key)).toBe(false);
    expect(device.ops("send")).toHaveLength(1);
  });

  it("retires a terminal choice if the screen changes while the answer is claimed", async () => {
    const { f, device, key, heard } = await ready();
    device.send({ ...question("menu"), tool: "TerminalPrompt" });
    await until(() => f.app.cliHub.requests(key).length === 1, "stored");
    device.onOp = () => {
      device.send({ type: "cli.request.resolved", id: "menu", by: "terminal" });
      return { ok: false, error: { code: "not_found", message: "request is closed" } };
    };
    await expect(f.app.cliHub.answer("owner", "menu", "deny")).rejects.toMatchObject({ code: "not_found" });
    expect(f.app.cliHub.requests(key)).toHaveLength(0);
    expect(heard).toContainEqual({ type: "request.resolved", key, id: "menu", by: "terminal" });
  });

  it("denies a permission with an optional message", async () => {
    const { f, device, key } = await ready();
    device.send(permission("r1"));
    await until(() => f.app.cliHub.requests(key).length === 1, "stored");
    expect((await f.call("cli-agents/answer", { id: "r1", decision: "deny", message: "not now" })).status).toBe(200);
    expect(device.ops("answer")[0].args).toMatchObject({ id: "r1", decision: "deny", message: "not now" });
  });

  it("shows the full arguments and relays always only for a request that offered it", async () => {
    const { f, device, key, heard } = await ready();
    device.send(permission("r1", "s1", { detail: "{\n  \"command\": \"secret build\"\n}", always: true }));
    device.send(permission("r2"));
    await until(() => f.app.cliHub.requests(key).length === 2, "stored");
    const [first, second] = f.app.cliHub.requests(key);
    expect(first).toMatchObject({ id: "r1", detail: "{\n  \"command\": \"secret build\"\n}", always: true });
    expect(second.always).toBeUndefined();
    expect(second.detail).toBeUndefined();
    const pushed = heard.filter((m) => m.type === "requests").at(-1) as Extract<ServerMessage, { type: "requests" }>;
    expect(pushed.requests[0]).toMatchObject({ detail: first.detail, always: true });
    // the detail is encrypted at rest like the summary
    expect(JSON.stringify(f.app.store.all("SELECT * FROM cli_agent_requests"))).not.toContain("secret build");

    expect((await f.call("cli-agents/answer", { id: "r1", decision: "allow", always: true })).status).toBe(200);
    expect(device.ops("answer")[0].args).toEqual({ id: "r1", decision: "allow", always: true });
    // a request that did not offer it gets a plain allow
    expect((await f.call("cli-agents/answer", { id: "r2", decision: "allow", always: true })).status).toBe(200);
    expect(device.ops("answer")[1].args).toEqual({ id: "r2", decision: "allow" });
    expect((await f.call("cli-agents/answer", { id: "r2", decision: "allow", always: "yes" })).status).toBe(400);
  });

  it("rejects malformed answers before anything reaches the device", async () => {
    const { f, device, key } = await ready();
    device.send(question("q1"));
    await until(() => f.app.cliHub.requests(key).length === 1, "stored");
    const bad: unknown[] = [
      { id: "q1" }, { id: "q1", decision: "maybe" }, { id: 7, decision: "allow" }, { id: "", decision: "allow" },
      { id: "q1", decision: "allow", answers: "red" }, { id: "q1", decision: "allow", answers: { "Which color?": 3 } },
      { id: "q1", decision: "allow", message: "x".repeat(2001) }, { id: "q1", decision: "allow", answers: { "Which color?": "x".repeat(4097) } },
      // a question is answered with its own question text; an empty or foreign answer is not accepted
      { id: "q1", decision: "allow" }, { id: "q1", decision: "allow", answers: {} }, { id: "q1", decision: "allow", answers: { Other: "red" } },
    ];
    for (const body of bad) expect((await f.call("cli-agents/answer", body)).status, JSON.stringify(body)).toBe(400);
    expect((await f.call("cli-agents/answer", { id: "nope", decision: "allow" })).status).toBe(404);
    expect(device.ops("answer")).toHaveLength(0);
    expect(f.app.cliHub.requests(key)).toHaveLength(1);
  });

  it("gives the request back when the device definitely refused, and closes it when the outcome is unknown", async () => {
    const { f, device, key } = await ready();
    device.send(permission("r1"));
    device.send(permission("r2"));
    await until(() => f.app.cliHub.requests(key).length === 2, "stored");
    device.onOp = () => ({ ok: false, error: { code: "not_found", message: "gone" } });
    expect((await f.call("cli-agents/answer", { id: "r1", decision: "allow" })).status).toBe(404);
    // still pending, so it can be answered again
    expect(f.app.cliHub.requests(key).map((r) => r.id)).toEqual(["r1", "r2"]);
    device.onOp = () => ({ ok: true, result: {} });
    expect((await f.call("cli-agents/answer", { id: "r1", decision: "allow" })).status).toBe(200);
    // the device dropped before answering: the outcome is unknown and the request stays closed
    device.onOp = () => { device.kill(); return undefined; };
    const unknown = await f.call("cli-agents/answer", { id: "r2", decision: "allow" });
    expect(unknown.status).toBe(409);
    expect(f.app.cliHub.requests(key).map((r) => r.id)).not.toContain("r2");
  });

  it("needs a signed in caller", async () => {
    const { f } = await ready();
    const anon = await fetch(f.app.origin + "/api/cli-agents/answer", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ id: "x", decision: "allow" }) });
    expect(anon.status).toBe(401);
  });

  it("reconciles pending, expired, closed, and orphaned approval cards across real Core restart without resurrecting stale approvals or auto-approving", async () => {
    const f1 = await fixture();
    const pair = (await f1.call("devices", { name: "restart-req-dev" })).data as { deviceId: string; token: string };
    const dev1 = await connectDevice(f1, "restart-req-dev", pair);
    const key1 = keyOf(dev1, "s1");
    const orphanKey = keyOf(dev1, "s-orphan");
    dev1.sessions([wire("s1")], { full: true });
    await until(() => f1.app.cliHub.session(key1), "s1 registered");

    // Seed: (1) live card, (2) answered card, (3) resolved card, (4) orphaned startup card without session row, (5) already-expired card.
    dev1.send(permission("req-live", "s1", { expiresAt: Date.now() + 180_000 }));
    dev1.send(permission("req-answered", "s1", { expiresAt: Date.now() + 180_000 }));
    dev1.send(permission("req-resolved", "s1", { expiresAt: Date.now() + 180_000 }));
    dev1.send(permission("req-orphan", "s-orphan", { expiresAt: Date.now() + 180_000 }));
    await until(() => f1.app.cliHub.requests().length === 4, "4 requests stored");

    expect((await f1.call("cli-agents/answer", { id: "req-answered", decision: "allow" })).status).toBe(200);
    dev1.send({ type: "cli.request.resolved", id: "req-resolved", by: "terminal" });
    await until(() => f1.app.store.get("SELECT status FROM cli_agent_requests WHERE id='req-resolved'")?.status === "resolved", "req-resolved closed");

    f1.app.store.insert("cli_agent_requests", {
      id: "req-expired-boot", session_key: key1, kind: "permission", tool: "Bash",
      summary_json: f1.app.store.encrypt(JSON.stringify({ summary: "expired while down" })),
      options_json: null, status: "pending", decided_by: null, decision_json: null,
      created_at: Date.now() - 30_000, expires_at: Date.now() - 1000,
    });

    // Disconnecting must NEVER auto-approve pending cards.
    dev1.kill();
    await until(() => !f1.app.cliHub.isDeviceOnline(dev1.id), "dev1 offline");
    expect(dev1.ops("answer").map((o) => o.args.id)).toEqual(["req-answered"]);

    // Restart Core on the same DB.
    await f1.close();
    const f2 = await fixture({ root: f1.root, key: f1.key });

    // Overdue card expired immediately at boot before the periodic sweep runs.
    expect(f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='req-expired-boot'")?.status).toBe("expired");
    expect(f2.app.cliHub.requests(key1).map((r) => r.id)).toEqual(["req-live"]);
    expect(f2.app.cliHub.requests(orphanKey).map((r) => r.id)).toEqual(["req-orphan"]);

    const dev2 = await connectDevice(f2, "restart-req-dev", pair);
    // Out-of-order `cli.request.resolved` for an unseen id followed by stale `cli.request` must not resurrect it.
    dev2.send({ type: "cli.request.resolved", id: "req-ooo-closed", by: "gone" });
    dev2.send(permission("req-ooo-closed", "s1", { expiresAt: Date.now() + 180_000 }));
    // Stale re-announcements of already answered/resolved/expired cards must be ignored.
    dev2.send(permission("req-answered", "s1", { expiresAt: Date.now() + 180_000 }));
    dev2.send(permission("req-resolved", "s1", { expiresAt: Date.now() + 180_000 }));
    dev2.send(permission("req-expired-boot", "s1", { expiresAt: Date.now() + 180_000 }));
    // Live card re-announcement is idempotent and does not duplicate the pending card.
    dev2.send(permission("req-live", "s1", { expiresAt: Date.now() + 180_000 }));

    // Full snapshot listing only `s1` (omitting `s-orphan`) closes the orphaned pending request as `gone`.
    dev2.sessions([wire("s1")], { full: true });
    await until(() => f2.app.cliHub.isSessionsSynced(dev2.id), "dev2 synced");
    await until(() => f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='req-orphan'")?.status === "resolved", "orphan closed");

    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='req-orphan'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.cliHub.requests().map((r) => r.id)).toEqual(["req-live"]);
    expect(dev2.ops("answer")).toHaveLength(0);
  });
});
