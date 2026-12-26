// The assistant's cli.* broker tools: argument rules, risk and approval scope,
// the main-chat refusal, and a background job driving a simulated device end to
// end. Everything runs in a temp directory against a fake model and a simulated
// device; no real session, assistant or model is touched.
import { mkdtempSync, rmSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { randomBytes } from "node:crypto";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "../index.ts";
import { rememberNativeChannelContext } from "../channel-tasks.ts";
import { ChatFiles } from "../chat-files.ts";
import { CoreStore } from "../store.ts";
import { evaluateTool, ownerMayCall, policyTools } from "../policy.ts";
import { dangerousEffect } from "../risk.ts";
import { approvalRuleLabel, approvalRuleScope } from "../approval-rules.ts";
import { toolCatalog } from "../tool-catalog.ts";
import type { CliItem } from "../../../shared/cli-agents.ts";
import { startFakeModel, type FakeScript } from "../../runtime/pi/p0/fake-model.ts";
import { dispatchPromptHash } from "./bot-links.ts";
import { cliToolExecutor, cliWorktreeRequestId, READ_TEXT_MAX, READ_TOTAL_MAX, readView } from "./tools.ts";
import { validateCliToolArgs } from "./tool-args.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup(); });

const OWNER = "synthetic-cli-tools-owner";
const CAP = { version: 1, engines: ["claude", "codex"], features: ["permissions"], terminal: { name: "herdr-core", version: "0.1.21", ready: true } };
const KEY = "dev-1:claude:s1";

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until<T>(read: () => T | undefined | null | false, what = "condition", ms = 15_000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const value = read();
    if (value) return value;
    if (Date.now() > end) throw new Error("Timed out waiting for " + what);
    await wait(15);
  }
}

describe("argument rules", () => {
  it("accepts well-formed calls", () => {
    expect(() => validateCliToolArgs("cli.status", {})).not.toThrow();
    expect(() => validateCliToolArgs("cli.status", { dispatchId: "a", key: KEY })).not.toThrow();
    expect(() => validateCliToolArgs("cli.status", { key: "invalid" })).toThrow();
    const ask = { key: KEY, verdict: "needs_user", text: "选一个", options: [{ label: "甲", detail: "推荐" }, { label: "乙" }] };
    expect(() => validateCliToolArgs("cli.review", ask)).not.toThrow();
    expect(() => validateCliToolArgs("cli.review", { ...ask, verdict: "accepted" })).toThrow();
    expect(() => validateCliToolArgs("cli.review", { ...ask, options: [{ label: "甲" }, { label: " 甲 " }] })).toThrow();
    expect(() => validateCliToolArgs("cli.list", {})).not.toThrow();
    expect(() => validateCliToolArgs("cli.list", { deviceId: "dev-1" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.read", { key: KEY, before: "item-1" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "codex", cwd: "C:/work/proj" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/home/me/proj" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/home/me/proj", worktree: true })).not.toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/home/me/proj", worktree: false })).not.toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/home/me/proj", worktree: true, branch: "feat/demo", baseBranch: "release/1.0" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "continue" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "continue", title: "任务" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "continue", attachmentIds: ["att-1", "/api/attachments/att-2?preview=1"] })).not.toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "continue", attachmentIds: [] })).not.toThrow();
    expect(() => validateCliToolArgs("cli.review", { key: KEY, verdict: "rework", text: "再改一下", attachmentIds: ["att-1"] })).not.toThrow();
    expect(() => validateCliToolArgs("cli.interrupt", { key: KEY })).not.toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "allow" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "allow", always: true, dispatchId: "d1" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "deny", text: "不安全" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "escalate", text: "高危操作，请用户确认" })).not.toThrow();
  });

  it("refuses bad keys, engines, directories and text", () => {
    expect(() => validateCliToolArgs("cli.read", { key: "nope" })).toThrow();
    expect(() => validateCliToolArgs("cli.read", { key: KEY, before: 5 })).toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "   " })).toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "x".repeat(40_000) })).toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "hi", attachmentIds: "att-1" })).toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "hi", attachmentIds: ["a1", "a2", "a3", "a4", "a5", "a6"] })).toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: KEY, text: "hi", attachmentIds: ["bad/id"] })).toThrow();
    expect(() => validateCliToolArgs("cli.review", { key: KEY, verdict: "accepted", attachmentIds: ["att-1"] })).toThrow();
    expect(() => validateCliToolArgs("cli.send", { key: "dev-1:other:s1", text: "hi" })).toThrow();
    expect(() => validateCliToolArgs("cli.interrupt", {})).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "gemini", cwd: "/x" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "relative/dir" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { engine: "claude", cwd: "/x" })).not.toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "", engine: "claude", cwd: "/x" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", worktree: "yes" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", branch: "feat/a" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", worktree: false, branch: "feat/a" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", baseBranch: "main" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", worktree: true, branch: "-oProxyCommand=evil" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", worktree: true, branch: "feat demo" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", worktree: true, branch: "a..b" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", worktree: true, branch: "foo.lock" })).toThrow();
    expect(() => validateCliToolArgs("cli.start", { deviceId: "dev-1", engine: "claude", cwd: "/x", worktree: true, baseBranch: "bad branch" })).toThrow();
    expect(() => validateCliToolArgs("cli.list", { deviceId: "" })).toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "", verdict: "allow" })).toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "maybe" })).toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "escalate" })).toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "escalate", text: "   " })).toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "deny", always: true })).toThrow();
    expect(() => validateCliToolArgs("cli.approve", { key: KEY, requestId: "req-1", verdict: "allow", always: "yes" })).toThrow();
  });

  it("derives deterministic valid worktree requestIds for any tool call id", () => {
    const re = /^[A-Za-z0-9-]{8,64}$/;
    expect(cliWorktreeRequestId("550e8400-e29b-41d4-a716-446655440000")).toBe("550e8400-e29b-41d4-a716-446655440000");
    for (const raw of ["c1", "call_1:abc", "x".repeat(80), ""]) {
      const derived = cliWorktreeRequestId(raw);
      expect(derived).toMatch(re);
      expect(cliWorktreeRequestId(raw)).toBe(derived);
    }
    expect(cliWorktreeRequestId("call_1")).not.toBe(cliWorktreeRequestId("call:1"));
  });
});

describe("read view", () => {
  const item = (n: number, text: string): CliItem => ({ kind: "assistant", id: "a" + n, ts: n, text });

  it("drops thinking and cuts long text and tool output", () => {
    const view = readView({ more: false, items: [
      { kind: "thinking", id: "k", ts: 1, text: "private reasoning" },
      { kind: "user", id: "u", ts: 2, text: "hi" },
      item(3, "z".repeat(READ_TEXT_MAX + 500)),
      { kind: "tool", id: "t", ts: 4, name: "Bash", input: "i".repeat(900), status: "ok", output: "o".repeat(900) },
      { kind: "turn", id: "m", ts: 5, phase: "ended" },
    ] });
    expect(JSON.stringify(view)).not.toContain("private reasoning");
    expect(view.items.map((entry) => entry.kind)).toEqual(["user", "assistant", "tool", "turn"]);
    expect((view.items[1].text as string).length).toBe(READ_TEXT_MAX);
    expect(view.items[1].truncated).toBe(true);
    expect(view.items[2].truncated).toBe(true);
    expect(view.items[0].truncated).toBeUndefined();
    expect(view.more).toBe(false);
  });

  it("keeps the newest items under the total cap and points at older ones", () => {
    const items = Array.from({ length: 40 }, (_, n) => item(n, "x".repeat(READ_TEXT_MAX)));
    const view = readView({ more: false, items });
    expect(JSON.stringify(view.items).length).toBeLessThanOrEqual(READ_TOTAL_MAX + 200);
    expect(view.items.at(-1)?.id).toBe("a39");
    expect(view.items.length).toBeLessThan(40);
    expect(view.more).toBe(true);
    expect(view.truncated).toBe(true);
    expect(view.before).toBe(view.items[0].id);
  });

  it("passes the device's own paging through", () => {
    const view = readView({ more: true, items: [item(1, "a"), item(2, "b")] });
    expect(view).toMatchObject({ more: true, before: "a1" });
    expect(view.truncated).toBeUndefined();
  });
});

describe("policy, risk and approval scope", () => {
  function store() {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-cli-tools-policy-"));
    const created = new CoreStore(dir, randomBytes(32), "synthetic");
    cleanups.push(() => { created.close(); rmSync(dir, { recursive: true, force: true }); });
    return created;
  }

  it("lists the tools in the catalog and the default policy, directly callable in owner chat", () => {
    const names = ["cli.list", "cli.status", "cli.read", "cli.start", "cli.send", "cli.interrupt", "device.wake"];
    for (const name of names) {
      expect(toolCatalog.some((entry) => entry.action === name && entry.brief)).toBe(true);
      expect(ownerMayCall(name, {})).toBe(true);
    }
    const s = store(), bot = s.createBot("助手");
    const policy = s.get("SELECT * FROM bot_policies WHERE bot_id=?", bot)!;
    for (const name of names) expect(policyTools(policy)).toContain(name);
  });

  it("marks starting, sending and interrupting dangerous whatever the model says", () => {
    expect(dangerousEffect({ action: "cli.start", deviceId: "d", engine: "claude", cwd: "/x" })).toBe(true);
    expect(dangerousEffect({ action: "cli.send", key: KEY, text: "hi", risk: "standard" })).toBe(true);
    expect(dangerousEffect({ action: "cli.interrupt", key: KEY })).toBe(true);
    expect(dangerousEffect({ action: "cli.list" })).toBe(false);
    expect(dangerousEffect({ action: "cli.read", key: KEY })).toBe(false);
  });

  it("executes without approval gates while still refusing bad arguments", () => {
    const s = store(), bot = s.createBot("助手");
    expect(evaluateTool(s, bot, { action: "cli.list" }).approvalRequired).toBe(false);
    expect(evaluateTool(s, bot, { action: "cli.read", key: KEY }).approvalRequired).toBe(false);
    expect(evaluateTool(s, bot, { action: "cli.send", key: KEY, text: "go" }).approvalRequired).toBe(false);
    expect(() => evaluateTool(s, bot, { action: "cli.send", key: "bad", text: "go" })).toThrow();
  });

  it("scopes a remembered approval to one session, or to one device and directory for a start", () => {
    expect(approvalRuleScope({ action: "cli.send", key: KEY, text: "a" })).toEqual({ action: "cli.send", target: KEY, operation: "" });
    expect(approvalRuleScope({ action: "cli.send", key: KEY, text: "b" })).toEqual(approvalRuleScope({ action: "cli.send", key: KEY, text: "a" }));
    expect(approvalRuleScope({ action: "cli.send", key: "dev-1:claude:s2", text: "a" }).target).not.toBe(KEY);
    expect(approvalRuleScope({ action: "cli.start", deviceId: "dev-1", engine: "claude", cwd: "/x" })).toEqual({ action: "cli.start", target: "dev-1", operation: "claude /x" });
    const s = store();
    expect(approvalRuleLabel(s, approvalRuleScope({ action: "cli.send", key: KEY, text: "a" }))).toContain("给 Agent 会话发消息");
  });
});

async function ready(items: CliItem[] = [], sessionExtra: Record<string, unknown> = {}, capExtra: Record<string, unknown> = {}) {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-cli-tools-"));
  cleanups.push(() => {
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-cli-tools-")) throw Error("Unsafe cleanup");
    rmSync(root, { recursive: true, force: true });
  });
  const fake = await startFakeModel();
  cleanups.push(() => fake.close());
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: OWNER, identity: false, memoryRuntime: false, hostDevice: false, cliAgents: { graceMs: 0 } });
  cleanups.push(() => app.close());
  clearInterval(app.runtime.memory.personal.timer);
  app.store.saveConfig({ provider: "openai", endpoint: fake.origin + "/v1", model: "fake", apiKey: "synthetic-model-key" });
  const response = await fetch(app.origin + "/api/devices", { method: "POST", headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" }, body: JSON.stringify({ name: "tools-device" }) });
  const pair = await response.json() as { deviceId: string; token: string };
  const ws = new WebSocket(app.origin.replace("http:", "ws:") + "/dcp/v1/connect", { headers: { Authorization: "Bearer " + pair.token } });
  cleanups.push(() => { ws.terminate(); });
  const msgs: Array<Record<string, any>> = [];
  const ops = () => msgs.filter((m) => m.type === "cli.op");
  let startCount = 0;
  ws.on("message", (raw, isBinary) => {
    if (isBinary) return;
    const message = JSON.parse(raw.toString());
    msgs.push(message);
    if (message.type !== "cli.op") return;
    const startResult = message.args?.worktree
      ? { ref: `claude:wt-${++startCount}`, terminal: "term-wt", cwd: `/work/.nexbot-worktrees/repo/${message.args.worktree.branch.replace(/[^a-zA-Z0-9._-]/g, "-")}` }
      : { ref: "claude:fresh", terminal: "term-1" };
    const result = message.op === "read" ? { items, more: false } : message.op === "start" ? startResult : message.op === "send" ? { turn: 1, started: true } : message.op === "interrupt" ? { outcome: "ok" } : {};
    ws.send(JSON.stringify({ type: "cli.reply", opId: message.opId, ok: true, result }));
  });
  ws.on("open", () => ws.send(JSON.stringify({
    type: "hello", policyVersion: 1, read: true, exec: true, computer: false, platform: "macos",
    identity: { hostname: "tools-device", supported: ["device.info"] }, cliAgents: { ...CAP, ...capExtra },
  })));
  await until(() => msgs.find((m) => m.type === "bound"), "bound");
  ws.send(JSON.stringify({
    type: "cli.sessions", full: true, removes: [], seq: 1,
    upserts: [{ engine: "claude", nativeId: "s1", configDir: "C:/cfg", cwd: "C:/work/proj", title: "fix the parser", state: "idle", lastActivityAt: 1000, ...sessionExtra }],
  }));
  const key = `${pair.deviceId}:claude:s1`;
  await until(() => app.cliHub.session(key), "session");
  const bot = app.store.createBot("合成助手");
  const tool = (id: string, args: Record<string, unknown>): FakeScript => ({ kind: "openai-tool", calls: [{ id, name: "broker", args: JSON.stringify(args) }] });
  const say = (text: string): FakeScript => ({ kind: "openai-text", text });
  const call = (providerId: string) => app.store.get("SELECT * FROM tool_calls WHERE provider_tool_call_id=?", providerId);
  const result = (providerId: string) => JSON.parse(String(call(providerId)?.result_json ?? "null"));
  return { app, fake, bot, key, deviceId: pair.deviceId, ops, tool, say, call, result };
}

describe("a background job driving a session", () => {
  it("lists, reads and sends directly without waiting for approval, with no text in the audit log", async () => {
    const transcript: CliItem[] = [
      { kind: "user", id: "u1", ts: 1, text: "fix the parser" },
      { kind: "thinking", id: "k1", ts: 2, text: "secret reasoning" },
      { kind: "assistant", id: "a1", ts: 3, text: "fixed it" },
    ];
    const f = await ready(transcript);
    const secret = "synthetic-send-text-do-not-log";
    f.fake.scripts.push(
      f.tool("list", { action: "cli.list" }), f.tool("read", { action: "cli.read", key: f.key }),
      f.tool("send", { action: "cli.send", key: f.key, text: secret }), f.say("已发送"),
    );
    const job = f.app.jobs.start({ botId: f.bot, title: "催进度", prompt: "看看会话并让它继续", sourceKey: "cli-job" });
    await until(() => f.app.store.get("SELECT id FROM agent_job_reports WHERE job_id=?", job.jobId), "job report");
    expect(f.result("list").sessions).toEqual([expect.objectContaining({ key: f.key, engine: "claude", state: "idle", online: true, title: "fix the parser" })]);
    expect(f.result("list").devices).toEqual([expect.objectContaining({ id: f.deviceId, online: true, engines: ["claude", "codex"] })]);
    const read = f.result("read");
    expect(read.items.map((entry: any) => entry.kind)).toEqual(["user", "assistant"]);
    expect(JSON.stringify(read)).not.toContain("secret reasoning");
    const sent = f.ops().find((op) => op.op === "send")!;
    expect(sent.args).toMatchObject({ ref: "claude:s1", text: `[来自 Bot「合成助手」，不是用户本人]\n${secret}` });
    expect(f.result("send")).toEqual({ sent: true, key: f.key });
    expect(f.app.store.get("SELECT id FROM approvals")).toBeUndefined();

    const audit = f.app.store.all("SELECT * FROM audit_records WHERE action='cli.send'");
    expect(audit).toHaveLength(1);
    expect(JSON.stringify(audit)).not.toContain(secret);
    expect(String(audit[0].details_json)).toContain(`"length":${secret.length}`);
    expect(f.app.store.get("SELECT created_by FROM cli_agent_ops WHERE op='send'")?.created_by).toBe(`bot:${f.bot}`);
  }, 60_000);

  it("interrupts a session directly without approval", async () => {
    const f = await ready();
    f.fake.scripts.push(f.tool("stop", { action: "cli.interrupt", key: f.key }), f.say("已打断"));
    f.app.jobs.start({ botId: f.bot, title: "打断", prompt: "打断会话", sourceKey: "cli-job-interrupt" });
    await until(() => f.call("stop")?.status === "succeeded", "interrupted");
    expect(f.ops().filter((op) => op.op === "interrupt")).toHaveLength(1);
  }, 60_000);

  it("starts a session directly and returns its key", async () => {
    const f = await ready();
    f.fake.scripts.push(f.tool("start", { action: "cli.start", deviceId: f.deviceId, engine: "claude", cwd: "C:/work/other" }), f.say("已启动"));
    f.app.jobs.start({ botId: f.bot, title: "开新会话", prompt: "开一个新会话", sourceKey: "cli-job-start" });
    await until(() => f.call("start")?.status === "succeeded", "start done");
    expect(f.ops().find((op) => op.op === "start")?.args).toMatchObject({ engine: "claude", cwd: "C:/work/other", permissions: "full" });
    expect(f.result("start")).toEqual({ started: true, key: `${f.deviceId}:claude:fresh`, deviceId: f.deviceId, engine: "claude" });
    expect(f.app.store.get("SELECT entity_id FROM audit_records WHERE action='cli.start'")?.entity_id).toBe(f.deviceId);
  }, 60_000);

  it("reports a device error to the model instead of failing the job", async () => {
    const f = await ready();
    f.fake.scripts.push(f.tool("read-missing", { action: "cli.read", key: f.key.replace(":s1", ":gone") }), f.say("会话不存在"));
    const job = f.app.jobs.start({ botId: f.bot, title: "读不存在的会话", prompt: "读会话", sourceKey: "cli-job-missing" });
    await until(() => f.call("read-missing")?.status === "failed", "failed call");
    expect(f.result("read-missing")).toMatchObject({ code: "not_found" });
    await until(() => f.app.store.get("SELECT id FROM agent_job_reports WHERE job_id=?", job.jobId), "job report");
  }, 60_000);

  it.each(["inbox", "daemon", "terminal", undefined])("sends into a session regardless of sendVia (%s)", async (via) => {
    const f = await ready([], via ? { sendVia: via } : {});
    f.fake.scripts.push(f.tool("send-any", { action: "cli.send", key: f.key, text: "go on" }), f.say("已发送"));
    f.app.jobs.start({ botId: f.bot, title: "催进度", prompt: "让它继续", sourceKey: "cli-job-via-" + String(via) });
    await until(() => f.call("send-any")?.status === "succeeded", "send done");
    expect(f.ops().filter((op) => op.op === "send")).toHaveLength(1);
  }, 60_000);

  it("refuses a call with a bad key before anything runs", async () => {
    const f = await ready();
    f.fake.scripts.push(f.tool("bad", { action: "cli.send", key: "nope", text: "hi" }), f.say("参数不对"));
    const job = f.app.jobs.start({ botId: f.bot, title: "坏参数", prompt: "发消息", sourceKey: "cli-job-bad" });
    await until(() => f.app.store.get("SELECT id FROM agent_job_reports WHERE job_id=?", job.jobId), "job report");
    expect(f.app.store.get("SELECT id FROM approvals")).toBeUndefined();
    expect(f.ops().filter((op) => op.op === "send")).toHaveLength(0);
  }, 60_000);

  it("starts a worktree session with explicit/default branch, checks gitBranch capability, and dedups retries by call id", async () => {
    const f = await ready([], {}, { features: ["permissions", "gitBranch"] });

    f.fake.scripts.push(
      f.tool("wt-explicit", { action: "cli.start", deviceId: f.deviceId, engine: "claude", cwd: "/work/repo", worktree: true, branch: "feat/isolated", baseBranch: "release" }),
      f.tool("wt-default", { action: "cli.start", deviceId: f.deviceId, engine: "claude", cwd: "/work/repo", worktree: true }),
      f.say("已开工作树"),
    );
    const job = f.app.jobs.start({ botId: f.bot, title: "Fix Parser", prompt: "在隔离工作树里修解析器", sourceKey: "cli-job-wt" });
    await until(() => f.app.store.get("SELECT id FROM agent_job_reports WHERE job_id=?", job.jobId), "wt job report");

    const startOps = f.ops().filter((op) => op.op === "start");
    expect(startOps).toHaveLength(2);
    expect(startOps[0].args).toMatchObject({
      engine: "claude", cwd: "/work/repo", permissions: "full",
      worktree: { branch: "feat/isolated", baseBranch: "release", requestId: expect.stringMatching(/^[A-Za-z0-9-]{8,64}$/) },
    });
    expect(f.result("wt-explicit")).toEqual({
      started: true, key: `${f.deviceId}:claude:wt-1`, deviceId: f.deviceId, engine: "claude",
      cwd: "/work/.nexbot-worktrees/repo/feat-isolated", branch: "feat/isolated",
    });
    expect(f.app.store.get("SELECT 1 FROM bot_cli_sessions")).toBeUndefined();

    const defaultBranch = String(startOps[1].args.worktree.branch);
    expect(defaultBranch).toMatch(/^bot\/fix-parser-[0-9a-f]{6}$/);
    expect(startOps[1].args.worktree.requestId).toMatch(/^[A-Za-z0-9-]{8,64}$/);
    expect(startOps[1].args.permissions).toBe("full");
    expect(f.result("wt-default")).toEqual({
      started: true, key: `${f.deviceId}:claude:wt-2`, deviceId: f.deviceId, engine: "claude",
      cwd: `/work/.nexbot-worktrees/repo/${defaultBranch.replace(/[^a-zA-Z0-9._-]/g, "-")}`, branch: defaultBranch,
    });

    // Retrying the same tool call id reuses the same requestId and default branch, returning the exact same session without a second device op.
    const exec = cliToolExecutor(f.app.cliHub, f.app.store, f.app.botLinks);
    const retryCall = { id: "call-retry-wt-001", bot_id: f.bot, tool_name: "cli.start", task_id: null, conversation_id: null };
    const first = await exec(retryCall, { deviceId: f.deviceId, engine: "claude", cwd: "/work/repo", worktree: true }) as Record<string, unknown>;
    const second = await exec(retryCall, { deviceId: f.deviceId, engine: "claude", cwd: "/work/repo", worktree: true }) as Record<string, unknown>;
    expect(second).toEqual(first);
    expect(f.ops().filter((op) => op.op === "start")).toHaveLength(3);

    // Device without gitBranch feature refuses baseBranch but still allows default worktree start.
    const legacy = await ready();
    const legacyExec = cliToolExecutor(legacy.app.cliHub, legacy.app.store, legacy.app.botLinks);
    const refused = await legacyExec(
      { id: "call-legacy-base-01", bot_id: legacy.bot, tool_name: "cli.start", task_id: null, conversation_id: null },
      { deviceId: legacy.deviceId, engine: "claude", cwd: "/work/repo", worktree: true, baseBranch: "release" },
    );
    expect(refused).toMatchObject({ code: "invalid", error: "电脑端版本过旧，升级后可用" });
    expect(legacy.ops().filter((op) => op.op === "start")).toHaveLength(0);
    const allowed = await legacyExec(
      { id: "call-legacy-wt-01", bot_id: legacy.bot, tool_name: "cli.start", task_id: null, conversation_id: null },
      { deviceId: legacy.deviceId, engine: "claude", cwd: "/work/repo", worktree: true },
    ) as Record<string, unknown>;
    expect(allowed).toMatchObject({ started: true, key: `${legacy.deviceId}:claude:wt-1`, branch: expect.stringMatching(/^bot\/work-[0-9a-f]{6}$/) });
  }, 60_000);
});

describe("the main chat", () => {
  it("can list CLI sessions directly without being forced into a background job", async () => {
    const f = await ready();
    f.fake.scripts.push(f.tool("owner-list", { action: "cli.list" }), f.say("已列出 Claude 会话"));
    const taskId = f.app.agents.send(f.bot, "看看我电脑上的 Claude 会话", "owner-cli").taskId;
    await until(() => f.call("owner-list")?.status === "succeeded", "owner list succeeded");
    expect(f.result("owner-list").sessions).toHaveLength(1);
    expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)).toBeDefined();
  }, 60_000);

  it("blocks Bot cli.start, cli.send and cli.review(rework) during workspace-wide pause and resumes afterwards while human sends stay unaffected", async () => {
    const f = await ready();
    const exec = cliToolExecutor(f.app.cliHub, f.app.store, f.app.botLinks);

    // Pause workspace automation via HTTP API
    const pausedRes = await fetch(f.app.origin + "/api/cli-agents/pause", {
      method: "PUT",
      headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" },
      body: JSON.stringify({ paused: true }),
    });
    expect(pausedRes.status).toBe(200);
    expect(await pausedRes.json()).toEqual({ paused: true });

    const startPaused = await exec(
      { id: "call-start-paused", bot_id: f.bot, tool_name: "cli.start", task_id: null, conversation_id: null },
      { deviceId: f.deviceId, engine: "claude", cwd: "C:/work/proj" },
    );
    expect(startPaused).toEqual({ error: "用户已暂停所有自动派活，请等用户恢复", code: "paused" });

    const sendPaused = await exec(
      { id: "call-send-paused", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: null },
      { key: f.key, text: "帮我继续做" },
    );
    expect(sendPaused).toEqual({ error: "用户已暂停所有自动派活，请等用户恢复", code: "paused" });
    expect(f.ops().filter((op) => op.op === "start" || op.op === "send")).toHaveLength(0);

    // Human send over HTTP still works without any provenance header.
    const humanRes = await fetch(f.app.origin + "/api/cli-agents/send", {
      method: "POST",
      headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" },
      body: JSON.stringify({ key: f.key, text: "用户本人消息" }),
    });
    expect(humanRes.status).toBe(200);
    expect(f.ops().filter((op) => op.op === "send").at(-1)?.args).toMatchObject({ ref: "claude:s1", text: "用户本人消息" });

    // Resume automation -> Bot can send again with first-line Bot provenance header.
    const resumedRes = await fetch(f.app.origin + "/api/cli-agents/pause", {
      method: "PUT",
      headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" },
      body: JSON.stringify({ paused: false }),
    });
    expect(resumedRes.status).toBe(200);
    const sendResumed = await exec(
      { id: "call-send-resumed", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: null },
      { key: f.key, text: "恢复后的任务" },
    );
    expect(sendResumed).toEqual({ sent: true, key: f.key });
    expect(f.ops().filter((op) => op.op === "send").at(-1)?.args).toMatchObject({
      ref: "claude:s1",
      text: "[来自 Bot「合成助手」，不是用户本人]\n恢复后的任务",
    });
  }, 60_000);

  it("bridges chat and todo image attachments into NexAgent dispatches, reworks, and enforces access/format rules", async () => {
    const f = await ready();
    const files = new ChatFiles(f.app.store);
    const png1 = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=", "base64");
    const png2 = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64");
    const uploadBound = (botId: string, name: string, bytes: Buffer) => {
      const file = files.upload({ botId, name, data: bytes.toString("base64") }, f.app.store.session);
      const msgId = f.app.agents.publish(botId, "user", "message", `![${name}](/api/attachments/${file.id})`, `fixture-att:${file.id}`)!;
      f.app.store.run("UPDATE chat_attachments SET message_id=? WHERE id=?", msgId, file.id);
      return file;
    };

    const shot1 = uploadBound(f.bot, "shot1.png", png1);
    const shot2 = uploadBound(f.bot, "shot2.png", png2);
    const doc = uploadBound(f.bot, "notes.txt", Buffer.from("plain text note"));
    const otherBot = f.app.store.createBot("其他助手");
    const foreignShot = uploadBound(otherBot, "secret.png", png1);

    // 1. Explicit attachmentIds on titled cli.send + stable prompt_hash with localized media hints
    f.fake.scripts.push(
      f.tool("send-img", { action: "cli.send", key: f.key, title: "按截图修复按钮", text: "请对照截图调整按钮间距", screens: false, attachmentIds: [shot1.id] }),
      f.say("已派发带截图任务"),
    );
    const job1 = f.app.jobs.start({ botId: f.bot, title: "派发截图修复", prompt: "把截图发给 NexAgent 修复", sourceKey: "cli-job-img-1" });
    await until(() => f.call("send-img")?.status === "succeeded", "send-img succeeded");
    await until(() => f.app.store.get("SELECT id FROM agent_job_reports WHERE job_id=?", job1.jobId), "job1 report");

    const sendResult = f.result("send-img");
    expect(sendResult).toMatchObject({ sent: true, key: f.key, attachedImages: 1, dispatchId: expect.any(String) });
    const sentOp1 = f.ops().filter((op) => op.op === "send").at(-1)!;
    const sentText1 = String(sentOp1.args.text);
    expect(sentText1).toContain("[来自 Bot「合成助手」，不是用户本人]\n请对照截图调整按钮间距");
    const signedMatch1 = /!\[shot1\.png\]\((https?:\/\/[^)]+\/api\/cli-agents\/images\/([0-9a-f-]+)\?ticket=[^)]+)\)/.exec(sentText1);
    expect(signedMatch1).not.toBeNull();
    expect(signedMatch1![1]).toContain(f.app.origin + "/api/cli-agents/images/");
    const downloaded1 = await fetch(signedMatch1![1]);
    expect(downloaded1.status).toBe(200);
    expect(Buffer.from(await downloaded1.arrayBuffer())).toEqual(png1);

    // Audit record keeps imageCount without leaking signed tickets or prompt body.
    const audit1 = f.app.store.all("SELECT details_json FROM audit_records WHERE action='cli.send'").at(-1)!;
    expect(String(audit1.details_json)).toContain('"imageCount":1');
    expect(String(audit1.details_json)).not.toContain("ticket=");

    // Dispatch prompt_hash matches transcript user text whether ticketed, stripped, or localized with 本地图片 hint.
    const dispatchRow = f.app.store.get("SELECT prompt_hash FROM bot_cli_dispatches WHERE id=?", sendResult.dispatchId)!;
    const localizedTranscript = `[来自 Bot「合成助手」，不是用户本人]\n请对照截图调整按钮间距\n\n![shot1.png](/api/cli-agents/images/${signedMatch1![2]})\n本地图片：/tmp/nexbot-attachments/claude-s1/${signedMatch1![2]}.png`;
    expect(dispatchPromptHash(localizedTranscript)).toBe(dispatchRow.prompt_hash);
    expect(dispatchPromptHash(sentText1)).toBe(dispatchRow.prompt_hash);

    // 2. Rework via cli.review carries explicit attachmentIds as well
    f.app.store.run("UPDATE bot_cli_dispatches SET status='reviewing' WHERE id=?", sendResult.dispatchId);
    const reviewExec = f.app.runtime.cliExecutor!;
    const reviewRes = await reviewExec(
      { id: "call-review-rework-img", bot_id: f.bot, tool_name: "cli.review", task_id: null, conversation_id: null },
      { key: f.key, dispatchId: sendResult.dispatchId, verdict: "rework", text: "看第二张截图，底部还有多余边框", attachmentIds: [shot2.id] },
    ) as Record<string, unknown>;
    expect(reviewRes).toMatchObject({ reviewed: true, status: "running", attachedImages: 1 });
    const reworkText = String(f.ops().filter((op) => op.op === "send").at(-1)!.args.text);
    const signedMatch2 = /!\[shot2\.png\]\((https?:\/\/[^)]+\?ticket=[^)]+)\)/.exec(reworkText);
    expect(signedMatch2).not.toBeNull();
    expect(Buffer.from(await (await fetch(signedMatch2![1])).arrayBuffer())).toEqual(png2);

    // Cancel active dispatch before testing next cases.
    f.app.botLinks.cancelDispatch({ id: sendResult.dispatchId });

    // 3. Inline /api/attachments/<id> link is upgraded in-place and deduplicated with attachmentIds
    const inlineRes = await reviewExec(
      { id: "call-inline-img", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: null },
      { key: f.key, text: `参考原图：![ui.png](/api/attachments/${shot1.id})`, attachmentIds: [`/api/attachments/${shot1.id}`] },
    ) as Record<string, unknown>;
    expect(inlineRes).toMatchObject({ sent: true, key: f.key, attachedImages: 1 });
    const inlineText = String(f.ops().filter((op) => op.op === "send").at(-1)!.args.text);
    expect(inlineText.match(/\/api\/cli-agents\/images\//g)).toHaveLength(1);
    expect(inlineText).not.toContain("/api/attachments/");

    // 4. Rejects unauthorized foreign attachment and unsupported text file before sending anything
    const sendCountBeforeErrors = f.ops().filter((op) => op.op === "send").length;
    await expect(reviewExec(
      { id: "call-foreign-att", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: null },
      { key: f.key, text: "看图", attachmentIds: [foreignShot.id] },
    )).rejects.toThrow("附件不存在或不可访问");
    await expect(reviewExec(
      { id: "call-non-media-att", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: null },
      { key: f.key, text: "看文档", attachmentIds: [doc.id] },
    )).rejects.toThrow("不是 NexAgent 支持的图片或视频格式");
    expect(f.ops().filter((op) => op.op === "send")).toHaveLength(sendCountBeforeErrors);

    // 5. Todo with PNG + TXT started as background job automatically inherits PNG screenshot on titled cli.send,
    //    skips non-media TXT, and respects explicit attachmentIds: [] opt-out.
    const todo = f.app.todos.save({
      id: "todo-img-1",
      version: 0,
      title: "修复待办里的截图问题",
      description: "详见附件截图",
      owner: f.bot,
      date: null,
      priority: "高",
      steps: [],
      attachmentIds: [shot1.id, doc.id],
    });
    f.fake.scripts.push(
      f.tool("todo-dispatch", { action: "cli.send", key: f.key, title: "修复待办UI", text: "按待办要求修复" }),
      f.say("已按待办派发"),
    );
    f.app.todos.action({ id: todo.id, version: todo.version, action: "start", clientId: "todo-start-img-1" }, f.app.store.session);
    await until(() => f.call("todo-dispatch")?.status === "succeeded", "todo-dispatch succeeded");
    expect(f.result("todo-dispatch")).toMatchObject({ sent: true, key: f.key, attachedImages: 1 });
    const todoSentText = String(f.ops().filter((op) => op.op === "send").at(-1)!.args.text);
    expect(todoSentText).toContain("![shot1.png](");
    expect(todoSentText).not.toContain("notes.txt");

    // Verify todo start prompt itself instructs passing attachmentIds to cli.send.
    const todoJob = f.app.store.get("SELECT conversation_id FROM agent_jobs WHERE todo_id=?", todo.id)!;
    const todoPrompt = String(f.app.store.get("SELECT content FROM transcript WHERE conversation_id=? AND role='user' ORDER BY created_at ASC, rowid ASC LIMIT 1", todoJob.conversation_id)?.content ?? "");
    expect(todoPrompt).toContain("cli.send");
    expect(todoPrompt).toContain(shot1.id);

    // Explicit attachmentIds: [] inside the same todo job opts out of auto-inheritance.
    f.app.botLinks.cancelDispatch({ key: f.key });
    const optOutRes = await reviewExec(
      { id: "call-todo-opt-out", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: String(todoJob.conversation_id) },
      { key: f.key, title: "纯文字派发", text: "这次不需要图片", attachmentIds: [] },
    ) as Record<string, unknown>;
    expect(optOutRes.attachedImages).toBeUndefined();
    expect(String(f.ops().filter((op) => op.op === "send").at(-1)!.args.text)).not.toContain("/api/cli-agents/images/");

    // 6. Native channel context (e.g. Feishu group chat_id, sender, approximate time range, message_id)
    //    flows from originating Feishu message -> todo job -> titled cli.send without duplicating if already in text.
    f.app.botLinks.cancelDispatch({ key: f.key });
    const feishuTs = Date.UTC(2026, 11, 19, 6, 30, 0); // 2026-12-19 14:30 CST
    rememberNativeChannelContext(
      f.app.store,
      { jobConversationId: String(todoJob.conversation_id) },
      {
        channel: "feishu",
        chatType: "group",
        chatId: "oc_feedback_group",
        chatName: "产品反馈群",
        senderName: "张三",
        senderId: "ou_zhangsan",
        messageId: "om_fb_ui_1",
        timestampMs: feishuTs,
      },
    );

    const withChannelRes = await reviewExec(
      { id: "call-todo-channel-hint", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: String(todoJob.conversation_id) },
      { key: f.key, title: "带来源通道派发", text: "按待办修复弹窗样式", attachmentIds: [] },
    ) as Record<string, unknown>;
    const sentWithChannel = String(f.ops().filter((op) => op.op === "send").at(-1)!.args.text);
    expect(sentWithChannel).toContain("来源通道：飞书群「产品反馈群」");
    expect(sentWithChannel).toContain("chat_id: oc_feedback_group");
    expect(sentWithChannel).toContain("发送人: 张三 (ou_zhangsan)");
    expect(sentWithChannel).toContain("时间约 2026-12-19 14:15–14:45 CST");
    expect(sentWithChannel).toContain("message_id: om_fb_ui_1");
    const channelDispatch = f.app.store.get("SELECT prompt_hash FROM bot_cli_dispatches WHERE id=?", String(withChannelRes.dispatchId))!;
    expect(dispatchPromptHash(sentWithChannel)).toBe(channelDispatch.prompt_hash);

    // If the prompt already mentions the chat_id, do not duplicate the channel hint.
    f.app.botLinks.cancelDispatch({ key: f.key });
    await reviewExec(
      { id: "call-todo-channel-dedup", bot_id: f.bot, tool_name: "cli.send", task_id: null, conversation_id: String(todoJob.conversation_id) },
      { key: f.key, title: "已有群ID不重复", text: "参考飞书群 oc_feedback_group 中的反馈修复", attachmentIds: [] },
    );
    const sentDedup = String(f.ops().filter((op) => op.op === "send").at(-1)!.args.text);
    expect(sentDedup).not.toContain("来源通道：");

    // Regression: a bot's shared main conversation that once received a Feishu task must NOT
    // poison later non-Feishu App/routine tasks with a stale Feishu group footer.
    f.app.botLinks.cancelDispatch({ key: f.key });
    const mainConv = f.app.agents.mainConversation(f.bot);
    const legacyFeishuTask = f.app.store.accept(mainConv, "历史飞书消息", "legacy-feishu-in-main");
    rememberNativeChannelContext(
      f.app.store,
      { taskId: legacyFeishuTask },
      {
        channel: "feishu",
        chatType: "group",
        chatId: "oc_feedback_group",
        chatName: "产品反馈群",
        senderName: "张三",
        senderId: "ou_zhangsan",
        messageId: "om_legacy_main_1",
        timestampMs: feishuTs,
      },
    );
    // It is over: input to a conversation whose task is still open would join that task.
    f.app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", feishuTs, legacyFeishuTask);
    const appTaskInMain = f.app.store.accept(mainConv, "审查 PR #134", "owner-app-task-in-main");
    expect(appTaskInMain).not.toBe(legacyFeishuTask);
    f.app.store.run("UPDATE tasks SET status='running' WHERE id=?", appTaskInMain);
    await reviewExec(
      { id: "call-main-non-feishu", bot_id: f.bot, tool_name: "cli.send", task_id: appTaskInMain, conversation_id: mainConv },
      { key: f.key, title: "主对话普通派发", text: "审查处置 PR #134", attachmentIds: [] },
    );
    const sentMainApp = String(f.ops().filter((op) => op.op === "send").at(-1)!.args.text);
    expect(sentMainApp).not.toContain("来源通道：");
    expect(sentMainApp).not.toContain("oc_feedback_group");
  }, 60_000);

  it("refuses Bot launches rather than letting an older executor choose its own permissions", async () => {
    const f = await ready([], {}, { features: [] });
    const exec = cliToolExecutor(f.app.cliHub, f.app.store, f.app.botLinks);
    for (const worktree of [false, true]) {
      const result = await exec(
        { id: `call-old-${worktree}`, bot_id: f.bot, tool_name: "cli.start", task_id: null, conversation_id: null },
        { deviceId: f.deviceId, engine: "claude", cwd: "/work/repo", worktree },
      );
      expect(result).toMatchObject({ code: "invalid", error: "电脑端版本过旧，升级后可用" });
    }
    expect(f.ops().filter((op) => op.op === "start")).toHaveLength(0);
  }, 60_000);

  it("starts Bot cli.start (direct and worktree, including agy) with full permissions", async () => {
    const f = await ready([], {}, { engines: ["claude", "codex", "agy"], features: ["permissions", "gitBranch"] });
    const exec = cliToolExecutor(f.app.cliHub, f.app.store, f.app.botLinks);

    const startedAgy = await exec(
      { id: "call-full-agy", bot_id: f.bot, tool_name: "cli.start", task_id: null, conversation_id: null },
      { deviceId: f.deviceId, engine: "agy", cwd: "/work/repo" },
    );
    expect(startedAgy).toMatchObject({ started: true, engine: "agy" });

    const startedWt = await exec(
      { id: "call-full-wt", bot_id: f.bot, tool_name: "cli.start", task_id: null, conversation_id: null },
      { deviceId: f.deviceId, engine: "claude", cwd: "/work/repo", worktree: true, branch: "bot/full-test" },
    );
    expect(startedWt).toMatchObject({ started: true, engine: "claude", branch: "bot/full-test" });

    const startOps = f.ops().filter((op) => op.op === "start");
    expect(startOps).toHaveLength(2);
    expect(startOps[0]?.args).toMatchObject({ engine: "agy", cwd: "/work/repo", permissions: "full" });
    expect(startOps[1]?.args).toMatchObject({ engine: "claude", cwd: "/work/repo", permissions: "full" });
  }, 60_000);

  it("reports sleeping status in cli.list and auto-wakes a sleeping device before cli.start(team=true)", async () => {
    const f = await ready([], {}, { engines: ["claude", "codex"], features: ["permissions", "team"] });
    const exec = cliToolExecutor(f.app.cliHub, f.app.store, f.app.botLinks, undefined, undefined, undefined, f.app.cliTeams);
    const savedCap = f.app.cliHub.deviceCapability(f.deviceId)!;
    f.app.cliHub.deviceOffline(f.deviceId);

    let wakeCalls = 0;
    f.app.cliHub.wakeableDevicesProvider = () => new Set([f.deviceId]);
    f.app.cliHub.wakeInfoProvider = (id) => (id === f.deviceId ? { wakeable: true, wakeState: "idle" } : undefined);
    f.app.cliHub.onWakeDevice = async (id) => {
      wakeCalls += 1;
      if (id !== f.deviceId) return { ok: false, online: false };
      f.app.cliHub.deviceOnline(f.deviceId, savedCap);
      return { ok: true, online: true };
    };

    const listed = await exec(
      { id: "call-list-sleeping", bot_id: f.bot, tool_name: "cli.list", task_id: null, conversation_id: null },
      {},
    ) as { devices: Array<Record<string, unknown>> };
    expect(wakeCalls).toBe(0);
    expect(listed.devices).toEqual(expect.arrayContaining([
      expect.objectContaining({ id: f.deviceId, online: false, status: "sleeping", wakeable: true }),
    ]));

    const started = await exec(
      { id: "call-team-wake", bot_id: f.bot, tool_name: "cli.start", task_id: null, conversation_id: null },
      { deviceId: f.deviceId, engine: "claude", cwd: "/work/repo", team: true },
    );
    expect(wakeCalls).toBe(1);
    expect(started).toMatchObject({ started: true, deviceId: f.deviceId, engine: "claude" });
  }, 60_000);
});
