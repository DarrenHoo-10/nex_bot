// The hook server and hook.mjs, against each other. No Claude Code runs: the
// hook input is what Claude Code writes to stdin, made up here.
import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { CliRequestWire, DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { HookError, HookServer, type HookServerOptions, REQUEST_TTL_MS, TurnTracker, locateHookPlugin, platformPlugin, windowsHooksJson } from "./hooks.ts";
import { CliAgentBridge } from "./bridge.ts";
import { ensureTeamBin } from "./team-cli.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const PLUGIN = path.join(here, "plugin");
const HOOK = path.join(PLUGIN, "hooks", "hook.mjs");
const REF = "claude:00000000-0000-4000-8000-000000000001";
const OTHER = "claude:00000000-0000-4000-8000-000000000002";
const WORKER = "codex:00000000-0000-4000-8000-000000000003";

let dir: string;
let servers: HookServer[] = [];
beforeEach(() => {
  dir = mkdtempSync(path.join(os.tmpdir(), "nex-hooks-"));
});
afterEach(async () => {
  for (const server of servers.splice(0)) await server.close();
  rmSync(dir, { recursive: true, force: true });
});

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until<T>(read: () => T | undefined | null | false, what: string, ms = 5000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const value = read();
    if (value) return value;
    if (Date.now() > end) throw new Error("Timed out waiting for " + what);
    await wait(10);
  }
}

interface Rig {
  server: HookServer;
  messages: DeviceCliMessage[];
  requests: () => CliRequestWire[];
  state: { active: boolean; link: boolean; live: Set<string> };
  turns: TurnTracker;
}

function rig(options: {
  ttlMs?: number;
  dir?: string;
  scopeKey?: string;
  allowNexInAsk?: () => boolean;
  teamGuard?: () => boolean;
  isWorker?: (ref: string) => boolean;
  sessionCwd?: (ref: string) => string | undefined;
} = {}): Rig {
  const messages: DeviceCliMessage[] = [];
  const state = { active: true, link: true, live: new Set([REF]) };
  const emit = (message: DeviceCliMessage) => (state.link ? (messages.push(message), true) : false);
  const turns = new TurnTracker(emit);
  const server = new HookServer({
    dir: options.dir ?? dir,
    scopeKey: options.scopeKey,
    emit,
    turns,
    active: () => state.active,
    linked: () => state.link,
    isLive: (ref) => state.live.has(ref),
    socketDir: dir,
    ...(options.ttlMs ? { ttlMs: options.ttlMs } : {}),
    ...(options.allowNexInAsk ? { allowNexInAsk: options.allowNexInAsk } : {}),
    ...(options.teamGuard ? { teamGuard: options.teamGuard } : {}),
    ...(options.isWorker ? { isWorker: options.isWorker } : {}),
    ...(options.sessionCwd ? { sessionCwd: options.sessionCwd } : {}),
  });
  servers.push(server);
  return { server, messages, requests: () => messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request"), state, turns };
}

interface Conn {
  reply: Promise<Record<string, any> | null>;
  socket: net.Socket;
}

/** Speaks the wire protocol the way hook.mjs does. */
function talk(pipe: string, message: unknown): Conn {
  const socket = net.connect(pipe);
  socket.setEncoding("utf8");
  socket.on("error", () => undefined);
  const reply = new Promise<Record<string, any> | null>((resolve) => {
    let buffer = "";
    socket.on("data", (chunk: string) => {
      buffer += chunk;
      const end = buffer.indexOf("\n");
      if (end >= 0) resolve(JSON.parse(buffer.slice(0, end)));
    });
    socket.on("close", () => resolve(null));
  });
  socket.on("connect", () => socket.write(JSON.stringify(message) + "\n"));
  return { reply, socket };
}

const permission = (token: string, input: Record<string, unknown>) => ({ v: 1, token, event: "permission", input });
const BASH = { hook_event_name: "PermissionRequest", session_id: "s", cwd: "/w", tool_name: "Bash", tool_use_id: "toolu_1", tool_input: { command: "npm test" } };
const QUESTION = {
  hook_event_name: "PermissionRequest",
  session_id: "s",
  tool_name: "AskUserQuestion",
  tool_use_id: "toolu_q",
  tool_input: { questions: [{ question: "Which database?", header: "DB", multiSelect: false, options: [{ label: "SQLite", description: "file" }, { label: "Postgres" }] }] },
};

async function started(options?: Parameters<typeof rig>[0]): Promise<Rig> {
  const r = rig(options);
  await r.server.start();
  return r;
}

describe("tokens and addresses", () => {
  it("derives the same pipe and tokens from the same data directory, and different ones per session", async () => {
    const a = rig();
    const b = rig();
    expect(a.server.pipe).toBe(b.server.pipe);
    expect(a.server.tokenFor(REF)).toBe(b.server.tokenFor(REF));
    expect(a.server.tokenFor(REF)).not.toBe(a.server.tokenFor(OTHER));
    expect(a.server.tokenFor(REF)).toMatch(/^[0-9a-f]{64}\.00000000-0000-4000-8000-000000000001$/);
    const other = mkdtempSync(path.join(os.tmpdir(), "nex-hooks-"));
    try {
      expect(rig({ dir: other }).server.pipe).not.toBe(a.server.pipe);
    } finally {
      rmSync(other, { recursive: true, force: true });
    }
    expect(a.server.environment(REF, "/usr/bin/node")).toEqual({ NEXBOT_HOOK_NODE: "/usr/bin/node", NEXBOT_HOOK_PIPE: a.server.pipe, NEXBOT_HOOK_TOKEN: a.server.tokenFor(REF) });
  });

  it("keeps the secret private", () => {
    rig();
    const file = path.join(dir, "hook-secret");
    expect(readFileSync(file, "utf8")).toMatch(/^[0-9a-f]{64}$/);
    if (process.platform !== "win32") expect(statSync(file).mode & 0o077).toBe(0);
  });

  it("replaces an unusable secret file", () => {
    writeFileSync(path.join(dir, "hook-secret"), "garbage");
    rig();
    expect(readFileSync(path.join(dir, "hook-secret"), "utf8")).toMatch(/^[0-9a-f]{64}$/);
  });

  it("rotates credentials for one ref across generations, aliases and bridge restarts", () => {
    const { server } = rig();
    const alias = "codex:pending-1234";
    const provisional = server.sessionTokenFor(alias);
    const unrelated = server.sessionTokenFor(OTHER);
    const revoked = [server.sessionTokenFor(WORKER)];
    expect(server.hasTeamBinding(WORKER)).toBe(false);
    server.aliasSession(alias, WORKER);
    expect(server.refForSession(provisional)).toBe(WORKER);
    for (const id of ["binding-A", "binding-B", "binding-A"]) {
      server.bindTeamWorker(WORKER, id);
      expect(server.hasTeamBinding(WORKER)).toBe(true);
      expect(server.hasTeamBinding(OTHER)).toBe(false);
      const current = server.sessionTokenFor(WORKER);
      expect(server.refForSession(current)).toBe(WORKER);
      expect(server.refForSession(provisional)).toBeNull();
      for (const token of revoked) expect(server.refForSession(token)).toBeNull();
      revoked.push(current);
    }
    const latest = revoked.pop()!;
    expect(() => server.bindTeamWorker(WORKER, " ")).toThrow(HookError);
    expect(server.sessionTokenFor(WORKER)).toBe(latest);
    const restarted = rig().server;
    expect(restarted.hasTeamBinding(WORKER)).toBe(true);
    expect(restarted.sessionTokenFor(WORKER)).toBe(latest);
    expect(restarted.refForSession(latest)).toBe(WORKER);
    expect(restarted.refForSession(unrelated)).toBe(OTHER);
    for (const token of revoked) expect(restarted.refForSession(token)).toBeNull();
    const otherScope = rig({ scopeKey: "unrelated" }).server;
    expect(otherScope.hasTeamBinding(WORKER)).toBe(false);
    expect(otherScope.refForSession(latest)).toBeNull();
    restarted.bindTeamWorker(WORKER, "binding-C");
    expect(restarted.refForSession(latest)).toBeNull();
    expect(rig().server.refForSession(latest)).toBeNull();
  });

  it("retires legacy Claude tokens and outstanding approval cards before handing out a new credential", async () => {
    const { server, requests } = await started();
    const original = server.tokenFor(REF);
    const conn = talk(server.pipe, { ...permission(original, BASH), teamBindingId: "forged" });
    const prompt = await until(() => requests()[0], "old worker permission");
    expect(prompt).not.toHaveProperty("teamBindingId");
    server.bindTeamWorker(REF, "new-launch");
    expect(await conn.reply).toMatchObject({ decision: "pass" });
    expect(server.refOf(prompt.id)).toBeUndefined();
    expect(server.refForSession(original)).toBeNull();
    expect(server.refForSession(server.tokenFor(REF))).toBe(REF);
    expect(await talk(server.pipe, permission(original, BASH)).reply).toMatchObject({ decision: "pass" });
    expect(requests()).toHaveLength(1);
  });

  it("keeps session tokens and refs off disk and fails closed when the binding record is corrupted", () => {
    const { server } = rig();
    server.bindTeamWorker(WORKER, "active");
    const file = path.join(dir, readdirSync(dir).find(name => name.startsWith("hook-workers-"))!);
    const raw = readFileSync(file, "utf8");
    expect(raw).not.toContain(WORKER);
    expect(raw).not.toContain(server.sessionTokenFor(WORKER));
    if (process.platform !== "win32") expect(statSync(file).mode & 0o077).toBe(0);
    writeFileSync(file, JSON.stringify({ ...JSON.parse(raw), bindings: {} }));
    expect(() => rig()).toThrow(HookError);
  });
});

describe("authentication", () => {
  it("passes a bad token, a token of a session that is not in a terminal, and drops garbage", async () => {
    const r = await started();
    const bad = await talk(r.server.pipe, permission("nope", BASH)).reply;
    expect(bad).toMatchObject({ v: 1, decision: "pass" });
    const forged = `${r.server.tokenFor(OTHER).slice(0, 64)}.00000000-0000-4000-8000-000000000001`;
    expect(await talk(r.server.pipe, permission(forged, BASH)).reply).toMatchObject({ decision: "pass" });
    expect(await talk(r.server.pipe, permission(r.server.tokenFor(OTHER), BASH)).reply).toMatchObject({ decision: "pass" });
    expect(r.server.refusals).toBe(3);
    expect(r.requests()).toHaveLength(0);

    const garbage = net.connect(r.server.pipe);
    garbage.on("error", () => undefined);
    garbage.on("connect", () => garbage.write("not json\n"));
    await new Promise((resolve) => garbage.on("close", resolve));
  });

  it("does not trust a token after the terminal of its session ended", async () => {
    const r = await started();
    r.state.live.delete(REF);
    expect(await talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH)).reply).toMatchObject({ decision: "pass" });
    expect(r.requests()).toHaveLength(0);
  });
});

describe("permission requests", () => {
  it("keeps the verified launch on delayed and repeated permission cards and rejects late answers and hooks", async () => {
    const { server, state, requests } = await started();
    server.bindTeamWorker(REF, "first");
    const old = server.tokenFor(REF);
    state.link = false;
    const first = talk(server.pipe, permission(old, { ...BASH, teamBindingId: "forged" }));
    await until(() => server.pendingCount === 1, "offline permission");
    state.link = true;
    server.relink();
    const card = requests()[0]!;
    expect(card).toMatchObject({ kind: "permission", teamBindingId: "first" });
    const duplicate = talk(server.pipe, permission(old, { ...BASH, permission_suggestions: [{ type: "addRules" }] }));
    await until(() => requests().length === 2, "updated permission");
    expect(requests()[1]).toMatchObject({ id: card.id, always: true, teamBindingId: "first" });

    server.bindTeamWorker(REF, "second");
    expect(await first.reply).toMatchObject({ decision: "pass" });
    expect(await duplicate.reply).toMatchObject({ decision: "pass" });
    const current = talk(server.pipe, permission(server.tokenFor(REF), BASH));
    const next = await until(() => requests()[2], "second launch permission");
    expect(next).toMatchObject({ teamBindingId: "second" });
    expect(next.id).not.toBe(card.id);
    expect(() => server.answer({ id: card.id, decision: "allow" })).toThrow(HookError);
    expect(await talk(server.pipe, { v: 1, token: old, event: "post", input: BASH }).reply).toMatchObject({ decision: "pass" });
    expect(server.refOf(next.id)).toBe(REF);
    server.answer({ id: next.id, decision: "deny" });
    expect(await current.reply).toMatchObject({ decision: "deny" });
  });

  it("drops unannounced old permissions and stamps questions only with the authenticated launch", async () => {
    const { server, state, requests } = await started();
    server.bindTeamWorker(REF, "prior");
    state.link = false;
    const waiting = talk(server.pipe, permission(server.tokenFor(REF), BASH));
    await until(() => server.pendingCount === 1, "unannounced old permission");
    server.bindTeamWorker(REF, "current");
    expect(await waiting.reply).toMatchObject({ decision: "pass" });
    state.link = true;
    server.relink();
    expect(requests()).toHaveLength(0);

    const question = talk(server.pipe, {
      v: 1, token: server.tokenFor(REF), event: "question", teamBindingId: "prior", input: QUESTION,
    });
    const card = await until(() => requests()[0], "question from current launch");
    expect(card).toMatchObject({ kind: "question", teamBindingId: "current" });
    server.answer({ id: card.id, decision: "deny" });
    expect(await question.reply).toMatchObject({ decision: "deny" });
  });

  it("emits a card and hands the allow decision to the waiting hook", async () => {
    const r = await started();
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    const request = await until(() => r.requests()[0], "cli.request");
    expect(request).toMatchObject({ ref: REF, kind: "permission", tool: "Bash", summary: "npm test" });
    expect(request.expiresAt).toBeGreaterThan(Date.now() + REQUEST_TTL_MS - 5000);
    expect(r.server.pendingCount).toBe(1);

    expect(r.server.answer({ id: request.id, decision: "allow" })).toBe("ok");
    expect(await conn.reply).toEqual({ v: 1, decision: "allow" });
    expect(r.server.pendingCount).toBe(0);
    // Core resolves its own copy when the answer succeeds: nothing else goes to Core.
    expect(r.messages.filter((m) => m.type === "cli.request.resolved")).toHaveLength(0);
    expect(() => r.server.answer({ id: request.id, decision: "allow" })).toThrow(HookError);
  });

  it("carries a deny message", async () => {
    const r = await started();
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    const request = await until(() => r.requests()[0], "cli.request");
    r.server.answer({ id: request.id, decision: "deny", message: "not now" });
    expect(await conn.reply).toEqual({ v: 1, decision: "deny", message: "not now" });
  });

  it("rejects an answer for an unknown request", async () => {
    const r = await started();
    expect(() => r.server.answer({ id: "missing", decision: "allow" })).toThrowError(expect.objectContaining({ code: "not_found" }));
  });

  it("answers a question with the chosen labels and refuses incomplete answers", async () => {
    const r = await started();
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), QUESTION));
    const request = await until(() => r.requests()[0], "cli.request");
    expect(request).toMatchObject({ kind: "question", tool: "AskUserQuestion", summary: "Which database?" });
    expect(request.questions).toEqual([{ question: "Which database?", header: "DB", options: [{ label: "SQLite", description: "file" }, { label: "Postgres" }] }]);

    expect(() => r.server.answer({ id: request.id, decision: "allow" })).toThrowError(expect.objectContaining({ code: "invalid" }));
    expect(() => r.server.answer({ id: request.id, decision: "allow", answers: { "Other?": "x" } })).toThrowError(expect.objectContaining({ code: "invalid" }));
    expect(r.server.pendingCount).toBe(1);

    r.server.answer({ id: request.id, decision: "allow", answers: { "Which database?": "Postgres" } });
    expect(await conn.reply).toEqual({ v: 1, decision: "allow", answers: { "Which database?": "Postgres" } });
  });

  it("keeps one card when Claude asks the same question again through PermissionRequest", async () => {
    const r = await started();
    const token = r.server.tokenFor(REF);
    const pre = talk(r.server.pipe, { v: 1, token, event: "question", input: { ...QUESTION, hook_event_name: "PreToolUse" } });
    const request = await until(() => r.requests()[0], "cli.request");
    const later = talk(r.server.pipe, permission(token, QUESTION));
    await wait(100);
    expect(r.requests()).toHaveLength(1);

    // the hook Claude stopped waiting for goes away; the card stays for the one it still waits on
    pre.socket.destroy();
    await wait(50);
    expect(r.messages.filter((m) => m.type === "cli.request.resolved")).toHaveLength(0);
    r.server.answer({ id: request.id, decision: "allow", answers: { "Which database?": "SQLite" } });
    expect(await later.reply).toEqual({ v: 1, decision: "allow", answers: { "Which database?": "SQLite" } });
    expect(r.server.pendingCount).toBe(0);
  });

  it("gives every hook waiting on a merged question the answer, and closes the card when the last one leaves", async () => {
    const r = await started();
    const token = r.server.tokenFor(REF);
    const { tool_use_id: _drop, ...noId } = QUESTION;
    const first = talk(r.server.pipe, { v: 1, token, event: "question", input: { ...QUESTION, hook_event_name: "PreToolUse" } });
    const request = await until(() => r.requests()[0], "cli.request");
    // a PermissionRequest without tool_use_id pairs by its questions
    const second = talk(r.server.pipe, permission(token, noId));
    await wait(50);
    expect(r.requests()).toHaveLength(1);
    r.server.answer({ id: request.id, decision: "deny" });
    expect(await first.reply).toEqual({ v: 1, decision: "deny" });
    expect(await second.reply).toEqual({ v: 1, decision: "deny" });

    const third = talk(r.server.pipe, permission(token, QUESTION));
    const next = await until(() => r.requests()[1], "a new card for a new prompt");
    const fourth = talk(r.server.pipe, { v: 1, token, event: "question", input: { ...QUESTION, hook_event_name: "PreToolUse" } });
    await wait(50);
    expect(r.requests()).toHaveLength(2);
    third.socket.destroy();
    await wait(50);
    expect(r.messages.filter((m) => m.type === "cli.request.resolved")).toHaveLength(0);
    fourth.socket.destroy();
    await until(() => r.messages.find((m) => m.type === "cli.request.resolved"), "resolved");
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: next.id, by: "terminal" });
  });

  it("does not merge a question with another tool call of the same session or another session", async () => {
    const r = await started();
    r.state.live.add(OTHER);
    const other = { ...QUESTION, tool_use_id: "toolu_q2", tool_input: { questions: [{ question: "Which cache?", options: [{ label: "Redis" }, { label: "None" }] }] } };
    const a = talk(r.server.pipe, permission(r.server.tokenFor(REF), QUESTION));
    const b = talk(r.server.pipe, permission(r.server.tokenFor(REF), other));
    const c = talk(r.server.pipe, permission(r.server.tokenFor(OTHER), QUESTION));
    await until(() => r.requests().length === 3, "three cards");
    for (const conn of [a, b, c]) conn.socket.destroy();
  });

  it("deduplicates repeated permission hooks for the same tool call and delivers the answer to both", async () => {
    const r = await started();
    const token = r.server.tokenFor(REF);
    const first = talk(r.server.pipe, permission(token, BASH));
    const card = await until(() => r.requests()[0], "first Bash card");
    expect(card.always).toBeUndefined();
    const second = talk(r.server.pipe, permission(token, { ...BASH, permission_suggestions: [{ type: "addRules" }] }));
    await wait(50);
    expect(r.server.pendingCount).toBe(1);
    expect(r.server.refOf(card.id)).toBe(REF);
    // the second hook promoted `always` on the same card id rather than creating a second card
    expect(r.requests().every((entry) => entry.id === card.id)).toBe(true);
    expect(r.requests().at(-1)?.always).toBe(true);
    r.server.answer({ id: card.id, decision: "allow", always: true });
    expect(await first.reply).toMatchObject({ decision: "allow", always: true });
    expect(await second.reply).toMatchObject({ decision: "allow", always: true });
  });

  it("leaves a question that Core cannot hold to the terminal", async () => {
    const r = await started();
    const input = { ...QUESTION, tool_input: { questions: [] } };
    expect(await talk(r.server.pipe, permission(r.server.tokenFor(REF), input)).reply).toMatchObject({ decision: "pass" });
    expect(r.requests()).toHaveLength(0);
  });

  it("closes the card when the hook goes away because the prompt was answered in the terminal", async () => {
    const r = await started();
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    const request = await until(() => r.requests()[0], "cli.request");
    conn.socket.destroy();
    await until(() => r.messages.find((m) => m.type === "cli.request.resolved"), "resolved");
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "terminal" });
    expect(() => r.server.answer({ id: request.id, decision: "allow" })).toThrowError(expect.objectContaining({ code: "not_found" }));
  });

  it("closes the card on PostToolUse of the same tool call", async () => {
    const r = await started();
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    const request = await until(() => r.requests()[0], "cli.request");
    // another tool call does not close it
    const other = talk(r.server.pipe, { v: 1, token: r.server.tokenFor(REF), event: "post", input: { tool_name: "Bash", tool_use_id: "toolu_other", tool_input: { command: "ls" } } });
    expect(await other.reply).toMatchObject({ decision: "pass" });
    expect(r.server.pendingCount).toBe(1);
    const post = talk(r.server.pipe, { v: 1, token: r.server.tokenFor(REF), event: "post", input: { tool_name: "Bash", tool_use_id: "toolu_1", tool_input: { command: "npm test" } } });
    expect(await post.reply).toMatchObject({ decision: "pass" });
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "terminal" });
    expect(await conn.reply).toMatchObject({ decision: "pass" });
  });

  it("pairs PostToolUse by input when the permission request had no tool_use_id", async () => {
    const r = await started();
    const { tool_use_id: _drop, ...noId } = BASH;
    const first = talk(r.server.pipe, permission(r.server.tokenFor(REF), { ...noId, tool_input: { command: "a" } }));
    const second = talk(r.server.pipe, permission(r.server.tokenFor(REF), { ...noId, tool_input: { command: "b" } }));
    await until(() => r.requests().length === 2, "two cards");
    const [a, b] = r.requests();
    expect(a.summary).toBe("a");
    await talk(r.server.pipe, { v: 1, token: r.server.tokenFor(REF), event: "post", input: { tool_name: "Bash", tool_use_id: "toolu_9", tool_input: { command: "b" } } }).reply;
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: b.id, by: "terminal" });
    expect(r.server.pendingCount).toBe(1);
    expect(await second.reply).toMatchObject({ decision: "pass" });
    first.socket.destroy();
  });

  it("expires a request on its own and tells the hook to pass", async () => {
    const r = await started({ ttlMs: 60 });
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    const request = await until(() => r.requests()[0], "cli.request");
    expect(await conn.reply).toMatchObject({ decision: "pass" });
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "timeout" });
    expect(r.server.pendingCount).toBe(0);
  });

  it("passes when the feature is paused", async () => {
    const r = await started();
    r.state.active = false;
    expect(await talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH)).reply).toMatchObject({ decision: "pass" });
    expect(r.server.pendingCount).toBe(0);
  });

  it("holds a prompt while Core cannot be reached and announces it on relink", async () => {
    const r = await started();
    r.state.link = false;
    const one = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    await until(() => r.server.pendingCount === 1, "held");
    expect(r.requests()).toHaveLength(0);
    r.state.link = true;
    r.server.relink();
    await until(() => r.requests().length === 1, "card after relink");
    expect(r.server.pendingFor(REF)).toBe(1);
    expect(r.server.answer({ id: r.requests()[0].id, decision: "allow" })).toBe("ok");
    expect(await one.reply).toEqual({ v: 1, decision: "allow" });
  });

  it("keeps waiting hooks across a dropped link and sends them back to the terminal when the server closes", async () => {
    const r = await started();
    const one = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    await until(() => r.requests().length === 1, "card");
    r.server.linkLost();
    await wait(50);
    expect(r.server.pendingCount).toBe(1);
    r.server.relink();
    await until(() => r.requests().length === 2, "announced again");
    expect(r.requests()[1].id).toBe(r.requests()[0].id);
    await r.server.close();
    expect(await one.reply).toMatchObject({ decision: "pass" });
  });

  it("tells Core on relink about a prompt that was answered in the terminal while the link was down", async () => {
    const r = await started();
    const one = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    await until(() => r.requests().length === 1, "card");
    r.state.link = false;
    r.server.linkLost();
    one.socket.destroy();
    await until(() => r.server.pendingCount === 0, "closed by the terminal");
    expect(r.messages.some((m) => m.type === "cli.request.resolved")).toBe(false);
    r.state.link = true;
    r.server.relink();
    expect(r.messages.filter((m) => m.type === "cli.request.resolved")).toEqual([{ type: "cli.request.resolved", id: r.requests()[0].id, by: "terminal" }]);
  });

  it("puts the full arguments on the card and offers always only with session suggestions", async () => {
    const r = await started();
    const edit = { ...BASH, tool_name: "Edit", tool_input: { file_path: "/w/a.ts", old_string: "a", new_string: "b" }, permission_suggestions: [{ type: "setMode", mode: "acceptEdits", destination: "session" }] };
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), edit));
    await until(() => r.requests().length === 1, "card");
    const card = r.requests()[0];
    expect(card).toMatchObject({ tool: "Edit", summary: "/w/a.ts", always: true });
    expect(JSON.parse(card.detail!)).toEqual(edit.tool_input);
    expect(r.server.answer({ id: card.id, decision: "allow", always: true })).toBe("ok");
    expect(await conn.reply).toEqual({ v: 1, decision: "allow", always: true });
  });

  it("caps the open requests of one session", async () => {
    const r = await started();
    const held: Conn[] = [];
    for (let i = 0; i < 50; i++) held.push(talk(r.server.pipe, permission(r.server.tokenFor(REF), { ...BASH, tool_use_id: `t${i}`, tool_input: { command: `c${i}` } })));
    await until(() => r.server.pendingCount === 50, "50 cards");
    expect(await talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH)).reply).toMatchObject({ decision: "pass" });
    expect(r.server.pendingCount).toBe(50);
    for (const conn of held) conn.socket.destroy();
  });
});

describe("turn ends", () => {
  it("reports the Stop hook once and numbers the turns", async () => {
    const r = await started();
    const stop = () => talk(r.server.pipe, { v: 1, token: r.server.tokenFor(REF), event: "stop", input: { hook_event_name: "Stop" } }).reply;
    expect(await stop()).toMatchObject({ decision: "pass" });
    const turns = () => r.messages.filter((m) => m.type === "cli.turn");
    expect(turns()).toHaveLength(1);
    expect(turns()[0]).toMatchObject({ type: "cli.turn", ref: REF, turn: 1, reason: "end" });
    await wait(5);
    await stop();
    expect(turns().map((m) => (m as { turn: number }).turn)).toEqual([1, 2]);
  });

  it("does not report turns while paused", async () => {
    const r = await started();
    r.state.active = false;
    await talk(r.server.pipe, { v: 1, token: r.server.tokenFor(REF), event: "stop", input: {} }).reply;
    expect(r.messages).toHaveLength(0);
  });
});

describe("TurnTracker", () => {
  const rigTurns = () => {
    const sent: DeviceCliMessage[] = [];
    let now = 1_000_000;
    const tracker = new TurnTracker((m) => (sent.push(m), true), () => now, 10_000);
    return { sent, tracker, advance: (ms: number) => (now += ms) };
  };

  it("sends a turn once per end whatever its source", () => {
    const { sent, tracker, advance } = rigTurns();
    expect(tracker.report(REF, "end", "stop")).toBe(true);
    advance(1500);
    // the status fallback that follows the Stop hook is the same turn
    expect(tracker.report(REF, "end", "status")).toBe(false);
    advance(30_000);
    expect(tracker.report(REF, "end", "status")).toBe(true);
    expect(sent.map((m) => (m as { turn: number }).turn)).toEqual([1, 2]);
  });

  it("lets a Stop hook that follows the fallback replace nothing", () => {
    const { tracker, advance } = rigTurns();
    expect(tracker.report(REF, "end", "status")).toBe(true);
    advance(2000);
    expect(tracker.report(REF, "end", "stop")).toBe(false);
    advance(20_000);
    expect(tracker.report(REF, "end", "stop")).toBe(true);
  });

  it("ignores an end that is not newer than the last one and keeps sessions apart", () => {
    const { sent, tracker } = rigTurns();
    expect(tracker.report(REF, "end", "codex", { endedAt: 5000 })).toBe(true);
    expect(tracker.report(REF, "end", "codex", { endedAt: 5000 })).toBe(false);
    expect(tracker.report(REF, "interrupted", "codex", { endedAt: 6000 })).toBe(true);
    expect(tracker.report(OTHER, "end", "codex", { endedAt: 5000 })).toBe(true);
    expect(sent).toMatchObject([
      { ref: REF, turn: 1, endedAt: 5000, reason: "end" },
      { ref: REF, turn: 2, endedAt: 6000, reason: "interrupted" },
      { ref: OTHER, turn: 1 },
    ]);
  });

  it("does not count a turn that could not be sent", () => {
    const sent: DeviceCliMessage[] = [];
    let open = false;
    const tracker = new TurnTracker((m) => (open ? (sent.push(m), true) : false));
    expect(tracker.report(REF, "end", "stop")).toBe(false);
    open = true;
    expect(tracker.report(REF, "end", "stop")).toBe(true);
    expect(sent[0]).toMatchObject({ turn: 1 });
  });

  it("deduplicates cross-source Codex turns by ref + native turnId without swallowing consecutive turns", () => {
    const { sent, tracker } = rigTurns();
    const codexA = "codex:019a0000-0000-7000-8000-000000000001" as const;
    const codexB = "codex:019a0000-0000-7000-8000-000000000002" as const;
    // Rollout reports first with item.ts, daemon reports second with later now(): deduped by turnId.
    expect(tracker.report(codexA, "error", "codex", { endedAt: 5000, error: "Codex 无法加载工作区要求", turnId: "t1" })).toBe(true);
    expect(tracker.report(codexA, "error", "codex", { endedAt: 5050, error: "Codex 执行失败", turnId: "t1" })).toBe(false);
    // Distinct consecutive turn even at the same or slightly earlier timestamp is NOT swallowed.
    expect(tracker.report(codexA, "end", "codex", { endedAt: 5000, turnId: "t2" })).toBe(true);
    // Daemon first, rollout second with earlier item.ts: deduped by turnId.
    expect(tracker.report(codexA, "end", "codex", { endedAt: 5100, turnId: "t3" })).toBe(true);
    expect(tracker.report(codexA, "end", "codex", { endedAt: 5080, turnId: "t3" })).toBe(false);
    // Same native turnId on another session is independent.
    expect(tracker.report(codexB, "end", "codex", { endedAt: 5000, turnId: "t1" })).toBe(true);
    expect(sent).toMatchObject([
      { ref: codexA, turn: 1, endedAt: 5000, reason: "error", error: "Codex 无法加载工作区要求" },
      { ref: codexA, turn: 2, endedAt: 5000, reason: "end" },
      { ref: codexA, turn: 3, endedAt: 5100, reason: "end" },
      { ref: codexB, turn: 1, endedAt: 5000, reason: "end" },
    ]);
    // Clearing tracker isolates scope/account switches.
    tracker.clear();
    expect(tracker.hasReportedTurn(codexA, "t1")).toBe(false);
    expect(tracker.report(codexA, "end", "codex", { endedAt: 5000, turnId: "t1" })).toBe(true);
    // Per-ref turnId tracking stays bounded (oldest evicted once cap is exceeded).
    for (let i = 0; i < 70; i += 1) {
      expect(tracker.report(codexA, "end", "codex", { endedAt: 6000 + i, turnId: `cap-${i}` })).toBe(true);
    }
    expect(tracker.hasReportedTurn(codexA, "cap-0")).toBe(false);
    expect(tracker.hasReportedTurn(codexA, "cap-69")).toBe(true);
  });
});

describe("locateHookPlugin", () => {
  it("finds the plugin next to the sources and honours an override", () => {
    expect(locateHookPlugin({ env: {}, moduleUrl: new URL("./bridge.ts", `file:///${here.replace(/\\/g, "/")}/`).href })).toBe(PLUGIN);
    const custom = path.join(dir, "custom");
    mkdirSync(path.join(custom, ".claude-plugin"), { recursive: true });
    writeFileSync(path.join(custom, ".claude-plugin", "plugin.json"), "{}");
    expect(locateHookPlugin({ env: { NEX_CLI_PLUGIN_PATH: custom } })).toBe(path.resolve(custom));
  });

  it("finds the packaged layout beside client-node and gives null when there is none", () => {
    const packaged = path.join(dir, "out");
    mkdirSync(path.join(packaged, "client-node"), { recursive: true });
    mkdirSync(path.join(packaged, "cli-agents-plugin", ".claude-plugin"), { recursive: true });
    writeFileSync(path.join(packaged, "cli-agents-plugin", ".claude-plugin", "plugin.json"), "{}");
    const moduleUrl = new URL(`file:///${path.join(packaged, "client-node", "client-node.js").replace(/\\/g, "/")}`).href;
    expect(locateHookPlugin({ env: {}, moduleUrl })).toBe(path.join(packaged, "cli-agents-plugin"));
    const empty = new URL(`file:///${path.join(dir, "client-node", "x.js").replace(/\\/g, "/")}`).href;
    expect(locateHookPlugin({ env: {}, moduleUrl: empty })).toBeNull();
  });
});

describe("the plugin files", () => {
  const read = (...parts: string[]) => JSON.parse(readFileSync(path.join(PLUGIN, ...parts), "utf8"));

  it("intercepts questions before permission checks and leaves other tools on the permission path", () => {
    expect(read(".claude-plugin", "plugin.json")).toMatchObject({ name: "nexbot" });
    const hooks = read("hooks", "hooks.json").hooks;
    expect(Object.keys(hooks).sort()).toEqual(["PermissionRequest", "PostToolUse", "PreToolUse", "Stop"]);
    expect(hooks.PreToolUse[0]).toMatchObject({ matcher: "AskUserQuestion", hooks: [{ type: "command", timeout: 1800 }] });
    expect(hooks.PreToolUse[1]).toMatchObject({ matcher: "Bash|PowerShell|mcp__nexbot_cli__.*", hooks: [{ type: "command", timeout: 10 }] });
    for (const manifest of [hooks, JSON.parse(windowsHooksJson()).hooks]) {
      for (const tool of ["Edit", "Write", "MultiEdit", "NotebookEdit"]) {
        expect(manifest.PreToolUse.some(({ matcher }: { matcher: string }) => new RegExp(matcher).test(tool))).toBe(false);
      }
    }
    expect(hooks.PermissionRequest[0]).toMatchObject({ matcher: "*" });
    expect(hooks.PermissionRequest[0].hooks[0]).toMatchObject({ type: "command", timeout: 1800 });
    for (const [event, mode] of [["PreToolUse", "question"], ["PermissionRequest", "permission"], ["PostToolUse", "post"], ["Stop", "stop"]] as const) {
      const command: string = hooks[event][0].hooks[0].command;
      expect(command).toContain("${CLAUDE_PLUGIN_ROOT}/hooks/hook.mjs");
      expect(command).toContain(` ${mode}`);
      // without the variables nex_bot sets, the hook must do nothing
      expect(command).toContain('[ -z "$NEXBOT_HOOK_NODE" ] ||');
      expect(command.trim().endsWith("|| true")).toBe(true);
    }
  });

  it("has a Windows copy whose hooks run in PowerShell, do nothing without nex_bot and always exit 0", () => {
    const shipped = read("hooks", "hooks.json").hooks;
    const windows = JSON.parse(windowsHooksJson()).hooks;
    expect(Object.keys(windows).sort()).toEqual(Object.keys(shipped).sort());
    for (const [event, mode] of [["PreToolUse", "question"], ["PermissionRequest", "permission"], ["PostToolUse", "post"], ["Stop", "stop"]] as const) {
      const entry = windows[event][0].hooks[0];
      const original = shipped[event][0].hooks[0];
      expect(entry).toMatchObject({ type: "command", shell: "powershell", timeout: original.timeout });
      expect(entry.async).toBe(original.async);
      expect(windows[event][0].matcher).toBe(shipped[event][0].matcher);
      // the pipe makes Windows PowerShell wait for the GUI-subsystem client executable
      expect(entry.command).toBe(`if ($env:NEXBOT_HOOK_NODE) { $env:ELECTRON_RUN_AS_NODE = '1'; & $env:NEXBOT_HOOK_NODE "\${CLAUDE_PLUGIN_ROOT}/hooks/hook.mjs" ${mode} | Write-Output }; exit 0`);
    }
    expect(windows.PreToolUse[1].matcher).toBe(shipped.PreToolUse[1].matcher);
  });

  it("writes the Windows copy into the data directory and leaves other platforms on the shipped plugin", () => {
    expect(platformPlugin(PLUGIN, dir, "darwin")).toBe(PLUGIN);
    expect(platformPlugin(PLUGIN, dir, "linux")).toBe(PLUGIN);
    const copy = platformPlugin(PLUGIN, dir, "win32");
    expect(copy).toBe(path.join(dir, "cli-agents-plugin"));
    expect(readFileSync(path.join(copy, "hooks", "hooks.json"), "utf8")).toBe(windowsHooksJson());
    expect(readFileSync(path.join(copy, "hooks", "hook.mjs"), "utf8")).toBe(readFileSync(HOOK, "utf8"));
    expect(readFileSync(path.join(copy, ".claude-plugin", "plugin.json"), "utf8")).toBe(readFileSync(path.join(PLUGIN, ".claude-plugin", "plugin.json"), "utf8"));
    // a stale copy is brought up to date
    writeFileSync(path.join(copy, "hooks", "hooks.json"), "{}");
    expect(platformPlugin(PLUGIN, dir, "win32")).toBe(copy);
    expect(readFileSync(path.join(copy, "hooks", "hooks.json"), "utf8")).toBe(windowsHooksJson());
    // a source without the plugin files stays as it is
    expect(platformPlugin(path.join(dir, "missing"), dir, "win32")).toBe(path.join(dir, "missing"));
  });
});

// ---------------------------------------------------------------------------
// hook.mjs as Claude Code runs it

interface HookRun {
  stdout: Promise<string>;
  code: Promise<number | null>;
  kill: () => void;
}

function runHook(mode: string, input: unknown, env: Record<string, string | undefined>): HookRun {
  const child = spawn(process.execPath, [HOOK, mode], { env: { PATH: process.env.PATH, ...env }, stdio: ["pipe", "pipe", "ignore"] });
  child.stdin.on("error", () => undefined);
  child.stdin.end(typeof input === "string" ? input : JSON.stringify(input));
  let out = "";
  child.stdout.on("data", (chunk) => (out += chunk));
  const code = new Promise<number | null>((resolve) => child.on("close", resolve));
  return { stdout: code.then(() => out), code, kill: () => child.kill() };
}

const hookEnv = (server: HookServer, extra: Record<string, string> = {}) => ({ NEXBOT_HOOK_PIPE: server.pipe, NEXBOT_HOOK_TOKEN: server.tokenFor(REF), ...extra });

describe("hook.mjs", () => {
  it("leaves the native question available when the remote UI is offline and never intercepts other tools", async () => {
    const r = await started();
    const input = { ...QUESTION, hook_event_name: "PreToolUse" };
    expect(await runHook("question", { ...input, tool_name: "Bash" }, hookEnv(r.server)).stdout).toBe("");
    r.state.link = false;
    expect(await runHook("question", input, hookEnv(r.server)).stdout).toBe("");
    expect(r.server.pendingCount).toBe(0);
  });

  it("keeps waiting while its shell lives and leaves once the shell is gone, which closes the card", async () => {
    const r = await started();
    // a stand-in for the shell Claude Code runs the hook in: it starts hook.mjs, hands it the question and lives on
    const shell = spawn(process.execPath, ["-e", [
      'const { spawn } = require("node:child_process");',
      'const hook = spawn(process.execPath, [process.argv[1], "question"], { stdio: ["pipe", "ignore", "ignore"], env: process.env });',
      "hook.stdin.end(process.argv[2]);",
      "setInterval(() => {}, 1000);",
    ].join(" "), HOOK, JSON.stringify({ ...QUESTION, hook_event_name: "PreToolUse" })], { env: { PATH: process.env.PATH, ...hookEnv(r.server) }, stdio: "ignore" });
    const request = await until(() => r.requests()[0], "question");
    // past the first parent checks the card is still open
    await wait(2500);
    expect(r.messages.some((m) => m.type === "cli.request.resolved")).toBe(false);
    shell.kill();
    await until(() => r.messages.find((m) => m.type === "cli.request.resolved"), "resolved", 8000);
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "terminal" });
  });

  it("dismisses a pre-tool question without executing it", async () => {
    const r = await started();
    const run = runHook("question", { ...QUESTION, hook_event_name: "PreToolUse" }, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "question");
    r.server.answer({ id: request.id, decision: "deny" });
    expect(JSON.parse(await run.stdout).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "deny" });
  });
  it("prints the allow decision for a permission request", async () => {
    const r = await started();
    const run = runHook("permission", BASH, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "cli.request");
    expect(request).toMatchObject({ tool: "Bash", summary: "npm test" });
    r.server.answer({ id: request.id, decision: "allow" });
    expect(await run.code).toBe(0);
    expect(JSON.parse(await run.stdout)).toEqual({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision: { behavior: "allow" } } });
  });

  it("applies Claude Code's own suggestions for the session when the answer is always", async () => {
    const r = await started();
    const suggestions = [
      { type: "addRules", rules: [{ toolName: "Read", ruleContent: "//c/Temp/**" }], behavior: "allow", destination: "localSettings" },
      "not a rule",
    ];
    const run = runHook("permission", { ...BASH, permission_suggestions: suggestions }, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "cli.request");
    expect(request.always).toBe(true);
    r.server.answer({ id: request.id, decision: "allow", always: true });
    expect(JSON.parse(await run.stdout)).toEqual({
      hookSpecificOutput: {
        hookEventName: "PermissionRequest",
        decision: { behavior: "allow", updatedPermissions: [{ type: "addRules", rules: [{ toolName: "Read", ruleContent: "//c/Temp/**" }], behavior: "allow", destination: "session" }] },
      },
    });
  });

  it("prints the deny decision with the message", async () => {
    const r = await started();
    const run = runHook("permission", BASH, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "cli.request");
    r.server.answer({ id: request.id, decision: "deny", message: "Use the test runner" });
    expect(JSON.parse(await run.stdout)).toEqual({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision: { behavior: "deny", message: "Use the test runner" } } });
  });

  it("answers AskUserQuestion with updatedInput: the original input plus answers", async () => {
    const r = await started();
    const run = runHook("permission", QUESTION, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "cli.request");
    r.server.answer({ id: request.id, decision: "allow", answers: { "Which database?": "SQLite" } });
    expect(JSON.parse(await run.stdout)).toEqual({
      hookSpecificOutput: {
        hookEventName: "PermissionRequest",
        decision: { behavior: "allow", updatedInput: { ...QUESTION.tool_input, answers: { "Which database?": "SQLite" } } },
      },
    });
  });

  it("prints ASCII only, so PowerShell's console code page cannot garble a Chinese answer", async () => {
    const r = await started();
    const input = { ...QUESTION, tool_input: { questions: [{ question: "用哪个数据库？", options: [{ label: "本地 SQLite" }, { label: "Postgres" }] }] } };
    const run = runHook("permission", input, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "cli.request");
    r.server.answer({ id: request.id, decision: "allow", answers: { "用哪个数据库？": "本地 SQLite" } });
    const stdout = await run.stdout;
    expect(stdout).toMatch(/^[\x20-\x7e]*$/);
    expect(JSON.parse(stdout).hookSpecificOutput.decision.updatedInput.answers).toEqual({ "用哪个数据库？": "本地 SQLite" });
  });

  it("prints nothing and exits 0 when the variables are missing, the bridge is not there, the token is wrong or the input is not JSON", async () => {
    const r = await started();
    const gone = path.join(dir, "no-such.sock");
    const cases: Array<[string, Record<string, string | undefined>, unknown]> = [
      ["no variables", {}, BASH],
      ["no node variable is a shell matter; no token", { NEXBOT_HOOK_PIPE: r.server.pipe }, BASH],
      ["nobody listens", { NEXBOT_HOOK_PIPE: process.platform === "win32" ? "\\\\.\\pipe\\nexbot-test-absent" : gone, NEXBOT_HOOK_TOKEN: "x.y" }, BASH],
      ["wrong token", { NEXBOT_HOOK_PIPE: r.server.pipe, NEXBOT_HOOK_TOKEN: "x.y" }, BASH],
      ["not json", hookEnv(r.server), "this is not json"],
      ["json that is not an object", hookEnv(r.server), "[1,2]"],
    ];
    for (const [label, env, input] of cases) {
      const run = runHook("permission", input, env);
      expect(await run.code, label).toBe(0);
      expect(await run.stdout, label).toBe("");
    }
    expect(r.requests()).toHaveLength(0);
    // an unknown mode does nothing either
    const odd = runHook("bogus", BASH, hookEnv(r.server));
    expect(await odd.code).toBe(0);
    expect(await odd.stdout).toBe("");
  });

  it("prints nothing when the answer does not fit the question", async () => {
    // A bridge that allows a question without answers must not make Claude Code run the tool unanswered.
    const server = net.createServer((socket) => {
      socket.on("data", () => socket.end(JSON.stringify({ v: 1, decision: "allow" }) + "\n"));
    });
    const pipe = process.platform === "win32" ? `\\\\.\\pipe\\nexbot-test-${process.pid}-${Date.now()}` : path.join(dir, "fake.sock");
    await new Promise<void>((resolve) => server.listen(pipe, resolve));
    try {
      const run = runHook("permission", QUESTION, { NEXBOT_HOOK_PIPE: pipe, NEXBOT_HOOK_TOKEN: "a.b" });
      expect(await run.code).toBe(0);
      expect(await run.stdout).toBe("");
    } finally {
      await new Promise((resolve) => server.close(resolve));
    }
  });

  it("gives up by itself after NEXBOT_HOOK_TIMEOUT_MS and leaves the prompt to the terminal", async () => {
    const r = await started();
    const run = runHook("permission", BASH, hookEnv(r.server, { NEXBOT_HOOK_TIMEOUT_MS: "300" }));
    const request = await until(() => r.requests()[0], "cli.request");
    expect(await run.code).toBe(0);
    expect(await run.stdout).toBe("");
    await until(() => r.messages.find((m) => m.type === "cli.request.resolved"), "the card closes");
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "terminal" });
  });

  it("closes the card when Claude Code ends the hook", async () => {
    const r = await started();
    const run = runHook("permission", BASH, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "cli.request");
    run.kill();
    await run.code;
    await until(() => r.messages.find((m) => m.type === "cli.request.resolved"), "the card closes");
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "terminal" });
  });

  it("forwards PostToolUse and Stop and prints nothing", async () => {
    const r = await started();
    const run = runHook("permission", BASH, hookEnv(r.server));
    const request = await until(() => r.requests()[0], "cli.request");
    const post = runHook("post", { hook_event_name: "PostToolUse", tool_name: "Bash", tool_use_id: "toolu_1", tool_input: { command: "npm test" }, tool_response: { huge: "x".repeat(50_000) } }, hookEnv(r.server));
    expect(await post.code).toBe(0);
    expect(await post.stdout).toBe("");
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "terminal" });
    await run.code;

    const stop = runHook("stop", { hook_event_name: "Stop", session_id: "s" }, hookEnv(r.server));
    expect(await stop.code).toBe(0);
    expect(await stop.stdout).toBe("");
    expect(r.messages.filter((m) => m.type === "cli.turn")).toHaveLength(1);
  });

  it("blocks direct agent CLI bypasses in nex_pre (even when oversized) and auto-allows nex MCP tools within workspace", async () => {
    let guarded = true;
    let worker = false;
    const r = await started({
      allowNexInAsk: () => true,
      teamGuard: () => guarded,
      isWorker: () => worker,
      sessionCwd: () => dir,
    });
    const env = hookEnv(r.server);

    // Direct CLI bypass denied on Bash & PowerShell, including commands exceeding hook.mjs's 2000-char string cap
    const denied = await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: 'agy "review this"' } }, env).stdout;
    expect(JSON.parse(denied).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: expect.stringContaining("nex start agy"),
    });

    const deniedPs = await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "PowerShell",
      tool_input: { command: `& "C:\\Users\\jay\\AppData\\Local\\Programs\\agy.exe" "review ${"x".repeat(2500)}"` },
    }, env).stdout;
    expect(JSON.parse(deniedPs).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: expect.stringContaining("--cwd"),
    });

    // Direct CLI bypass placed AFTER the 2000-char slim() threshold is still detected and denied
    const deniedTail = await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "Bash",
      tool_input: { command: `echo ${"a".repeat(2500)}; agy "review tail"` },
    }, env).stdout;
    expect(JSON.parse(deniedTail).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: expect.stringContaining("nex start agy"),
    });

    // Direct CLI bypass placed in the middle of a >256 KB command (or heavy JSON-escaped payload) is still caught within LINE_LIMIT
    const deniedMiddle = await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "Bash",
      tool_input: { command: `echo "${"a".repeat(150_000)}"; agy "review middle"; echo "${"b".repeat(150_000)}"` },
    }, env).stdout;
    expect(JSON.parse(deniedMiddle).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: expect.stringContaining("nex start agy"),
    });

    const deniedEscaped = await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "Bash",
      tool_input: { command: `echo "${"\u0001".repeat(100_000)}"; agy "review escaped"` },
    }, env).stdout;
    expect(JSON.parse(deniedEscaped).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: expect.stringContaining("nex start agy"),
    });

    // Huge quoted string containing `; agy review` as literal text must NOT false-positive
    expect(await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "Bash",
      tool_input: { command: `echo "${"a".repeat(150_000)}; agy review"` },
    }, env).stdout).toBe("");

    // Huge quoted executable invocation (`& "C:\...\agy.exe" "<150KB>"`) is still denied
    const deniedHugeQuotedExe = await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "PowerShell",
      tool_input: { command: `& "C:\\Users\\jay\\agy.exe" "review ${"a".repeat(150_000)}"` },
    }, env).stdout;
    expect(JSON.parse(deniedHugeQuotedExe).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
    });

    // Huge unquoted env prefix before an absolute CLI path or shell wrapper is still denied
    const deniedHugeEnvAbs = await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "Bash",
      tool_input: { command: `env VAR=${"a".repeat(150_000)} /opt/bin/agy.exe review` },
    }, env).stdout;
    expect(JSON.parse(deniedHugeEnvAbs).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
    });

    const deniedHugeEnvBash = await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "Bash",
      tool_input: { command: `env VAR=${"a".repeat(150_000)} bash -c "agy review"` },
    }, env).stdout;
    expect(JSON.parse(deniedHugeEnvBash).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
    });

    // Safe inspection/admin invocations pass through untouched
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "agy --version" } }, env).stdout).toBe("");
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "claude mcp list" } }, env).stdout).toBe("");

    // Mounted nexbot_cli MCP tools auto-allow in ask mode, except out-of-workspace nex_start.cwd and removed tools
    const allowMcp = await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", title: "review", body: "check" } }, env).stdout;
    expect(JSON.parse(allowMcp).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    const allowDevices = await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_devices", tool_input: {} }, env).stdout;
    expect(JSON.parse(allowDevices).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    const allowRemoteAgents = await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_agents", tool_input: { device: "Mac Air" } }, env).stdout;
    expect(JSON.parse(allowRemoteAgents).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    const allowRemoteModels = await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_models", tool_input: { agent: "codex", device: "Mac Air" } }, env).stdout;
    expect(JSON.parse(allowRemoteModels).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    // Remote nex_start with `device` must NOT auto-allow in ask mode
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", device: "Mac Air", cwd: "~/repo", title: "remote", body: "check" } }, env).stdout).toBe("");
    // nex_start with `--in here` / `--in worktree` auto-allows, while `--in <worker>` or invalid `in`/`device`/`cwd` passes
    expect(JSON.parse(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", in: "here", title: "local", body: "check" } }, env).stdout).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    expect(JSON.parse(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", in: "worktree", title: "wt", body: "check" } }, env).stdout).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", in: "codex-1", title: "reuse", body: "check" } }, env).stdout).toBe("");
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", device: "", title: "empty-dev", body: "check" } }, env).stdout).toBe("");
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", cwd: ` ${dir} `, title: "padded-cwd", body: "check" } }, env).stdout).toBe("");
    // hook.mjs slim() preserves device/cwd/in beyond MAX_ITEMS (50) and flags oversized target fields (>2000 chars)
    const manyFields: Record<string, unknown> = {};
    for (let i = 0; i < 60; i++) manyFields[`pad_${i}`] = "v";
    expect(await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "mcp__nexbot_cli__nex_start",
      tool_input: { ...manyFields, agent: "agy", in: "codex-1", title: "pad-in", body: "check" },
    }, env).stdout).toBe("");
    expect(await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "mcp__nexbot_cli__nex_start",
      tool_input: { ...manyFields, agent: "agy", device: "Mac Air", title: "pad-dev", body: "check" },
    }, env).stdout).toBe("");
    expect(await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "mcp__nexbot_cli__nex_start",
      tool_input: { agent: "agy", in: "x".repeat(2500), title: "huge-in", body: "check" },
    }, env).stdout).toBe("");
    // Oversized body with safe local target still auto-allows
    expect(JSON.parse(await runHook("nex_pre", {
      hook_event_name: "PreToolUse",
      tool_name: "mcp__nexbot_cli__nex_start",
      tool_input: { agent: "agy", in: "here", title: "huge-body", body: "b".repeat(2500) },
    }, env).stdout).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    // CLI ask-mode guards: safe here/worktree allow; `--in <worker>`, duplicate/ambiguous/empty-quoted flags conservatively pass
    expect(JSON.parse(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: 'nex start codex --in here --title t --text b' } }, env).stdout).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    expect(JSON.parse(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: 'nex start codex --in worktree --title t --text b' } }, env).stdout).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    for (const unsafeCmd of [
      'nex start codex --in codex-1 --title t --text b',
      'nex start codex --in here --in codex-1 --title t --text b',
      'nex start codex --device "Mac Air" --cwd ~/repo --title t --text b',
      'nex start codex --cwd "" --title t --text b',
      'nex start codex --unknown flag --title t --text b',
    ]) {
      expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: unsafeCmd } }, env).stdout, unsafeCmd).toBe("");
    }
    const allowMcpInsideCwd = await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", title: "review", body: "check", cwd: dir } }, env).stdout;
    expect(JSON.parse(allowMcpInsideCwd).hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    const outsideDir = mkdtempSync(path.join(os.tmpdir(), "nex-hooks-out-"));
    try {
      expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_start", tool_input: { agent: "agy", title: "review", body: "check", cwd: outsideDir } }, env).stdout).toBe("");
    } finally {
      rmSync(outsideDir, { recursive: true, force: true });
    }
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "mcp__nexbot_cli__nex_open", tool_input: { agent: "agy" } }, env).stdout).toBe("");

    // Worker gets a worker-specific deny reason
    worker = true;
    const workerDenied = await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: 'codex exec "help"' } }, env).stdout;
    expect(JSON.parse(workerDenied).hookSpecificOutput).toMatchObject({
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: expect.stringContaining("协作工人"),
    });

    // When collaboration dispatch is turned off, direct CLI invocations are not blocked
    guarded = false;
    expect(await runHook("nex_pre", { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: 'agy "review this"' } }, env).stdout).toBe("");
  });
});

describe("Stage 2: Persistent quiet HTTP hook fallback & resolveAllAsGone (R09 / S2.33 / S2.39)", () => {
  it("persists per-scope quiet HTTP fallback ports in v2 hook-http.json, preserves saved port on conflict, and isolates A -> B -> A", async () => {
    const messages: DeviceCliMessage[] = [];
    const emit = (message: DeviceCliMessage) => { messages.push(message); return true; };
    const turns = new TurnTracker(emit);
    const controlledRanges = async () => ({ dynamic: { start: 49152, end: 65535 }, excluded: [] });
    const makeScoped = (scopeKey: string) =>
      new HookServer({
        dir,
        socketDir: dir,
        enableHttpFallback: true,
        scopeKey,
        rebindDelaysMs: [0, 5],
        portRanges: controlledRanges,
        emit,
        turns,
        active: () => true,
        linked: () => true,
        isLive: (ref) => ref === REF,
      });

    // 1. Scope A binds and persists its quiet HTTP port in v2 scope map.
    const firstA = makeScoped("scope-hook-A");
    servers.push(firstA);
    await firstA.start();
    const portA = firstA.httpPort;
    expect(portA).toEqual(expect.any(Number));
    const saved1 = JSON.parse(readFileSync(path.join(dir, "hook-http.json"), "utf8")) as {
      version: number;
      scopes: Record<string, { port: number }>;
    };
    expect(saved1.version).toBe(2);
    expect(saved1.scopes["scope-hook-A"]?.port).toBe(portA);
    await firstA.close();

    // 2. Scope A conflict: hold `portA` occupied -> fallback binds a temporary port, reports conflict,
    //    preserves `scopes["scope-hook-A"].port === portA`, AND records the temporary fallback port in `fallbackPorts`
    //    so conflict-era terminals ALSO remain reachable after restart (S2.33)!
    const blocker = net.createServer();
    await new Promise<void>((resolve, reject) => {
      blocker.once("error", reject);
      blocker.listen(portA!, "127.0.0.1", () => resolve());
    });
    let conflictFallbackPort: number | null = null;
    try {
      const conflictedA = makeScoped("scope-hook-A");
      servers.push(conflictedA);
      await conflictedA.start();
      conflictFallbackPort = conflictedA.httpPort;
      expect(conflictFallbackPort).toEqual(expect.any(Number));
      expect(conflictFallbackPort).not.toBe(portA);
      expect(conflictedA.httpPortConflict).toEqual({
        scopeKey: "scope-hook-A",
        expectedPort: portA,
        activePort: conflictFallbackPort,
      });
      const savedDuringConflict = JSON.parse(readFileSync(path.join(dir, "hook-http.json"), "utf8")) as {
        version: number;
        scopes: Record<string, { port: number; fallbackPorts?: number[] }>;
      };
      expect(savedDuringConflict.scopes["scope-hook-A"]?.port).toBe(portA);
      expect(savedDuringConflict.scopes["scope-hook-A"]?.fallbackPorts).toContain(conflictFallbackPort);
      await conflictedA.close();
    } finally {
      await new Promise<void>((resolve) => blocker.close(() => resolve()));
    }

    // 3. Scope B picks a distinct port (avoiding A's reserved primary AND fallback ports) while preserving A's entry!
    const serverB = makeScoped("scope-hook-B");
    servers.push(serverB);
    await serverB.start();
    expect(serverB.httpPort).toEqual(expect.any(Number));
    expect(serverB.httpPort).not.toBe(portA);
    expect(serverB.httpPort).not.toBe(conflictFallbackPort);
    const savedWithB = JSON.parse(readFileSync(path.join(dir, "hook-http.json"), "utf8")) as {
      version: number;
      scopes: Record<string, { port: number; fallbackPorts?: number[] }>;
    };
    expect(savedWithB.scopes["scope-hook-A"]?.port).toBe(portA);
    expect(savedWithB.scopes["scope-hook-A"]?.fallbackPorts).toContain(conflictFallbackPort);
    expect(savedWithB.scopes["scope-hook-B"]?.port).toBe(serverB.httpPort);
    await serverB.close();

    // 4. Restart Scope A (A -> B -> A) -> cleanly rebinds BOTH its original `portA` AND its conflict-era `conflictFallbackPort` (S2.33)!
    const restoredA = makeScoped("scope-hook-A");
    servers.push(restoredA);
    await restoredA.start();
    expect(restoredA.httpPort).toBe(portA);
    expect(restoredA.httpPorts).toContain(portA);
    expect(restoredA.httpPorts).toContain(conflictFallbackPort);
    expect(restoredA.httpPortConflict).toBeNull();
    await restoredA.close();
  });

  it("discards and closes a paused scope-A HookServer start when bridge switches to scope B mid-startup (S2.33)", async () => {
    let releaseStartA!: () => void;
    let startACalled!: () => void;
    const startAGate = new Promise<void>((resolve) => { releaseStartA = resolve; });
    const startAStarted = new Promise<void>((resolve) => { startACalled = resolve; });
    const created: Array<{ scopeKey: string; closed: boolean; server: HookServer }> = [];

    const bridge = new CliAgentBridge({
      dir,
      hookSocketDir: dir,
      pluginDir: PLUGIN,
      claudeDirs: [path.join(dir, "claude")],
      codexHomes: [path.join(dir, "codex")],
      zcodeHomes: [path.join(dir, "zcode")],
      agyDir: path.join(dir, "agy"),
      homedir: dir,
      resolveCli: async () => null,
      housekeeping: false,
      sweepHerdrCores: false,
      createHookServer: (opts) => {
        const real = new HookServer({ ...opts, enableHttpFallback: false });
        const rec = { scopeKey: real.scopeKey, closed: false, server: real };
        created.push(rec);
        const origStart = real.start.bind(real);
        const origClose = real.close.bind(real);
        real.close = async () => {
          rec.closed = true;
          await origClose();
        };
        if (created.length === 1) {
          real.start = async () => {
            startACalled();
            await startAGate;
            await origStart();
          };
        }
        return real;
      },
    });
    try {
      bridge.setScope("https://core-a.test", "core-A", { deviceId: "dev-A" });
      // Trigger async ensureHooks() for scope A via link() and wait until A's start() pauses.
      bridge.link({ json: () => true, binary: () => true });
      await startAStarted;
      expect(created).toHaveLength(1);

      // Switch to scope B BEFORE scope A's HookServer.start() finishes!
      bridge.setScope("https://core-b.test", "core-B", { deviceId: "dev-B" });
      bridge.link({ json: () => true, binary: () => true });
      await until(() => created.length === 2, "scope B hook server constructed");

      // Release scope A's paused start() and verify A's server is closed and NEVER committed to B.
      releaseStartA();
      await until(() => created[0]!.closed, "stale scope A hook server closed");
      expect(created[0]!.scopeKey).not.toBe(created[1]!.scopeKey);
      expect(created[1]!.closed).toBe(false);
    } finally {
      await bridge.detach();
    }
  });

  it("reuses persisted fallback ports on repeated conflicts, preserves >8 fallbacks without eviction, and refuses unpersisted HTTP ports (S2.33)", async () => {
    const messages: DeviceCliMessage[] = [];
    const emit = (message: DeviceCliMessage) => { messages.push(message); return true; };
    const turns = new TurnTracker(emit);
    const makeScoped = (scopeKey: string, stateDir = dir) =>
      new HookServer({
        dir: stateDir,
        socketDir: dir,
        platform: "win32",
        enableHttpFallback: true,
        rebindDelaysMs: [0],
        portRanges: async () => ({ dynamic: { start: 49_152, end: 65_535 }, excluded: [] }),
        scopeKey,
        emit,
        turns,
        active: () => true,
        linked: () => true,
        isLive: (ref) => ref === REF,
      });

    // 1. Seed a primary port and 9 distinct historical fallback ports -> none of the 9 (including the 1st!) may be truncated!
    const blockerPrimary = net.createServer();
    await new Promise<void>((resolve) => blockerPrimary.listen(0, "127.0.0.1", () => resolve()));
    const primaryPort = (blockerPrimary.address() as net.AddressInfo).port;
    const reserveSockets: net.Server[] = [];
    const historicalFallbacks: number[] = [];
    try {
      for (let i = 0; i < 9; i += 1) {
        const s = net.createServer();
        await new Promise<void>((resolve) => s.listen(0, "127.0.0.1", () => resolve()));
        historicalFallbacks.push((s.address() as net.AddressInfo).port);
        reserveSockets.push(s);
      }
      // Close all 9 reserved fallback ports so HookServer can rebind them.
      for (const s of reserveSockets) await new Promise<void>((resolve) => s.close(() => resolve()));
      reserveSockets.length = 0;

      const stateFile = path.join(dir, "hook-http.json");
      writeFileSync(
        stateFile,
        JSON.stringify({
          version: 2,
          scopes: {
            "scope-many-fb": {
              port: primaryPort,
              updatedAt: Date.now(),
              fallbackPorts: historicalFallbacks,
            },
          },
        }),
      );

      // Start while primaryPort is STILL occupied -> MUST reuse an existing registered fallback port (NOT allocate a brand-new one)
      // AND rebind ALL 9 historical fallbacks including the very first one!
      const s1 = makeScoped("scope-many-fb");
      servers.push(s1);
      await s1.start();
      expect(historicalFallbacks).toContain(s1.httpPort!);
      expect(s1.httpPorts).toContain(historicalFallbacks[0]!);
      for (const fb of historicalFallbacks) {
        expect(s1.httpPorts).toContain(fb);
      }
      await s1.close();

      // 2. Persistence write failure: if `hook-http.json` is an existing directory so rename fails,
      //    HookServer MUST NOT publish an unpersisted HTTP fallback port!
      const badDir = mkdtempSync(path.join(os.tmpdir(), "nexbot-hooks-ro-"));
      try {
        mkdirSync(path.join(badDir, "hook-http.json"), { recursive: true });
        const unpersisted = makeScoped("scope-unpersisted", badDir);
        servers.push(unpersisted);
        await unpersisted.start();
        expect(unpersisted.httpPort).toBeNull();
        expect(unpersisted.httpUrl).toBeNull();
        await unpersisted.close();
      } finally {
        rmSync(badDir, { recursive: true, force: true });
      }
    } finally {
      for (const s of reserveSockets) await new Promise<void>((resolve) => s.close(() => resolve()));
      await new Promise<void>((resolve) => blockerPrimary.close(() => resolve()));
    }
  });

  it("keeps HTTP fallback disabled by default on non-Windows platforms when enableHttpFallback is omitted (S2.39)", async () => {
    const messages: DeviceCliMessage[] = [];
    const emit = (message: DeviceCliMessage) => { messages.push(message); return true; };
    const turns = new TurnTracker(emit);
    const unixOnly = new HookServer({
      dir,
      // Keep Linux fallback defaults while using the host's IPC namespace.
      // The unique secret in this test's temporary dir isolates the pipe name.
      socketDir: process.platform === "win32" ? "\\\\.\\pipe\\" : dir,
      platform: "linux",
      scopeKey: "scope-linux-default",
      emit,
      turns,
      active: () => true,
      linked: () => true,
      isLive: (ref) => ref === REF,
    });
    servers.push(unixOnly);
    await unixOnly.start();
    expect(unixOnly.endpointStatus()).toMatchObject({ listening: true, httpEnabled: false });
    expect(unixOnly.httpPort).toBeNull();
    expect(unixOnly.httpUrl).toBeNull();
    await unixOnly.close();
  });

  it("resolves all open pending approval cards with by='gone' via resolveAllAsGone()", async () => {
    const r = await started();
    const conn = talk(r.server.pipe, permission(r.server.tokenFor(REF), BASH));
    const request = await until(() => r.requests()[0], "cli.request");
    expect(r.server.pendingCount).toBe(1);

    const closed = r.server.resolveAllAsGone();
    expect(closed).toBe(1);
    expect(r.server.pendingCount).toBe(0);
    expect(await conn.reply).toEqual({ v: 1, decision: "pass" });
    expect(r.messages.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "gone" });
  });
});

describe("Stage 3 endpoint reclamation & collaborative write idempotency (R09)", () => {
  it("reports HookServer endpointStatus reclaimed=true on exact HTTP port rebind and reclaimed=false on squatter conflict", async () => {
    const messages: DeviceCliMessage[] = [];
    const emit = (message: DeviceCliMessage) => { messages.push(message); return true; };
    const turns = new TurnTracker(emit);
    const makeScoped = () =>
      new HookServer({
        dir,
        socketDir: dir,
        platform: "win32",
        scopeKey: "scope-ep-reclaim",
        enableHttpFallback: true,
        emit,
        turns,
        active: () => true,
        linked: () => true,
        isLive: (ref) => ref === REF,
      });

    const first = makeScoped();
    servers.push(first);
    await first.start();
    const savedPort = first.httpPort!;
    expect(savedPort).toBeGreaterThan(0);
    expect(first.endpointStatus()).toMatchObject({ listening: true, actualHttpPort: savedPort, reclaimed: true });
    await first.close();

    // Restart with port free -> exact port reclaimed!
    const second = makeScoped();
    servers.push(second);
    await second.start();
    expect(second.endpointStatus()).toMatchObject({
      listening: true,
      actualHttpPort: savedPort,
      expectedHttpPort: savedPort,
      reclaimed: true,
    });
    await second.close();

    // Occupy savedPort -> restart falls back and MUST report reclaimed=false so coordinator refuses silent cutover!
    const squatter = net.createServer();
    await new Promise<void>((resolve) => squatter.listen(savedPort, "127.0.0.1", resolve));
    try {
      const third = makeScoped();
      servers.push(third);
      await third.start();
      const status = third.endpointStatus();
      expect(status.listening).toBe(true);
      expect(status.expectedHttpPort).toBe(savedPort);
      expect(status.actualHttpPort).not.toBe(savedPort);
      expect(status.reclaimed).toBe(false);
      await third.close();
    } finally {
      await new Promise<void>((resolve) => squatter.close(() => resolve()));
    }
  });

  it("hook.mjs retries retryable pre-write/server-retryable errors with invariant requestId and NEVER auto-retries after write-out (R09)", async () => {
    const runHook = (pipePath: string, token: string, extraEnv: Record<string, string> = {}) =>
      new Promise<{ code: number; stdout: string }>((resolve) => {
        const child = spawn(process.execPath, [HOOK, "permission"], {
          env: { ...process.env, NEXBOT_HOOK_PIPE: pipePath, NEXBOT_HOOK_TOKEN: token, NEXBOT_HOOK_TIMEOUT_MS: "2500", ...extraEnv },
          stdio: ["pipe", "pipe", "pipe"],
          windowsHide: true,
        });
        let stdout = "";
        child.stdout.on("data", (chunk) => { stdout += chunk.toString("utf8"); });
        child.on("close", (code) => resolve({ code: code ?? 1, stdout }));
        child.stdin.end(JSON.stringify(BASH));
      });

    // 1. Server replies `{ retryable: true }` first, then `{ decision: "allow" }` -> same `requestId` across retries!
    const pipeRetry = process.platform === "win32"
      ? `\\\\.\\pipe\\nex-hook-s3-retry-${process.pid}-${Date.now()}`
      : path.join(dir, "retry.sock");
    const seenRequestIds: string[] = [];
    const retryServer = net.createServer((socket) => {
      let buf = "";
      socket.setEncoding("utf8");
      socket.on("data", (chunk: string) => {
        buf += chunk;
        const nl = buf.indexOf("\n");
        if (nl < 0) return;
        const msg = JSON.parse(buf.slice(0, nl)) as { requestId?: string };
        if (msg.requestId) seenRequestIds.push(msg.requestId);
        if (seenRequestIds.length === 1) {
          socket.end(JSON.stringify({ v: 1, retryable: true }) + "\n");
        } else {
          socket.end(JSON.stringify({ v: 1, decision: "allow" }) + "\n");
        }
      });
    });
    await new Promise<void>((resolve) => retryServer.listen(pipeRetry, resolve));
    try {
      const res = await runHook(pipeRetry, "tok-retry");
      expect(res.code).toBe(0);
      expect(seenRequestIds).toHaveLength(2);
      expect(seenRequestIds[0]).toBe(seenRequestIds[1]);
      expect(JSON.parse(res.stdout)).toMatchObject({
        hookSpecificOutput: { decision: { behavior: "allow" } },
      });
    } finally {
      await new Promise<void>((resolve) => retryServer.close(() => resolve()));
    }

    // 2. Post-write disconnect: server receives written payload and destroys socket -> ZERO automatic retry!
    const pipeDrop = process.platform === "win32"
      ? `\\\\.\\pipe\\nex-hook-s3-drop-${process.pid}-${Date.now()}`
      : path.join(dir, "drop.sock");
    let dropHits = 0;
    const dropServer = net.createServer((socket) => {
      let buf = "";
      socket.setEncoding("utf8");
      socket.on("data", (chunk: string) => {
        buf += chunk;
        if (buf.includes("\n")) {
          dropHits += 1;
          socket.destroy();
        }
      });
    });
    await new Promise<void>((resolve) => dropServer.listen(pipeDrop, resolve));
    try {
      const res = await runHook(pipeDrop, "tok-drop");
      expect(res.code).toBe(0);
      expect(res.stdout.trim()).toBe("");
      expect(dropHits).toBe(1);
    } finally {
      await new Promise<void>((resolve) => dropServer.close(() => resolve()));
    }
  });

  it("nex.mjs retries HTTP 503 with invariant requestId within budget, and returns explicit unknown (exit 2) with ZERO blind retry after post-write drop (R09)", async () => {
    const teamPaths = ensureTeamBin(dir, process.execPath);
    const nexScript = path.join(teamPaths.binDir, "nex.mjs");

    const runNex = (httpUrl: string, args: string[]) =>
      new Promise<{ code: number; stdout: string; stderr: string }>((resolve) => {
        const child = spawn(process.execPath, [nexScript, ...args], {
          env: {
            ...process.env,
            NEX_HTTP: httpUrl,
            NEX_SESSION: "tok-team",
            NEX_PIPE: "",
          },
          stdio: ["ignore", "pipe", "pipe"],
          windowsHide: true,
        });
        let stdout = "";
        let stderr = "";
        child.stdout.on("data", (c) => { stdout += c.toString("utf8"); });
        child.stderr.on("data", (c) => { stderr += c.toString("utf8"); });
        child.on("close", (code) => resolve({ code: code ?? 1, stdout, stderr }));
      });

    // 1. Pre-execution HTTP 503 `{ retryable: true }` -> retries with exact same `requestId` and succeeds on attempt 2!
    const retryIds: string[] = [];
    const retryHttp = http.createServer((req, res) => {
      const chunks: Buffer[] = [];
      req.on("data", (c: Buffer) => chunks.push(c));
      req.on("end", () => {
        const body = JSON.parse(Buffer.concat(chunks).toString("utf8")) as { requestId?: string };
        if (body.requestId) retryIds.push(body.requestId);
        if (retryIds.length === 1) {
          res.writeHead(503, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ ok: false, error: "draining", data: { retryable: true } }));
          return;
        }
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ ok: true, text: "已送达", requestId: body.requestId }));
      });
    });
    await new Promise<void>((resolve) => retryHttp.listen(0, "127.0.0.1", resolve));
    const retryAddr = retryHttp.address();
    if (!retryAddr || typeof retryAddr === "string") throw new Error("bad addr");
    try {
      const okRes = await runNex(`http://127.0.0.1:${retryAddr.port}`, ["send", "agy-1", "--text", "hello"]);
      expect(okRes.code).toBe(0);
      expect(okRes.stdout).toContain("已送达");
      expect(retryIds).toHaveLength(2);
      expect(retryIds[0]).toBe(retryIds[1]);
    } finally {
      await new Promise<void>((resolve) => retryHttp.close(() => resolve()));
    }

    // 2. Post-write disconnect: server receives body and destroys socket -> ZERO automatic retry, exit code 2, explicit `unknown` + `requestId`!
    const dropIds: string[] = [];
    const dropHttp = http.createServer((req) => {
      const chunks: Buffer[] = [];
      req.on("data", (c: Buffer) => chunks.push(c));
      req.on("end", () => {
        const body = JSON.parse(Buffer.concat(chunks).toString("utf8")) as { requestId?: string };
        if (body.requestId) dropIds.push(body.requestId);
        req.socket.destroy();
      });
    });
    await new Promise<void>((resolve) => dropHttp.listen(0, "127.0.0.1", resolve));
    const dropAddr = dropHttp.address();
    if (!dropAddr || typeof dropAddr === "string") throw new Error("bad addr");
    try {
      const unkJsonRes = await runNex(`http://127.0.0.1:${dropAddr.port}`, ["send", "agy-1", "--text", "do-not-dup", "--json"]);
      expect(dropIds).toHaveLength(1);
      expect(unkJsonRes.code).toBe(2);
      expect(JSON.parse(unkJsonRes.stdout)).toMatchObject({
        ok: false,
        status: "unknown",
        uncertain: true,
        requestId: dropIds[0]!,
      });

      const unkTextRes = await runNex(`http://127.0.0.1:${dropAddr.port}`, ["send", "agy-1", "--text", "do-not-dup-text"]);
      expect(dropIds).toHaveLength(2);
      expect(unkTextRes.code).toBe(2);
      expect(unkTextRes.stderr).toContain("操作结果未知");
      expect(unkTextRes.stderr).toContain(dropIds[1]!);
    } finally {
      await new Promise<void>((resolve) => dropHttp.close(() => resolve()));
    }
  });
});

describe("Stage B1 native token isolation and pipe/HTTP parity", () => {
  async function startTeamServer(options: Partial<HookServerOptions>): Promise<HookServer> {
    const emit = () => true;
    const server = new HookServer({
      dir,
      socketDir: dir,
      enableHttpFallback: true,
      emit,
      turns: new TurnTracker(emit),
      active: () => true,
      isLive: ref => ref === REF || ref === WORKER,
      ...options,
    });
    servers.push(server);
    await server.start();
    return server;
  }

  function postJson(url: string, token: string, payload: unknown): Promise<{ status: number; body: Record<string, unknown> }> {
    return new Promise((resolve, reject) => {
      const parsed = new URL(url);
      const raw = JSON.stringify(payload);
      const req = http.request(
        {
          hostname: parsed.hostname,
          port: parsed.port,
          path: parsed.pathname,
          method: "POST",
          headers: {
            "Content-Type": "application/json; charset=utf-8",
            "Content-Length": Buffer.byteLength(raw),
            Authorization: `Bearer ${token}`,
          },
        },
        (res) => {
          const chunks: Buffer[] = [];
          res.on("data", (chunk: Buffer) => chunks.push(chunk));
          res.on("end", () => {
            try {
              resolve({ status: res.statusCode ?? 0, body: JSON.parse(Buffer.concat(chunks).toString("utf8")) as Record<string, unknown> });
            } catch (error) {
              reject(error);
            }
          });
        },
      );
      req.on("error", reject);
      req.end(raw);
    });
  }

  it("snapshots the authenticated binding before queueing and preserves it for duplicate submissions", async () => {
    const forwarded: Array<{ requestId?: string; args: Record<string, unknown> }> = [];
    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    const server = await startTeamServer({
      teamCall: async (_ref, _command, args, requestId) => {
        forwarded.push({ requestId, args });
        if (requestId === "original" && forwarded.length <= 2) await gate;
        return { ok: true };
      },
    });
    const unbound = server.sessionTokenFor(WORKER);
    const report = { v: 1, kind: "team", command: "report", requestId: "original", args: { outcome: "succeeded" } };
    server.bindTeamWorker(WORKER, "first");
    const token = server.sessionTokenFor(WORKER);
    const first = talk(server.pipe, { ...report, token }).reply;
    const duplicate = postJson(`${server.httpUrl}/team`, token, report);
    try {
      await until(() => forwarded.length === 2, "original requests staged");
      server.bindTeamWorker(WORKER, "second");
      expect(await talk(server.pipe, { ...report, token }).reply).toMatchObject({ ok: false });
      expect((await postJson(`${server.httpUrl}/team`, unbound, report)).status).toBe(401);
      expect(await postJson(`${server.httpUrl}/team`, server.sessionTokenFor(WORKER), {
        command: "task", requestId: "next", args: {},
      })).toMatchObject({ body: { ok: true } });
      expect(await talk(server.pipe, { ...report, requestId: "plain", token: server.tokenFor(REF) }).reply).toMatchObject({ ok: true });
    } finally {
      release();
    }
    await Promise.all([first, duplicate]);
    const original = { requestId: "original", args: { outcome: "succeeded", _teamBinding: "first" } };
    expect(forwarded).toEqual([
      original,
      original,
      { requestId: "next", args: { _teamBinding: "second" } },
      { requestId: "plain", args: { outcome: "succeeded" } },
    ]);
  });

  it("rejects an HTTP body arriving after its authenticated generation was replaced", async () => {
    let authenticated = false;
    let calls = 0;
    const server = await startTeamServer({
      isLive: () => { authenticated = true; return true; },
      teamCall: async () => { calls += 1; return { ok: true }; },
    });
    server.bindTeamWorker(WORKER, "before");
    const req = http.request(`${server.httpUrl}/team`, {
      method: "POST",
      headers: { Authorization: `Bearer ${server.sessionTokenFor(WORKER)}` },
    });
    const response = new Promise<number | undefined>((resolve, reject) => {
      req.on("error", reject);
      req.on("response", res => { res.resume(); resolve(res.statusCode); });
    });
    try {
      req.flushHeaders();
      await until(() => authenticated, "HTTP headers authenticated");
      server.bindTeamWorker(WORKER, "after");
      req.end(JSON.stringify({ command: "task", args: {} }));
      expect(await response).toBe(401);
      expect(calls).toBe(0);
    } finally {
      req.destroy();
    }
  });

  it("rejects self-reported bindings from managed, native and non-team entry points", async () => {
    let calls = 0;
    const track = async () => { calls += 1; return { ok: true }; };
    const server = await startTeamServer({ teamCall: track, nativeCall: track, todoCall: track });
    server.bindTeamWorker(WORKER, "actual");
    const lead = server.sessionTokenFor(REF);
    const caller = { source: "cli", pid: 2222, ppid: 1111 };
    for (const token of [lead, server.sessionTokenFor(WORKER), server.issueNativeToken()]) {
      const input = { command: "inbox", args: { _teamBinding: "actual" }, caller };
      expect(await talk(server.pipe, { v: 1, kind: "team", token, ...input }).reply).toMatchObject({ ok: false });
      expect(await postJson(`${server.httpUrl}/team`, token, input)).toMatchObject({ body: { ok: false } });
    }
    const todo = { command: "list", args: { _teamBinding: null } };
    expect(await talk(server.pipe, { v: 1, kind: "todo", token: lead, ...todo }).reply).toMatchObject({ ok: false });
    expect(await postJson(`${server.httpUrl}/todo`, lead, todo)).toMatchObject({ body: { ok: false } });
    expect(calls).toBe(0);
  });

  it("checks pool, park and status arguments and restricts them to authenticated leads", async () => {
    const allowed = [
      { command: "pool", args: { action: "list", area: "groups/api", role: "实现" } },
      { command: "pool", args: { action: "remove", worker: "W03" } },
      { command: "park", args: { worker: "codex-2" } },
      { command: "status", args: { pool: true } },
    ];
    const bad = [
      { command: "pool", args: { action: "list", worker: "W03" } },
      { command: "pool", args: { action: "remove", worker: "codex-2" } },
      { command: "pool", args: { action: "unknown" } },
      { command: "park", args: { worker: "W03" } },
      { command: "status", args: { pool: "true" } },
      { command: "start", args: { reuse: true } },
    ];
    const calls: unknown[] = [];
    const server = await startTeamServer({
      isWorker: ref => ref === WORKER,
      teamCall: async (_ref, command, args) => { calls.push({ command, args }); return { ok: true }; },
      nativeCall: async (command, args) => { calls.push({ command, args }); return { ok: true }; },
    });
    const lead = server.sessionTokenFor(REF);
    const native = server.issueNativeToken();
    const caller = { source: "codex-mcp", pid: 2222, ppid: 1111 };
    const pipe = (token: string, input: object) => talk(server.pipe, { v: 1, kind: "team", token, ...input }).reply;
    for (const input of allowed) {
      expect(await pipe(lead, input)).toMatchObject({ ok: true });
      expect(await postJson(`${server.httpUrl}/team`, native, { ...input, caller })).toMatchObject({ body: { ok: true } });
      expect(await pipe(server.sessionTokenFor(WORKER), input)).toMatchObject({ ok: false });
      expect(await pipe(native, { ...input, caller: { ...caller, source: "codex-hook" } })).toMatchObject({ ok: false });
    }
    for (const input of bad) {
      expect(await pipe(lead, input)).toMatchObject({ ok: false });
      expect(await pipe(native, { ...input, caller })).toMatchObject({ ok: false });
    }
    server.bindTeamWorker(REF, "resumed");
    for (const input of allowed) {
      expect(await postJson(`${server.httpUrl}/team`, server.sessionTokenFor(REF), input)).toMatchObject({ body: { ok: false } });
    }
    expect(calls).toEqual(allowed.flatMap(input => [input, input]));
  });

  it("only auto-approves valid pool commands from leads", async () => {
    let worker = false;
    const { server } = await started({ isWorker: () => worker });
    const pre = (tool_name: string, tool_input: object) => talk(server.pipe, {
      v: 1, token: server.tokenFor(REF), event: "nex_pre", input: { tool_name, tool_input },
    }).reply;
    const pool = "mcp__nexbot_cli__nex_pool";
    expect(await pre(pool, { action: "list" })).toMatchObject({ decision: "allow" });
    expect(await pre(pool, { action: "remove" })).toMatchObject({ decision: "pass" });
    expect(await pre("mcp__nexbot_cli__nex_task", { _teamBinding: "forged" })).toMatchObject({ decision: "pass" });
    expect(await pre("Bash", { command: "nex status --pool" })).toMatchObject({ decision: "allow" });
    worker = true;
    expect(await pre(pool, { action: "remove", worker: "W03" })).toMatchObject({ decision: "pass" });
    expect(await pre("mcp__nexbot_cli__nex_park", { worker: "codex-2" })).toMatchObject({ decision: "pass" });
    expect(await pre("Bash", { command: "nex status --pool" })).toMatchObject({ decision: "pass" });
    expect(await pre("Bash", { command: "nex pool list" })).toMatchObject({ decision: "pass" });
  });

  it("isolates native tokens from managed tokens, enforces command/source allowlists identically on pipe and HTTP, and revokes on linkLost/rotation", async () => {
    const messages: DeviceCliMessage[] = [];
    const emit = (message: DeviceCliMessage) => { messages.push(message); return true; };
    const turns = new TurnTracker(emit);
    const nativeCalls: Array<{ command: string; source: string }> = [];
    const managedCalls: string[] = [];
    let holdPromise: Promise<void> | null = null;

    const server = new HookServer({
      dir,
      socketDir: dir,
      enableHttpFallback: true,
      emit,
      turns,
      active: () => true,
      linked: () => true,
      isLive: (ref) => ref === REF,
      teamCall: async (_ref, command) => {
        managedCalls.push(command);
        return { ok: true, text: `managed:${command}` };
      },
      nativeCall: async (command, _args, caller, ctx) => {
        if (holdPromise) await holdPromise;
        if (!ctx.isTokenValid()) return { ok: false, error: "token rotated" };
        nativeCalls.push({ command, source: caller.source });
        return { ok: true, text: `native:${caller.source}:${command}` };
      },
    });
    servers.push(server);
    await server.start();

    const nativeToken = server.issueNativeToken();
    const managedToken = server.sessionTokenFor(REF);
    expect(nativeToken).toMatch(/^native\.[0-9a-f]{64}$/);
    expect(server.refForSession(nativeToken)).toBeNull();
    expect(server.refForSession(managedToken)).toBe(REF);
    expect(server.httpUrl).toMatch(/^http:\/\/127\.0\.0\.1:\d+$/);

    const cliCaller = { source: "cli", pid: 2222, ppid: 1111 };
    const hookCaller = { source: "codex-hook", pid: 2222, ppid: 1111, hints: { codexThreadId: "019a0000-0000-7000-8000-000000000001" } };

    // Valid native call works identically over pipe and HTTP.
    const pipeOk = await talk(server.pipe, { v: 1, kind: "team", token: nativeToken, command: "devices", args: {}, caller: cliCaller }).reply;
    expect(pipeOk).toMatchObject({ ok: true, text: "native:cli:devices" });
    const httpOk = await postJson(`${server.httpUrl}/team`, nativeToken, { v: 1, kind: "team", command: "status", args: {}, caller: cliCaller });
    expect(httpOk).toMatchObject({ status: 200, body: { ok: true, text: "native:cli:status" } });

    // `pull` / `pull-ack` accepted ONLY for hook sources, rejected for cli/codex-mcp/managed tokens.
    expect(await talk(server.pipe, { v: 1, kind: "team", token: nativeToken, command: "pull", args: {}, caller: hookCaller }).reply).toMatchObject({ ok: true, text: "native:codex-hook:pull" });
    expect(await talk(server.pipe, { v: 1, kind: "team", token: nativeToken, command: "pull", args: {}, caller: cliCaller }).reply).toMatchObject({ ok: false });
    expect(await talk(server.pipe, { v: 1, kind: "team", token: managedToken, command: "pull", args: {} }).reply).toMatchObject({ ok: false });
    expect(managedCalls).toEqual([]);

    // Forged `args.ref` / `args.native` / `caller.ref` rejected on both transports.
    expect(await talk(server.pipe, { v: 1, kind: "team", token: nativeToken, command: "devices", args: { ref: REF }, caller: cliCaller }).reply).toMatchObject({ ok: false });
    expect(await postJson(`${server.httpUrl}/team`, nativeToken, { v: 1, kind: "team", command: "devices", args: { native: true }, caller: cliCaller })).toMatchObject({ body: { ok: false } });
    expect(await postJson(`${server.httpUrl}/team`, nativeToken, { v: 1, kind: "team", command: "devices", args: {}, caller: { ...cliCaller, ref: REF } })).toMatchObject({ body: { ok: false } });

    // Native token rejected on non-team endpoints over both pipe and HTTP.
    for (const kind of ["secret", "todo", "memory", "kb"] as const) {
      expect(await talk(server.pipe, { v: 1, kind, token: nativeToken, command: "list", args: {} }).reply).toMatchObject({ ok: false });
      expect((await postJson(`${server.httpUrl}/${kind}`, nativeToken, { v: 1, kind, command: "list", args: {} })).status).toBe(401);
    }

    // Async token rotation invalidates an in-flight native call.
    const releaseHold: { fn?: () => void } = {};
    holdPromise = new Promise<void>((resolve) => { releaseHold.fn = resolve; });
    const pendingRotated = postJson(`${server.httpUrl}/team`, nativeToken, { v: 1, kind: "team", command: "devices", args: {}, caller: cliCaller });
    await wait(20);
    const rotatedToken = server.issueNativeToken();
    expect(rotatedToken).not.toBe(nativeToken);
    releaseHold.fn?.();
    holdPromise = null;
    expect((await pendingRotated).body.ok).toBe(false);

    // `linkLost()` immediately revokes the current native token.
    server.linkLost();
    expect(await talk(server.pipe, { v: 1, kind: "team", token: rotatedToken, command: "devices", args: {}, caller: cliCaller }).reply).toMatchObject({ ok: false });
    expect((await postJson(`${server.httpUrl}/team`, rotatedToken, { v: 1, kind: "team", command: "devices", args: {}, caller: cliCaller })).status).toBe(401);
    expect(nativeCalls).toEqual([
      { command: "devices", source: "cli" },
      { command: "status", source: "cli" },
      { command: "pull", source: "codex-hook" },
    ]);
  });

  it("preserves uncertain/unknown with requestId on mid-flight mutating writes when token invalidates, while keeping pre-dispatch failures non-uncertain", async () => {
    const messages: DeviceCliMessage[] = [];
    const emit = (message: DeviceCliMessage) => { messages.push(message); return true; };
    const turns = new TurnTracker(emit);
    let mode: "uncertain" | "mutating_ok" | "pre_dispatch_fail" = "uncertain";
    let pendingGate: Promise<void> | null = null;

    const server = new HookServer({
      dir,
      socketDir: dir,
      enableHttpFallback: true,
      emit,
      turns,
      active: () => true,
      linked: () => true,
      isLive: (ref) => ref === REF,
      nativeCall: async (_command, _args, _caller, ctx) => {
        if (pendingGate) await pendingGate;
        if (mode === "uncertain") {
          return {
            ok: false,
            status: "unknown",
            uncertain: true,
            requestId: ctx.requestId,
            error: "设备与 Core 断开连接，操作结果未知，请勿重复派发，请运行 `nex status` 或 `nex inbox` 核对状态",
          };
        }
        if (mode === "mutating_ok") {
          return { ok: true, text: "SENSITIVE_CORE_PAYLOAD", requestId: ctx.requestId };
        }
        return { ok: false, requestId: ctx.requestId, error: "身份查验阶段已中止" };
      },
    });
    servers.push(server);
    await server.start();

    const cliCaller = { source: "cli", pid: 2222, ppid: 1111 };

    // 1. In-flight Core write interrupted by `linkLost()`: preserves `status: "unknown"`, `uncertain: true`, `requestId`, HTTP 200 (never 503 / "请重试").
    const tok1 = server.issueNativeToken();
    const gate1: { release?: () => void } = {};
    pendingGate = new Promise<void>((resolve) => { gate1.release = resolve; });
    mode = "uncertain";
    const req1 = postJson(`${server.httpUrl}/team`, tok1, {
      v: 1,
      kind: "team",
      requestId: "req-uncertain-1",
      command: "start",
      args: { agent: "codex", title: "t", body: "b" },
      caller: cliCaller,
    });
    await wait(20);
    server.linkLost();
    gate1.release?.();
    pendingGate = null;
    const res1 = await req1;
    expect(res1.status).toBe(200);
    expect(res1.body).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-uncertain-1" });
    expect(String(res1.body.error)).toContain("请勿重复派发");
    expect(String(res1.body.error)).not.toContain("请重试");

    // 2. Mutating write returned `ok: true` right as token rotated: strips sensitive payload, returns sanitized `unknown` + `uncertain` + `requestId`.
    const tok2 = server.issueNativeToken();
    const gate2: { release?: () => void } = {};
    pendingGate = new Promise<void>((resolve) => { gate2.release = resolve; });
    mode = "mutating_ok";
    const req2 = talk(server.pipe, {
      v: 1,
      kind: "team",
      token: tok2,
      requestId: "req-mutating-2",
      command: "send",
      args: { worker: "codex-1", body: "hi" },
      caller: cliCaller,
    }).reply;
    await wait(20);
    server.issueNativeToken();
    gate2.release?.();
    pendingGate = null;
    const res2 = await req2;
    expect(res2).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-mutating-2" });
    expect(JSON.stringify(res2)).not.toContain("SENSITIVE_CORE_PAYLOAD");
    expect(String(res2?.error)).not.toContain("请重试");

    // 3. Pre-dispatch failure before reaching Core returns ordinary failure (no `uncertain`, no `status: "unknown"`, no `retryable`).
    const tok3 = server.issueNativeToken();
    const gate3: { release?: () => void } = {};
    pendingGate = new Promise<void>((resolve) => { gate3.release = resolve; });
    mode = "pre_dispatch_fail";
    const req3 = postJson(`${server.httpUrl}/team`, tok3, {
      v: 1,
      kind: "team",
      requestId: "req-pre-3",
      command: "start",
      args: { agent: "codex", title: "t", body: "b" },
      caller: cliCaller,
    });
    await wait(20);
    server.linkLost();
    gate3.release?.();
    pendingGate = null;
    const res3 = await req3;
    expect(res3.status).toBe(200);
    expect(res3.body).toMatchObject({ ok: false, requestId: "req-pre-3" });
    expect(res3.body.uncertain).toBeUndefined();
    expect(res3.body.status).toBeUndefined();
    expect(String(res3.body.error)).toContain("请求未发出");
  });
});
