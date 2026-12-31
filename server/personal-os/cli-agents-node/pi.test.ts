import { chmodSync, copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CLI_LIMITS, type CliRequestWire, type DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { DEFAULT_TEAM_DEVICE_CONFIG } from "../../../shared/cli-team.ts";
import { CliLocalStore } from "./local-store.ts";
import { sessionInstruction } from "./team-cli.ts";
import { parsePiModelList, piModels } from "./pi-catalog.ts";
import { PiRuntime } from "./pi.ts";
import { isOverlaySeq, SessionStreamDiff } from "./session-ledger.ts";

const cleanups: (() => Promise<void>)[] = [];
afterEach(async () => {
  vi.useRealTimers();
  for (const cleanup of cleanups.splice(0)) await cleanup();
});

function fixture() {
  const dir = mkdtempSync(path.join(os.tmpdir(), "pi-fixture-"));
  const executable = path.join(dir, "pi.mjs"), log = path.join(dir, "argv");
  copyFileSync(new URL("./testdata/pi-rpc-fixture.mjs", import.meta.url), executable);
  chmodSync(executable, 0o700);
  const store = new CliLocalStore(":memory:"), team = { ...DEFAULT_TEAM_DEVICE_CONFIG };
  const requests: CliRequestWire[] = [], ended = vi.fn(), chunk = vi.fn();
  const env: NodeJS.ProcessEnv = { PATH: process.env.PATH, FIXTURE_LOG: log };
  const teamEnv = vi.fn(async (_id: string, _worker: boolean) => ({}));
  const open = (account = dir) => new PiRuntime({
    dir: account, dataDir: dir, store, platform: process.platform, env,
    origin: () => "", executable: async () => executable, teamConfig: () => team,
    proxy: async () => ({}), teamEnv, writers: async () => [],
    changed: vi.fn(), onStreamChunk: chunk, onStreamDone: vi.fn(), ended,
    emit: (e: DeviceCliMessage) => { if (e.type === "cli.request") requests.push(e); },
  });
  const runtimes: PiRuntime[] = [];
  const restart = (account = dir) => {
    const runtime = open(account);
    runtime.setVersion("0.83.0");
    runtimes.push(runtime);
    return runtime;
  };
  const runtime = restart();
  cleanups.push(async () => {
    for (const instance of runtimes) await instance.close();
    store.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const done = async (n: number) => vi.waitFor(() => expect(ended).toHaveBeenCalledTimes(n));
  const launches = () => readFileSync(log, "utf8").trim().split("\n").map(line => JSON.parse(line));
  return { runtime, dir, team, env, requests, done, ended, chunk, launches, store, restart, teamEnv };
}

it("reads context windows from the Pi --list-models table, including abbreviated token counts", () => {
  const windows = new Map<string, number>();
  const rows = parsePiModelList([
    "provider model context max-out thinking images",
    "api a 200K 32K yes no",
    "api b 1.0M 64K no yes",
    "api c 8192 1024 no no",
    "api d unknown 1024 no no",
  ].join("\r\n"));
  const catalog = piModels(rows, {}, {}, {}, windows);
  expect(catalog.models.map(m => m.id)).toEqual(["api/a", "api/b", "api/c", "api/d"]);
  expect(Object.fromEntries(windows)).toEqual({ "api/a": 200000, "api/b": 1000000, "api/c": 8192 });
});

describe.skipIf(process.platform === "win32")("Pi RPC lifecycle (POSIX fixture launcher)", () => {
  it.each(["0.73.0", "1.0.4"])("isolates Pi %s workers across accounts, restart, forks and archival", async version => {
    const { runtime, restart, teamEnv, dir, launches, done, env } = fixture();
    runtime.setVersion(version);
    if (version === "0.73.0") env.PI_FIXTURE_UPSTREAM = "1";
    const id = await runtime.start(dir, {}, true);
    const worker = runtime.rows()[0];
    const file = worker.transcript;
    expect(worker).toMatchObject({ workerSpace: true, configDir: dir });
    expect(file.startsWith(path.join(dir, "workers", "pi") + path.sep)).toBe(true);
    expect(existsSync(path.join(dir, "sessions"))).toBe(false);
    expect(teamEnv).toHaveBeenCalledWith(id, true);
    expect(launches()[0].args).toEqual(expect.arrayContaining(["--session", file, "--session-dir", path.dirname(file)]));
    await runtime.send(id, "worker task");
    await done(1);
    await runtime.close();

    const other = restart(path.join(dir, "other"));
    await other.scan();
    expect(other.rows()).toHaveLength(0);
    const next = restart();
    next.setVersion(version);
    await next.scan();
    expect(next.rows()[0]).toMatchObject({ workerSpace: true, nativeId: id, transcript: file, configDir: dir });
    teamEnv.mockClear();
    await next.resume(next.rows()[0], {});
    expect(teamEnv).toHaveBeenCalledWith(id, true);
    expect(launches()[1].args).toEqual(expect.arrayContaining(["--session", file, "--session-dir", path.dirname(file)]));
    const fork = await next.start(dir, {}, false, id);
    await next.stopSession(fork);
    await next.archiveSession(id, true);
    await next.scan();
    const ordinary = next.rows().find(r => r.nativeId === fork)!;
    expect(ordinary.workerSpace).toBeUndefined();
    expect(ordinary.forkOf).toBe(id);
    expect(ordinary.transcript.startsWith(path.join(dir, "sessions") + path.sep)).toBe(true);
    expect(next.rows().find(r => r.nativeId === id)).toMatchObject({ workerSpace: true, archived: true });
    await next.deleteSession(id);
    expect(existsSync(file)).toBe(false);
    expect(existsSync(ordinary.transcript)).toBe(true);
  });

  it("rejects redirected worker storage before launch", async () => {
    const { runtime, dir } = fixture();
    symlinkSync(dir, path.join(dir, "workers"), "dir");
    await expect(runtime.start(dir, {}, true)).rejects.toMatchObject({ code: "invalid" });
    expect(existsSync(path.join(dir, "pi"))).toBe(false);
  });

  it("streams before the first flush, converges after steering, resumes, compacts and forks", async () => {
    const { runtime: r, dir, done, chunk, launches, team, store } = fixture();
    const id = await r.start(dir, { model: "cpa/alpha", effort: "high" });
    expect(launches()[0]).toMatchObject({ skip: "1", args: expect.arrayContaining(["--approve", "--append-system-prompt"]) });
    const { args } = launches()[0];
    const file = path.join(dir, "cli-agents-bin", `pi-system-prompt-${team.dispatchMode}.txt`);
    expect(args[args.indexOf("--append-system-prompt") + 1]).toBe(file);
    expect(args).not.toContain(sessionInstruction(team.dispatchMode));
    expect(statSync(file).mode & 0o777).toBe(0o600);
    expect(readFileSync(file, "utf8")).toBe(sessionInstruction(team.dispatchMode));
    expect(r.rows()[0]).toMatchObject({ state: "idle", sendVia: "rpc", effort: "high" });
    expect(await r.skills(id, dir)).toMatchObject({ skills: [{ name: "skill:help" }], commands: [{ name: "run" }] });
    await r.send(id, "hold");
    await vi.waitFor(() => expect(chunk).toHaveBeenCalled());
    const live = await r.page(id);
    expect(live.items.map(i => i.kind)).toEqual(["user", "thinking"]);
    expect(live.items.every(i => isOverlaySeq(i.seq))).toBe(true);
    const diff = new SessionStreamDiff({ hasOverlays: true });
    diff.advance(live.items, false);
    await r.send(id, "go", true);
    await done(1);
    const persisted = await r.page(id);
    expect(persisted.items.map(i => i.kind)).toEqual(["user", "user", "assistant"]);
    expect(persisted.items.every(i => !isOverlaySeq(i.seq))).toBe(true);
    expect(diff.advance(persisted.items, false)?.removeIds).toEqual(live.items.map(i => i.id));
    await r.resume(r.rows()[0], { permissions: "readonly" });
    expect(launches()[1].args).toEqual(expect.arrayContaining(["--session", "--tools", "read,grep,find,ls"]));
    expect(launches()[1].args).not.toContain("--append-system-prompt");
    await r.compact(r.rows()[0], "focus", Date.now() + 5000);
    expect(readFileSync(r.rows()[0].transcript, "utf8")).toContain("focus");
    const child = await r.start(dir, {}, false, id, persisted.items.at(-1)!.id);
    expect((await r.page(child)).items).toHaveLength(3);
    await r.stopSession(child);
    await r.archiveSession(child, true);
    await r.scan();
    const archived = r.rows().find(row => row.nativeId === child);
    expect(archived?.archived).toBe(true);
    const childPath = archived!.transcript;
    expect(store.scanFile(childPath)?.mtimeMs).toBe(Math.round(statSync(childPath).mtimeMs));
    await r.scan();
    expect(r.rows().find(row => row.nativeId === child)?.archived).toBe(true);
    await r.deleteSession(child);
    expect(r.rows().some(row => row.nativeId === child)).toBe(false);
  });

  it("reports a late prompt rejection exactly once without rejecting an already accepted send", async () => {
    const { runtime: r, dir, done, ended } = fixture();
    const id = await r.start(dir, {});
    const unhandled = vi.fn();
    process.on("unhandledRejection", unhandled);
    try {
      await expect(r.send(id, "late-error")).resolves.toMatchObject({ started: true, turn: 1 });
      await done(1);
      await new Promise(resolve => setImmediate(resolve));
      expect(ended.mock.calls).toEqual([[id, 1, "error", "late-error"]]);
      expect(r.rows()[0].state).toBe("idle");
      expect(unhandled).not.toHaveBeenCalled();
      await expect(r.send(id, "early-error")).rejects.toThrow("early-error");
      expect(ended).toHaveBeenCalledTimes(2);
    } finally { process.off("unhandledRejection", unhandled); }
  });

  it.each(["confirm", "select", "input", "editor"])("declines %s and asks Core to deliver guidance", async method => {
    const { runtime: r, dir, done, requests } = fixture();
    const id = await r.start(dir, { permissions: "ask" });
    await r.send(id, method);
    await vi.waitFor(() => expect(requests).toHaveLength(1));
    expect(await r.answer({ id: requests[0].id, decision: "deny", message: "discuss" }))
      .toEqual({ outcome: "denied_without_reason" });
    await done(1);
    expect((await r.page(id)).items.at(-1)).toMatchObject({ text: method === "confirm" ? "false" : "cancelled" });
    await r.send(id, method);
    await vi.waitFor(() => expect(requests).toHaveLength(2));
    expect(await r.answer({ id: requests[1].id, decision: "deny" })).toEqual({ outcome: "ok" });
    await done(2);
  });

  it("counts pending requests per Pi session", async () => {
    const { runtime: r, dir, requests, env } = fixture();
    env.BURST_COUNT = String(CLI_LIMITS.requestsPerSession);
    const first = await r.start(dir, {}), other = await r.start(dir, {});
    await r.send(first, "burst");
    await vi.waitFor(() => expect(requests).toHaveLength(CLI_LIMITS.requestsPerSession));
    await r.send(other, "select");
    await vi.waitFor(() => expect(requests.at(-1)?.ref).toBe("pi:" + other));
    expect(requests).toHaveLength(CLI_LIMITS.requestsPerSession + 1);
  });

  it("accepts a canonical path alias on resume and refuses another file with the same claimed id", async () => {
    const { runtime: r, dir, env, done } = fixture();
    const id = await r.start(dir, {});
    await r.send(id, "first");
    await done(1);
    const row = r.rows()[0];
    const alias = path.join(dir, "alias.jsonl");
    symlinkSync(row.transcript, alias);
    env.REPORTED_FILE = alias;
    await r.resume(row, { permissions: "readonly" });
    expect(r.rows()[0].transcript).toBe(row.transcript);
    env.REPORTED_FILE = path.join(dir, "other.jsonl");
    await expect(r.resume(row, { permissions: "ask" })).rejects.toMatchObject({ code: "conflict" });
  });

  it("handles abort, old agent_end and extension selection", async () => {
    const { runtime: r, dir, done, requests, ended } = fixture();
    const id = await r.start(dir, {});
    await r.send(id, "hold");
    await r.interrupt(id);
    await done(1);
    expect(ended.mock.calls[0][2]).toBe("interrupted");
    await r.send(id, "legacy");
    await done(2);
    await r.send(id, "select");
    await vi.waitFor(() => expect(requests[0]).toMatchObject({ kind: "question", options: ["a", "b"] }));
    await r.answer({ id: requests[0].id, decision: "allow", answers: { Choose: "b" } });
    await done(3);
    expect((await r.page(id)).items.at(-1)).toMatchObject({ text: "b" });
  });

  it("fails closed on missing guard readiness, validates the nonce and honors live safe-nex rules and exact grants", async () => {
    const { runtime: r, dir, env, team, done, requests, launches } = fixture();
    env.SKIP_READY = "1";
    await expect(r.start(dir, { permissions: "ask" })).rejects.toMatchObject({ code: "read_only" });
    delete env.SKIP_READY;
    const id = await r.start(dir, { permissions: "ask" }, true);
    expect(launches()[1].args).not.toContain("--append-system-prompt");
    await r.send(id, "guard:spoof");
    await done(1);
    expect((await r.page(id)).items.at(-1)).toMatchObject({ text: "cancelled" });
    await r.send(id, "guard:nex task");
    await done(2);
    expect(requests).toHaveLength(0);
    team.allowNexInAsk = false;
    await r.send(id, "guard:nex task");
    await vi.waitFor(() => expect(requests[0]).toMatchObject({ kind: "permission", tool: "bash", always: true }));
    await r.answer({ id: requests[0].id, decision: "allow", always: true });
    await done(3);
    await r.send(id, "guard:nex task");
    await done(4);
    expect(requests).toHaveLength(1);
    await r.send(id, "guard:pwd");
    await vi.waitFor(() => expect(requests).toHaveLength(2));
    expect(await r.answer({ id: requests[1].id, decision: "deny", message: "no" })).toEqual({ outcome: "ok" });
    await done(5);
    expect((await r.page(id)).items.at(-1)).toMatchObject({ text: expect.stringContaining('"message":"no"') });
  });

  it("uses a short offline probe and caches provider metadata without auth material", async () => {
    const { runtime: r, dir, launches } = fixture();
    writeFileSync(path.join(dir, "auth.json"), JSON.stringify({ cpa: { type: "oauth", access: "never-export" } }));
    writeFileSync(path.join(dir, "models.json"), JSON.stringify({ providers: { cpa: { name: "CPA" } } }));
    expect((await r.models()).models).toMatchObject([
      { id: "cpa/alpha", providerLabel: "CPA", providerKind: "plan", efforts: expect.arrayContaining(["minimal"]) },
      { id: "cloudflare/@cf/a/b", providerKind: "api", efforts: [] },
    ]);
    await r.models();
    expect(launches()).toHaveLength(1);
    expect(launches()[0].args).toContain("--offline");
    expect(readFileSync(path.join(dir, "pi-models-cache.json"), "utf8")).not.toContain("never-export");
  });

  it("checks live ownership before replacing a running prompt and cancels an unanswered card on unlink", async () => {
    const { runtime: r, dir, done, requests } = fixture();
    const id = await r.start(dir, { permissions: "edits" });
    await r.send(id, "hold");
    const interrupt = vi.fn(async () => { await r.interrupt(id); await done(1); });
    await expect(r.send(id, "replacement", false, { current: () => false, interrupt })).rejects.toMatchObject({ code: "turn_changed" });
    expect(interrupt).not.toHaveBeenCalled();
    await r.send(id, "replacement", false, { current: () => true, interrupt });
    await done(2);
    expect(interrupt).toHaveBeenCalledOnce();
    await r.send(id, "guard:pwd");
    await vi.waitFor(() => expect(requests).toHaveLength(1));
    r.unlink();
    await done(3);
    expect(r.hasRequest(requests[0].id)).toBe(false);
    expect((await r.page(id)).items.at(-1)).toMatchObject({ text: "cancelled" });
  });

  it("retires an idle process and reopens its file on the next send", async () => {
    const { runtime: r, dir, done, launches } = fixture();
    const id = await r.start(dir, {});
    // Fire only the idle timeout. RPC replies and child process shutdown use real I/O.
    const timers = vi.spyOn(globalThis, "setTimeout");
    try {
      await r.send(id, "first");
      await done(1);
      const idle = timers.mock.calls.findLast(([, ms]) => ms === 300_000);
      expect(idle).toBeDefined();
      idle![0]();
    } finally { timers.mockRestore(); }
    await r.send(id, "second");
    await done(2);
    expect(launches()[1].args).toContain("--session");
  });

  it("supports upstream Pi without --session-id/--approve and surfaces stderr on startup exit", async () => {
    const { runtime: r, dir, env, done, launches } = fixture();
    env.PI_FIXTURE_UPSTREAM = "1";
    r.setVersion("0.73.0");
    const id = await r.start(dir, { permissions: "full" });
    const firstArgs = launches()[0].args as string[];
    expect(firstArgs).toContain("--session");
    expect(firstArgs).toContain("--append-system-prompt");
    expect(firstArgs).not.toContain("--session-id");
    expect(firstArgs).not.toContain("--approve");
    await r.send(id, "hello");
    await done(1);
    expect((await r.page(id)).items.at(-1)).toMatchObject({ text: "reply" });

    env.PI_FIXTURE_FAIL_STDERR = "Error: Unknown option: --session-id";
    await expect(r.start(dir, { permissions: "full" })).rejects.toMatchObject({
      code: "stopped",
      message: expect.stringContaining("Error: Unknown option: --session-id"),
    });
  });
});
