// Sessions that run outside nex_bot's terminals: a Claude inbox, a shared Codex daemon and
// Codex App chats that live only in the App's database. Everything here is synthetic: an
// in-process inbox server, a fake JSON-RPC daemon peer and a sqlite file made for the test.
import { execFile } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { promisify } from "node:util";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { CliOp, CliOpArgs, DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { CliAgentBridge, type CliAgentBridgeOptions } from "./bridge.ts";
import type { DaemonPeer } from "./codex-daemon.ts";
import { FakeHc } from "./fake-hc.ts";
import { keyFileName } from "./inbox.ts";
import type { CommandRunner } from "./liveness.ts";

const CID = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const XID = (n: number) => `019a0000-0000-7000-8000-${String(n).padStart(12, "0")}`;
const LSTART = "Sun Nov 15 09:00:00 2026";
const TOKEN = "bridge-test-token-" + "z".repeat(20);
const run: CommandRunner = async (_file, args) => ({ code: 0, stdout: args[args.length - 1].split(",").map((p) => `${p} ${LSTART}`).join("\n") });

type Rec = Record<string, unknown>;

let root: string;
let claudeDir: string;
let codexHome: string;
let workDir: string;
let servers: net.Server[] = [];
const bridges: CliAgentBridge[] = [];

beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), "cli-outside-"));
  claudeDir = path.join(root, "claude");
  codexHome = path.join(root, "codex");
  workDir = path.join(root, "work");
  for (const dir of [path.join(root, "data"), claudeDir, codexHome, workDir]) mkdirSync(dir, { recursive: true });
});
afterEach(async () => {
  for (const bridge of bridges.splice(0)) await bridge.detach();
  for (const server of servers) await new Promise<void>((resolve) => server.close(() => resolve()));
  servers = [];
  rmSync(root, { recursive: true, force: true });
});

function setup(extra: Partial<CliAgentBridgeOptions> = {}) {
  const messages: DeviceCliMessage[] = [];
  const bridge = new CliAgentBridge({
    dir: path.join(root, "data"),
    hc: new FakeHc(),
    binary: path.resolve("C:\\fake\\herdr-core\\herdr-core.exe"),
    claudeDirs: [claudeDir],
    codexHomes: [codexHome],
    discovery: { claudeLive: { isAlive: () => true, start: { platform: "linux", run } }, codex: { writer: () => "no" }, coalesceMs: 0, liveMs: 50, historyMs: 100 },
    resolveCli: async () => null,
    cliVersion: async () => "9.9.9",
    homedir: path.join(root, "home"),
    readerPollMs: 40,
    coalesceMs: 5,
    pluginDir: null,
    inboxConfirmMs: 1500,
    ...extra,
  });
  bridges.push(bridge);
  const link = { json: (message: DeviceCliMessage) => (messages.push(message), true), binary: () => true };
  let counter = 0;
  const call = async <K extends CliOp>(op: K, args: CliOpArgs[K]) => {
    const opId = `op-${++counter}`;
    bridge.handle({ type: "cli.op", opId, op, args, deadlineMs: 10_000 });
    await until(() => messages.some((m) => m.type === "cli.reply" && m.opId === opId));
    return messages.find((m) => m.type === "cli.reply" && m.opId === opId) as Extract<DeviceCliMessage, { type: "cli.reply" }>;
  };
  const start = async () => {
    await bridge.prepare();
    bridge.setScope("https://core.test", "ws-1");
    bridge.link(link);
    await until(() => messages.some((m) => m.type === "cli.sessions"));
  };
  return { bridge, messages, call, start };
}

async function until(check: () => boolean, ms = 5000): Promise<void> {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

// ---------------------------------------------------------------------------
// Claude inbox

function inboxName(): string {
  const id = Math.random().toString(16).slice(2, 10);
  return process.platform === "win32" ? `\\\\.\\pipe\\nex-bridge-${id}` : path.join(root, `inbox-${id}.sock`);
}

async function inbox(onLine?: (line: string) => void): Promise<{ socketPath: string; lines: string[] }> {
  const state = { socketPath: inboxName(), lines: [] as string[] };
  const server = net.createServer((socket) => {
    let buffer = "";
    socket.setEncoding("utf8");
    socket.on("data", (chunk: string) => {
      buffer += chunk;
      let at = buffer.indexOf("\n");
      while (at >= 0) {
        const line = buffer.slice(0, at);
        buffer = buffer.slice(at + 1);
        state.lines.push(line);
        onLine?.(line);
        at = buffer.indexOf("\n");
      }
    });
    socket.on("error", () => {});
  });
  servers.push(server);
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(state.socketPath, resolve);
  });
  return state;
}

function liveClaude(pid: number, id: string, status: string, extra: Rec = {}): string {
  const folder = path.join(claudeDir, "projects", "proj");
  mkdirSync(folder, { recursive: true });
  const transcript = path.join(folder, `${id}.jsonl`);
  writeFileSync(transcript, JSON.stringify({ type: "user", uuid: "u-1", timestamp: new Date(Date.now() - 60_000).toISOString(), cwd: workDir, message: { role: "user", content: "earlier" } }) + "\n");
  const old = new Date(Date.now() - 60_000);
  utimesSync(transcript, old, old);
  mkdirSync(path.join(claudeDir, "sessions"), { recursive: true });
  writeFileSync(path.join(claudeDir, "sessions", `${pid}.json`), JSON.stringify({ pid, sessionId: id, cwd: workDir, entrypoint: "cli", status, procStart: LSTART, updatedAt: Date.now(), ...extra }));
  return transcript;
}

function writeKey(pid: number, socketPath: string): void {
  writeFileSync(path.join(claudeDir, "sessions", keyFileName(pid, socketPath)), JSON.stringify({ peerToken: TOKEN, procStartFt: "1", pidDomain: "x" }));
}

describe("native nex open", () => {
  it("publishes only while linked and authorizes a live project without borrowing a managed identity", async () => {
    const home = path.join(root, "home");
    const bin = path.join(home, ".nexbot", "bin");
    const endpoint = path.join(root, "data", "cli-agents-bin", "open.json");
    const launcher = path.join(bin, process.platform === "win32" ? "nex.cmd" : "nex");
    const skill = path.join(home, ".agents", "skills", "nex-open", "SKILL.md");
    const existing = path.join(home, ".claude", "skills", "nex-open");
    mkdirSync(existing, { recursive: true });
    writeFileSync(path.join(existing, "SKILL.md"), "user skill");
    const staleManaged = path.join(home, ".codex", "skills", "nex-open");
    mkdirSync(staleManaged, { recursive: true });
    writeFileSync(path.join(staleManaged, "SKILL.md"), "<!-- NexBot managed nex-open launcher -->\nstale skill\n");
    workDir = realpathSync(workDir);
    liveClaude(501, CID(1), "idle");
    liveClaude(502, CID(2), "idle");
    const t = setup({ nativeOpen: true });
    expect(existsSync(launcher)).toBe(false);
    await t.start();
    await until(() => existsSync(endpoint));
    const credentials = JSON.parse(readFileSync(endpoint, "utf8"));
    if (process.platform !== "win32") expect(statSync(endpoint).mode & 0o077).toBe(0);
    expect(readFileSync(launcher, "utf8")).not.toContain(credentials.token);
    expect(readFileSync(skill, "utf8")).toContain("open --list");
    expect(readFileSync(skill, "utf8")).toContain("nex start");
    expect(readFileSync(path.join(staleManaged, "SKILL.md"), "utf8")).toContain("nex start");
    expect(readFileSync(path.join(existing, "SKILL.md"), "utf8")).toBe("user skill");
    const invoke = (cwd: string) => promisify(execFile)(
      process.platform === "win32" ? process.execPath : launcher,
      [...(process.platform === "win32" ? [path.join(root, "data", "cli-agents-bin", "nex.mjs")] : []),
        "open", "codex", "--device", "Mac Air", "--cwd", "~/Remote project", "--text", "检查改动", "--json"],
      { cwd, env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot } },
    );
    await expect(invoke(root)).rejects.toMatchObject({ code: 1 });
    const result = invoke(workDir);
    await until(() => t.messages.some((m) => m.type === "cli.team.call"));
    const call = t.messages.find((m) => m.type === "cli.team.call")!;
    expect(call).toMatchObject({ ref: null, command: "open", args: {
      sourceCwd: workDir, device: "Mac Air", cwd: "~/Remote project", agent: "codex", text: "检查改动",
    } });
    expect(JSON.stringify(call)).not.toContain(credentials.token);
    t.bridge.handle({ type: "cli.team.result", callId: call.callId, ok: true, data: { key: "device:codex:fresh" } });
    expect(JSON.parse((await result).stdout).data.key).toBe("device:codex:fresh");
    t.bridge.unlink();
    expect(existsSync(endpoint)).toBe(false);
    expect(existsSync(launcher)).toBe(false);
    expect(existsSync(skill)).toBe(false);
    expect(readFileSync(path.join(existing, "SKILL.md"), "utf8")).toBe("user skill");
    await t.start();
    await until(() => existsSync(endpoint));
    expect(JSON.parse(readFileSync(endpoint, "utf8")).token).not.toBe(credentials.token);
    await t.bridge.detach();
    expect(existsSync(endpoint)).toBe(false);
  });
});

describe("Claude inbox", () => {
  it("marks a live session in the user's terminal as sendable and keeps the socket off the wire", async () => {
    const socket = await inbox();
    liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    liveClaude(502, CID(2), "idle");
    liveClaude(503, CID(3), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 2 });
    const t = setup();
    await t.start();
    await until(() => t.bridge.sessions().length === 3);
    const rows = Object.fromEntries(t.bridge.sessions().map((row) => [row.nativeId, row]));
    expect(rows[CID(1)].sendVia).toBe("inbox");
    expect(rows[CID(2)].sendVia).toBeUndefined();
    expect(rows[CID(3)].sendVia).toBeUndefined();
    const wire = JSON.stringify(t.messages.filter((m) => m.type === "cli.sessions"));
    expect(wire).not.toContain(socket.socketPath.replace(/\\/g, "\\\\"));
    expect(wire).not.toContain("messagingSocketPath");
    expect(wire).not.toContain('"route"');
    expect(wire).not.toContain(TOKEN);
  });

  it("sends through the inbox and confirms from the transcript", async () => {
    let transcript = "";
    const socket = await inbox((line) => {
      if (line.includes('"type":"user"')) appendFileSync(transcript, '{"type":"queue-operation","operation":"enqueue"}\n');
    });
    transcript = liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    writeKey(501, socket.socketPath);
    const t = setup();
    await t.start();
    await until(() => t.bridge.sessions().some((row) => row.sendVia === "inbox"));
    const reply = await t.call("send", { ref: `claude:${CID(1)}`, text: "please continue" });
    expect(reply).toMatchObject({ ok: true, result: { turn: 0, started: false, delivery: "confirmed" } });
    expect((reply.result as Rec).waiting).toBeUndefined();
    expect(JSON.parse(socket.lines[0])).toEqual({ type: "auth", token: TOKEN });
    const sent = JSON.parse(socket.lines[1]);
    expect(sent).toMatchObject({ type: "user", session_id: CID(1), priority: "next", msgV: 1 });
    expect(sent.message.content).toContain("please continue");
    expect(sent.message.content).toContain("[NexBot] ");
    expect(JSON.stringify(reply)).not.toContain(TOKEN);
  });

  it("says so when the message could not be confirmed, and when the session waits for an answer", async () => {
    const socket = await inbox();
    liveClaude(501, CID(1), "waiting", { messagingSocketPath: socket.socketPath, peerProtocol: 1, waitingFor: "approve Bash" });
    writeKey(501, socket.socketPath);
    const t = setup({ inboxConfirmMs: 100 });
    await t.start();
    await until(() => t.bridge.sessions().some((row) => row.sendVia === "inbox"));
    const reply = await t.call("send", { ref: `claude:${CID(1)}`, text: "hello" });
    expect(reply).toMatchObject({ ok: true, result: { delivery: "unconfirmed", waiting: true } });
  });

  it("steers a running Claude inbox at priority now without sending the stop message", async () => {
    const socket = await inbox();
    liveClaude(501, CID(1), "busy", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    liveClaude(502, CID(2), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    writeKey(501, socket.socketPath);
    writeKey(502, socket.socketPath);
    const t = setup({ inboxConfirmMs: 100 });
    await t.start();
    await until(() => t.bridge.sessions().filter((row) => row.sendVia === "inbox").length === 2);
    expect(await t.call("steer", { ref: `claude:${CID(1)}`, text: "Change the plan" })).toMatchObject({ ok: true, result: { accepted: true, delivery: "unconfirmed" } });
    await until(() => socket.lines.length === 2);
    const sent = JSON.parse(socket.lines[1]);
    expect(sent).toMatchObject({ priority: "now", session_id: CID(1) });
    expect(sent.message.content).toContain("Change the plan");
    expect(sent.message.content).not.toContain("NexBot remote stop");
    expect(await t.call("steer", { ref: `claude:${CID(2)}`, text: "Too late" })).toMatchObject({ ok: false, error: { code: "turn_changed" } });
    expect(socket.lines).toHaveLength(2);
  });

  it("stops a working session through its inbox at priority now, and refuses Stop for one at rest", async () => {
    let transcript = "";
    const socket = await inbox((line) => {
      if (line.includes('"priority":"now"')) appendFileSync(transcript, '{"type":"queue-operation","operation":"enqueue"}\n');
    });
    transcript = liveClaude(501, CID(1), "busy", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    liveClaude(502, CID(2), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    writeKey(501, socket.socketPath);
    writeKey(502, socket.socketPath);
    const t = setup();
    await t.start();
    await until(() => t.bridge.sessions().filter((row) => row.sendVia === "inbox").length === 2);
    expect(await t.call("interrupt", { ref: `claude:${CID(1)}` })).toMatchObject({ ok: true, result: { outcome: "stopped" } });
    const sent = JSON.parse(socket.lines[1]);
    expect(sent).toMatchObject({ type: "user", session_id: CID(1), priority: "now" });
    expect(sent.message.content).toContain("NexBot remote stop");
    // nothing runs, so there is nothing to stop and nothing is sent
    const before = socket.lines.length;
    expect(await t.call("interrupt", { ref: `claude:${CID(2)}` })).toMatchObject({ ok: false, error: { code: "turn_changed" } });
    expect(socket.lines.length).toBe(before);
  });

  it("refuses a slash command and a session whose inbox is gone, and sends nothing", async () => {
    const socket = await inbox();
    liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    const gone = inboxName();
    liveClaude(502, CID(2), "idle", { messagingSocketPath: gone, peerProtocol: 1 });
    writeKey(501, socket.socketPath);
    writeKey(502, gone);
    const t = setup();
    await t.start();
    await until(() => t.bridge.sessions().filter((row) => row.sendVia === "inbox").length === 2);
    expect(await t.call("send", { ref: `claude:${CID(1)}`, text: "/clear" })).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(socket.lines).toEqual([]);
    expect(await t.call("send", { ref: `claude:${CID(2)}`, text: "hi" })).toMatchObject({ ok: false, error: { code: "stopped" } });
  });

  it("reports a missing key file without detail", async () => {
    const socket = await inbox();
    liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
    const t = setup();
    await t.start();
    await until(() => t.bridge.sessions().some((row) => row.sendVia === "inbox"));
    const reply = await t.call("send", { ref: `claude:${CID(1)}`, text: "hi" });
    expect(reply).toMatchObject({ ok: false, error: { code: "not_in_terminal" } });
    expect(socket.lines).toEqual([]);
  });
});

// ---------------------------------------------------------------------------
// Codex shared daemon

class FakeDaemon {
  readonly received: Rec[] = [];
  loaded: string[] = [];
  private onLine: (line: string) => void = () => {};
  private onClose: () => void = () => {};
  closed = false;
  readonly peer: DaemonPeer = {
    send: (line) => {
      if (this.closed) return false;
      const message = JSON.parse(line) as Rec;
      this.received.push(message);
      queueMicrotask(() => this.handle(message));
      return true;
    },
    close: () => {
      if (this.closed) return;
      this.closed = true;
      this.onClose();
    },
    onLine: (listener) => void (this.onLine = listener),
    onClose: (listener) => void (this.onClose = listener),
  };
  push(message: Rec): void {
    this.onLine(JSON.stringify(message));
  }
  private handle(message: Rec): void {
    const { id, method } = message;
    if (id === undefined || typeof method !== "string") return;
    const params = (message.params ?? {}) as Rec;
    const result: Rec =
      method === "thread/loaded/list"
        ? { data: this.loaded, nextCursor: null }
        : method === "thread/turns/list"
          ? { data: [], nextCursor: null }
          : method === "turn/start"
            ? { turn: { id: "turn-1", status: "inProgress" } }
            : method === "thread/resume"
              ? { thread: { id: params.threadId } }
              : {};
    this.push({ id, result });
  }
  methods(): string[] {
    return this.received.flatMap((m) => (typeof m.method === "string" ? [m.method] : []));
  }
}

function codexRollout(id: string, originator = "codex-tui", cliVersion = "0.99.0"): string {
  const day = new Date(Date.now() - 3_600_000);
  const folder = path.join(codexHome, "sessions", String(day.getUTCFullYear()), String(day.getUTCMonth() + 1).padStart(2, "0"), String(day.getUTCDate()).padStart(2, "0"));
  mkdirSync(folder, { recursive: true });
  const file = path.join(folder, `rollout-2026-11-15T10-00-00-${id}.jsonl`);
  const at = day.toISOString();
  writeFileSync(
    file,
    [
      JSON.stringify({ timestamp: at, type: "session_meta", payload: { id, cwd: workDir, originator, source: "cli", cli_version: cliVersion } }),
      JSON.stringify({ timestamp: at, type: "event_msg", payload: { type: "user_message", message: "earlier" } }),
    ].join("\n") + "\n",
  );
  utimesSync(file, day, day);
  return file;
}

describe("Codex shared daemon", () => {
  async function joined() {
    codexRollout(XID(1));
    codexRollout(XID(2));
    const daemon = new FakeDaemon();
    daemon.loaded = [XID(1)];
    const t = setup({ codexDaemon: { connect: async () => daemon.peer, detect: async () => true, listEveryMs: 0, retryMs: 60_000 } });
    await t.start();
    await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(1) && row.sendVia === "daemon"));
    return { t, daemon };
  }

  it("offers sending only for the threads the daemon has loaded", async () => {
    const { t } = await joined();
    const rows = Object.fromEntries(t.bridge.sessions().map((row) => [row.nativeId, row]));
    expect(rows[XID(1)]).toMatchObject({ sendVia: "daemon", state: "idle" });
    expect(rows[XID(2)].sendVia).toBeUndefined();
    expect(JSON.stringify(t.messages)).not.toContain('"route"');
  });

  it("starts a turn through the daemon", async () => {
    const { t, daemon } = await joined();
    const reply = await t.call("send", { ref: `codex:${XID(1)}`, text: "go on" });
    expect(reply).toMatchObject({ ok: true, result: { turn: 0, started: true } });
    expect(daemon.methods()).toEqual(expect.arrayContaining(["initialize", "initialized", "thread/resume", "turn/start"]));
    const start = daemon.received.find((m) => m.method === "turn/start")?.params as Rec;
    expect(start).toMatchObject({ threadId: XID(1), input: [{ type: "text", text: "go on" }] });
  });

  it("keeps refusing a thread the daemon does not have", async () => {
    const { t, daemon } = await joined();
    // a rollout that nothing runs reads as stopped, exactly as before
    expect(await t.call("send", { ref: `codex:${XID(2)}`, text: "x" })).toMatchObject({ ok: false, error: { code: "stopped" } });
    expect(daemon.methods()).not.toContain("turn/start");
  });

  it("relays an approval as a request and answers it through the daemon", async () => {
    const { t, daemon } = await joined();
    daemon.push({ id: "srv-1", method: "item/commandExecution/requestApproval", params: { threadId: XID(1), turnId: "t", itemId: "i", command: "npm test" } });
    await until(() => t.messages.some((m) => m.type === "cli.request"));
    const request = t.messages.find((m) => m.type === "cli.request") as Extract<DeviceCliMessage, { type: "cli.request" }>;
    expect(request).toMatchObject({ ref: `codex:${XID(1)}`, kind: "permission", tool: "shell", summary: "npm test" });
    const reply = await t.call("answer", { id: request.id, decision: "allow" });
    expect(reply).toMatchObject({ ok: true, result: { outcome: "ok" } });
    expect(daemon.received.at(-1)).toEqual({ id: "srv-1", result: { decision: "accept" } });
    expect(await t.call("answer", { id: request.id, decision: "allow" })).toMatchObject({ ok: false, error: { code: "not_found" } });
  });

  it("asks a request_user_input_async question as a card and answers it the way the Codex app does", async () => {
    const file = codexRollout(XID(1));
    const asked = { questions: [{ title: "发到哪一端？", options: ["Android", "全部"] }] };
    appendFileSync(file, JSON.stringify({
      timestamp: new Date(Date.now() - 60_000).toISOString(),
      type: "response_item",
      payload: { type: "function_call", name: "request_user_input_async", arguments: JSON.stringify(asked), call_id: "call_q1" },
    }) + "\n");
    const daemon = new FakeDaemon();
    daemon.loaded = [XID(1)];
    const t = setup({ codexDaemon: { connect: async () => daemon.peer, detect: async () => true, listEveryMs: 0, retryMs: 60_000 } });
    await t.start();
    await until(() => t.messages.some((m) => m.type === "cli.request"));
    const request = t.messages.find((m) => m.type === "cli.request") as Extract<DeviceCliMessage, { type: "cli.request" }>;
    expect(request).toMatchObject({
      ref: `codex:${XID(1)}`,
      kind: "question",
      tool: "request_user_input_async",
      questions: [{ question: "发到哪一端？", options: [{ label: "Android" }, { label: "全部" }] }],
    });
    await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(1) && row.sendVia === "daemon"));
    const reply = await t.call("answer", { id: request.id, decision: "allow", answers: { "发到哪一端？": "Android" } });
    expect(reply).toMatchObject({ ok: true, result: { outcome: "ok" } });
    const start = daemon.received.find((m) => m.method === "turn/start")?.params as Rec;
    const text = String((start.input as Rec[])[0]?.text);
    expect(text.startsWith("<send_user_message_question_reply>\n")).toBe(true);
    expect(JSON.parse(text.split("\n")[1]!)).toEqual([
      { questionItemId: JSON.stringify(["request_user_input_async", "call_q1", 0]), question: "发到哪一端？", answer: "Android" },
    ]);
    expect(await t.call("answer", { id: request.id, decision: "allow", answers: { "发到哪一端？": "全部" } })).toMatchObject({ ok: false, error: { code: "not_found" } });
  });

  it("takes the send route away when the daemon goes", async () => {
    const { t, daemon } = await joined();
    daemon.peer.close();
    await until(() => t.bridge.sessions().find((row) => row.nativeId === XID(1))?.sendVia === undefined);
    expect(await t.call("send", { ref: `codex:${XID(1)}`, text: "x" })).toMatchObject({ ok: false, error: { code: "stopped" } });
  });

  it("does nothing about a daemon when there is no control socket", async () => {
    codexRollout(XID(1));
    let connects = 0;
    const t = setup({ codexDaemon: { connect: async () => (connects++, new FakeDaemon().peer) } });
    await t.start();
    await until(() => t.bridge.sessions().length === 1);
    expect(connects).toBe(0);
    expect(t.bridge.sessions()[0].sendVia).toBeUndefined();
  });
});

// ---------------------------------------------------------------------------
// Codex App chats that live only in the database

describe("Codex App chats", () => {
  it("queues once in a matching active App chat and keeps other routes unchanged", async () => {
    codexRollout(XID(1), "Codex Desktop", "0.171.0-alpha.13");
    codexRollout(XID(2), "Codex Desktop", "0.163.0");
    codexRollout(XID(3), "codex-tui", "0.171.0-alpha.13");
    const queued: unknown[] = [];
    const t = setup({
      discovery: { codex: { writer: () => "yes" } },
      codexDesktopQueue: {
        refresh: async () => {},
        supports: (version) => version === "0.171.0-alpha.13",
        send: async (input) => { queued.push(input); },
      },
    });
    await t.start();
    const rows = Object.fromEntries(t.bridge.sessions().map((row) => [row.nativeId, row]));
    expect(rows[XID(1)]).toMatchObject({ sendVia: "inbox", liveIn: "desktop" });
    expect(rows[XID(2)].sendVia).toBeUndefined();
    expect(rows[XID(3)].sendVia).toBeUndefined();
    const ref = `codex:${XID(1)}` as const;
    expect(await t.call("send", { ref, text: "-keep going" })).toMatchObject({
      ok: true, result: { started: false, delivery: "unconfirmed" },
    });
    expect(queued).toEqual([{ home: codexHome, threadId: XID(1), version: "0.171.0-alpha.13", text: "-keep going" }]);
  });

  function makeDb(): { addItem: (id: string, text: string, ordinal: number) => void } {
    const state = new DatabaseSync(path.join(codexHome, "state_5.sqlite"));
    state.exec("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, title TEXT, name TEXT, archived INTEGER, recency_at_ms INTEGER, originator TEXT, source TEXT)");
    state.prepare("INSERT INTO threads (id, rollout_path, cwd, title, name, archived, recency_at_ms, originator, source) VALUES (?, '', ?, ?, NULL, 0, ?, 'Codex Desktop', 'vscode')").run(XID(7), workDir, "App only chat", Date.now() - 1000);
    state.close();
    const history = new DatabaseSync(path.join(codexHome, "thread_history_1.sqlite"));
    history.exec("CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER, status TEXT, error_json TEXT, started_at INTEGER, completed_at INTEGER, rollout_end_ordinal INTEGER)");
    history.exec("CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, created_at_ms INTEGER, item_json TEXT, item_type TEXT, updated_at_ordinal INTEGER)");
    history.prepare("INSERT INTO thread_turns (thread_id, turn_id, rollout_ordinal, status, started_at, completed_at) VALUES (?, 't1', 0, 'completed', ?, ?)").run(XID(7), Date.now() - 9000, Date.now() - 8000);
    history.close();
    const addItem = (id: string, text: string, ordinal: number): void => {
      const db = new DatabaseSync(path.join(codexHome, "thread_history_1.sqlite"));
      db.prepare("INSERT INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, created_at_ms, item_json, item_type, updated_at_ordinal) VALUES (?, 't1', ?, ?, ?, ?, NULL, ?)").run(
        XID(7),
        id,
        ordinal,
        Date.now() - 5000 + ordinal,
        JSON.stringify({ type: "agentMessage", id, text }),
        ordinal,
      );
      db.close();
    };
    return { addItem };
  }

  it("lists the chat, reads it and streams new items while watched", async () => {
    const { addItem } = makeDb();
    addItem("i1", "first answer", 1);
    const t = setup();
    await t.start();
    await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(7)));
    const row = t.bridge.sessions().find((r) => r.nativeId === XID(7))!;
    expect(row).toMatchObject({ title: "App only chat", state: "idle", liveIn: "desktop" });
    expect(row.sendVia).toBeUndefined();

    const read = await t.call("read", { ref: `codex:${XID(7)}` });
    const items = (read.result as { items: Array<{ kind: string; text?: string }> }).items;
    expect(items.some((item) => item.kind === "assistant" && item.text === "first answer")).toBe(true);

    expect(await t.call("watch", { ref: `codex:${XID(7)}` })).toMatchObject({ ok: true });
    const pages = () => t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.items" }> => m.type === "cli.items" && m.ref === `codex:${XID(7)}`);
    expect(pages()[0].reset).toBe(true);
    addItem("i2", "second answer", 2);
    await until(() => pages().some((page) => page.items.some((item) => item.kind === "assistant" && item.text === "second answer")));
    const delta = pages().at(-1)!;
    expect(delta.reset).toBeUndefined();
    expect(delta.epoch).toBe(pages()[0].epoch);
    expect(delta.items).not.toContainEqual(expect.objectContaining({ text: "first answer" }));

    await t.call("unwatch", { ref: `codex:${XID(7)}` });
    const count = pages().length;
    addItem("i3", "third answer", 3);
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(pages()).toHaveLength(count);
  });

  it("cannot be sent to or continued", async () => {
    makeDb();
    const t = setup();
    await t.start();
    await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(7)));
    expect(await t.call("send", { ref: `codex:${XID(7)}`, text: "hi" })).toMatchObject({ ok: false, error: { code: "not_in_terminal" } });
    expect(await t.call("continue", { ref: `codex:${XID(7)}` })).toMatchObject({ ok: false, error: { code: "open_elsewhere" } });
  });
});
