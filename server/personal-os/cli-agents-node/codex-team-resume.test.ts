import { appendFileSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it, vi } from "vitest";
import { defaultCliAccountId } from "../../../shared/cli-accounts.ts";
import type { CliOpArgs, DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { CliAgentBridge } from "./bridge.ts";
import * as recovery from "./codex-team-resume.ts";
import { CodexQuestions } from "./codex-questions.ts";
import { FakeHc } from "./fake-hc.ts";
import { HookServer, type HookServerOptions } from "./hooks.ts";
import { CliLocalStore } from "./local-store.ts";
import { resolveCodexHomeLayout } from "./codex-shadow-home.ts";
import { workerHome } from "./worker-home.ts";

const git = vi.hoisted(() => ({ branch: "topic", changes: "", diff: "", head: "a".repeat(40), descendant: true }));
vi.mock("./device-git.ts", async importOriginal => ({
  ...await importOriginal<typeof import("./device-git.ts")>(),
  gitRunner: () => async (cwd: string, args: string[]) => {
    if (args.includes("rev-parse")) return [cwd, cwd, cwd, git.head, git.branch].join("\n");
    if (args.includes("status")) return git.changes;
    if (args.includes("diff")) return git.diff;
    if (args.includes("merge-base") && git.descendant) return "";
    throw new Error("unrelated revision");
  },
}));

const id = "019a0000-0000-7000-8000-000000000123";
const ref = `codex:${id}` as const;
const accountId = defaultCliAccountId("codex");
const sourceRunId = "source", bindingId = "binding";
const launchId = "original-launch";
const turnId = "delivered";
const roots: string[] = [];
const bridges: CliAgentBridge[] = [];
afterEach(async () => {
  for (const bridge of bridges.splice(0)) await bridge.detach();
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true });
  vi.restoreAllMocks();
  Object.assign(git, { branch: "topic", changes: "", diff: "", head: "a".repeat(40), descendant: true });
});

async function fixture(noDaemon = true, live = false, isolated = false) {
  const root = mkdtempSync(path.join(os.tmpdir(), "worker-resume-"));
  roots.push(root);
  const accountHome = path.join(root, "home"), cwd = path.join(root, "repo"), dir = path.join(root, "device");
  const dbFile = path.join(dir, "cli-agents.db");
  const store = new CliLocalStore(dbFile);
  store.ensureBuiltInAccount("codex", accountId, true);
  store.setSessionAccount(ref, accountId);
  const row = store.getAccount(accountId)!;
  store.close();
  const layout = resolveCodexHomeLayout({ sharedHome: accountHome, platform: process.platform });
  const original = { row, effectiveDir: accountHome, continuationKey: layout.continuationKey, codexLayout: layout, dirLabel: "", managed: false };
  const account = isolated ? workerHome(dir, original, process.platform) : original;
  const home = account.effectiveDir;
  const endedAt = Date.now() - 120_000;
  const day = new Date(endedAt);
  const folder = path.join(home, "sessions", ...day.toISOString().slice(0, 10).split("-"));
  mkdirSync(folder, { recursive: true });
  mkdirSync(path.join(home, "thread-writer-locks"));
  mkdirSync(cwd);
  mkdirSync(accountHome, { recursive: true });
  const auth = path.join(accountHome, "auth.json");
  writeFileSync(auth, JSON.stringify({ tokens: { account_id: "fixture" } }));
  const file = path.join(folder, `rollout-2026-12-01T00-00-00-${id}.jsonl`);
  const record = (type: string, payload: object) => JSON.stringify({ type, timestamp: day.toISOString(), payload }) + "\n";
  const prefix = record("session_meta", { id, cwd, originator: "nexbot" }) +
    record("event_msg", { type: "task_started", turn_id: turnId });
  const offset = Buffer.byteLength(prefix);
  const end = record("event_msg", { type: "task_complete", turn_id: turnId });
  writeFileSync(file, prefix + end);
  utimesSync(file, day, day);
  const state = new DatabaseSync(path.join(home, "state_5.sqlite"));
  state.exec("CREATE TABLE threads(id TEXT, cwd TEXT, rollout_path TEXT, archived INTEGER)");
  state.prepare("INSERT INTO threads VALUES(?,?,?,0)").run(id, cwd, file);
  state.close();

  const context = recovery.workerContext(account, cwd, undefined, accountHome);
  const repository = await recovery.workerRepository(cwd);
  const seal = await recovery.sealDelivery(file, id, cwd, offset, turnId, endedAt);
  const delivery = { launchId, context, repository, ...seal, turnId, endedAt };
  const hc = new FakeHc();
  hc.onRun = terminal => {
    terminal.status = "idle";
    terminal.screen = "› Ask a follow-up question\n  90% context left";
  };
  const writer = vi.spyOn(recovery, "threadWriter").mockImplementation(async () => hc.last().pid);
  const empty = vi.fn(async () => true);
  const fresh = vi.fn(async () => id);
  let call: HookServerOptions["teamCall"];
  const bridge = new CliAgentBridge({
    dir, hc, codexHomes: [accountHome], claudeDirs: [], homedir: root, env: { CODEX_HOME: accountHome },
    resolveCli: async engine => engine === "codex" ? path.join(root, "codex") : null,
    cliVersion: async () => "codex-cli 0.177.3",
    codexHasNoDaemonFlag: async () => noDaemon,
    codexQueueEmpty: empty, prepareCodexThread: fresh, forkCodexThread: fresh,
    readProcessCreateTime: async pid => String(pid), endProcess: async pid => hc.killPid(pid),
    verifyProcessTreeExited: async () => "exited",
    discovery: { codex: { writer: () => "no" }, coalesceMs: 0 },
    createHookServer: options => {
      call = options.teamCall;
      return new HookServer({ ...options, enableHttpFallback: false });
    },
    readerPollMs: 30,
    systemProxy: async () => ({}), pluginDir: null, hookSocketDir: root,
  });
  bridges.push(bridge);
  await bridge.prepare();
  bridge.setScope("https://core.test", "fixture");
  const scopeKey = bridge.getScopeKey();
  const old = live ? await hc.run({
    argv: ["codex", "resume", id, "--no-daemon", "--dangerously-bypass-approvals-and-sandbox"], cwd,
    labels: { nexbot: "1", "nexbot.scope": scopeKey, "nexbot.launchId": launchId, "nexbot.engine": "codex",
      "nexbot.native": id, "nexbot.team-run": sourceRunId, "nexbot.codex-home": home },
  }) : null;
  const oldStore = new CliLocalStore(dbFile);
  oldStore.recordLaunchIntent({ scopeKey, launchId, engine: "codex", nativeId: id, accountId, cwd, configDir: home, createdAt: endedAt - 1000 });
  const pid = old?.pid ?? 2001;
  oldStore.completeLaunchIntent({ launchId, address: old?.address ?? "old", pid, processCreateTime: String(pid) });
  if (!live) oldStore.markLaunchEnded(launchId);
  oldStore.close();
  const checkpoints = new recovery.WorkerCheckpoints(dbFile);
  checkpoints.save(scopeKey, ref, sourceRunId, delivery);
  const messages: DeviceCliMessage[] = [];
  bridge.link({ json: m => (messages.push(m), true), binary: () => true });
  bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true,
    activeLeadRefs: [], activeWorkerRefs: [], activeTeamRuns: ["next"] } });
  await vi.waitFor(() => expect(messages.some(m => m.type === "cli.sessions")).toBe(true));
  const resume = { ref, sourceRunId, bindingId, checkpointAt: endedAt - 100 };
  const args: CliOpArgs["start"] = { engine: "codex", cwd, permissions: "full",
    team: { runId: "next", workerName: "codex-1", resume } };
  const start = async (opId: string, input = args) => {
    const from = messages.length;
    bridge.handle({ type: "cli.op", op: "start", args: input, opId, deadlineMs: 10000 });
    return vi.waitFor(() => {
      const reply = messages.slice(from).find(m => m.type === "cli.reply" && m.opId === opId);
      if (reply?.type !== "cli.reply") throw new Error("waiting for device");
      return reply;
    }, { timeout: 11_000 });
  };
  const report = async () => {
    const pending = call!(ref, "report", { outcome: "succeeded" }, "receipt");
    const request = messages.find(m => m.type === "cli.team.call" && m.command === "report");
    if (request?.type !== "cli.team.call") throw new Error("missing report");
    bridge.handle({ type: "cli.team.result", callId: request.callId, requestId: "receipt", ok: true,
      data: { runId: "next", outcome: "succeeded" } });
    return pending;
  };
  return { bridge, start, args, resume, hc, writer, empty, fresh, auth, file, cwd, offset, end, endedAt, checkpoints, scopeKey, report, messages };
}

describe("managed Codex worker recovery", () => {
  it("recovers a private worker using the same history root and original account login", async () => {
    const t = await fixture(true, false, true);
    const prior = t.bridge.sessions().find(session => session.nativeId === id);
    expect(prior?.workerSpace).toBe(true);
    expect(prior?.configDir).not.toBe(path.dirname(t.auth));
    expect(await t.start("private-resume")).toMatchObject({ ok: true, result: { ref, teamBindingId: bindingId } });
    expect(t.hc.last().env.CODEX_HOME).toBe(prior?.configDir);
    expect(t.hc.last().env.CODEX_SQLITE_HOME).toBe(prior?.configDir);
    expect(t.fresh).not.toHaveBeenCalled();
  });

  it("rejects a changed account login before opening a private worker", async () => {
    const t = await fixture(true, false, true);
    writeFileSync(t.auth, JSON.stringify({ tokens: { account_id: "different" } }));
    expect(await t.start("private-login-changed")).toMatchObject({ ok: false });
    expect(t.hc.runs).toHaveLength(0);
  });

  it("requires a private backend and never falls through to a new launch", async () => {
    const t = await fixture(false);
    expect(t.bridge.capability().features).not.toContain("teamResumeV1");
    expect(await t.start("unsupported")).toMatchObject({ ok: false });
    expect(t.fresh).not.toHaveBeenCalled();
    expect(t.hc.runs).toHaveLength(0);
  });

  it("reopens durable evidence, confirms the original writer, and replays the same start receipt", async () => {
    const t = await fixture();
    expect(t.bridge.capability().features).toContain("teamResumeV1");
    const bind = vi.spyOn(HookServer.prototype, "bindTeamWorker");
    const result = await t.start("resume");
    expect(result).toMatchObject({ ok: true, result: { ref, teamBindingId: bindingId, cwd: t.cwd } });
    expect(bind).toHaveBeenCalledWith(ref, bindingId);
    expect(t.writer).toHaveBeenCalled();
    expect(t.hc.last().argv).toEqual(expect.arrayContaining(["resume", id, "--no-daemon"]));
    expect(t.hc.last().env.NEX_TEAM_ROLE).toBe("worker");
    expect(t.hc.last().labels["nexbot.team-run"]).toBe("next");
    expect(t.checkpoints.get(t.scopeKey, ref, sourceRunId)).toBeNull();
    expect(await t.start("resume")).toEqual(result);
    expect(await t.start("second")).toMatchObject({ ok: false });
    expect(t.hc.runs).toHaveLength(1);
    expect(t.fresh).not.toHaveBeenCalled();
  });

  it.each(["run", "time", "login", "queue", "branch", "history", "dirty", "unrelated", "permissions", "worktree"])(
    "rejects a changed %s before binding or spawning", async change => {
      const t = await fixture();
      const bind = vi.spyOn(HookServer.prototype, "bindTeamWorker");
      if (change === "run") t.resume.sourceRunId = "wrong";
      if (change === "time") t.resume.checkpointAt = t.endedAt + 1;
      if (change === "login") writeFileSync(t.auth, JSON.stringify({ tokens: { account_id: "other" } }));
      if (change === "queue") t.empty.mockResolvedValue(false);
      if (change === "branch") git.branch = "unrelated";
      if (change === "history") appendFileSync(t.file, t.end);
      if (change === "dirty") git.changes = " M another-worker.ts\0";
      if (change === "unrelated") Object.assign(git, { head: "b".repeat(40), descendant: false });
      if (change === "permissions") t.args.permissions = "readonly";
      if (change === "worktree") t.args.worktree = { requestId: "tree", branch: "other" };
      expect(await t.start(change)).toMatchObject({ ok: false });
      expect(bind).not.toHaveBeenCalled();
      expect(t.fresh).not.toHaveBeenCalled();
      expect(t.hc.runs).toHaveLength(0);
    },
  );

  it("does not bless an extra user input following the report", async () => {
    const t = await fixture();
    appendFileSync(t.file, JSON.stringify({ type: "event_msg", payload: { type: "user_message" } }) + "\n");
    await expect(recovery.sealDelivery(t.file, id, t.cwd, t.offset, turnId, t.endedAt)).rejects.toThrow();
  });

  it("accepts exactly the shared worktree seal, never a new change under the same path", async () => {
    const t = await fixture();
    writeFileSync(path.join(t.cwd, "other.ts"), "accepted");
    git.changes = " M other.ts\0";
    git.diff = "+accepted";
    const saved = await recovery.workerRepository(t.cwd);
    expect(await recovery.workerRepository(t.cwd, saved)).toEqual(saved);
    git.diff = "+modified";
    await expect(recovery.workerRepository(t.cwd, saved)).rejects.toThrow();
  });

  it("keys reconnect evidence to the actual launch and blocks generic continue", async () => {
    const t = await fixture();
    expect(await t.start("resume")).toMatchObject({ ok: true });
    const terminal = t.hc.last();
    expect(t.checkpoints.launches(t.scopeKey).get(ref)).toMatchObject({
      launchId: terminal.labels["nexbot.launchId"], bindingId, runId: "next",
    });
    t.bridge.handle({ type: "cli.op", opId: "ordinary", op: "continue", args: { ref }, deadlineMs: 5000 });
    await vi.waitFor(() => expect(t.messages.find(m => m.type === "cli.reply" && m.opId === "ordinary"))
      .toMatchObject({ ok: false, error: { code: "conflict" } }));
    expect(t.hc.runs).toHaveLength(1);
    t.hc.exit(terminal.address);
    await vi.waitFor(() => expect(t.messages.some(m => m.type === "cli.sessions" &&
      m.upserts.some(row => row.state === "stopped" && row.teamBindingId === bindingId))).toBe(true));
    expect(t.checkpoints.launches(t.scopeKey).get(ref)?.stoppedStamp).toBe(recovery.rolloutStamp(t.file));
  });

  it("relinks an offline request with its creation-time binding and ignores pre-launch questions", async () => {
    const t = await fixture();
    const ask = (id: string) => JSON.stringify({ timestamp: new Date().toISOString(), type: "response_item",
      payload: { type: "function_call", name: "request_user_input_async", call_id: id,
        arguments: JSON.stringify({ questions: [{ title: id }] }) } }) + "\n";
    const file = path.join(t.cwd, "questions.jsonl");
    const before = ask("old");
    writeFileSync(file, before + ask("current"));
    let active = bindingId;
    let linked = false;
    const messages: DeviceCliMessage[] = [];
    const questions = new CodexQuestions({
      linked: () => linked,
      emit: message => (messages.push(message), true),
      workerLaunch: () => ({ bindingId: active, offset: Buffer.byteLength(before), since: t.endedAt, current: () => true }),
    });
    expect(await questions.check(ref, file)).toBe(true);
    expect(messages).toHaveLength(0);
    active = "later";
    linked = true;
    questions.relink();
    expect(messages).toMatchObject([{ type: "cli.request", summary: "current", teamBindingId: bindingId }]);
  });

  it("does not advance the checkpoint until the reporting turn finishes normally", async () => {
    const t = await fixture();
    expect(await t.start("next-run")).toMatchObject({ ok: true });
    const record = (type: string) => JSON.stringify({ type: "event_msg", timestamp: new Date().toISOString(),
      payload: { type, turn_id: "next-turn" } }) + "\n";
    appendFileSync(t.file, record("task_started"));
    await t.bridge.refreshSessions();
    expect(await t.report()).toMatchObject({ ok: true });
    expect(t.checkpoints.get(t.scopeKey, ref, "next")).toBeNull();
    appendFileSync(t.file, record("task_complete"));
    await vi.waitFor(() => expect(t.checkpoints.get(t.scopeKey, ref, "next")?.turnId).toBe("next-turn"));
    expect(t.messages.filter(m => m.type === "cli.turn")).toMatchObject([{ ref, reason: "end", teamBindingId: bindingId }]);
  });

  it("only binds after the exact idle worker has exited", async () => {
    const t = await fixture(true, true);
    const owner = t.hc.last();
    const bind = vi.spyOn(HookServer.prototype, "bindTeamWorker");
    const idle = owner.screen;
    owner.screen = "› private draft\n  90% context left";
    expect(await t.start("draft")).toMatchObject({ ok: false });
    expect(bind).not.toHaveBeenCalled();
    expect(t.hc.killed).toEqual([]);
    owner.screen = idle;
    const kill = vi.spyOn(t.hc, "killPid");
    expect(await t.start("idle")).toMatchObject({ ok: true, result: { ref, teamBindingId: bindingId } });
    expect(t.hc.killed).toEqual([owner.pid]);
    expect(kill.mock.invocationCallOrder[0]).toBeLessThan(bind.mock.invocationCallOrder[0]);
  });

  it("rejects a competing reservation and fails closed when rotation fails", async () => {
    const t = await fixture();
    const bind = vi.spyOn(HookServer.prototype, "bindTeamWorker").mockImplementation(() => { throw new Error("disk unavailable"); });
    const [first, other] = await Promise.all([t.start("first"), t.start("other")]);
    expect(first).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(other).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(bind).toHaveBeenCalledTimes(1);
    expect(t.checkpoints.get(t.scopeKey, ref, sourceRunId)).toBeNull();
    expect(t.hc.runs).toHaveLength(0);
  });

  it("cannot issue another binding after an ambiguous launch", async () => {
    const t = await fixture();
    t.hc.onRun = terminal => { terminal.labels["nexbot.native"] = "different"; };
    expect(await t.start("mismatch")).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(await t.start("repeat")).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(t.hc.runs).toHaveLength(1);
    expect(t.fresh).not.toHaveBeenCalled();
  });
});
