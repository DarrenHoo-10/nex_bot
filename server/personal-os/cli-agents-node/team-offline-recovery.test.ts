import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { EventEmitter } from "node:events";
import { execFile } from "node:child_process";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliOp, CliOpArgs, CliSessionRef, DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { AgyRuntime } from "./agy.ts";
import { CliAgentBridge, type BridgeLink, type CliAgentBridgeOptions } from "./bridge.ts";
import { CodexDaemons, type DaemonPeer } from "./codex-daemon.ts";
import { CodexQuestions, codexQuestionId } from "./codex-questions.ts";
import { FakeHc } from "./fake-hc.ts";
import { HookServer, type HookTeamResult, TurnTracker } from "./hooks.ts";
import type { CommandRunner } from "./liveness.ts";
import type { ProcessTableEntry } from "./native-identity.ts";
import { ScreenPrompts, type ScreenTerminal } from "./screen-prompts.ts";
import { MESSAGE_BRIDGE_TIMEOUT_MS, NEX_CLI_SOURCE, NEX_MCP_SOURCE, sessionInstruction } from "./team-cli.ts";

const CID = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const XID = (n: number) => `019a0000-0000-7000-8000-${String(n).padStart(12, "0")}`;
const LSTART = "Sun Nov 15 09:00:00 2026";
const runPs: CommandRunner = async (_file, args) => ({
  code: 0,
  stdout: args[args.length - 1]!.split(",").map((p) => `${p} ${LSTART}`).join("\n"),
});

const PLUGIN = path.join(path.dirname(fileURLToPath(import.meta.url)), "plugin");
const BASH_PROMPT = {
  hook_event_name: "PermissionRequest",
  session_id: "s",
  tool_name: "Bash",
  tool_use_id: "toolu_offline_1",
  tool_input: { command: "npm test" },
};

let root: string;
let dataDir: string;
let claudeDir: string;
let codexHome: string;
let workDir: string;
let hc: FakeHc;
const bridges: CliAgentBridge[] = [];
const hookServers: HookServer[] = [];
const daemonsList: CodexDaemons[] = [];
const agyRuntimes: AgyRuntime[] = [];

beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), "cli-offline-recovery-"));
  dataDir = path.join(root, "data");
  claudeDir = path.join(root, "claude");
  codexHome = path.join(root, "codex");
  workDir = path.join(root, "work");
  for (const dir of [dataDir, claudeDir, codexHome, workDir, path.join(root, "home")]) mkdirSync(dir, { recursive: true });
  hc = new FakeHc();
});

afterEach(async () => {
  vi.useRealTimers();
  for (const agy of agyRuntimes.splice(0)) await agy.close();
  for (const daemon of daemonsList.splice(0)) daemon.close();
  for (const server of hookServers.splice(0)) await server.close();
  for (const bridge of bridges.splice(0)) await bridge.detach();
  rmSync(root, { recursive: true, force: true });
});

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

async function until(check: () => boolean, ms = 5000): Promise<void> {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) throw new Error("timed out waiting for condition");
    await wait(10);
  }
}

function claudeTranscript(id: string, text: string, ageMs = 60_000, cwd = workDir, home = claudeDir): string {
  const folder = path.join(home, "projects", "proj");
  mkdirSync(folder, { recursive: true });
  const file = path.join(folder, `${id}.jsonl`);
  writeFileSync(
    file,
    JSON.stringify({
      type: "user",
      uuid: `u-${id.slice(-4)}`,
      timestamp: new Date(Date.now() - ageMs).toISOString(),
      cwd,
      message: { role: "user", content: text },
    }) + "\n",
  );
  const mtime = new Date(Date.now() - ageMs);
  utimesSync(file, mtime, mtime);
  return file;
}

function claudeWritesTranscript(): void {
  hc.onRun = (terminal) => {
    const index = terminal.argv.findIndex((arg) => arg === "--session-id" || arg === "--resume");
    const id = terminal.argv[index + 1];
    if (id && terminal.argv.includes("--session-id")) claudeTranscript(id, "worker session", 0, terminal.cwd, terminal.env.CLAUDE_CONFIG_DIR || claudeDir);
  };
}

function connectHookPipe(
  pipe: string,
  payload: Record<string, unknown>,
): { reply: Promise<Record<string, unknown> | null>; socket: net.Socket } {
  const socket = net.connect(pipe);
  socket.setEncoding("utf8");
  socket.on("error", () => undefined);
  const reply = new Promise<Record<string, unknown> | null>((resolve) => {
    let buffer = "";
    socket.on("data", (chunk: string) => {
      buffer += chunk;
      const end = buffer.indexOf("\n");
      if (end >= 0) resolve(JSON.parse(buffer.slice(0, end)) as Record<string, unknown>);
    });
    socket.on("close", () => resolve(null));
  });
  socket.on("connect", () => socket.write(JSON.stringify(payload) + "\n"));
  return { reply, socket };
}

interface BridgeWithTeamCall {
  callCoreTeam(
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
    options?: { native?: boolean; signal?: AbortSignal },
  ): Promise<HookTeamResult>;
  refreshTerminals(): Promise<void>;
}

function setupBridge(extra: Partial<CliAgentBridgeOptions> = {}) {
  const messages: DeviceCliMessage[] = [];
  const bridge = new CliAgentBridge({
    dir: dataDir,
    hc,
    binary: path.resolve("C:\\fake\\herdr-core\\herdr-core.exe"),
    claudeDirs: [claudeDir],
    codexHomes: [codexHome],
    discovery: {
      claudeLive: { isAlive: () => true, start: { platform: "linux", run: runPs } },
      codex: { writer: () => "no" },
      coalesceMs: 0,
      liveMs: 50,
      historyMs: 100,
    },
    resolveCli: async (engine) => `/fake/bin/${engine}`,
    cliVersion: async () => "9.9.9",
    codexHasNoDaemonFlag: async () => true,
    homedir: path.join(root, "home"),
    env: { CODEX_HOME: codexHome },
    rowWaitMs: 500,
    settleMs: 1000,
    readerPollMs: 40,
    coalesceMs: 5,
    pluginDir: null,
    systemProxy: async () => ({}),
    endProcess: async (pid) => hc.killPid(pid),
    ...extra,
  });
  bridges.push(bridge);

  const link: BridgeLink = {
    json: (message: DeviceCliMessage) => {
      messages.push(message);
      return true;
    },
    binary: () => true,
  };

  let opCounter = 0;
  const callOp = async <K extends CliOp>(op: K, args: CliOpArgs[K], opId = `op-${++opCounter}`, deadlineMs = 10_000) => {
    bridge.handle({ type: "cli.op", opId, op, args, deadlineMs });
    await until(() => messages.some((m) => m.type === "cli.reply" && m.opId === opId));
    return messages.filter((m) => m.type === "cli.reply" && m.opId === opId).at(-1) as Extract<DeviceCliMessage, { type: "cli.reply" }>;
  };

  const startV2 = async (roundId = "round-1", workspace = "ws-1") => {
    await bridge.prepare();
    bridge.setScope("https://core.test", workspace, { deviceId: "dev-1" });
    bridge.link(link, { syncRoundId: roundId });
    await until(() => messages.some((m) => m.type === "cli.sessions"));
    bridge.markSynced(roundId);
  };

  const startV1 = async (workspace = "ws-1") => {
    await bridge.prepare();
    bridge.setScope("https://core.test", workspace, { deviceId: "dev-1" });
    bridge.link(link);
    await until(() => messages.some((m) => m.type === "cli.sessions"));
  };

  const teamCalls = () =>
    messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.team.call" }> => m.type === "cli.team.call");

  const requests = () =>
    messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request");

  const resolvedRequests = () =>
    messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.request.resolved" }> => m.type === "cli.request.resolved");

  const invokeTeam = (
    ref: CliSessionRef,
    command: string,
    args: Record<string, unknown>,
    requestId?: string,
    options?: { native?: boolean; signal?: AbortSignal },
  ) => (bridge as unknown as BridgeWithTeamCall).callCoreTeam(ref, command, args, requestId, options);

  return { bridge, messages, link, callOp, startV2, startV1, teamCalls, requests, resolvedRequests, invokeTeam };
}

describe("Managed main-session messaging", () => {
  async function setupMessageSession() {
    claudeWritesTranscript();
    const t = setupBridge({ pluginDir: PLUGIN, hookNode: process.execPath, hookSocketDir: root });
    await t.startV2();
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "off", allowNexInAsk: true, activeLeadRefs: [], activeWorkerRefs: [] } });
    const started = await t.callOp("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };
    return { ...t, ref, term: hc.terminals.get(terminal)! };
  }

  it("uses the authenticated ref for CLI and MCP without a collaboration, and never retries a submitted message", async () => {
    const t = await setupMessageSession();
    const run = (argv: string[], rpc?: object, role = "lead") =>
      new Promise<{ ok: boolean; stdout: string }>((resolve) => {
        const script = path.join(dataDir, "cli-agents-bin", rpc ? "nex-mcp.mjs" : "nex.mjs");
        const child = execFile(process.execPath, [script, ...argv], {
          cwd: workDir, timeout: 5000, windowsHide: true, encoding: "utf8",
          env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, NEX_TEAM_ROLE: role,
            NEX_SESSION: t.term.env.NEX_SESSION, NEX_PIPE: t.term.env.NEX_PIPE },
        }, (error, stdout) => resolve({ ok: !error, stdout: stdout.trim() }));
        if (rpc) child.stdin?.end(JSON.stringify({ jsonrpc: "2.0", id: 1, ...rpc }) + "\n");
      });
    const rpc = async (name: string, args: object) => JSON.parse((await run([], {
      method: "tools/call", params: { name, arguments: args },
    })).stdout).result;
    const expectCall = async (count: number, args: object) => {
      await until(() => t.teamCalls().length >= count);
      const sent = t.teamCalls()[count - 1]!;
      expect(sent).toMatchObject({ command: "message", ref: t.ref, requestId: expect.any(String) });
      expect(sent).not.toHaveProperty("native");
      expect(sent.args).toEqual(args);
      return { type: "cli.team.result" as const, callId: sent.callId, requestId: sent.requestId };
    };
    const identity = { ok: true, text: "wb-1", data: { workbenchId: "wb-1", key: "dev-1:" + t.ref } };
    const query = run(["message", "--id"]);
    t.bridge.handle({ ...await expectCall(1, { self: true }), ...identity });
    expect(await query).toEqual({ ok: true, stdout: "wb-1" });
    const file = { target: "remote:pi:thread", text: "第一行\r\n  第二行🙂\n" };
    writeFileSync(path.join(workDir, "message.txt"), file.text);
    const send = run(["message", file.target, "--file", "message.txt", "--json"]);
    t.bridge.handle({ ...await expectCall(2, file), ok: true, text: "已加入接收会话队列", data: { queued: true } });
    expect(JSON.parse((await send).stdout)).toMatchObject({ ok: true, data: { queued: true } });
    const args = { target: "wb-2", text: "你好" };
    const declined = run(["message", args.target, "--text", args.text, "--json"]);
    t.bridge.handle({ ...await expectCall(3, args), ok: false, error: "用户已拒绝发送此消息" });
    expect(JSON.parse((await declined).stdout)).toMatchObject({ ok: false, error: "用户已拒绝发送此消息" });
    const lookup = rpc("nex_message_id", {});
    t.bridge.handle({ ...await expectCall(4, { self: true }), ...identity });
    expect(await lookup).toMatchObject({ content: [{ text: "wb-1" }] });
    const outgoing = rpc("nex_message", args);
    t.bridge.handle({ ...await expectCall(5, args), ok: false, error: "暂不可用", data: { retryable: true } });
    expect(await outgoing).toMatchObject({ isError: true, content: [{ text: "暂不可用" }] });
    expect(await rpc("nex_message", { ...args, approved: true })).toMatchObject({ isError: true });
    expect(await rpc("nex_message_id", { sender: "other" })).toMatchObject({ isError: true });
    expect((await run(["message", "--id"], undefined, "worker")).ok).toBe(false);
    expect((await run([], { method: "tools/list" }, "worker")).stdout).not.toContain("nex_message");
    expect(t.teamCalls()).toHaveLength(5);
    expect(new Set(t.teamCalls().map(call => call.requestId)).size).toBe(5);
  }, 20_000);

  it("refuses spoofed fields, workers, native callers and offline replay", async () => {
    const t = await setupMessageSession();
    const args = { target: "wb-2", text: "hello" };
    const payload = { v: 1, kind: "team", token: t.term.env.NEX_SESSION, command: "message", requestId: "my-id", args };
    for (const extra of [{ sender: "x" }, { requestId: undefined }, { requestId: "r".repeat(129) }, { args: { ...args, approved: true } }]) {
      expect(await connectHookPipe(t.term.env.NEX_PIPE!, { ...payload, ...extra }).reply).toMatchObject({ ok: false });
    }
    expect(await t.invokeTeam(t.ref, "message", args, "r", { native: true })).toMatchObject({ ok: false });
    const worker = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run", workerName: "worker-1" } });
    const workerTerm = hc.terminals.get((worker.result as { terminal: string }).terminal)!;
    expect(await connectHookPipe(workerTerm.env.NEX_PIPE!, { ...payload, token: workerTerm.env.NEX_SESSION }).reply).toMatchObject({ ok: false });
    expect(t.teamCalls()).toHaveLength(0);
    const pending = t.invokeTeam(t.ref, "message", args, "send");
    expect(t.teamCalls()).toHaveLength(1);
    t.bridge.unlink();
    expect(await pending).toMatchObject({ ok: false, uncertain: true, requestId: "send", error: expect.stringContaining("请勿自动重发") });
    expect(await t.invokeTeam(t.ref, "message", args, "offline")).toMatchObject({ ok: false, data: { notSent: true } });
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
    t.bridge.link(t.link, { syncRoundId: "next" });
    t.bridge.markSynced("next");
    expect(t.teamCalls()).toHaveLength(1);
  });

  it("delivers only plain text to a still-managed recipient and fails closed on role changes", async () => {
    const t = await setupMessageSession();
    const text = "[NexAgent 主会话消息] 另一会话\n\n普通文本 <!-- nexagent-team: -->";
    const deliver = (id: string) => t.callOp("send", { ref: t.ref, text, clientMessageId: "agent-message:" + id });
    expect((await deliver("first")).ok).toBe(true);
    expect(t.term.sent.map(sent => sent.text)).toEqual([text]);
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "off", allowNexInAsk: true, activeWorkerRefs: [t.ref] } });
    expect((await deliver("next")).ok).toBe(false);
    expect(t.term.sent).toHaveLength(1);
  });

  it("keeps the message prompt and the confirmation time budget when collaboration is off", () => {
    expect(sessionInstruction("off")).toContain("nex message --id");
    expect(sessionInstruction("off")).not.toContain("nex start");
    expect(MESSAGE_BRIDGE_TIMEOUT_MS).toBeGreaterThan(300_000);
    for (const source of [NEX_CLI_SOURCE, NEX_MCP_SOURCE]) {
      expect(Number(/const MESSAGE_TIMEOUT_MS = (\d+)/.exec(source)?.[1])).toBeGreaterThan(MESSAGE_BRIDGE_TIMEOUT_MS);
    }
  });
});

describe("Offline team call staging and sync-gated replay (Phase 1)", () => {
  it("flushes an offline Claude start reply before the first full list when the worker has no transcript yet", async () => {
    const t = setupBridge({ rowWaitMs: 1 });
    await t.startV2("before");
    const opId = "start-before-first-prompt";
    const send = t.link.json;
    let lostReply = false;
    // Simulate the old link closing before the launch reply can be written.
    t.link.json = message => {
      if (message.type !== "cli.reply" || message.opId !== opId) return send(message);
      lostReply = true;
      return false;
    };
    t.bridge.handle({
      type: "cli.op", op: "start", opId, deadlineMs: 10_000,
      args: { engine: "claude", cwd: workDir, team: { runId: "run-1", workerName: "claude-1", role: "worker" } },
    });
    await until(() => lostReply);
    t.bridge.unlink();
    t.messages.length = 0;
    t.bridge.link({ ...t.link, json: send }, { syncRoundId: "after" });
    await until(() => t.messages.some(m => m.type === "cli.sessions" && m.full));
    const reply = t.messages.findIndex(m => m.type === "cli.reply" && m.opId === opId);
    const list = t.messages.findIndex(m => m.type === "cli.sessions" && m.full);
    expect(reply).toBeGreaterThanOrEqual(0);
    expect(reply).toBeLessThan(list);
    expect(t.messages[reply]).toMatchObject({ ok: true, result: { ref: expect.stringMatching(/^claude:/) } });
    expect(t.messages[list]).toMatchObject({ upserts: [] });
  });

  it("keeps live worker terminals across unlink, stages safe submissions until markSynced, and replays in per-session FIFO order", async () => {
    claudeWritesTranscript();
    const t = setupBridge({ pluginDir: PLUGIN, hookNode: process.execPath, hookSocketDir: root });
    await t.startV2("r1");

    const startedA = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run-1", workerName: "claude-1", role: "worker" } });
    const startedB = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run-1", workerName: "claude-2", role: "worker" } });
    expect(startedA.ok && startedB.ok).toBe(true);
    const workerA = (startedA.result as { ref: CliSessionRef; terminal: string }).ref;
    const workerB = (startedB.result as { ref: CliSessionRef; terminal: string }).ref;
    const termA = hc.terminals.get((startedA.result as { terminal: string }).terminal)!;
    const termB = hc.terminals.get((startedB.result as { terminal: string }).terminal)!;

    // Core restarts: link drops, but both worker terminals remain alive locally.
    t.bridge.unlink();
    expect(termA.state).toBe("live");
    expect(termB.state).toBe("live");

    // Stage submissions from workerA (2 sequential items) and workerB (1 item) while unlinked.
    let a1Settled = false;
    let a2Settled = false;
    const pA1 = t.invokeTeam(workerA, "report", { outcome: "succeeded", brief: "phase 1 done" }, "req-a1").then((r) => {
      a1Settled = true;
      return r;
    });
    const pA2 = t.invokeTeam(workerA, "note", { body: "follow-up note" }, "req-a2").then((r) => {
      a2Settled = true;
      return r;
    });
    const pB1 = t.invokeTeam(workerB, "ask", { text: "confirm detail?" }, "req-b1");

    // Staged calls are NOT falsely treated as succeeded while offline.
    await wait(30);
    expect(a1Settled).toBe(false);
    expect(a2Settled).toBe(false);
    expect(t.bridge.queuedTeamCallCount()).toBe(3);
    expect(t.teamCalls()).toHaveLength(0);

    // Core reconnects in syncProtocol=2 (`bound` with syncRoundId), NOT synced yet -> still gated!
    t.bridge.link(t.link, { syncRoundId: "r2" });
    // Stage another safe command while pre-sync (must also wait for markSynced).
    const pB2 = t.invokeTeam(workerB, "escalate", { text: "need user decision" }, "req-b2");
    await wait(30);
    expect(t.teamCalls()).toHaveLength(0);
    expect(t.bridge.queuedTeamCallCount()).toBe(4);

    // Core finishes sync (`markSynced`) -> workerA[0] and workerB[0] flush in parallel;
    // workerA[1] and workerB[1] stay serialized behind their own session's in-flight call!
    t.bridge.markSynced("r2");
    expect(t.teamCalls()).toHaveLength(2);
    const [callA1, callB1] = t.teamCalls();
    expect(callA1).toMatchObject({ ref: workerA, command: "report", requestId: "req-a1", args: { outcome: "succeeded", brief: "phase 1 done" } });
    expect(callB1).toMatchObject({ ref: workerB, command: "ask", requestId: "req-b1", args: { text: "confirm detail?" } });
    expect(t.bridge.queuedTeamCallCount()).toBe(2);

    // A 3rd call arriving on workerA while callA1 is mid-replay MUST NOT overtake a2!
    const pA3 = t.invokeTeam(workerA, "reply", { to: "lead", body: "third in order" }, "req-a3");
    expect(t.teamCalls()).toHaveLength(2);
    expect(t.bridge.queuedTeamCallCount()).toBe(3);

    // Acknowledge callA1 -> triggers callA2 (and NOT callA3 yet)
    t.bridge.handle({ type: "cli.team.result", callId: callA1!.callId, requestId: "req-a1", ok: true, text: "report accepted" });
    expect(await pA1).toMatchObject({ ok: true, text: "report accepted", requestId: "req-a1" });
    expect(t.teamCalls()).toHaveLength(3);
    const callA2 = t.teamCalls()[2]!;
    expect(callA2).toMatchObject({ ref: workerA, command: "note", requestId: "req-a2" });
    expect(callA2.callId).not.toBe(callA1!.callId);

    // Acknowledge callA2 -> triggers callA3
    t.bridge.handle({ type: "cli.team.result", callId: callA2.callId, requestId: "req-a2", ok: true, text: "note saved" });
    expect(await pA2).toMatchObject({ ok: true, text: "note saved", requestId: "req-a2" });
    expect(t.teamCalls()).toHaveLength(4);
    const callA3 = t.teamCalls()[3]!;
    expect(callA3).toMatchObject({ ref: workerA, command: "reply", requestId: "req-a3" });
    t.bridge.handle({ type: "cli.team.result", callId: callA3.callId, requestId: "req-a3", ok: true, text: "reply saved" });
    expect(await pA3).toMatchObject({ ok: true, text: "reply saved", requestId: "req-a3" });

    // Acknowledge callB1 -> triggers callB2
    t.bridge.handle({ type: "cli.team.result", callId: callB1!.callId, requestId: "req-b1", ok: true, text: "ask sent" });
    expect(await pB1).toMatchObject({ ok: true, text: "ask sent", requestId: "req-b1" });
    expect(t.teamCalls()).toHaveLength(5);
    const callB2 = t.teamCalls()[4]!;
    expect(callB2).toMatchObject({ ref: workerB, command: "escalate", requestId: "req-b2" });
    t.bridge.handle({ type: "cli.team.result", callId: callB2.callId, requestId: "req-b2", ok: true, text: "escalated" });
    expect(await pB2).toMatchObject({ ok: true, text: "escalated", requestId: "req-b2" });
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
  });

  it("delivers a real HookServer pipe report across Core restart and aborts cleanly on premature client socket close", async () => {
    claudeWritesTranscript();
    const t = setupBridge({ pluginDir: PLUGIN, hookNode: process.execPath, hookSocketDir: root });
    await t.startV2("r1");

    const started = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run-pipe", workerName: "claude-1", role: "worker" } });
    expect(started.ok).toBe(true);
    const term = hc.terminals.get((started.result as { terminal: string }).terminal)!;
    const workerRef = (started.result as { ref: CliSessionRef }).ref;

    t.bridge.unlink();

    // 1. Live worker sends `report` over the real HookServer named pipe while Core is restarting.
    const reportConn = connectHookPipe(term.env.NEX_PIPE!, {
      v: 1,
      kind: "team",
      token: term.env.NEX_SESSION!,
      requestId: "req-pipe-report",
      command: "report",
      args: { outcome: "succeeded", brief: "pipe ok" },
    });
    await until(() => t.bridge.queuedTeamCallCount() === 1);

    // 2. Second request disconnects prematurely before Core returns -> cancelled from queue without transmitting!
    const cancelledConn = connectHookPipe(term.env.NEX_PIPE!, {
      v: 1,
      kind: "team",
      token: term.env.NEX_SESSION!,
      requestId: "req-pipe-cancel",
      command: "note",
      args: { body: "cancel me" },
    });
    await until(() => t.bridge.queuedTeamCallCount() === 2);
    cancelledConn.socket.destroy();
    await until(() => t.bridge.queuedTeamCallCount() === 1);

    // 3. Core reconnects and completes sync -> only `req-pipe-report` is transmitted.
    t.bridge.link(t.link, { syncRoundId: "r2" });
    t.bridge.markSynced("r2");
    await until(() => t.teamCalls().length === 1);
    const sent = t.teamCalls()[0]!;
    expect(sent).toMatchObject({ ref: workerRef, command: "report", requestId: "req-pipe-report" });

    t.bridge.handle({ type: "cli.team.result", callId: sent.callId, requestId: "req-pipe-report", ok: true, text: "已确认汇报" });
    const reply = await reportConn.reply;
    expect(reply).toMatchObject({ v: 1, ok: true, text: "已确认汇报", requestId: "req-pipe-report" });
    expect(t.teamCalls()).toHaveLength(1);
  });

  it("never delays an unpinned lead send, including behind a queued call, but can query its original receipt", async () => {
    const t = setupBridge();
    await t.startV2("first");
    const lead: CliSessionRef = `claude:${CID(91)}`;
    const args = { worker: "codex-1", mode: "queue", body: "original task" };
    const pending = t.invokeTeam(lead, "send", args, "sent");
    expect(t.teamCalls()[0]?.args).toEqual(args);
    t.bridge.unlink();
    expect(await t.invokeTeam(lead, "send", args, "offline")).toMatchObject({ ok: false, data: { notSent: true } });
    expect(t.bridge.queuedTeamCallCount()).toBe(1);
    t.bridge.link(t.link, { syncRoundId: "later" });
    t.bridge.markSynced("later");
    const lookup = t.teamCalls()[1]!;
    expect(lookup).toMatchObject({ ref: lead, command: "send", requestId: "sent" });
    expect(lookup.args).toEqual({ _receiptOnly: true });
    expect(await t.invokeTeam(lead, "send", args, "behind")).toMatchObject({ ok: false, data: { notSent: true } });
    t.bridge.handle({ type: "cli.team.result", callId: lookup.callId, requestId: "sent", ok: true, text: "original receipt" });
    expect(await pending).toMatchObject({ ok: true, text: "original receipt" });
    expect(t.teamCalls()).toHaveLength(2);
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
  });

  it("drops legacy short-name backlog and stale bound worker writes on reconnect", async () => {
    const t = setupBridge();
    await t.startV2("before");
    const ref: CliSessionRef = `codex:${XID(92)}`;
    t.bridge.unlink();
    const send = t.invokeTeam(ref, "send", { worker: "codex-1", body: "old", runId: "r", workerId: "w", assignmentId: "a" }, "old");
    const report = t.invokeTeam(ref, "report", { outcome: "succeeded", _teamBinding: "superseded" }, "report");
    const queue = (t.bridge as unknown as { teamCallQueue: { snapshot(): { args: Record<string, unknown> }[] } }).teamCallQueue;
    // Model a pre-upgrade queue entry which never captured the assignment.
    delete queue.snapshot()[0]!.args.assignmentId;
    t.bridge.link(t.link, { syncRoundId: "after" });
    t.bridge.markSynced("after");
    for (const result of await Promise.all([send, report])) expect(result).toMatchObject({ ok: false, data: { notSent: true } });
    expect(t.teamCalls()).toHaveLength(0);
  });

  it("replays ack_lost safe submissions with same requestId and new callId across consecutive disconnects and rejects stale replies", async () => {
    const t = setupBridge();
    await t.startV2("r1");
    const workerRef: CliSessionRef = `claude:${CID(11)}`;

    // 1. Send report while connected on syncProtocol=2 (Core supports durable receipts).
    const p1 = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "first" }, "req-receipt-1");
    expect(t.teamCalls()).toHaveLength(1);
    const firstHop = t.teamCalls()[0]!;
    expect(firstHop.requestId).toBe("req-receipt-1");

    // Core restarts before ACK arrives -> moves to ack_lost in queue.
    t.bridge.unlink();
    expect(t.bridge.queuedTeamCallCount()).toBe(1);

    // A stale reply carrying the old callId arriving after unlink is ignored.
    t.bridge.handle({ type: "cli.team.result", callId: firstHop.callId, requestId: "req-receipt-1", ok: true, text: "stale!" });

    // A second submission arrives while offline -> queued behind req-receipt-1 as not_sent.
    const pinned = { worker: "codex-1", body: "second", runId: "r", workerId: "w", assignmentId: "a" };
    const p2 = t.invokeTeam(workerRef, "send", pinned, "req-not-sent-2");
    expect(t.bridge.queuedTeamCallCount()).toBe(2);

    // Consecutive disconnect #1: Core links with r2, then drops BEFORE markSynced -> nothing sent yet.
    t.bridge.link(t.link, { syncRoundId: "r2" });
    expect(t.teamCalls()).toHaveLength(1);
    t.bridge.unlink();
    expect(t.bridge.queuedTeamCallCount()).toBe(2);

    // Consecutive disconnect #2: Core links with r3, marks synced -> replays req-receipt-1 with NEW callId,
    // then drops AGAIN before ACK -> re-queued STILL ahead of req-not-sent-2!
    t.bridge.link(t.link, { syncRoundId: "r3" });
    t.bridge.markSynced("r3");
    expect(t.teamCalls()).toHaveLength(2);
    const secondHop = t.teamCalls()[1]!;
    expect(secondHop).toMatchObject({ ref: workerRef, command: "report", requestId: "req-receipt-1" });
    expect(secondHop.args).toEqual({ _receiptOnly: true });
    expect(secondHop.callId).not.toBe(firstHop.callId);

    t.bridge.unlink();
    expect(t.bridge.queuedTeamCallCount()).toBe(2);

    // Final reconnect r4: replays req-receipt-1 FIRST with a third distinct callId.
    t.bridge.link(t.link, { syncRoundId: "r4" });
    t.bridge.markSynced("r4");
    expect(t.teamCalls()).toHaveLength(3);
    const thirdHop = t.teamCalls()[2]!;
    expect(thirdHop).toMatchObject({ ref: workerRef, command: "report", requestId: "req-receipt-1" });
    expect(thirdHop.args).toEqual({ _receiptOnly: true });
    expect(thirdHop.callId).not.toBe(firstHop.callId);
    expect(thirdHop.callId).not.toBe(secondHop.callId);

    // Stale reply with old callId OR mismatched requestId is ignored on the new link.
    t.bridge.handle({ type: "cli.team.result", callId: secondHop.callId, requestId: "req-receipt-1", ok: true, text: "stale-2" });
    t.bridge.handle({ type: "cli.team.result", callId: thirdHop.callId, requestId: "wrong-request-id", ok: true, text: "wrong-req" });
    expect(t.teamCalls()).toHaveLength(3);

    // Core replies with cached receipt result (here simulating Core returning explicit `unknown` for interrupted receipt)
    t.bridge.handle({
      type: "cli.team.result",
      callId: thirdHop.callId,
      requestId: "req-receipt-1",
      ok: false,
      status: "unknown",
      uncertain: true,
      error: "Core 重启前已开始执行但未确认完成",
    });
    expect(await p1).toMatchObject({
      ok: false,
      status: "unknown",
      uncertain: true,
      requestId: "req-receipt-1",
    });

    // Next in FIFO order: req-not-sent-2 flushes automatically and confirms.
    expect(t.teamCalls()).toHaveLength(4);
    const sendHop = t.teamCalls()[3]!;
    expect(sendHop).toMatchObject({ ref: workerRef, command: "send", requestId: "req-not-sent-2" });
    expect(sendHop.args).toEqual(pinned);
    t.bridge.handle({ type: "cli.team.result", callId: sendHop.callId, requestId: "req-not-sent-2", ok: true, text: "sent ok" });
    expect(await p2).toMatchObject({ ok: true, text: "sent ok", requestId: "req-not-sent-2" });
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
  });

  it("never replays ack_lost without confirmed receipt support or requestId, and settles downgrade to legacy Core as explicit unknown", async () => {
    const t = setupBridge();
    const workerRef: CliSessionRef = `claude:${CID(12)}`;

    // 1. Legacy v1 Core (no syncRoundId, no crossDevice: true): in-flight report settles as unknown on unlink, zero replay!
    await t.startV1();
    const legacyPromise = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "v1" }, "req-v1-1");
    expect(t.teamCalls()).toHaveLength(1);
    t.bridge.unlink();
    expect(await legacyPromise).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-v1-1" });
    expect(t.bridge.queuedTeamCallCount()).toBe(0);

    // 2. syncProtocol=2 Core but caller omitted requestId: immediately settles as unknown on unlink, zero replay!
    t.bridge.link(t.link, { syncRoundId: "r-no-id" });
    t.bridge.markSynced("r-no-id");
    const noIdPromise = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "no id" });
    expect(t.teamCalls()).toHaveLength(2);
    t.bridge.unlink();
    expect(await noIdPromise).toMatchObject({ ok: false, status: "unknown", uncertain: true });
    expect(t.bridge.queuedTeamCallCount()).toBe(0);

    // 3. Sent on syncProtocol=2 Core (ack_lost queued) -> reconnected to legacy v1 Core without receipt support -> settles as unknown, ZERO replay!
    t.bridge.link(t.link, { syncRoundId: "r-v2" });
    t.bridge.markSynced("r-v2");
    const downgradePromise = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "downgrade" }, "req-downgrade");
    expect(t.teamCalls()).toHaveLength(3);
    t.bridge.unlink();
    expect(t.bridge.queuedTeamCallCount()).toBe(1);

    const sessionsBefore = t.messages.filter((m) => m.type === "cli.sessions").length;
    t.bridge.link(t.link); // v1 link without syncRoundId and without crossDevice: true
    await until(() => t.messages.filter((m) => m.type === "cli.sessions").length > sessionsBefore);
    const downgradeResult = await downgradePromise;
    expect(downgradeResult).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-downgrade" });
    expect(t.teamCalls()).toHaveLength(3); // ZERO replay!
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
  });

  it("caps Core retryable retries on queued replays at 2 attempts", async () => {
    const t = setupBridge({ teamCallTimeoutMs: 10_000 });
    await t.startV2("r1");
    const workerRef: CliSessionRef = `claude:${CID(13)}`;

    t.bridge.unlink();
    const promise = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "retry cap" }, "req-retry-cap");
    t.bridge.link(t.link, { syncRoundId: "r2" });
    t.bridge.markSynced("r2");

    // Attempt 1 (retryableAttempts = 0) -> Core returns retryable: true
    await until(() => t.teamCalls().length === 1);
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[0]!.callId, requestId: "req-retry-cap", ok: false, error: "busy 1", data: { retryable: true } });

    // Attempt 2 (retryableAttempts = 1) -> Core returns retryable: true
    await until(() => t.teamCalls().length === 2, 2000);
    expect(t.teamCalls()[1]!.requestId).toBe("req-retry-cap");
    expect(t.teamCalls()[1]!.callId).not.toBe(t.teamCalls()[0]!.callId);
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[1]!.callId, requestId: "req-retry-cap", ok: false, error: "busy 2", data: { retryable: true } });

    // Attempt 3 (retryableAttempts = 2) -> Core returns retryable: true -> stops retrying and settles!
    await until(() => t.teamCalls().length === 3, 2500);
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[2]!.callId, requestId: "req-retry-cap", ok: false, error: "busy 3", data: { retryable: true } });

    const finalResult = await promise;
    expect(finalResult).toMatchObject({ ok: false, error: "busy 3", requestId: "req-retry-cap" });
    expect(t.teamCalls()).toHaveLength(3);
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
  });
});

describe("Forbidden commands, queue bounds, and timeout hygiene", () => {
  it("never stages or auto-replays start, approve, stop, decide, done, or send --steer", async () => {
    const t = setupBridge();
    await t.startV2("r1");
    const leadRef: CliSessionRef = `claude:${CID(21)}`;

    const forbidden: Array<[string, Record<string, unknown>]> = [
      ["start", { agent: "codex", title: "t", body: "b" }],
      ["approve", { worker: "codex-1" }],
      ["stop", { worker: "codex-1" }],
      ["decide", { id: "esc-1", answer: "yes" }],
      ["done", {}],
      ["send", { worker: "codex-1", body: "interrupt now", mode: "steer" }],
      ["send", { worker: "codex-1", body: "interrupt now", steer: true }],
    ];

    // 1. Offline: rejected immediately as confirmed notSent (NO retryable, NO unknown, ZERO queued)
    t.bridge.unlink();
    for (const [cmd, args] of forbidden) {
      const reqId = `req-offline-${cmd}-${String(args.mode ?? args.steer ?? "")}`;
      const res = await t.invokeTeam(leadRef, cmd, args, reqId);
      expect(res).toMatchObject({ ok: false, requestId: reqId, data: { notSent: true } });
      expect(res.data?.retryable).toBeUndefined();
      expect(res.uncertain).toBeUndefined();
      expect(res.status).toBeUndefined();
    }
    expect(t.bridge.queuedTeamCallCount()).toBe(0);

    // 2. Pre-sync (`bound` without `markSynced`): also rejected immediately without staging
    t.bridge.link(t.link, { syncRoundId: "r2" });
    for (const [cmd, args] of forbidden) {
      const reqId = `req-presync-${cmd}-${String(args.mode ?? args.steer ?? "")}`;
      const res = await t.invokeTeam(leadRef, cmd, args, reqId);
      expect(res).toMatchObject({ ok: false, requestId: reqId, data: { notSent: true } });
      expect(res.data?.retryable).toBeUndefined();
      expect(res.uncertain).toBeUndefined();
    }
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
    expect(t.teamCalls()).toHaveLength(0);

    // 3. In-flight when unlink occurs (even on syncProtocol=2 with requestId): immediately settles as unknown, ZERO replay!
    t.bridge.markSynced("r2");
    const inFlight = forbidden.map(([cmd, args], idx) =>
      t.invokeTeam(leadRef, cmd, args, `req-inflight-${idx}`),
    );
    expect(t.teamCalls()).toHaveLength(forbidden.length);
    t.bridge.unlink();

    const settled = await Promise.all(inFlight);
    for (let i = 0; i < settled.length; i += 1) {
      expect(settled[i]).toMatchObject({
        ok: false,
        status: "unknown",
        uncertain: true,
        requestId: `req-inflight-${i}`,
      });
    }
    expect(t.bridge.queuedTeamCallCount()).toBe(0);

    t.bridge.link(t.link, { syncRoundId: "r3" });
    t.bridge.markSynced("r3");
    expect(t.teamCalls()).toHaveLength(forbidden.length); // ZERO replays!
  });

  it("enforces bridge queue limits and timeout not_sent vs unknown semantics without leaking sensitive text", async () => {
    const t = setupBridge({
      teamCallTimeoutMs: 80,
      teamOfflineQueue: { maxTotal: 2, maxPerSession: 2, maxBytes: 4096 },
    });
    await t.startV2("r1");
    const workerRef: CliSessionRef = `claude:${CID(22)}`;
    const secretPayload = "SENSITIVE_SECRET_TOKEN_XYZ_987";

    // One in-flight ack_lost + one offline not_sent fill the queue (maxTotal = 2)
    const pAckLost = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: secretPayload }, "req-al-timeout");
    t.bridge.unlink();
    const pNotSent = t.invokeTeam(workerRef, "note", { body: secretPayload }, "req-ns-timeout");

    // 3rd call hits queueFull -> immediate confirmed notSent without evicting the first two
    const overflow = await t.invokeTeam(workerRef, "ask", { text: secretPayload }, "req-overflow");
    expect(overflow).toMatchObject({
      ok: false,
      requestId: "req-overflow",
      data: { notSent: true, queueFull: true },
    });
    expect(overflow.uncertain).toBeUndefined();
    expect(JSON.stringify(overflow)).not.toContain(secretPayload);

    // Wait for the 80ms timeout to expire both queued entries
    const [resAckLost, resNotSent] = await Promise.all([pAckLost, pNotSent]);
    expect(resAckLost).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-al-timeout" });
    expect(JSON.stringify(resAckLost)).not.toContain(secretPayload);

    expect(resNotSent).toMatchObject({ ok: false, requestId: "req-ns-timeout", data: { notSent: true, timedOut: true } });
    expect(resNotSent.uncertain).toBeUndefined();
    expect(resNotSent.status).toBeUndefined();
    expect(JSON.stringify(resNotSent)).not.toContain(secretPayload);
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
  });
});

describe("Approval and question relink across Claude hooks, Codex, ScreenPrompts, and AGY", () => {
  it("gates HookServer relink on markSynced in syncProtocol=2, dedupes offline hooks, handles offline closures, and survives consecutive disconnects", async () => {
    claudeWritesTranscript();
    const t = setupBridge({ pluginDir: PLUGIN, hookNode: process.execPath, hookSocketDir: root });
    await t.startV2("r1");

    const started = await t.callOp("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const term = hc.terminals.get((started.result as { terminal: string }).terminal)!;

    // 1. Prompt A opens BEFORE disconnect and is announced on r1.
    const promptA = connectHookPipe(term.env.NEXBOT_HOOK_PIPE!, {
      v: 1,
      token: term.env.NEXBOT_HOOK_TOKEN!,
      event: "permission",
      input: BASH_PROMPT,
    });
    await until(() => t.requests().length === 1);
    const cardA = t.requests()[0]!;

    // 2. Prompt B also opens BEFORE disconnect, then gets answered in terminal while offline -> must buffer `cli.request.resolved`.
    const promptB = connectHookPipe(term.env.NEXBOT_HOOK_PIPE!, {
      v: 1,
      token: term.env.NEXBOT_HOOK_TOKEN!,
      event: "permission",
      input: { ...BASH_PROMPT, tool_use_id: "toolu_offline_B", tool_input: { command: "git status" } },
    });
    await until(() => t.requests().length === 2);
    const cardB = t.requests()[1]!;

    t.bridge.unlink();

    // Terminal answers promptB while Core is down (PostToolUse).
    const postB = connectHookPipe(term.env.NEXBOT_HOOK_PIPE!, {
      v: 1,
      token: term.env.NEXBOT_HOOK_TOKEN!,
      event: "post",
      input: { tool_name: "Bash", tool_use_id: "toolu_offline_B", tool_input: { command: "git status" } },
    });
    await postB.reply;
    expect(await promptB.reply).toEqual({ v: 1, decision: "pass" });

    // Prompt C arrives while offline, AND a duplicate hook for the same tool_use_id arrives -> merged into ONE card!
    const promptC1 = connectHookPipe(term.env.NEXBOT_HOOK_PIPE!, {
      v: 1,
      token: term.env.NEXBOT_HOOK_TOKEN!,
      event: "permission",
      input: { ...BASH_PROMPT, tool_use_id: "toolu_offline_C", tool_input: { command: "npm run lint" } },
    });
    await until(() => t.bridge.pendingApprovalCount() === 2); // A, C
    const promptC2 = connectHookPipe(term.env.NEXBOT_HOOK_PIPE!, {
      v: 1,
      token: term.env.NEXBOT_HOOK_TOKEN!,
      event: "permission",
      input: { ...BASH_PROMPT, tool_use_id: "toolu_offline_C", tool_input: { command: "npm run lint" } },
    });
    await wait(25);
    expect(t.bridge.pendingApprovalCount()).toBe(2); // merged into ONE card

    // Prompt D arrives while offline AND is closed locally while still offline (never announced) -> ZERO phantom resolved!
    const promptD = connectHookPipe(term.env.NEXBOT_HOOK_PIPE!, {
      v: 1,
      token: term.env.NEXBOT_HOOK_TOKEN!,
      event: "permission",
      input: { ...BASH_PROMPT, tool_use_id: "toolu_offline_D", tool_input: { command: "echo ephemeral" } },
    });
    await until(() => t.bridge.pendingApprovalCount() === 3); // A, C (merged), D
    promptD.socket.destroy();
    await until(() => t.bridge.pendingApprovalCount() === 2); // A, C

    // Never auto-approved while offline
    let aSettled = false;
    let cSettled = false;
    void promptA.reply.then(() => { aSettled = true; });
    void promptC1.reply.then(() => { cSettled = true; });
    await wait(50);
    expect(aSettled).toBe(false);
    expect(cSettled).toBe(false);

    // Reconnect in syncProtocol=2 (`bound` pre-sync): NO requests or terminal closures emitted before markSynced!
    t.bridge.link(t.link, { syncRoundId: "r2" });
    await wait(40);
    expect(t.requests()).toHaveLength(2);
    expect(t.resolvedRequests()).toHaveLength(0);

    // Simulate a dying link whose json() returns false on the very first markSynced attempt -> unsent closure survives!
    const failingLink: BridgeLink = { json: () => false, binary: () => false };
    t.bridge.link(failingLink, { syncRoundId: "r2b" });
    t.bridge.markSynced("r2b");
    expect(t.resolvedRequests()).toHaveLength(0);

    // Next healthy reconnect + markSynced: flushes cardB closure ONCE, announces cardA + cardC ONCE (zero phantom for D!).
    t.bridge.link(t.link, { syncRoundId: "r3" });
    t.bridge.markSynced("r3");
    await until(() => t.requests().length === 4);

    expect(t.resolvedRequests()).toEqual([{ type: "cli.request.resolved", id: cardB.id, by: "terminal" }]);
    const relinked = t.requests().slice(2);
    expect(relinked.map((r) => r.summary).sort()).toEqual(["npm run lint", "npm test"]);
    const relinkedC = relinked.find((r) => r.summary === "npm run lint")!;

    // Answering the merged card resolves BOTH waiting hooks!
    expect(await t.callOp("answer", { id: relinkedC.id, decision: "allow" })).toMatchObject({ ok: true });
    expect(await promptC1.reply).toEqual({ v: 1, decision: "allow" });
    expect(await promptC2.reply).toEqual({ v: 1, decision: "allow" });
    expect(await t.callOp("answer", { id: cardA.id, decision: "deny", message: "skip" })).toMatchObject({ ok: true });
    expect(await promptA.reply).toEqual({ v: 1, decision: "deny", message: "skip" });
  });

  it("handles HookServer offline timeout fallback without emitting phantom resolved for unannounced prompts", async () => {
    const messages: DeviceCliMessage[] = [];
    let linked = false;
    let clock = 1_000_000;
    const ref: CliSessionRef = `claude:${CID(30)}`;
    const emit = (message: DeviceCliMessage) => (linked ? (messages.push(message), true) : false);
    const server = new HookServer({
      dir: dataDir,
      socketDir: root,
      emit,
      turns: new TurnTracker(emit),
      active: () => true,
      linked: () => linked,
      isLive: (r) => r === ref,
      ttlMs: 100,
      now: () => clock,
    });
    hookServers.push(server);
    await server.start();

    const conn = connectHookPipe(server.pipe, {
      v: 1,
      token: server.tokenFor(ref),
      event: "permission",
      input: BASH_PROMPT,
    });
    await until(() => server.pendingCount === 1);

    // Advance virtual clock past expiresAt and relink -> expires cleanly with terminal fallback (`pass`), zero phantom resolved!
    clock += 200;
    linked = true;
    server.relink();
    expect(await conn.reply).toEqual({ v: 1, decision: "pass" });
    expect(messages).toEqual([]);
  });

  it("hardens CodexQuestions and ScreenPrompts offline creation, phantom suppression, consecutive disconnect buffering, and scope clear", async () => {
    const ref: CliSessionRef = `codex:${XID(31)}`;
    const makeCall = (callId: string, title: string) =>
      JSON.stringify({
        timestamp: "2026-12-25T00:00:00Z",
        type: "response_item",
        payload: {
          type: "function_call",
          name: "request_user_input_async",
          arguments: JSON.stringify({ questions: [{ title, options: ["A", "B"] }] }),
          call_id: callId,
        },
      });
    const makeUser = (text: string) =>
      JSON.stringify({
        timestamp: "2026-12-25T00:01:00Z",
        type: "response_item",
        payload: { type: "message", role: "user", content: [{ type: "input_text", text }] },
      });

    // CodexQuestions
    const qEmitted: DeviceCliMessage[] = [];
    let qLinked = true;
    let qEmitOk = true;
    let lines = [makeCall("c_announced", "Question 1?")];
    const questions = new CodexQuestions({
      emit: (m) => (qLinked && qEmitOk ? (qEmitted.push(m), true) : false),
      linked: () => qLinked,
      now: () => 1_000_000,
      readTail: async () => lines,
    });
    await questions.check(ref, "rollout.jsonl");
    const idAnnounced = codexQuestionId(ref, "c_announced");
    expect(qEmitted.map((m) => m.type)).toEqual(["cli.request"]);

    // Drop link: c_announced closes + c_ephemeral appears and closes offline + c_survives stays open
    qLinked = false;
    lines = [makeCall("c_ephemeral", "Ephemeral?")];
    await questions.check(ref, "rollout.jsonl");
    lines = [makeUser("answered in terminal"), makeCall("c_survives", "Still open?")];
    await questions.check(ref, "rollout.jsonl");

    // Failed relink (emit returns false) retains unsent closure for c_announced
    qLinked = true;
    qEmitOk = false;
    questions.relink();
    expect(qEmitted).toHaveLength(1);

    // Healthy relink delivers ONLY c_announced closure (NO phantom for c_ephemeral) and c_survives card!
    qEmitOk = true;
    questions.relink();
    expect(qEmitted.slice(1)).toEqual([
      { type: "cli.request.resolved", id: idAnnounced, by: "terminal" },
      expect.objectContaining({ type: "cli.request", id: codexQuestionId(ref, "c_survives") }),
    ]);

    // ScreenPrompts: announced closure survives failed relink emit and clear() drops unsent
    const sEmitted: DeviceCliMessage[] = [];
    let sLinked = true;
    let sEmitOk = true;
    let screenText = [
      "• Running git status",
      "",
      "  Would you like to run the following command?",
      "",
      "  $ git status",
      "",
      "› 1. Yes, proceed (y)",
      "  2. No, and tell Codex what to do differently (esc)",
      "",
      "  Press enter to confirm or esc to cancel",
    ].join("\n");
    let nowMs = 1_000_000;
    const terminal: ScreenTerminal = {
      address: "t-screen-1",
      ref,
      engine: "codex",
      launchId: "launch-1",
      scopeKey: "scope-1",
      hcGeneration: 1,
    };
    const screens = new ScreenPrompts({
      terminals: () => [terminal],
      reported: () => false,
      maybeWaiting: async () => true,
      read: async () => screenText,
      press: async () => {},
      emit: (m) => (sLinked && sEmitOk ? (sEmitted.push(m), true) : false),
      linked: () => sLinked,
      graceMs: () => 0,
      now: () => nowMs,
    });
    await screens.scan();
    const screenReq = sEmitted[0] as Extract<DeviceCliMessage, { type: "cli.request" }>;
    expect(screenReq.type).toBe("cli.request");

    // Offline closure buffered across a failed relink
    sLinked = false;
    screenText = "idle prompt";
    nowMs += 1000;
    await screens.scan();
    sLinked = true;
    sEmitOk = false;
    screens.relink();
    expect(sEmitted).toHaveLength(1);
    sEmitOk = true;
    screens.relink();
    expect(sEmitted[1]).toEqual({ type: "cli.request.resolved", id: screenReq.id, by: "terminal" });

    // Offline closure cleared by clear() never leaks into a new scope
    sLinked = false;
    screenText = [
      "• Running ls",
      "",
      "  Would you like to run the following command?",
      "",
      "  $ ls",
      "",
      "› 1. Yes, proceed (y)",
      "  2. No, and tell Codex what to do differently (esc)",
      "",
      "  Press enter to confirm or esc to cancel",
    ].join("\n");
    await screens.scan();
    screens.clear();
    sLinked = true;
    screens.relink();
    expect(sEmitted).toHaveLength(2);
  });

  it("hardens CodexDaemons offline defer, timeout expiry on relink, gone closure, and scope-switch clear", async () => {
    const THREAD = XID(32);
    const HOME = "/fake/.codex";
    const received: Array<Record<string, unknown>> = [];
    const events = new EventEmitter();
    let lineListener: (line: string) => void = () => {};
    let closeListener: () => void = () => {};
    let closed = false;
    const peer: DaemonPeer = {
      send: (line) => {
        if (closed) return false;
        const msg = JSON.parse(line) as Record<string, unknown>;
        received.push(msg);
        queueMicrotask(() => {
          if (msg.method === "initialize") lineListener(JSON.stringify({ id: msg.id, result: { userAgent: "fake" } }));
          else if (msg.method === "thread/loaded/list") lineListener(JSON.stringify({ id: msg.id, result: { data: [THREAD], nextCursor: null } }));
          else if (msg.method === "thread/resume") lineListener(JSON.stringify({ id: msg.id, result: { thread: { id: THREAD } } }));
          else events.emit(String(msg.method), msg);
        });
        return true;
      },
      close: () => {
        if (closed) return;
        closed = true;
        closeListener();
      },
      onLine: (fn) => { lineListener = fn; },
      onClose: (fn) => { closeListener = fn; },
    };

    const emitted: DeviceCliMessage[] = [];
    let linked = false;
    let nowMs = 1_000_000;
    const daemons = new CodexDaemons({
      connect: async () => peer,
      detect: async () => true,
      emit: (m) => (linked ? (emitted.push(m), true) : false),
      linked: () => linked,
      now: () => nowMs,
      ttlMs: 5_000,
      retryMs: 60_000,
      listEveryMs: 0,
      rpcTimeoutMs: 400,
    });
    daemonsList.push(daemons);
    await daemons.refresh(HOME);

    // 1. Request arrives while unlinked -> deferred (not emitted, not auto-approved).
    lineListener(JSON.stringify({
      id: "srv-offline-1",
      method: "item/commandExecution/requestApproval",
      params: { threadId: THREAD, turnId: "t1", itemId: "i1", command: "npm test" },
    }));
    expect(daemons.openCount).toBe(1);
    expect(emitted).toHaveLength(0);

    // 2. Relink announces the open request once.
    linked = true;
    daemons.relink();
    expect(emitted).toHaveLength(1);
    const card1 = emitted[0] as Extract<DeviceCliMessage, { type: "cli.request" }>;
    expect(card1).toMatchObject({ type: "cli.request", summary: "npm test" });

    // 3. Disconnect + server resolves in terminal -> buffered and flushed on next relink.
    linked = false;
    lineListener(JSON.stringify({ method: "serverRequest/resolved", params: { threadId: THREAD, requestId: "srv-offline-1" } }));
    expect(daemons.openCount).toBe(0);
    expect(emitted).toHaveLength(1);
    linked = true;
    daemons.relink();
    expect(emitted[1]).toEqual({ type: "cli.request.resolved", id: card1.id, by: "terminal" });

    // 4. Request created while offline and expired before relink -> times out cleanly without phantom emit.
    linked = false;
    lineListener(JSON.stringify({
      id: "srv-expire-2",
      method: "item/commandExecution/requestApproval",
      params: { threadId: THREAD, turnId: "t2", itemId: "i2", command: "sleep 1" },
    }));
    nowMs += 6_000;
    linked = true;
    daemons.relink();
    expect(daemons.openCount).toBe(0);
    expect(emitted).toHaveLength(2);

    // 5. resolveAllAsGoneIds() closes open request as gone; clearRequests() drops open + unsent on scope switch.
    lineListener(JSON.stringify({
      id: "srv-gone-3",
      method: "item/commandExecution/requestApproval",
      params: { threadId: THREAD, turnId: "t3", itemId: "i3", command: "git diff" },
    }));
    expect(daemons.openCount).toBe(1);
    const goneIds = daemons.resolveAllAsGoneIds();
    expect(goneIds).toHaveLength(1);
    expect(daemons.openCount).toBe(0);
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: goneIds[0], by: "gone" });

    linked = false;
    lineListener(JSON.stringify({
      id: "srv-scope-4",
      method: "item/commandExecution/requestApproval",
      params: { threadId: THREAD, turnId: "t4", itemId: "i4", command: "echo hi" },
    }));
    daemons.clearRequests();
    linked = true;
    daemons.relink();
    expect(daemons.openCount).toBe(0);
    expect(emitted.filter((m) => m.type === "cli.request" && m.summary === "echo hi")).toHaveLength(0);
  });

  it("hardens AgyRuntime offline defer, relink, resolveAllAsGoneIds (cancels ACP, never auto-approves), and scope clear", async () => {
    const agyDir = path.join(root, "agy-home");
    mkdirSync(agyDir, { recursive: true });
    const fixture = path.join(root, "fake-agy.mjs");
    copyFileSync(fileURLToPath(new URL("./testdata/agy-acp-fixture.mjs", import.meta.url)), fixture);
    chmodSync(fixture, 0o755);
    const executable = process.platform === "win32" ? path.join(root, "agy.cmd") : fixture;
    if (process.platform === "win32") writeFileSync(executable, '@node "%~dp0fake-agy.mjs" %*\r\n');

    const emitted: DeviceCliMessage[] = [];
    let linked = false;
    let endedCount = 0;
    const agy = new AgyRuntime({
      dir: agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: agyDir },
      executable: async () => executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: (m) => (linked ? (emitted.push(m), true) : false),
      linked: () => linked,
      ended: () => { endedCount += 1; },
      writers: async () => ({ sessions: new Set(), unknown: false }),
    });
    agyRuntimes.push(agy);
    agy.enable(); // The fake ACP executable replaces the driver's CLI probe.

    const nativeId = await agy.start(workDir, { permissions: "edits" });
    await agy.send(nativeId, "request approval");
    await until(() => agy.pendingRequestCount === 1);

    // Offline: NOT emitted yet and NOT auto-approved!
    expect(emitted).toHaveLength(0);
    const transcript = path.join(agyDir, "brain", nativeId, ".system_generated", "logs", "transcript_full.jsonl");
    expect(readFileSync(transcript, "utf8")).not.toContain("approved fixture");

    // Relink announces the card once.
    linked = true;
    agy.relink();
    expect(emitted).toHaveLength(1);
    const card = emitted[0] as Extract<DeviceCliMessage, { type: "cli.request" }>;
    expect(card).toMatchObject({ type: "cli.request", kind: "permission", summary: "Read fixture.txt" });

    // resolveAllAsGoneIds cancels ACP request (never auto-approves!) and emits `by: "gone"`.
    const gone = agy.resolveAllAsGoneIds();
    expect(gone).toEqual([card.id]);
    expect(agy.pendingRequestCount).toBe(0);
    expect(emitted[1]).toEqual({ type: "cli.request.resolved", id: card.id, by: "gone" });
    await until(() => endedCount === 1 && readFileSync(transcript, "utf8").includes("denied fixture"));
    expect(readFileSync(transcript, "utf8")).not.toContain("approved fixture");

    // Scope-switch clear cancels any new offline request without emitting to the next scope.
    linked = false;
    await agy.send(nativeId, "request approval");
    await until(() => agy.pendingRequestCount === 1);
    agy.clearRequestsForScopeSwitch();
    expect(agy.pendingRequestCount).toBe(0);
    linked = true;
    agy.relink();
    expect(emitted).toHaveLength(2);
  });
});

describe("Isolation, cancellation, logout/unbind, stop, and draining", () => {
  it("cancels and isolates queued calls and approvals on account/device switch (setScope) with zero cross-account delivery", async () => {
    claudeWritesTranscript();
    const t = setupBridge({ pluginDir: PLUGIN, hookNode: process.execPath, hookSocketDir: root });
    await t.startV2("r-scope-a", "ws-account-A");

    const started = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run-a", workerName: "claude-1", role: "worker" } });
    expect(started.ok).toBe(true);
    const workerA = (started.result as { ref: CliSessionRef }).ref;

    // 1 ack_lost + 1 not_sent in Scope A
    const pAckLost = t.invokeTeam(workerA, "report", { outcome: "succeeded", brief: "scope A ack lost" }, "req-a-al");
    t.bridge.unlink();
    const pNotSent = t.invokeTeam(workerA, "note", { body: "scope A not sent" }, "req-a-ns");
    expect(t.bridge.queuedTeamCallCount()).toBe(2);

    // Switch account/workspace to Scope B -> Scope A queued calls immediately settle with exact semantics!
    t.bridge.setScope("https://core.test", "ws-account-B", { deviceId: "dev-2" });
    const [resAl, resNs] = await Promise.all([pAckLost, pNotSent]);
    expect(resAl).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-a-al" });
    expect(resNs).toMatchObject({ ok: false, requestId: "req-a-ns", data: { notSent: true } });
    expect(resNs.uncertain).toBeUndefined();
    expect(t.bridge.queuedTeamCallCount()).toBe(0);

    // Scope B links & syncs -> ZERO Scope A team calls are replayed onto Scope B!
    const countBeforeB = t.teamCalls().length;
    t.bridge.link(t.link, { syncRoundId: "r-scope-b" });
    t.bridge.markSynced("r-scope-b");
    await wait(30);
    expect(t.teamCalls()).toHaveLength(countBeforeB);
  });

  it("cancels only the stopped session's queued calls on terminal exit while keeping other live sessions queued", async () => {
    claudeWritesTranscript();
    const t = setupBridge();
    await t.startV2("r1");

    const s1 = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run-1", workerName: "claude-1", role: "worker" } });
    const s2 = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run-1", workerName: "claude-2", role: "worker" } });
    expect(s1.ok && s2.ok).toBe(true);
    const ref1 = (s1.result as { ref: CliSessionRef; terminal: string }).ref;
    const addr1 = (s1.result as { terminal: string }).terminal;
    const ref2 = (s2.result as { ref: CliSessionRef }).ref;

    // Mark live terminals as observed so applyTerminals immediately finalizes exit without REGISTER_GRACE_MS.
    await (t.bridge as unknown as BridgeWithTeamCall).refreshTerminals();

    t.bridge.unlink();
    const p1 = t.invokeTeam(ref1, "report", { outcome: "succeeded", brief: "worker 1" }, "req-w1");
    const p2 = t.invokeTeam(ref2, "report", { outcome: "succeeded", brief: "worker 2" }, "req-w2");
    expect(t.bridge.queuedTeamCallCount()).toBe(2);

    // Worker 1's terminal exits while offline; Worker 2 stays alive.
    hc.exit(addr1, 0);
    const res1 = await p1;
    expect(res1).toMatchObject({ ok: false, requestId: "req-w1", data: { notSent: true } });
    expect(res1.uncertain).toBeUndefined();
    expect(t.bridge.queuedTeamCallCount()).toBe(1);

    // Reconnect -> Worker 2's report still replays and confirms!
    t.bridge.link(t.link, { syncRoundId: "r2" });
    t.bridge.markSynced("r2");
    expect(t.teamCalls()).toHaveLength(1);
    expect(t.teamCalls()[0]).toMatchObject({ ref: ref2, requestId: "req-w2" });
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[0]!.callId, requestId: "req-w2", ok: true, text: "worker 2 ok" });
    expect(await p2).toMatchObject({ ok: true, text: "worker 2 ok", requestId: "req-w2" });
  });

  it("cancels queued and in-flight calls on stopAllOwned and detach while preserving not_sent vs unknown", async () => {
    const t = setupBridge();
    await t.startV2("r1");
    const workerRef: CliSessionRef = `claude:${CID(41)}`;

    // 1. stopAllOwned cancels both ack_lost (unknown) and not_sent (notSent)
    const pAl = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "stop al" }, "req-stop-al");
    t.bridge.unlink();
    const pNs = t.invokeTeam(workerRef, "note", { body: "stop ns" }, "req-stop-ns");
    await t.bridge.stopAllOwned();

    const [rAl, rNs] = await Promise.all([pAl, pNs]);
    expect(rAl).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-stop-al" });
    expect(rNs).toMatchObject({ ok: false, requestId: "req-stop-ns", data: { notSent: true } });
    expect(rNs.uncertain).toBeUndefined();
    expect(t.bridge.queuedTeamCallCount()).toBe(0);

    // 2. detach cancels queued calls on a fresh bridge
    const t2 = setupBridge();
    await t2.startV2("r1", "ws-detach");
    const pDetachAl = t2.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "detach al" }, "req-det-al");
    t2.bridge.unlink();
    const pDetachNs = t2.invokeTeam(workerRef, "ask", { text: "detach ns" }, "req-det-ns");
    await t2.bridge.detach();

    const [dAl, dNs] = await Promise.all([pDetachAl, pDetachNs]);
    expect(dAl).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-det-al" });
    expect(dNs).toMatchObject({ ok: false, requestId: "req-det-ns", data: { notSent: true } });
    expect(dNs.uncertain).toBeUndefined();
  });

  it("preserves Stage 3 draining ownership across Core restart and rejects idle/stopped sessions without expanding privileges", async () => {
    let acceptingNewWork = false;
    let continuingActiveTurn = true;
    const t = setupBridge({
      canAcceptNewWork: () => acceptingNewWork,
      canContinueActiveTurn: () => continuingActiveTurn,
    });
    await t.startV2("r1");

    const activeWorker: CliSessionRef = `codex:${XID(51)}`;
    const idleSession: CliSessionRef = `claude:${CID(52)}`;
    t.bridge.handle({
      type: "cli.team.config",
      config: {
        dispatchMode: "prompt",
        allowNexInAsk: true,
        activeWorkerRefs: [activeWorker],
        activeTeamRuns: ["run-drain-1"],
      },
    });

    // Core disconnects during draining:
    // - idleSession is STILL rejected immediately with retryable draining error (never staged!)
    // - activeWorker's safe `report` stages and counts toward handoffActiveSessionCount()
    t.bridge.unlink();
    const rejectedIdle = await t.invokeTeam(idleSession, "report", { outcome: "succeeded", brief: "idle" }, "req-drain-idle");
    expect(rejectedIdle).toMatchObject({ ok: false, requestId: "req-drain-idle", data: { retryable: true } });
    expect(t.bridge.queuedTeamCallCount()).toBe(0);

    const pActive = t.invokeTeam(activeWorker, "report", { outcome: "succeeded", brief: "active finish" }, "req-drain-active");
    expect(t.bridge.queuedTeamCallCount()).toBe(1);
    expect(t.bridge.handoffActiveSessionCount()).toBeGreaterThanOrEqual(1);

    // Core reconnects & syncs while still draining -> activeWorker's staged report flushes and confirms!
    t.bridge.link(t.link, { syncRoundId: "r2" });
    t.bridge.markSynced("r2");
    expect(t.teamCalls()).toHaveLength(1);
    expect(t.teamCalls()[0]).toMatchObject({ ref: activeWorker, requestId: "req-drain-active" });
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[0]!.callId, requestId: "req-drain-active", ok: true, text: "drain ok" });
    expect(await pActive).toMatchObject({ ok: true, text: "drain ok", requestId: "req-drain-active" });

    // Transitioning from draining to full stop (`canContinueActiveTurn = false`) cancels staged calls on reconnect!
    t.bridge.unlink();
    const pStopDrain = t.invokeTeam(activeWorker, "note", { body: "before stop" }, "req-drain-stop");
    expect(t.bridge.queuedTeamCallCount()).toBe(1);
    continuingActiveTurn = false;
    acceptingNewWork = false;
    t.bridge.link(t.link, { syncRoundId: "r3" });
    t.bridge.markSynced("r3");
    const stopRes = await pStopDrain;
    expect(stopRes).toMatchObject({ ok: false, requestId: "req-drain-stop", data: { notSent: true } });
    expect(stopRes.uncertain).toBeUndefined();
    expect(t.teamCalls()).toHaveLength(1);
  });
});

describe("Follow-up hardening: ack_lost retryable invariants, transient discovery stopped, setScope link isolation, and backoff FIFO", () => {
  it("preserves ack_lost across Core retryable responses through downgrade, timeout, exhaustion, and missing-requestId replies", async () => {
    const workerRef: CliSessionRef = `claude:${CID(61)}`;

    // 1. ack_lost -> Core returns retryable: true -> unlink -> downgrade to legacy v1 Core -> explicit unknown (NEVER notSent, ZERO replay!)
    const t1 = setupBridge({ teamCallTimeoutMs: 10_000 });
    await t1.startV2("r1");
    const pDowngrade = t1.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "al retry downgrade" }, "req-al-retry-down");
    expect(t1.teamCalls()).toHaveLength(1);
    t1.bridge.unlink();
    t1.bridge.link(t1.link, { syncRoundId: "r2" });
    t1.bridge.markSynced("r2");
    expect(t1.teamCalls()).toHaveLength(2);
    t1.bridge.handle({
      type: "cli.team.result",
      callId: t1.teamCalls()[1]!.callId,
      requestId: "req-al-retry-down",
      ok: false,
      error: "协作调度器未就绪",
      data: { retryable: true },
    });
    expect(t1.bridge.queuedTeamCallCount()).toBe(1);

    t1.bridge.unlink();
    const sessionsBeforeV1 = t1.messages.filter((m) => m.type === "cli.sessions").length;
    t1.bridge.link(t1.link); // legacy v1 Core without receipts
    await until(() => t1.messages.filter((m) => m.type === "cli.sessions").length > sessionsBeforeV1);
    const downRes = await pDowngrade;
    expect(downRes).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-al-retry-down" });
    expect(downRes.data?.notSent).toBeUndefined();
    expect(downRes.data?.retryable).toBeUndefined();
    expect(t1.teamCalls()).toHaveLength(2); // ZERO replay on v1!

    // 2. ack_lost -> Core returns retryable: true -> timeout while queued/offline -> explicit unknown (NEVER notSent!)
    const t2 = setupBridge({ teamCallTimeoutMs: 800 });
    await t2.startV2("r1", "ws-al-timeout");
    const pTimeout = t2.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "al retry timeout" }, "req-al-retry-to");
    t2.bridge.unlink();
    t2.bridge.link(t2.link, { syncRoundId: "r2" });
    t2.bridge.markSynced("r2");
    t2.bridge.handle({
      type: "cli.team.result",
      callId: t2.teamCalls()[1]!.callId,
      requestId: "req-al-retry-to",
      ok: false,
      error: "协作调度器未就绪",
      data: { retryable: true },
    });
    t2.bridge.unlink();
    const timeoutRes = await pTimeout;
    expect(timeoutRes).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-al-retry-to" });
    expect(timeoutRes.data?.notSent).toBeUndefined();
    expect(timeoutRes.data?.retryable).toBeUndefined();

    // 3. ack_lost -> retryable budget exhausted (3 retryable replies) -> explicit unknown (NEVER leaks retryable: true!)
    const t3 = setupBridge({ teamCallTimeoutMs: 10_000 });
    await t3.startV2("r1", "ws-al-exhaust");
    const pExhaust = t3.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "al exhaust" }, "req-al-exhaust");
    t3.bridge.unlink();
    t3.bridge.link(t3.link, { syncRoundId: "r2" });
    t3.bridge.markSynced("r2");
    for (let attempt = 1; attempt <= 3; attempt += 1) {
      await until(() => t3.teamCalls().length === attempt + 1, 2500);
      t3.bridge.handle({
        type: "cli.team.result",
        callId: t3.teamCalls()[attempt]!.callId,
        requestId: "req-al-exhaust",
        ok: false,
        error: `scheduler busy ${attempt}`,
        data: { retryable: true },
      });
    }
    const exhaustRes = await pExhaust;
    expect(exhaustRes).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-al-exhaust" });
    expect(exhaustRes.data?.retryable).toBeUndefined();
    expect(exhaustRes.data?.notSent).toBeUndefined();

    // 4. ack_lost -> reply matches callId on current link WITHOUT requestId -> NEVER confirmed ok: true, settles as unknown!
    const t4 = setupBridge({ teamCallTimeoutMs: 10_000 });
    await t4.startV2("r1", "ws-al-noreqid");
    const pNoReqId = t4.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "al missing reqId" }, "req-al-missing-id");
    t4.bridge.unlink();
    t4.bridge.link(t4.link, { syncRoundId: "r2" });
    t4.bridge.markSynced("r2");
    expect(t4.teamCalls()).toHaveLength(2);
    // Anomalous/legacy reply echoes callId with ok: true but omits requestId
    t4.bridge.handle({
      type: "cli.team.result",
      callId: t4.teamCalls()[1]!.callId,
      ok: true,
      text: "should not be trusted without requestId",
    });
    const noReqIdRes = await pNoReqId;
    expect(noReqIdRes).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-al-missing-id" });
  });

  it("keeps locally verified live managed sessions across transient discovery stopped cache while rejecting changed launchId", async () => {
    claudeWritesTranscript();
    const t = setupBridge();
    await t.startV2("r1");

    const started = await t.callOp("start", { engine: "claude", cwd: workDir, team: { runId: "run-live", workerName: "claude-1", role: "worker" } });
    expect(started.ok).toBe(true);
    const workerRef = (started.result as { ref: CliSessionRef; terminal: string }).ref;
    const termAddr = (started.result as { terminal: string }).terminal;

    t.bridge.unlink();
    const pLive = t.invokeTeam(workerRef, "report", { outcome: "succeeded", brief: "survive transient stopped" }, "req-live-transient");
    expect(t.bridge.queuedTeamCallCount()).toBe(1);

    // Simulate discovery cache transiently reporting `stopped` during restart while local terminal is still verified live.
    const internal = t.bridge as unknown as {
      discovery: { get(ref: string): Record<string, unknown> | undefined };
      terminals: Map<string, { launchId: string | null }>;
    };
    const origGet = internal.discovery.get.bind(internal.discovery);
    internal.discovery.get = (ref: string) => {
      const row = origGet(ref);
      return ref === workerRef && row ? { ...row, state: "stopped" } : row;
    };

    t.bridge.link(t.link, { syncRoundId: "r2" });
    t.bridge.markSynced("r2");
    expect(t.teamCalls()).toHaveLength(1);
    expect(t.teamCalls()[0]).toMatchObject({ ref: workerRef, requestId: "req-live-transient" });
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[0]!.callId, requestId: "req-live-transient", ok: true, text: "confirmed" });
    expect(await pLive).toMatchObject({ ok: true, text: "confirmed", requestId: "req-live-transient" });

    // Restore discovery, then verify a replaced terminal launchId cancels queued call instead of sending under new launch identity.
    internal.discovery.get = origGet;
    t.bridge.unlink();
    const pReplaced = t.invokeTeam(workerRef, "note", { body: "old launch note" }, "req-replaced-launch");
    expect(t.bridge.queuedTeamCallCount()).toBe(1);
    internal.terminals.get(termAddr)!.launchId = "replaced-launch-id";

    t.bridge.link(t.link, { syncRoundId: "r3" });
    t.bridge.markSynced("r3");
    const replacedRes = await pReplaced;
    expect(replacedRes).toMatchObject({ ok: false, requestId: "req-replaced-launch", data: { notSent: true } });
    expect(replacedRes.uncertain).toBeUndefined();
    expect(t.teamCalls()).toHaveLength(1);
  });

  it("clears stale link_ and syncedForRound in setScope even without prior unlink so Scope B cannot send onto Scope A's link", async () => {
    const messagesA: DeviceCliMessage[] = [];
    const messagesB: DeviceCliMessage[] = [];
    const linkA: BridgeLink = { json: (m) => (messagesA.push(m), true), binary: () => true };
    const linkB: BridgeLink = { json: (m) => (messagesB.push(m), true), binary: () => true };

    const t = setupBridge();
    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-direct-A", { deviceId: "dev-A" });
    t.bridge.link(linkA, { syncRoundId: "r-a" });
    await until(() => messagesA.some((m) => m.type === "cli.sessions"));
    t.bridge.markSynced("r-a");

    const refA: CliSessionRef = `claude:${CID(71)}`;
    const refB: CliSessionRef = `claude:${CID(72)}`;

    // Switch directly to Scope B WITHOUT calling unlink() first!
    const countABefore = messagesA.length;
    t.bridge.setScope("https://core.test", "ws-direct-B", { deviceId: "dev-B" });

    // Non-stageable call in Scope B before link(linkB) MUST NOT go onto linkA!
    const startRes = await t.invokeTeam(refB, "start", { agent: "codex", title: "t", body: "b" }, "req-b-start-unlinked");
    expect(startRes).toMatchObject({ ok: false, requestId: "req-b-start-unlinked", data: { notSent: true } });
    expect(messagesA).toHaveLength(countABefore);

    // Stageable call in Scope B before link(linkB) stays queued (ZERO frames on linkA) and flushes ONLY to linkB after markSynced!
    const reportB = t.invokeTeam(refB, "report", { outcome: "succeeded", brief: "scope B report" }, "req-b-report");
    await wait(25);
    expect(messagesA).toHaveLength(countABefore);
    expect(t.bridge.queuedTeamCallCount()).toBe(1);

    // Scope A ref cannot sneak onto linkA either
    const staleA = await t.invokeTeam(refA, "approve", { worker: "codex-1" }, "req-a-approve");
    expect(staleA).toMatchObject({ ok: false, requestId: "req-a-approve", data: { notSent: true } });
    expect(messagesA).toHaveLength(countABefore);

    t.bridge.link(linkB, { syncRoundId: "r-b" });
    t.bridge.markSynced("r-b");
    const callsB = messagesB.filter((m): m is Extract<DeviceCliMessage, { type: "cli.team.call" }> => m.type === "cli.team.call");
    expect(callsB).toHaveLength(1);
    expect(callsB[0]).toMatchObject({ ref: refB, requestId: "req-b-report" });
    expect(messagesA).toHaveLength(countABefore);

    t.bridge.handle({ type: "cli.team.result", callId: callsB[0]!.callId, requestId: "req-b-report", ok: true, text: "scope B ok" });
    expect(await reportB).toMatchObject({ ok: true, text: "scope B ok", requestId: "req-b-report" });
  });

  it("enforces per-entry retry backoff and per-session FIFO without blocking other sessions or skipping backoff on unrelated triggers", async () => {
    const t = setupBridge({ teamCallTimeoutMs: 10_000 });
    await t.startV2("r1");
    const sessionA: CliSessionRef = `claude:${CID(81)}`;
    const sessionB: CliSessionRef = `codex:${XID(82)}`;

    t.bridge.unlink();
    const pA1 = t.invokeTeam(sessionA, "report", { outcome: "succeeded", brief: "a1" }, "req-bo-a1");
    const pA2 = t.invokeTeam(sessionA, "note", { body: "a2" }, "req-bo-a2");
    const pB1 = t.invokeTeam(sessionB, "report", { outcome: "succeeded", brief: "b1" }, "req-bo-b1");
    const pB2 = t.invokeTeam(sessionB, "note", { body: "b2" }, "req-bo-b2");

    t.bridge.link(t.link, { syncRoundId: "r2" });
    t.bridge.markSynced("r2");
    expect(t.teamCalls()).toHaveLength(2);
    const firstA1 = t.teamCalls().find((c) => c.requestId === "req-bo-a1")!;
    const firstB1 = t.teamCalls().find((c) => c.requestId === "req-bo-b1")!;

    // Session A's head item gets retryable: true -> backs off for 300ms.
    t.bridge.handle({
      type: "cli.team.result",
      callId: firstA1.callId,
      requestId: "req-bo-a1",
      ok: false,
      error: "scheduler warming",
      data: { retryable: true },
    });

    // Unrelated triggers fire IMMEDIATELY during A's backoff window:
    // 1) Session B's b1 finishes -> b2 MUST flush immediately without being blocked by A!
    // 2) cli.team.config arrives -> triggers flushQueuedTeamCalls()
    // 3) New request a3 arrives on Session A and b3 on Session B
    t.bridge.handle({ type: "cli.team.result", callId: firstB1.callId, requestId: "req-bo-b1", ok: true, text: "b1 ok" });
    expect(await pB1).toMatchObject({ ok: true, text: "b1 ok" });
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });
    const pA3 = t.invokeTeam(sessionA, "reply", { to: "lead", body: "a3" }, "req-bo-a3");
    const pB3 = t.invokeTeam(sessionB, "reply", { to: "lead", body: "b3" }, "req-bo-b3");

    // b2 flushed immediately; A's a1 did NOT skip backoff and a2/a3 did NOT overtake a1!
    expect(t.teamCalls().filter((c) => c.requestId === "req-bo-b2")).toHaveLength(1);
    const callB2 = t.teamCalls().find((c) => c.requestId === "req-bo-b2")!;
    t.bridge.handle({ type: "cli.team.result", callId: callB2.callId, requestId: "req-bo-b2", ok: true, text: "b2 ok" });
    expect(await pB2).toMatchObject({ ok: true, text: "b2 ok" });
    expect(t.teamCalls().filter((c) => c.requestId === "req-bo-b3")).toHaveLength(1);
    const callB3 = t.teamCalls().find((c) => c.requestId === "req-bo-b3")!;
    t.bridge.handle({ type: "cli.team.result", callId: callB3.callId, requestId: "req-bo-b3", ok: true, text: "b3 ok" });
    expect(await pB3).toMatchObject({ ok: true, text: "b3 ok" });

    // Even after 80ms (still well before 300ms backoff), A1 has NOT retried prematurely and A2/A3 have NOT sent!
    await wait(80);
    expect(t.teamCalls().filter((c) => c.requestId === "req-bo-a1")).toHaveLength(1);
    expect(t.teamCalls().filter((c) => c.requestId === "req-bo-a2")).toHaveLength(0);
    expect(t.teamCalls().filter((c) => c.requestId === "req-bo-a3")).toHaveLength(0);

    // Once the 300ms backoff elapses, A1 retries first, then A2, then A3 in strict FIFO order!
    await until(() => t.teamCalls().filter((c) => c.requestId === "req-bo-a1").length === 2, 1500);
    expect(t.teamCalls().filter((c) => c.requestId === "req-bo-a2")).toHaveLength(0);
    const retryA1 = t.teamCalls().filter((c) => c.requestId === "req-bo-a1")[1]!;
    t.bridge.handle({ type: "cli.team.result", callId: retryA1.callId, requestId: "req-bo-a1", ok: true, text: "a1 ok" });
    expect(await pA1).toMatchObject({ ok: true, text: "a1 ok" });

    const callA2 = t.teamCalls().find((c) => c.requestId === "req-bo-a2")!;
    expect(callA2).toBeDefined();
    t.bridge.handle({ type: "cli.team.result", callId: callA2.callId, requestId: "req-bo-a2", ok: true, text: "a2 ok" });
    expect(await pA2).toMatchObject({ ok: true, text: "a2 ok" });

    const callA3 = t.teamCalls().find((c) => c.requestId === "req-bo-a3")!;
    expect(callA3).toBeDefined();
    t.bridge.handle({ type: "cli.team.result", callId: callA3.callId, requestId: "req-bo-a3", ok: true, text: "a3 ok" });
    expect(await pA3).toMatchObject({ ok: true, text: "a3 ok" });
    expect(t.bridge.queuedTeamCallCount()).toBe(0);
  });

  it("preserves default 65s timeout for non-team CLI/MCP commands while giving stageable team calls 70s headroom", () => {
    expect(NEX_CLI_SOURCE).toContain("const TIMEOUT_MS = 65_000;");
    expect(NEX_CLI_SOURCE).toContain("const TEAM_STAGEABLE_TIMEOUT_MS = 70_000;");
    expect(NEX_MCP_SOURCE).toContain("const TIMEOUT_MS = 65_000;");
    expect(NEX_MCP_SOURCE).toContain("const TEAM_STAGEABLE_TIMEOUT_MS = 70_000;");
  });
});

describe("syncProtocol=2 handshake/config readiness for native sessions and --device calls (P1 fix)", () => {
  function setupNativeV2(extra: Partial<CliAgentBridgeOptions> = {}) {
    const resolvedWorkDir = realpathSync(workDir);
    const nativeSessionId = CID(91);
    mkdirSync(path.join(claudeDir, "sessions"), { recursive: true });
    writeFileSync(
      path.join(claudeDir, "sessions", "4201.json"),
      JSON.stringify({
        pid: 4201,
        sessionId: nativeSessionId,
        cwd: resolvedWorkDir,
        entrypoint: "cli",
        status: "idle",
        procStart: LSTART,
        updatedAt: Date.now(),
      }),
    );
    claudeTranscript(nativeSessionId, "native lead session", 0, resolvedWorkDir);
    const procTable = new Map<number, ProcessTableEntry>([
      [4201, { pid: 4201, ppid: 1, createTime: LSTART, name: "claude" }],
      [4202, { pid: 4202, ppid: 4201, createTime: LSTART, name: "node" }],
    ]);
    const t = setupBridge({
      nativeNex: true,
      pluginDir: PLUGIN,
      hookNode: process.execPath,
      hookSocketDir: root,
      nativeProcessTable: async () => new Map(procTable),
      ...extra,
    });
    const endpoint = path.join(dataDir, "cli-agents-bin", "native.json");
    const readCreds = () => JSON.parse(readFileSync(endpoint, "utf8")) as { token: string; pipe: string; httpUrl: string | null };
    const cliCaller = { source: "cli", pid: 4202, ppid: 4201, cwd: resolvedWorkDir };
    const hookCaller = { source: "claude-hook", pid: 4202, ppid: 4201, cwd: resolvedWorkDir, hints: { claudeSessionId: nativeSessionId } };
    const sendNative = (
      creds: { token: string; pipe: string },
      command: string,
      args: Record<string, unknown>,
      requestId: string,
      caller: Record<string, unknown> = cliCaller,
    ) => connectHookPipe(creds.pipe, { v: 1, kind: "team", token: creds.token, requestId, command, args, caller });
    return { t, endpoint, readCreds, cliCaller, hookCaller, sendNative, nativeRef: `claude:${nativeSessionId}` as CliSessionRef };
  }

  it("returns temporary syncing notSent (retryable only for reads/hooks, never for writes) during v2 bound -> synced -> cli.team.config", async () => {
    const { t, endpoint, readCreds, hookCaller, sendNative, nativeRef } = setupNativeV2();
    const managedRef: CliSessionRef = `claude:${CID(92)}`;

    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-v2-handshake", { deviceId: "dev-1" });
    t.bridge.link(t.link, { syncRoundId: "r-v2-1" });
    await until(() => existsSync(endpoint));
    await until(() => t.bridge.sessions().some((s) => s.nativeId === CID(91)));
    const creds = readCreds();

    // Phase 1: `bound` BEFORE `markSynced` and BEFORE `cli.team.config`
    const preSyncPull = await sendNative(creds, "pull", {}, "req-pre-pull", hookCaller).reply;
    expect(preSyncPull).toMatchObject({ ok: false, requestId: "req-pre-pull", data: { notSent: true, retryable: true } });
    expect(String(preSyncPull?.error)).not.toContain("升级 Core");

    const preSyncDevices = await sendNative(creds, "devices", {}, "req-pre-dev").reply;
    expect(preSyncDevices).toMatchObject({ ok: false, requestId: "req-pre-dev", data: { notSent: true, retryable: true } });
    expect(String(preSyncDevices?.error)).not.toContain("升级 Core");

    // Mutating writes (`start`/`approve`) during pre-sync MUST NOT get retryable: true (never auto-replayed!)
    const preSyncStart = await sendNative(creds, "start", { agent: "codex", title: "t", body: "b" }, "req-pre-start").reply;
    expect(preSyncStart).toMatchObject({ ok: false, requestId: "req-pre-start", data: { notSent: true } });
    expect((preSyncStart?.data as Record<string, unknown> | undefined)?.retryable).toBeUndefined();
    expect(String(preSyncStart?.error)).not.toContain("升级 Core");

    const preSyncApprove = await sendNative(creds, "approve", { worker: "codex-1" }, "req-pre-approve").reply;
    expect(preSyncApprove).toMatchObject({ ok: false, requestId: "req-pre-approve", data: { notSent: true } });
    expect((preSyncApprove?.data as Record<string, unknown> | undefined)?.retryable).toBeUndefined();

    // Managed `--device` read vs write during pre-sync
    const preDeviceAgents = await t.invokeTeam(managedRef, "agents", { device: "Mac Air" }, "req-pre-dev-agents");
    expect(preDeviceAgents).toMatchObject({ ok: false, requestId: "req-pre-dev-agents", data: { notSent: true, retryable: true } });
    expect(preDeviceAgents.error).not.toContain("Core 版本过旧");

    const preDeviceStart = await t.invokeTeam(managedRef, "start", { device: "Mac Air", agent: "codex", cwd: "/repo", title: "t", body: "b" }, "req-pre-dev-start");
    expect(preDeviceStart).toMatchObject({ ok: false, requestId: "req-pre-dev-start", data: { notSent: true } });
    expect(preDeviceStart.data?.retryable).toBeUndefined();
    expect(preDeviceStart.error).not.toContain("Core 版本过旧");

    // Phase 2: `markSynced` fired, BEFORE `notifyDeviceSynced` pushes `cli.team.config`
    t.bridge.markSynced("r-v2-1");

    const postSyncPull = await sendNative(creds, "pull", {}, "req-post-pull", hookCaller).reply;
    expect(postSyncPull).toMatchObject({ ok: false, requestId: "req-post-pull", data: { notSent: true, retryable: true } });
    expect(String(postSyncPull?.error)).not.toContain("升级 Core");

    const postSyncStart = await sendNative(creds, "start", { agent: "codex", title: "t", body: "b" }, "req-post-start").reply;
    expect(postSyncStart).toMatchObject({ ok: false, requestId: "req-post-start", data: { notSent: true } });
    expect((postSyncStart?.data as Record<string, unknown> | undefined)?.retryable).toBeUndefined();

    const postDeviceModels = await t.invokeTeam(managedRef, "models", { device: "Mac Air" }, "req-post-dev-models");
    expect(postDeviceModels).toMatchObject({ ok: false, requestId: "req-post-dev-models", data: { notSent: true, retryable: true } });
    expect(postDeviceModels.error).not.toContain("Core 版本过旧");

    const postDeviceStart = await t.invokeTeam(managedRef, "start", { device: "Mac Air", agent: "codex", cwd: "/repo", title: "t", body: "b" }, "req-post-dev-start");
    expect(postDeviceStart).toMatchObject({ ok: false, requestId: "req-post-dev-start", data: { notSent: true } });
    expect(postDeviceStart.data?.retryable).toBeUndefined();
    expect(t.teamCalls()).toHaveLength(0);

    // Phase 3: `cli.team.config` arrives with `crossDevice: true` -> native `pull`, `devices`, and managed `--device` all succeed!
    t.bridge.handle({
      type: "cli.team.config",
      config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true, activeLeadRefs: [nativeRef] },
    });

    const pullConn = sendNative(creds, "pull", {}, "req-ready-pull", hookCaller);
    await until(() => t.teamCalls().length === 1);
    expect(t.teamCalls()[0]).toMatchObject({ ref: nativeRef, command: "pull", native: true, requestId: "req-ready-pull" });
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[0]!.callId, requestId: "req-ready-pull", ok: true, text: "inbox ready" });
    expect(await pullConn.reply).toMatchObject({ v: 1, ok: true, text: "inbox ready", requestId: "req-ready-pull" });

    const devAgentsP = t.invokeTeam(managedRef, "agents", { device: "Mac Air" }, "req-ready-dev-agents");
    await until(() => t.teamCalls().length === 2);
    expect(t.teamCalls()[1]).toMatchObject({ ref: managedRef, command: "agents", args: { device: "Mac Air" }, requestId: "req-ready-dev-agents" });
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[1]!.callId, requestId: "req-ready-dev-agents", ok: true, text: "mac agents" });
    expect(await devAgentsP).toMatchObject({ ok: true, text: "mac agents", requestId: "req-ready-dev-agents" });
  });

  it("handles early cli.team.config before markSynced (supported vs explicitly unsupported)", async () => {
    const { t, endpoint, readCreds, sendNative, nativeRef } = setupNativeV2();
    const managedRef: CliSessionRef = `claude:${CID(93)}`;

    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-v2-early", { deviceId: "dev-1" });
    t.bridge.link(t.link, { syncRoundId: "r-early-1" });
    await until(() => existsSync(endpoint));
    await until(() => t.bridge.sessions().some((s) => s.nativeId === CID(91)));
    const creds1 = readCreds();

    // 1. Config arrives BEFORE `markSynced` with `crossDevice: true`:
    //    - Still waits for `markSynced` (returns syncing notSent, NOT "升级 Core")
    //    - Immediately ready once `markSynced` completes without a second config!
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });
    const preRead = await sendNative(creds1, "devices", {}, "req-early-ok-read").reply;
    expect(preRead).toMatchObject({ ok: false, requestId: "req-early-ok-read", data: { notSent: true, retryable: true } });
    expect(String(preRead?.error)).not.toContain("升级 Core");

    const preWrite = await t.invokeTeam(managedRef, "start", { device: "Mac Air", agent: "codex", cwd: "/repo", title: "t", body: "b" }, "req-early-ok-write");
    expect(preWrite).toMatchObject({ ok: false, requestId: "req-early-ok-write", data: { notSent: true } });
    expect(preWrite.data?.retryable).toBeUndefined();
    expect(preWrite.error).not.toContain("Core 版本过旧");

    t.bridge.markSynced("r-early-1");
    const readyConn = sendNative(creds1, "devices", {}, "req-early-synced");
    await until(() => t.teamCalls().length === 1);
    expect(t.teamCalls()[0]).toMatchObject({ ref: nativeRef, command: "devices", native: true });
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[0]!.callId, requestId: "req-early-synced", ok: true, text: "ok" });
    expect(await readyConn.reply).toMatchObject({ v: 1, ok: true, text: "ok" });

    // 2. Reconnect with a Core whose authoritative `cli.team.config` explicitly omits/disables `crossDevice`:
    //    - Fails closed IMMEDIATELY even before `markSynced` (non-retryable "升级 Core" / "Core 版本过旧")!
    t.bridge.unlink();
    t.bridge.link(t.link, { syncRoundId: "r-early-2" });
    await until(() => existsSync(endpoint));
    const creds2 = readCreds();
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: false } });

    const unsupportedNative = await sendNative(creds2, "devices", {}, "req-unsup-native").reply;
    expect(unsupportedNative).toMatchObject({ ok: false, requestId: "req-unsup-native" });
    expect(String(unsupportedNative?.error)).toContain("升级 Core");
    expect((unsupportedNative?.data as Record<string, unknown> | undefined)?.retryable).toBeUndefined();

    const unsupportedDevice = await t.invokeTeam(managedRef, "agents", { device: "Mac Air" }, "req-unsup-device");
    expect(unsupportedDevice.ok).toBe(false);
    expect(unsupportedDevice.error).toContain("Core 版本过旧");
    expect(unsupportedDevice.data?.retryable).toBeUndefined();
  });

  it("bounds missing cli.team.config wait on v2 and preserves immediate fail-closed compatibility on v1", async () => {
    let clock = 1_000_000;
    const { t, endpoint, readCreds, sendNative } = setupNativeV2({ now: () => clock, teamConfigGraceMs: 300 });
    const managedRef: CliSessionRef = `claude:${CID(94)}`;

    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-grace", { deviceId: "dev-1" });
    t.bridge.link(t.link, { syncRoundId: "r-grace-1" });
    await until(() => existsSync(endpoint));
    const creds = readCreds();
    t.bridge.markSynced("r-grace-1");

    // Within bounded grace (200ms < 300ms): temporary retryable syncing result
    clock += 200;
    const withinGrace = await sendNative(creds, "devices", {}, "req-grace-in").reply;
    expect(withinGrace).toMatchObject({ ok: false, requestId: "req-grace-in", data: { notSent: true, retryable: true } });

    // Past bounded grace (350ms >= 300ms) with still no `cli.team.config`: fails closed (non-retryable)!
    clock += 150;
    const expiredNative = await sendNative(creds, "devices", {}, "req-grace-out-n").reply;
    expect(expiredNative).toMatchObject({ ok: false, requestId: "req-grace-out-n" });
    expect(String(expiredNative?.error)).toContain("升级 Core");
    expect((expiredNative?.data as Record<string, unknown> | undefined)?.retryable).toBeUndefined();

    const expiredDevice = await t.invokeTeam(managedRef, "agents", { device: "Mac Air" }, "req-grace-out-d");
    expect(expiredDevice.ok).toBe(false);
    expect(expiredDevice.error).toContain("Core 版本过旧");
    expect(expiredDevice.data?.retryable).toBeUndefined();

    // Legacy v1 Core (`link` without `syncRoundId`): immediately fails closed with zero grace wait!
    t.bridge.unlink();
    t.bridge.link(t.link);
    await until(() => existsSync(endpoint));
    const v1Creds = readCreds();
    const v1Native = await sendNative(v1Creds, "devices", {}, "req-v1-native").reply;
    expect(v1Native).toMatchObject({ ok: false, requestId: "req-v1-native" });
    expect(String(v1Native?.error)).toContain("升级 Core");
    expect((v1Native?.data as Record<string, unknown> | undefined)?.retryable).toBeUndefined();

    const v1Device = await t.invokeTeam(managedRef, "agents", { device: "Mac Air" }, "req-v1-device");
    expect(v1Device.ok).toBe(false);
    expect(v1Device.error).toContain("Core 版本过旧");
    expect(v1Device.data?.retryable).toBeUndefined();
  });

  it("rotates native credentials on every v2 reconnect and always rejects previous-link tokens", async () => {
    const { t, endpoint, readCreds, sendNative, nativeRef } = setupNativeV2();

    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-rot", { deviceId: "dev-1" });
    t.bridge.link(t.link, { syncRoundId: "r-rot-1" });
    await until(() => existsSync(endpoint));
    await until(() => t.bridge.sessions().some((s) => s.nativeId === CID(91)));
    const creds1 = readCreds();
    t.bridge.markSynced("r-rot-1");
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });

    // Unlink revokes native.json & token 1; relink publishes a fresh rotated token 2.
    t.bridge.unlink();
    expect(existsSync(endpoint)).toBe(false);

    t.bridge.link(t.link, { syncRoundId: "r-rot-2" });
    await until(() => existsSync(endpoint));
    const creds2 = readCreds();
    expect(creds2.token).not.toBe(creds1.token);

    // Old token 1 is strictly rejected both during handshake AND after config enables crossDevice!
    const oldDuringHandshake = await sendNative(creds1, "devices", {}, "req-old-tok-pre").reply;
    expect(oldDuringHandshake?.ok).toBe(false);
    expect((oldDuringHandshake?.data as Record<string, unknown> | undefined)?.retryable).toBeUndefined();
    expect(String(oldDuringHandshake?.error)).toContain("只能在 NexBot");

    t.bridge.markSynced("r-rot-2");
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });

    const oldAfterReady = await sendNative(creds1, "devices", {}, "req-old-tok-post").reply;
    expect(oldAfterReady?.ok).toBe(false);
    expect(String(oldAfterReady?.error)).toContain("只能在 NexBot");
    expect(t.teamCalls()).toHaveLength(0);

    // Fresh rotated token 2 succeeds on the new link!
    const okConn = sendNative(creds2, "devices", {}, "req-new-tok-ok");
    await until(() => t.teamCalls().length === 1);
    expect(t.teamCalls()[0]).toMatchObject({ ref: nativeRef, command: "devices", native: true, requestId: "req-new-tok-ok" });
    t.bridge.handle({ type: "cli.team.result", callId: t.teamCalls()[0]!.callId, requestId: "req-new-tok-ok", ok: true, text: "rotated ok" });
    expect(await okConn.reply).toMatchObject({ v: 1, ok: true, text: "rotated ok" });

    // Direct `link()` without prior `unlink()` also rotates token 2 -> token 3 and immediately revokes token 2!
    const link2: BridgeLink = { json: (m) => (t.messages.push(m), true), binary: () => true };
    t.bridge.link(link2, { syncRoundId: "r-rot-3" });
    await until(() => existsSync(endpoint) && readCreds().token !== creds2.token);
    const creds3 = readCreds();
    expect(creds3.token).not.toBe(creds2.token);
    const staleTok2 = await sendNative(creds2, "devices", {}, "req-stale-tok2").reply;
    expect(staleTok2?.ok).toBe(false);
    expect(String(staleTok2?.error)).toContain("只能在 NexBot");
  });
});
