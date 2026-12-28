import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import type { IncomingMessage, ServerResponse } from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createPersonalApp } from "../index.ts";
import { enableCapture, pauseCapture } from "./capture.ts";
import { drainForHandoff, inspectDrainBlockers, type PersonalApp } from "./drain.ts";
import type { CdcSelection } from "./types.ts";

const WORKSPACE_KEY = "a".repeat(64);
const GENERATION = "1".repeat(32);

const SELECTION: CdcSelection = {
  workspaceKey: WORKSPACE_KEY,
  generation: GENERATION,
  maxEvents: 1000,
};

const cleanupDirs: string[] = [];
const openedApps: PersonalApp[] = [];

afterEach(async () => {
  for (const app of openedApps.splice(0)) {
    try {
      await app.close();
    } catch {
      // Ignore already closed apps.
    }
  }
  for (const dir of cleanupDirs.splice(0)) {
    if (path.dirname(dir) !== os.tmpdir() || !path.basename(dir).startsWith("nex-cdc-drain-")) {
      throw new Error("Unsafe temp cleanup path");
    }
    rmSync(dir, { recursive: true, force: true });
  }
});

async function createFixtureApp(options?: { enableCdc?: boolean }): Promise<PersonalApp> {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-cdc-drain-"));
  cleanupDirs.push(dir);
  const app = await createPersonalApp({
    dir,
    key: randomBytes(32),
    token: "synthetic-drain-owner-token",
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
    dictationProvider: null,
    listen: false,
    serviceOrigin: "http://127.0.0.1:18799",
  });
  openedApps.push(app);
  await vi.waitFor(() => expect(app.handoff.inspectInFlight()).not.toContain("reminder_in_flight"));
  if (options?.enableCdc !== false) {
    enableCapture({ core: app.store.db, runtime: app.runtime.projection.db }, SELECTION);
  }
  return app;
}

function seedBotConversation(app: PersonalApp): { botId: string; conversationId: string } {
  const botId = app.store.createBot("Drain Test Bot");
  const conversationId = app.store.createConversation(botId, "Drain Test Chat");
  return { botId, conversationId };
}

function insertTask(
  app: PersonalApp,
  botId: string,
  conversationId: string,
  overrides: { id: string; status: string; endedAt: number | null },
) {
  const createdAt = Date.now() - 5_000;
  app.store.insert("tasks", {
    id: overrides.id,
    ...app.store.scope(),
    conversation_id: conversationId,
    bot_id: botId,
    initiated_by_session_id: app.store.session,
    authorized_session_id: app.store.session,
    objective: "drain fixture task",
    status: overrides.status,
    legacy_max_model_calls: 10,
    legacy_max_tool_calls: 10,
    legacy_token_budget: 10_000,
    legacy_deadline_at: createdAt + 60_000,
    run_generation: 1,
    result_summary: overrides.endedAt ? "done" : null,
    created_at: createdAt,
    ended_at: overrides.endedAt,
    version: 1,
  });
}

describe("CDC handoff drain (drainForHandoff)", () => {
  it("refuses to drain coupled root workspace without side effects", async () => {
    const app = await createFixtureApp();

    expect(inspectDrainBlockers(app, true)).toEqual(["root_workspace_coupled"]);
    expect(await drainForHandoff(app, true)).toBe(false);
    expect(app.handoff.isDrained()).toBe(false);
    expect(app.runtime.closing).toBe(false);
    expect(app.handoff.isClosed()).toBe(false);
  });

  it("keeps admission open while a device response is pending", async () => {
    const app = await createFixtureApp();
    const timer = setTimeout(() => {}, 60_000);
    try {
      app.gateway.pending.set("pending", { deviceId: "fixture", timer, resolve() {}, reject() {} });
      expect(inspectDrainBlockers(app, false)).toContain("device_calls_in_flight");
      expect(await drainForHandoff(app, false)).toBe(false);
      expect(app.handoff.hasStoppedAdmission()).toBe(false);
      expect(app.gateway.pending.has("pending")).toBe(true);
    } finally {
      clearTimeout(timer);
      app.gateway.pending.delete("pending");
    }
  });

  it("drains an idle non-root app, keeps both DBs readable with active CDC, and coordinates close()", async () => {
    const app = await createFixtureApp();
    // Historically settled task, idle bound device, and settled assistant_usage must NOT block drain.
    const { botId, conversationId } = seedBotConversation(app);
    const settledAt = Date.now() - 1_000;
    insertTask(app, botId, conversationId, { id: "task-settled", status: "succeeded", endedAt: settledAt });
    app.gateway.pair("Idle Laptop Fixture");
    app.store.insert("assistant_usage", {
      id: "usage-historical",
      bot_id: botId,
      task_id: null,
      purpose: "extract",
      model: "fixture-model",
      status: "unknown",
      reserved_tokens: 100,
      input_tokens: null,
      cache_read: null,
      cache_write: null,
      output_tokens: null,
      created_at: settledAt - 500,
      finished_at: settledAt,
    });

    expect(inspectDrainBlockers(app, false)).toEqual([]);
    expect(await drainForHandoff(app, false)).toBe(true);
    expect(app.handoff.isDrained()).toBe(true);
    expect(app.runtime.closing).toBe(true);

    // Both source DBs stay open, readable, and CDC metadata remains active for final watermark signing.
    const coreMeta = app.store.db.prepare("SELECT state, workspace_key, generation FROM __nex_cdc_meta WHERE id = 1").get() as {
      state?: string;
      workspace_key?: string;
      generation?: string;
    };
    const runtimeMeta = app.runtime.projection.db
      .prepare("SELECT state, workspace_key, generation FROM __nex_cdc_meta WHERE id = 1")
      .get() as { state?: string; workspace_key?: string; generation?: string };
    expect(coreMeta).toEqual({ state: "active", workspace_key: WORKSPACE_KEY, generation: GENERATION });
    expect(runtimeMeta).toEqual({ state: "active", workspace_key: WORKSPACE_KEY, generation: GENERATION });

    // Repeat drain call is idempotent while both DBs remain open and CDC stays active.
    expect(await drainForHandoff(app, false)).toBe(true);

    // New HTTP requests routed directly to a drained app are rejected cleanly without touching business logic.
    let statusCode = 0;
    let bodyText = "";
    const fakeReq = { method: "GET", url: "/health", headers: { host: "127.0.0.1:18799" } } as IncomingMessage;
    const fakeRes = {
      req: fakeReq,
      writeHead(code: number) {
        statusCode = code;
        return this;
      },
      end(chunk?: string | Buffer) {
        if (chunk !== undefined) bodyText += chunk.toString();
        return this;
      },
    } as unknown as ServerResponse;
    await app.handleRequest(fakeReq, fakeRes);
    expect(statusCode).toBe(503);
    expect(bodyText).toContain("workspace_handoff");

    // Coordinated shutdown must close projection & core DBs cleanly without double-close errors.
    await app.close();
    await app.close();
    expect(app.handoff.isClosed()).toBe(true);
    expect(await drainForHandoff(app, false)).toBe(false);
  });

  it("refuses drain when CDC is missing or paused", async () => {
    const appNoCdc = await createFixtureApp({ enableCdc: false });
    expect(inspectDrainBlockers(appNoCdc, false)).toContain("cdc_not_active");
    expect(await drainForHandoff(appNoCdc, false)).toBe(false);
    expect(appNoCdc.handoff.isDrained()).toBe(false);

    const appPaused = await createFixtureApp({ enableCdc: true });
    pauseCapture({ core: appPaused.store.db, runtime: appPaused.runtime.projection.db }, SELECTION);
    expect(inspectDrainBlockers(appPaused, false)).toContain("cdc_not_active");
    expect(await drainForHandoff(appPaused, false)).toBe(false);
    expect(appPaused.handoff.isDrained()).toBe(false);
  });

  it("returns false without cancelling or stopping when an active task is present", async () => {
    const app = await createFixtureApp();
    const { botId, conversationId } = seedBotConversation(app);
    insertTask(app, botId, conversationId, { id: "task-open", status: "running", endedAt: null });

    expect(inspectDrainBlockers(app, false)).toContain("tasks_in_flight");
    expect(await drainForHandoff(app, false)).toBe(false);
    expect(app.handoff.isDrained()).toBe(false);
    expect(app.runtime.closing).toBe(false);

    // Must not cancel or modify the active task.
    const row = app.store.get("SELECT status, ended_at FROM tasks WHERE id = ?", "task-open");
    expect(row).toEqual({ status: "running", ended_at: null });
  });

  it("returns false for unknown or unsettled remote CLI ops, Feishu/WeCom deliveries, memory forget, auth, and attachments", async () => {
    const app = await createFixtureApp();

    // 1. Unknown CLI op receipt (must not replay or drop)
    app.store.insert("cli_agent_ops", {
      id: "op-unknown",
      device_id: "dev-1",
      session_key: "dev-1:s1",
      op: "send",
      args_json: "{}",
      status: "unknown",
      error_code: null,
      created_by: app.store.session,
      created_at: Date.now(),
      finished_at: null,
    });
    expect(inspectDrainBlockers(app, false)).toContain("cli_ops_in_flight");
    expect(await drainForHandoff(app, false)).toBe(false);
    app.store.run("UPDATE cli_agent_ops SET status = 'succeeded', finished_at = ? WHERE id = ?", Date.now(), "op-unknown");

    // 2. Feishu delivery requiring reconciliation
    app.store.insert("feishu_delivery_parts", {
      id: "fp-1",
      source_key: "src-1",
      app_id: "cli_app_1",
      chat_id: "oc_1",
      conversation_id: "conv-1",
      root_id: null,
      job_id: null,
      content: "{}",
      part: 0,
      operation: "send",
      target_id: null,
      message_id: null,
      uuid: "uuid-1",
      state: "needs_reconciliation",
      attempts: 1,
      next_at: Date.now(),
      subscription_id: null,
      subscription_version: null,
      content_kind: null,
      audience: "private",
      actor_open_id: null,
      created_at: Date.now(),
    });
    expect(inspectDrainBlockers(app, false)).toContain("feishu_delivery_in_flight");
    expect(await drainForHandoff(app, false)).toBe(false);
    app.store.run("UPDATE feishu_delivery_parts SET state = 'sent' WHERE id = ?", "fp-1");

    // 3. Unfinished memory forget rule
    app.store.insert("memory_forget_rules", {
      id: "mf-1",
      selector_hash: "c".repeat(64),
      plan_json: "{}",
      status: "cleaning",
      created_at: Date.now(),
      completed_at: null,
    });
    expect(inspectDrainBlockers(app, false)).toContain("memory_forget_pending");
    expect(await drainForHandoff(app, false)).toBe(false);
    app.store.run("UPDATE memory_forget_rules SET status = 'completed', completed_at = ? WHERE id = ?", Date.now(), "mf-1");

    // 4. Active non-expired login transaction
    app.store.insert("login_transactions", {
      id: "lt-1",
      provider_id: "oidc-1",
      protocol: "oidc",
      client_binding_hash: "d".repeat(64),
      nonce_hash: "e".repeat(64),
      status: "pending",
      state_hash: "f".repeat(64),
      secret_ref: "identity-login:lt-1",
      challenge_json: null,
      attempts: 0,
      created_at: Date.now(),
      expires_at: Date.now() + 60_000,
    });
    expect(inspectDrainBlockers(app, false)).toContain("login_transactions_pending");
    expect(await drainForHandoff(app, false)).toBe(false);
    app.store.run("UPDATE login_transactions SET status = 'consumed', secret_ref = NULL, consumed_at = ? WHERE id = ?", Date.now(), "lt-1");

    // 5. Pending attachment deletion
    app.store.insert("pending_attachment_deletions", {
      object_key: "att/obj-1",
      created_at: Date.now(),
      attempts: 0,
      next_retry_at: 0,
    });
    expect(inspectDrainBlockers(app, false)).toContain("attachments_pending");
    expect(await drainForHandoff(app, false)).toBe(false);
    app.store.run("DELETE FROM pending_attachment_deletions WHERE object_key = ?", "att/obj-1");

    // Once all blockers clear, drain succeeds cleanly.
    expect(inspectDrainBlockers(app, false)).toEqual([]);
    expect(await drainForHandoff(app, false)).toBe(true);
  });
});
