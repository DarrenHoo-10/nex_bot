// A `failed` team worker row is an inference from one failed delivery, not a verdict:
// when the underlying session proves alive again, the row must follow the evidence back
// to `active` (and its failed task back to `running`), or the worker stays unreachable
// to the lead even though it is working. `stopped` stays deliberate and is never revived.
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

function seed(
  app: Awaited<ReturnType<typeof fixture>>,
  opts: { runStatus?: string; workerStatus?: string; sessionState?: string | null } = {},
): void {
  const store = app.store;
  const now = Date.now();
  store.run(
    "INSERT INTO cli_team_runs (id, lead_key, device_id, title, cwd, limits_json, status, created_at, updated_at) VALUES ('run1', ?, ?, '协作', '/tmp/w', '{}', ?, ?, ?)",
    LEAD_KEY, DEV, opts.runStatus ?? "active", now, now,
  );
  store.run(
    "INSERT INTO cli_team_workers (id, run_id, name, engine, device_id, cwd, title, permissions, status, created_at, updated_at, session_key) VALUES ('w1', 'run1', 'codex-1', 'codex', ?, '/tmp/w', '', 'full', ?, ?, ?, ?)",
    DEV, opts.workerStatus ?? "failed", now, now, WORKER_KEY,
  );
  store.run(
    "INSERT INTO cli_team_tasks (id, run_id, worker_id, title, spec, status, created_at, updated_at) VALUES ('t1', 'run1', 'w1', '任务', 'spec', 'failed', ?, ?)",
    now, now,
  );
  if (opts.sessionState !== null) {
    store.run(
      "INSERT INTO cli_agent_sessions (key, device_id, engine, native_id, config_dir, cwd, title, state, last_activity_at, hidden, first_seen_at, updated_at) VALUES (?, ?, 'codex', 'nx1', '', '/tmp/w', '', ?, ?, 0, ?, ?)",
      WORKER_KEY, DEV, opts.sessionState ?? "idle", now, now, now,
    );
  }
}

const sweep = (app: Awaited<ReturnType<typeof fixture>>) =>
  (app.cliTeams as unknown as { sweep(): void }).sweep();
const workerStatus = (app: Awaited<ReturnType<typeof fixture>>) =>
  String(app.store.get("SELECT status FROM cli_team_workers WHERE id='w1'")?.status);
const taskStatus = (app: Awaited<ReturnType<typeof fixture>>) =>
  String(app.store.get("SELECT status FROM cli_team_tasks WHERE id='t1'")?.status);
type Teams = {
  handleCall(deviceId: string, ref: CliSessionRef | null, command: string, args: Record<string, unknown>): Promise<{ ok: boolean; error?: string }>;
  cmdSend(leadKey: string, args: Record<string, unknown>): Promise<{ ok: boolean; error?: string }>;
};
const teams = (app: Awaited<ReturnType<typeof fixture>>) => app.cliTeams as unknown as Teams;

describe("failed worker revival from liveness evidence", () => {
  it("sweep revives a failed worker whose device session still exists", async () => {
    const app = await fixture();
    seed(app);
    sweep(app);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
  });

  it("sweep leaves `failed` alone when the session is stopped or absent", async () => {
    const stopped = await fixture();
    seed(stopped, { sessionState: "stopped" });
    sweep(stopped);
    expect(workerStatus(stopped)).toBe("failed");
    expect(taskStatus(stopped)).toBe("failed");

    const absent = await fixture();
    seed(absent, { sessionState: null });
    sweep(absent);
    expect(workerStatus(absent)).toBe("failed");
  });

  it("sweep never revives stopped workers or rows of finished runs", async () => {
    const stopped = await fixture();
    seed(stopped, { workerStatus: "stopped", sessionState: "idle" });
    sweep(stopped);
    expect(workerStatus(stopped)).toBe("stopped");

    const finished = await fixture();
    seed(finished, { runStatus: "finished" });
    sweep(finished);
    expect(workerStatus(finished)).toBe("failed");
  });

  it("an authenticated self op proves liveness and revives the row", async () => {
    const app = await fixture();
    seed(app);
    const res = await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "恢复了" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
  });

  it("a self op never flips a deliberately stopped worker", async () => {
    const app = await fixture();
    seed(app, { workerStatus: "stopped" });
    const res = await teams(app).handleCall(DEV, WORKER_REF, "note", { text: "还在" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("stopped");
  });

  it("lead send revives a failed worker whose session is present and delivers", async () => {
    const app = await fixture();
    seed(app);
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(true);
    expect(workerStatus(app)).toBe("active");
    expect(taskStatus(app)).toBe("running");
  });

  it("lead send stays rejected when the failed worker's session is gone", async () => {
    const app = await fixture();
    seed(app, { sessionState: "stopped" });
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(false);
    expect(res.error ?? "").toContain("已不在设备上");
    expect(workerStatus(app)).toBe("failed");
  });

  it("lead send keeps rejecting a deliberately stopped worker", async () => {
    const app = await fixture();
    seed(app, { workerStatus: "stopped" });
    const res = await teams(app).cmdSend(LEAD_KEY, { worker: "codex-1", text: "继续" });
    expect(res.ok).toBe(false);
    expect(res.error ?? "").toContain("已停止");
    expect(workerStatus(app)).toBe("stopped");
  });
});
