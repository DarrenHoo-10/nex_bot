// A `failed` team worker row is an inference from one failed delivery, not a verdict:
// when the underlying session proves alive again, the row must follow the evidence back
// to `active` (with its task and newest failed dispatch), or the worker stays unreachable
// to the lead even though it is working. `stopped` stays deliberate and is never revived,
// and rows outside their review turn (waiting, needs_decision, terminal gates, replaced
// reviewers) stay historical so `nex done` and the review state machine stay consistent.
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

/** Replace the workbench with a stub whose steer submissions settle immediately. */
function stubSteerDelivery(app: Awaited<ReturnType<typeof fixture>>): void {
  (app.cliTeams as unknown as { workbench: Record<string, unknown> }).workbench = {
    submit: async () => ({ status: "sent", messageId: "stub-message" }),
    queueForSessionKey: () => undefined,
  };
}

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
const freshRunning = () => ({ state: "running", lastActivityAt: Date.now() });
const quietIdle = () => ({ state: "idle", lastActivityAt: Date.now() - 60_000 });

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
    gatePending?: string;
    gateRole?: "implementer" | "reviewer";
    failedAtMsAgo?: number;
  } = {},
): void {
  const store = app.store;
  const now = Date.now();
  store.run(
    "INSERT INTO cli_team_runs (id, lead_key, device_id, title, cwd, limits_json, status, created_at, updated_at) VALUES ('run1', ?, ?, '协作', '/tmp/w', '{}', ?, ?, ?)",
    LEAD_KEY, DEV, opts.runStatus ?? "active", now, now,
  );
  if (opts.replaced || opts.gatePhase) {
    store.run(
      "INSERT INTO cli_team_workers (id, run_id, name, engine, device_id, cwd, title, permissions, status, created_at, updated_at) VALUES ('w2', 'run1', 'claude-1', 'claude', ?, '/tmp/w', '', 'full', 'active', ?, ?)",
      DEV, now, now,
    );
  }
  const failedAt = now - (opts.failedAtMsAgo ?? (opts.workerStatus === undefined || opts.workerStatus === "failed" ? 60_000 : 0));
  store.run(
    "INSERT INTO cli_team_workers (id, run_id, name, engine, device_id, cwd, title, permissions, status, created_at, updated_at, session_key, review_replaced_by) VALUES ('w1', 'run1', 'codex-1', 'codex', ?, '/tmp/w', '', 'full', ?, ?, ?, ?, ?)",
    DEV, opts.workerStatus ?? "failed", now, failedAt, WORKER_KEY, opts.replaced ? "w2" : null,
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
    const implementer = opts.gateRole === "reviewer" ? "w2" : "w1";
    const reviewer = opts.gateRole === "reviewer" ? "w1" : "w2";
    store.run(
      "INSERT INTO cli_team_reviews (run_id, implementer, reviewer, phase, pending_phase, round, max_rounds, updated_at) VALUES ('run1', ?, ?, ?, ?, 1, 3, ?)",
      implementer, reviewer, opts.gatePhase, opts.gatePending ?? null, now,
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

describe("sweep reconciliation of failed workers", () => {
  it("revives a failed worker whose session still runs, restoring task and dispatch", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, freshRunning());
    sweep(app);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
    const dispatch = latestDispatch(app);
    expect(String(dispatch?.status)).toBe("running");
    expect(dispatch?.settled_at).toBeNull();
  });

  it("keeps a failure younger than the grace window even while the session runs", async () => {
    const app = await fixture();
    seed(app, { failedAtMsAgo: 500 });
    syncSession(app, WORKER_REF, freshRunning());
    sweep(app);
    expect(workerStatus(app)).toBe("failed");
  });

  it("ignores a quiet idle session, even with a device-clock-fresh mtime", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, { state: "idle", lastActivityAt: Date.now() + 60_000 });
    sweep(app);
    expect(workerStatus(app)).toBe("failed");
    expect(taskStatus(app)).toBe("failed");
    expect(String(latestDispatch(app)?.status)).toBe("failed");
  });

  it("ignores rows of an offline device", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, freshRunning());
    syncSession(app, WORKER_REF, freshRunning(), false); // device went offline
    sweep(app);
    expect(workerStatus(app)).toBe("failed");
  });

  it("ignores a hidden or an archived session", async () => {
    const hidden = await fixture();
    seed(hidden);
    syncSession(hidden, WORKER_REF, freshRunning());
    hidden.store.run("UPDATE cli_agent_sessions SET hidden=1 WHERE key=?", WORKER_KEY);
    sweep(hidden);
    expect(workerStatus(hidden)).toBe("failed");

    const archived = await fixture();
    seed(archived);
    syncSession(archived, WORKER_REF, { ...freshRunning(), archived: true });
    sweep(archived);
    expect(workerStatus(archived)).toBe("failed");
  });

  it("only revives the member whose review turn it is", async () => {
    const replaced = await fixture();
    seed(replaced, { replaced: true });
    syncSession(replaced, WORKER_REF, freshRunning());
    sweep(replaced);
    expect(workerStatus(replaced)).toBe("failed");

    const deciding = await fixture();
    seed(deciding, { gatePhase: "needs_decision", gateRole: "reviewer" });
    syncSession(deciding, WORKER_REF, freshRunning());
    sweep(deciding);
    expect(workerStatus(deciding)).toBe("failed");

    const waitingOnImpl = await fixture();
    seed(waitingOnImpl, { gatePhase: "reviewing", gateRole: "implementer" });
    syncSession(waitingOnImpl, WORKER_REF, freshRunning());
    sweep(waitingOnImpl);
    expect(workerStatus(waitingOnImpl)).toBe("failed");

    const reviewing = await fixture();
    seed(reviewing, { gatePhase: "reviewing", gateRole: "reviewer", workerStatus: "failed" });
    syncSession(reviewing, WORKER_REF, freshRunning());
    sweep(reviewing);
    expect(workerStatus(reviewing)).toBe("active");

    const implementing = await fixture();
    seed(implementing, { gatePhase: "implementing" });
    syncSession(implementing, WORKER_REF, freshRunning());
    sweep(implementing);
    expect(workerStatus(implementing)).toBe("active");
  });

  it("a terminal gate with a lingering pending_phase never revives", async () => {
    const sweepCase = await fixture();
    seed(sweepCase, { gatePhase: "failed", gatePending: "implementing" });
    syncSession(sweepCase, WORKER_REF, freshRunning());
    sweep(sweepCase);
    expect(workerStatus(sweepCase)).toBe("failed");

    const selfOpCase = await fixture();
    seed(selfOpCase, { gatePhase: "cancelled", gatePending: "implementing" });
    await teams(selfOpCase).handleCall(DEV, WORKER_REF, "note", { text: "还在" });
    expect(workerStatus(selfOpCase)).toBe("failed");
  });

  it("never revives stopped workers or rows of finished runs", async () => {
    const stopped = await fixture();
    seed(stopped, { workerStatus: "stopped" });
    syncSession(stopped, WORKER_REF, freshRunning());
    sweep(stopped);
    expect(workerStatus(stopped)).toBe("stopped");

    const finished = await fixture();
    seed(finished, { runStatus: "finished" });
    syncSession(finished, WORKER_REF, freshRunning());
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

  it("a revived worker can report its assignment end to end", async () => {
    const app = await fixture();
    seed(app);
    const res = await teams(app).handleCall(DEV, WORKER_REF, "report", { taskId: "t1", outcome: "succeeded", brief: "完成" });
    expect(res.ok).toBe(true);
    expect(taskStatus(app)).toBe("succeeded");
  });

  it("a self op never flips a deliberately stopped worker", async () => {
    const app = await fixture();
    seed(app, { workerStatus: "stopped" });
    const res = await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "还在" });
    expect(res.ok).toBe(false);
    expect(workerStatus(app)).toBe("stopped");
  });

  it("note rejects finished runs, reported assignments, and mismatched assignmentId", async () => {
    const finished = await fixture();
    seed(finished, { runStatus: "finished", dispatchStatus: "running", workerStatus: "active" });
    const finRes = await teams(finished).handleCall(DEV, WORKER_REF, "note", { text: "迟到备注" });
    expect(finRes.ok).toBe(false);

    const reported = await fixture();
    seed(reported, { workerStatus: "active", dispatchStatus: "reported" });
    const repRes = await teams(reported).handleCall(DEV, WORKER_REF, "note", { text: "汇报后备注", assignmentId: "d1" });
    expect(repRes.ok).toBe(false);

    const running = await fixture();
    seed(running, { workerStatus: "active", dispatchStatus: "running" });
    const mismatchRes = await teams(running).handleCall(DEV, WORKER_REF, "note", { text: "旧指派备注", assignmentId: "stale-d0" });
    expect(mismatchRes.ok).toBe(false);
    expect((await teams(running).handleCall(DEV, WORKER_REF, "note", { text: "有效备注", assignmentId: "d1" })).ok).toBe(true);
  });

  it("a self op on a finished run stays historical", async () => {
    const app = await fixture();
    seed(app, { runStatus: "finished" });
    await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "晚了" });
    expect(workerStatus(app)).toBe("failed");
  });

  it("a self op cannot revive a row outside its review turn", async () => {
    const gateFailed = await fixture();
    seed(gateFailed, { gatePhase: "failed" });
    await teams(gateFailed).handleCall(DEV, WORKER_REF, "note", { text: "还在" });
    expect(workerStatus(gateFailed)).toBe("failed");

    const deciding = await fixture();
    seed(deciding, { gatePhase: "needs_decision", gateRole: "reviewer" });
    await teams(deciding).handleCall(DEV, WORKER_REF, "note", { text: "还在" });
    expect(workerStatus(deciding)).toBe("failed");
  });
});

describe("lead send and reply revival", () => {
  it("queue send delivers to a failed worker with a live session and reopens the assignment", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, quietIdle()); // explicit lead probe may revive a quiet idle session
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
    // The reopen supersedes the failed dispatch with a fresh running one.
    const dispatches = app.store.all("SELECT status FROM cli_team_dispatches WHERE worker_id='w1' ORDER BY rowid");
    expect(dispatches.map((d) => String(d.status))).toEqual(["failed", "running"]);
  });

  it("steer delivers to a failed worker with a live session and revives via the reopen", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, quietIdle());
    stubSteerDelivery(app);
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续", steer: true });
    expect(res.ok, JSON.stringify(res)).toBe(true);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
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
    syncSession(app, WORKER_REF, freshRunning());
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(false);
    expect(res.error ?? "").toContain("已停止");
    expect(workerStatus(app)).toBe("stopped");
  });

  it("lead reply reaches a failed worker with a live session and revives the row", async () => {
    const app = await fixture();
    seed(app);
    syncSession(app, WORKER_REF, quietIdle());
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

  it("lead reply rejects a replaced reviewer instead of queueing an answer", async () => {
    const app = await fixture();
    seed(app, { replaced: true });
    syncSession(app, WORKER_REF, quietIdle());
    app.store.insert("cli_team_mail", {
      id: "q1", run_id: "run1", seq: 1, sender: "worker:w1", recipient: "lead",
      type: "question", subject: "提问", body: "继续吗？", status: "pending", created_at: Date.now(),
    });
    const res = teams(app).cmdReply(LEAD_KEY, { mailId: "q1", text: "继续" });
    expect(res.ok).toBe(false);
    expect(workerStatus(app)).toBe("failed");
    const answers = app.store.all("SELECT id FROM cli_team_mail WHERE type='answer'");
    expect(answers).toHaveLength(0);
  });
});
