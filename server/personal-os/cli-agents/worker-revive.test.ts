// A `failed` team worker row is an inference from one failed delivery, not a verdict:
// when the underlying session proves alive again, the row must follow the evidence back
// to `active` (with its task and newest failed dispatch), or the worker stays unreachable
// to the lead even though it is working. `stopped` stays deliberate and is never revived,
// and rows the review state machine has retired (replaced reviewers, terminal gates) stay
// historical so `nex done` and worker slots stay consistent.
import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { cliKey, type CliSessionRef } from "../../../shared/cli-agents.ts";
import { createPersonalApp } from "../index.ts";

const OWNER = "synthetic-revive-owner";
const DEV = "dev1";
const LEAD_REF: CliSessionRef = "claude:lead1";
const WORKER_REF: CliSessionRef = "codex:nx1";
const LEAD_KEY = cliKey(DEV, LEAD_REF);
const WORKER_KEY = cliKey(DEV, WORKER_REF);
const CAP = { version: 1, engines: ["claude", "codex"], terminal: { name: "herdr-core", version: "1", ready: true } };

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup();
});

async function fixture() {
  const root = mkdtempSync(path.join(os.tmpdir(), "nexbot-revive-"));
  const app = await createPersonalApp({
    dir: root,
    key: randomBytes(32),
    token: OWNER,
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
    cliAgents: { graceMs: 0, opTimeoutMs: 2000 },
  });
  cleanups.push(async () => {
    await app.close();
    rmSync(root, { recursive: true, force: true });
  });
  return app;
}

let syncSeq = 0;
const wire = (ref: CliSessionRef, extra: Record<string, unknown> = {}) => ({
  engine: ref.split(":")[0],
  nativeId: ref.split(":")[1],
  configDir: "/cfg",
  cwd: "/tmp/w",
  title: "title " + ref,
  state: "idle",
  lastActivityAt: 1000 + (++syncSeq),
  ...extra,
});

/** Register the device and sync a session exactly like a reconnecting device would. */
function syncSession(
  app: Awaited<ReturnType<typeof fixture>>,
  ref: CliSessionRef,
  extra: Record<string, unknown> = {},
  online = true,
): void {
  const hub = app.cliHub as unknown as {
    deviceOnline(deviceId: string, cap: unknown): void;
    fromDevice(deviceId: string, message: Record<string, unknown>): void;
  };
  hub.deviceOnline(DEV, online ? CAP : null);
  hub.fromDevice(DEV, { type: "cli.sessions", full: false, removes: [], seq: ++syncSeq, upserts: [wire(ref, extra)] });
}

function seed(
  app: Awaited<ReturnType<typeof fixture>>,
  opts: {
    runStatus?: string;
    workerStatus?: string;
    dispatchStatus?: string;
    replaced?: boolean;
    gatePhase?: string;
  } = {},
): void {
  const store = app.store;
  const now = Date.now();
  store.run(
    "INSERT INTO cli_team_runs (id, lead_key, device_id, title, cwd, limits_json, status, created_at, updated_at) VALUES ('run1', ?, ?, '协作', '/tmp/w', '{}', ?, ?, ?)",
    LEAD_KEY, DEV, opts.runStatus ?? "active", now, now,
  );
  if (opts.replaced || opts.gatePhase) {
    // The reviewer row exists before w1 references it as its replacement.
    store.run(
      "INSERT INTO cli_team_workers (id, run_id, name, engine, device_id, cwd, title, permissions, status, created_at, updated_at) VALUES ('w2', 'run1', 'claude-1', 'claude', ?, '/tmp/w', '', 'full', 'active', ?, ?)",
      DEV, now, now,
    );
  }
  store.run(
    "INSERT INTO cli_team_workers (id, run_id, name, engine, device_id, cwd, title, permissions, status, created_at, updated_at, session_key, review_replaced_by) VALUES ('w1', 'run1', 'codex-1', 'codex', ?, '/tmp/w', '', 'full', ?, ?, ?, ?, ?)",
    DEV, opts.workerStatus ?? "failed", now, now, WORKER_KEY, opts.replaced ? "w2" : null,
  );
  store.run(
    "INSERT INTO cli_team_tasks (id, run_id, worker_id, title, spec, status, created_at, updated_at) VALUES ('t1', 'run1', 'w1', '任务', 'spec', 'failed', ?, ?)",
    now, now,
  );
  store.insert("cli_team_dispatches", {
    id: "d1", task_id: "t1", worker_id: "w1",
    status: opts.dispatchStatus ?? "failed",
    created_at: now, updated_at: now,
    settled_at: (opts.dispatchStatus ?? "failed") === "failed" ? now : null,
  });
  if (opts.gatePhase) {
    store.run(
      "INSERT INTO cli_team_reviews (run_id, implementer, reviewer, phase, round, max_rounds, updated_at) VALUES ('run1', 'w1', 'w2', ?, 1, 3, ?)",
      opts.gatePhase, now,
    );
  }
}

const sweep = (app: Awaited<ReturnType<typeof fixture>>) =>
  (app.cliTeams as unknown as { sweep(): void }).sweep();
const workerStatus = (app: Awaited<ReturnType<typeof fixture>>) =>
  String(app.store.get("SELECT status FROM cli_team_workers WHERE id='w1'")?.status);
const taskStatus = (app: Awaited<ReturnType<typeof fixture>>) =>
  String(app.store.get("SELECT status FROM cli_team_tasks WHERE id='t1'")?.status);
const latestDispatch = (app: Awaited<ReturnType<typeof fixture>>) =>
  app.store.get("SELECT status, settled_at FROM cli_team_dispatches WHERE worker_id='w1' ORDER BY created_at DESC, rowid DESC LIMIT 1");
type Teams = {
  handleCall(deviceId: string, ref: CliSessionRef | null, command: string, args: Record<string, unknown>): Promise<{ ok: boolean; error?: string }>;
  cmdSend(leadKey: string, args: Record<string, unknown>): Promise<{ ok: boolean; error?: string }>;
  cmdReply(leadKey: string, args: Record<string, unknown>): { ok: boolean; error?: string };
};
const teams = (app: Awaited<ReturnType<typeof fixture>>) => app.cliTeams as unknown as Teams;

const FRESH_RUNNING = { state: "running", lastActivityAt: Date.now() + 5_000 };
const QUIET_IDLE = { state: "idle", lastActivityAt: Date.now() - 60_000 };

describe("sweep reconciliation of failed workers", () => {
  it("revives a failed worker whose session runs again, restoring task and dispatch", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, FRESH_RUNNING);
    sweep(app);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
    const dispatch = latestDispatch(app);
    expect(String(dispatch?.status)).toBe("running");
    expect(dispatch?.settled_at).toBeNull();
  });

  it("revives on fresh activity even when the session is idle again", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, { state: "idle", lastActivityAt: Date.now() + 5_000 });
    sweep(app);
    expect(workerStatus(app)).toBe("active");
  });

  it("leaves a quiet idle session failed (quota exhaustion, model error)", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, QUIET_IDLE);
    sweep(app);
    expect(workerStatus(app)).toBe("failed");
    expect(taskStatus(app)).toBe("failed");
    expect(String(latestDispatch(app)?.status)).toBe("failed");
  });

  it("ignores rows of an offline device", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, FRESH_RUNNING);
    syncSession(app, WORKER_REF, FRESH_RUNNING, false); // device went offline
    sweep(app);
    expect(workerStatus(app)).toBe("failed");
  });

  it("ignores a hidden session", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, FRESH_RUNNING);
    app.store.run("UPDATE cli_agent_sessions SET hidden=1 WHERE key=?", WORKER_KEY);
    sweep(app);
    expect(workerStatus(app)).toBe("failed");
  });

  it("never revives replaced reviewers or terminal review gates", async () => {
    const replaced = await fixture();
    seed(replaced, { replaced: true });
    syncSession(replaced, WORKER_REF, FRESH_RUNNING);
    sweep(replaced);
    expect(workerStatus(replaced)).toBe("failed");

    const gated = await fixture();
    seed(gated, { gatePhase: "failed" });
    syncSession(gated, WORKER_REF, FRESH_RUNNING);
    sweep(gated);
    expect(workerStatus(gated)).toBe("failed");

    const live = await fixture();
    seed(live, { gatePhase: "implementing" });
    syncSession(live, WORKER_REF, FRESH_RUNNING);
    sweep(live);
    expect(workerStatus(live)).toBe("active");
  });

  it("never revives stopped workers or rows of finished runs", async () => {
    const stopped = await fixture();
    seed(stopped, { workerStatus: "stopped" });
    syncSession(stopped, WORKER_REF, FRESH_RUNNING);
    sweep(stopped);
    expect(workerStatus(stopped)).toBe("stopped");

    const finished = await fixture();
    seed(finished, { runStatus: "finished" });
    syncSession(finished, WORKER_REF, FRESH_RUNNING);
    sweep(finished);
    expect(workerStatus(finished)).toBe("failed");
  });
});

describe("self-op revival", () => {
  it("an authenticated self op proves liveness and revives the row", async () => {
    const app = await fixture();
    seed(app);
    const res = await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "恢复了" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
    expect(String(latestDispatch(app)?.status)).toBe("running");
    expect(latestDispatch(app)?.settled_at).toBeNull();
  });

  it("a self op never flips a deliberately stopped worker", async () => {
    const app = await fixture();
    seed(app, { workerStatus: "stopped" });
    const res = await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "还在" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("stopped");
  });

  it("a self op on a finished run stays historical", async () => {
    const app = await fixture();
    seed(app, { runStatus: "finished" });
    await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "晚了" });
    expect(workerStatus(app)).toBe("failed");
  });

  it("a self op cannot revive a retired review gate", async () => {
    const app = await fixture();
    seed(app, { gatePhase: "failed" });
    await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "还在" });
    expect(workerStatus(app)).toBe("failed");
  });
});

describe("lead send and reply revival", () => {
  it("queue send delivers to a failed worker with a live session and reopens the assignment", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, QUIET_IDLE); // explicit lead probe may revive a quiet idle session
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
    // The reopen supersedes the failed dispatch with a fresh running one.
    const dispatches = app.store.all("SELECT status FROM cli_team_dispatches WHERE worker_id='w1' ORDER BY rowid");
    expect(dispatches.map((d) => String(d.status))).toEqual(["failed", "running"]);
  });

  it("lead send stays rejected when the failed worker's session is gone", async () => {
    const app = await fixture();
    seed(app);
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(false);
    expect(res.error ?? "").toContain("已不在设备上");
    expect(workerStatus(app)).toBe("failed");
  });

  it("lead send keeps rejecting a deliberately stopped worker", async () => {
    const app = await fixture();
    seed(app, { workerStatus: "stopped" });
    syncSession(app, WORKER_REF, FRESH_RUNNING);
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(false);
    expect(res.error ?? "").toContain("已停止");
    expect(workerStatus(app)).toBe("stopped");
  });

  it("lead reply reaches a failed worker with a live session and revives the row", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, QUIET_IDLE);
    app.store.insert("cli_team_mail", {
      id: "q1", run_id: "run1", seq: 1, sender: "worker:w1", recipient: "lead",
      type: "question", subject: "提问", body: "继续吗？", status: "pending", created_at: Date.now(),
    });
    const res = teams(app).cmdReply(LEAD_KEY, { mailId: "q1", text: "继续" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("active");
  });

  it("lead reply stays rejected when the failed worker's session is gone", async () => {
    const app = await fixture();
    seed(app);
    app.store.insert("cli_team_mail", {
      id: "q1", run_id: "run1", seq: 1, sender: "worker:w1", recipient: "lead",
      type: "question", subject: "提问", body: "继续吗？", status: "pending", created_at: Date.now(),
    });
    const res = teams(app).cmdReply(LEAD_KEY, { mailId: "q1", text: "继续" });
    expect(res.ok).toBe(false);
    expect(res.error ?? "").toContain("已不在设备上");
    expect(workerStatus(app)).toBe("failed");
  });
});
