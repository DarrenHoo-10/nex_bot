import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createPersonalApp } from "./index.ts";
import { CoreStore, canonical, hash, id, now } from "./store.ts";
import type { TaskRuntime } from "./runtime.ts";
import {
  A2ATaskCoordinator,
  mapBotDelegationToA2AEnvelope,
  mapBotDispatchToA2AEnvelope,
  mapTeamAssignmentToA2AEnvelope,
} from "./a2a-tasks.ts";
import { A2A_PROTOCOL_VERSION, A2AProtocolError } from "../../shared/a2a-task.ts";

const cleanup: (() => void | Promise<void>)[] = [];
afterEach(async () => {
  for (const fn of cleanup.splice(0).reverse()) await fn();
});

function createTestStore(): CoreStore {
  const dir = mkdtempSync(path.join(tmpdir(), "a2a-tasks-test-"));
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  const store = new CoreStore(dir, randomBytes(32), "synthetic-token");
  store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
  return store;
}

function testModel(store: CoreStore) {
  const connection = store.defaultConnection();
  if (!connection) throw new Error("fixture model connection missing");
  return {
    connectionId: String(connection.id),
    provider: String(connection.provider_id),
    endpoint: String(connection.endpoint),
    model: String(connection.default_model),
    reasoning: "off" as const,
  };
}

function seedBotTask(store: CoreStore, botId: string, objective = "完成第一阶段切片"): string {
  const convId = store.createConversation(botId, objective);
  return store.accept(convId, objective, `msg-${id()}`, store.session, testModel(store));
}

function seedTaskRun(store: CoreStore, taskId: string, conversationId: string, botId: string, runtimeSessionId: string): string {
  const connection = store.defaultConnection();
  if (!connection) throw new Error("fixture model connection missing");
  const runId = id();
  store.insert("task_runs", {
    id: runId,
    task_id: taskId,
    ...store.scope(),
    conversation_id: conversationId,
    bot_id: botId,
    runtime_session_id: runtimeSessionId,
    run_no: 1,
    worker_instance_id: id(),
    model_connection_id: String(connection.id),
    model_connection_version: Number(connection.version ?? 1),
    model_id: String(connection.default_model),
    status: "active",
    wait_started_at: null,
    release_after_at: null,
    started_at: now(),
    ended_at: null,
    version: 1,
  });
  return runId;
}

function seedCliSession(
  store: CoreStore,
  key: string,
  engine: "claude" | "codex" | "agy" | "zcode" | "pi",
  deviceId: string,
  cwd = "/repo/a2a",
): void {
  const ts = now();
  const nativeId = key.split(":")[2] ?? id();
  store.run(
    `INSERT OR REPLACE INTO cli_agent_sessions
      (key, device_id, engine, native_id, config_dir, cwd, title, git_branch, state, waiting_for, live_in, terminal, model, cli_version, last_activity_at, hidden, first_seen_at, updated_at)
     VALUES(?,?,?,?,?,?,?,?,?,NULL,'background',NULL,NULL,NULL,?,0,?,?)`,
    key,
    deviceId,
    engine,
    nativeId,
    "/cfg",
    cwd,
    "CLI Session",
    "main",
    "idle",
    ts,
    ts,
    ts,
  );
}

function seedVerifiedLeadSession(
  store: CoreStore,
  key: string,
  engine: "claude" | "codex" | "agy" | "zcode" | "pi",
  deviceId: string,
  cwd = "/repo/a2a",
): void {
  seedCliSession(store, key, engine, deviceId, cwd);
  const ts = now();
  store.insert("cli_team_runs", {
    id: `lead_seed_${id()}`,
    lead_key: key,
    device_id: deviceId,
    title: "可信主控会话",
    cwd,
    limits_json: JSON.stringify({ maxWorkers: 2 }),
    status: "finished",
    limit_hit: null,
    summary: null,
    created_at: ts,
    updated_at: ts,
    finished_at: ts,
  });
}


describe("A2ATaskCoordinator and legacy mappers", () => {
  it("preserves parent/root lineage across Bot A -> Lead -> Worker -> Lead handoffs", () => {
    const store = createTestStore();
    let clockMs = 10_000;
    const coordinator = new A2ATaskCoordinator(store, () => clockMs++);

    const botA = store.createBot("Bot-A");
    const rootTaskId = seedBotTask(store, botA, "协调 Codex 主控与 AGY 执行实现 A2A 切片");

    const dispatchId = id();
    const codexLeadKey = "dev1:codex:lead-1";
    const agyLeadKey = "dev2:agy:lead-2";
    const claudeLeadKey = "dev3:claude:lead-3";
    seedCliSession(store, codexLeadKey, "codex", "dev1");
    seedVerifiedLeadSession(store, agyLeadKey, "agy", "dev2");
    seedVerifiedLeadSession(store, claudeLeadKey, "claude", "dev3");
    const convId = String(store.get("SELECT conversation_id FROM tasks WHERE id=?", rootTaskId)!.conversation_id);

    store.insert("bot_cli_dispatches", {
      id: dispatchId,
      bot_id: botA,
      session_key: codexLeadKey,
      conversation_id: convId,
      session_id: store.session,
      title: "Codex 主控任务",
      done_when_json: JSON.stringify(["实现协议", "静态检查通过"]),
      team_runs_json: "[]",
      status: "running",
      rework_count: 0,
      after_turn: 0,
      base_turn: 0,
      base_ended_at: null,
      prompt_hash: null,
      sent_at: clockMs,
      created_at: clockMs,
      updated_at: clockMs,
    });

    coordinator.recordBotDispatchCreated({
      dispatchId,
      botId: botA,
      sessionKey: codexLeadKey,
      parentTaskId: rootTaskId,
      title: "Codex 主控任务",
      criteria: ["实现协议", "静态检查通过"],
      conversationId: convId,
      createdAt: clockMs,
    });

    const dispatchEnv = mapBotDispatchToA2AEnvelope(store, dispatchId);
    expect(dispatchEnv.parentTaskId).toBe(rootTaskId);
    expect(dispatchEnv.rootTaskId).toBe(rootTaskId);
    expect(dispatchEnv.receiver.engine).toBe("codex");
    expect(dispatchEnv.role).toBe("把关");

    // Create a Team run + worker task linked to the dispatch (Codex as Lead, AGY as Worker)
    const runId = `team_${id()}`;
    const workerId = id();
    const teamTaskId = id();
    const assign1 = id();

    store.insert("cli_team_runs", {
      id: runId,
      lead_key: codexLeadKey,
      device_id: "dev1",
      title: "A2A 垂直切片",
      cwd: "/repo/a2a",
      limits_json: JSON.stringify({ maxWorkers: 2 }),
      status: "active",
      limit_hit: null,
      summary: null,
      created_at: clockMs,
      updated_at: clockMs,
      finished_at: null,
    });

    store.insert("cli_team_workers", {
      id: workerId,
      run_id: runId,
      name: "agy-1",
      engine: "agy",
      device_id: "dev2",
      session_key: "dev2:agy:worker-1",
      workbench_id: null,
      cwd: "/repo/a2a",
      base_ref: "main",
      role: "实现",
      title: "执行端实现",
      permissions: "default",
      model: null,
      effort: null,
      status: "active",
      created_at: clockMs,
      updated_at: clockMs,
    });

    const launchMeta = coordinator.buildTeamTaskLaunchMeta({
      taskId: teamTaskId,
      runId,
      leadKey: codexLeadKey,
      workerId,
      workerName: "agy-1",
      engine: "agy",
      deviceId: "dev2",
      role: "实现",
      permissions: "default",
      upstreamDispatchId: dispatchId,
      callRequestId: "start-req-1",
    });

    store.insert("cli_team_tasks", {
      id: teamTaskId,
      run_id: runId,
      worker_id: workerId,
      role: "实现",
      title: "执行端实现",
      spec: store.encrypt("实现统一任务协议与护栏"),
      launch_json: JSON.stringify({
        engine: "agy",
        inTarget: "here",
        deviceId: "dev2",
        permissions: "default",
        a2a: launchMeta,
      }),
      after_json: "[]",
      status: "running",
      rounds: 1,
      result: null,
      created_at: clockMs,
      updated_at: clockMs,
    });
    store.insert("cli_team_dispatches", {
      id: assign1,
      task_id: teamTaskId,
      worker_id: workerId,
      start_op_id: null,
      retry_of: null,
      followup_spec: null,
      failures: 0,
      status: "running",
      nudged_turn: null,
      last_action_turn: null,
      created_at: clockMs,
      updated_at: clockMs,
      settled_at: null,
    });
    coordinator.recordTeamTaskStarted(teamTaskId);

    const beforeHandoff = mapTeamAssignmentToA2AEnvelope(store, teamTaskId);
    expect(beforeHandoff.parentTaskId).toBe(`dispatch:${dispatchId}`);
    expect(beforeHandoff.rootTaskId).toBe(rootTaskId);
    expect(beforeHandoff.sender.engine).toBe("codex");
    expect(beforeHandoff.receiver.engine).toBe("agy");
    expect(beforeHandoff.assignmentId).toBe(assign1);
    expect(beforeHandoff.version).toBe(1);

    // Lead Codex hands off task leadership to AGY Lead while preserving rootTaskId, permissions, and context
    const handoffReq = {
      taskId: teamTaskId,
      expectedVersion: 1,
      idempotencyKey: "handoff-codex-to-agy",
      from: {
        kind: "session",
        id: codexLeadKey,
        role: "把关",
        engine: "codex",
        deviceId: "dev1",
        sessionKey: codexLeadKey,
      },
      to: {
        kind: "session",
        id: agyLeadKey,
        role: "把关",
        engine: "agy",
        deviceId: "dev2",
        sessionKey: agyLeadKey,
      },
      targetRole: "把关",
      requiredCapabilities: ["orchestrate", "handoff", "workspace:read"],
      contextSummaryRef: {
        kind: "handover",
        refId: "ctx-handoff-1",
        digest: "sha256:handoff1",
        summary: "已确认边界条件，交由 AGY 主控接手验收",
      },
      reason: "主控接力",
    };

    const handoffRes = coordinator.handoff(handoffReq);
    expect(handoffRes.idempotent).toBe(false);
    expect(handoffRes.version).toBe(2);
    expect(handoffRes.rootTaskId).toBe(rootTaskId);
    expect(handoffRes.parentTaskId).toBe(`dispatch:${dispatchId}`);
    expect(handoffRes.assignmentId).not.toBe(assign1);
    expect(handoffRes.envelope.receiver.engine).toBe("agy");
    expect(handoffRes.envelope.status).toBe("delegated");
    expect(handoffRes.envelope.contextSummaryRef?.ancestry).toContain(`session:${codexLeadKey}`);

    // Persisted A2A status must take priority over legacy cli_team_tasks.status='running'
    expect(coordinator.resolveEnvelope(teamTaskId).status).toBe("delegated");

    // Exact duplicate handoff request returns idempotent replay without advancing version
    const replayRes = coordinator.handoff(handoffReq);
    expect(replayRes.idempotent).toBe(true);
    expect(replayRes.version).toBe(2);
    expect(replayRes.assignmentId).toBe(handoffRes.assignmentId);

    // Reusing the same idempotencyKey with a different field triggers idempotency_conflict
    try {
      coordinator.handoff({
        ...handoffReq,
        reason: "篡改参数重试",
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("idempotency_conflict");
    }

    // Old lead trying to handoff again is rejected (not_owner), and stale assignmentId report is blocked
    expect(() =>
      coordinator.handoff({
        ...handoffReq,
        expectedVersion: 2,
        idempotencyKey: "old-lead-hijack",
      }),
    ).toThrow(/不是当前任务持有者/);

    const staleGuard = coordinator.guardTeamReport({
      runId,
      workerId,
      workerName: "agy-1",
      task: store.get("SELECT t.*, ? AS assignment_id, 'stopped' AS assignment_status FROM cli_team_tasks t WHERE id=?", assign1, teamTaskId)!,
      assignmentId: assign1,
      outcome: "succeeded",
      hasReviewGate: false,
    });
    expect(staleGuard.action).toBe("reject");
    if (staleGuard.action === "reject") {
      expect(staleGuard.code).toBe("stale_assignment");
    }

    // Stale expectedVersion conflict on new owner handoff
    expect(() =>
      coordinator.handoff({
        taskId: teamTaskId,
        expectedVersion: 1,
        idempotencyKey: "stale-ver-handoff",
        from: handoffReq.to,
        to: { kind: "session", id: claudeLeadKey, role: "把关", engine: "claude", deviceId: "dev3", sessionKey: claudeLeadKey },
        targetRole: "把关",
        requiredCapabilities: ["orchestrate"],
      }),
    ).toThrow(/版本冲突/);

    // Cycle detection when AGY Lead attempts to hand off directly back to Codex Lead in ancestry
    try {
      coordinator.handoff({
        taskId: teamTaskId,
        expectedVersion: 2,
        idempotencyKey: "cycle-back-to-codex",
        from: handoffReq.to,
        to: handoffReq.from,
        targetRole: "把关",
        requiredCapabilities: ["orchestrate"],
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("cycle_detected");
    }
  });

  it("enforces recordEvent strict versioning, legal transitions, full idempotency hashes, and persisted status precedence", () => {
    const store = createTestStore();
    let clockMs = 20_000;
    const coordinator = new A2ATaskCoordinator(store, () => clockMs++);
    const bot = store.createBot("Bot-State");
    const rootTaskId = seedBotTask(store, bot, "状态流转检查");
    const dispatchId = id();
    const leadKey = "dev1:codex:lead";
    seedCliSession(store, leadKey, "codex", "dev1");

    store.insert("bot_cli_dispatches", {
      id: dispatchId,
      bot_id: bot,
      session_key: leadKey,
      conversation_id: null,
      session_id: store.session,
      title: "事件检查",
      done_when_json: "[]",
      team_runs_json: "[]",
      status: "running",
      rework_count: 0,
      after_turn: 0,
      base_turn: 0,
      base_ended_at: null,
      prompt_hash: null,
      sent_at: clockMs,
      created_at: clockMs,
      updated_at: clockMs,
    });
    coordinator.recordBotDispatchCreated({
      dispatchId,
      botId: bot,
      sessionKey: leadKey,
      parentTaskId: rootTaskId,
      title: "事件检查",
      criteria: [],
      createdAt: clockMs,
    });
    const dTaskId = `dispatch:${dispatchId}`;

    // Missing expectedVersion -> reject
    try {
      coordinator.recordEvent({
        protocolVersion: A2A_PROTOCOL_VERSION,
        eventId: id(),
        kind: "progress",
        taskId: dTaskId,
        parentTaskId: rootTaskId,
        rootTaskId,
        sender: { kind: "session", id: leadKey, role: "把关" },
        receiver: { kind: "bot", id: bot, role: "把关" },
        role: "把关",
        fromStatus: "delegated",
        toStatus: "in_progress",
        version: 2,
        idempotencyKey: "ev-missing-exp",
        occurredAt: clockMs,
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("version_conflict");
    }

    // Jumping version (version: 9 instead of current+1 = 2) -> reject without persisting
    try {
      coordinator.recordEvent({
        protocolVersion: A2A_PROTOCOL_VERSION,
        eventId: id(),
        kind: "progress",
        taskId: dTaskId,
        parentTaskId: rootTaskId,
        rootTaskId,
        sender: { kind: "session", id: leadKey, role: "把关" },
        receiver: { kind: "bot", id: bot, role: "把关" },
        role: "把关",
        fromStatus: "delegated",
        toStatus: "in_progress",
        version: 9,
        expectedVersion: 1,
        idempotencyKey: "ev-jump-ver",
        occurredAt: clockMs,
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("version_conflict");
    }

    // Mismatched fromStatus -> reject without persisting
    try {
      coordinator.recordEvent({
        protocolVersion: A2A_PROTOCOL_VERSION,
        eventId: id(),
        kind: "delivered",
        taskId: dTaskId,
        parentTaskId: rootTaskId,
        rootTaskId,
        sender: { kind: "session", id: leadKey, role: "把关" },
        receiver: { kind: "bot", id: bot, role: "把关" },
        role: "把关",
        fromStatus: "in_progress",
        toStatus: "delivered",
        version: 2,
        expectedVersion: 1,
        idempotencyKey: "ev-bad-from",
        occurredAt: clockMs,
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("invalid_transition");
    }
    expect(coordinator.listEvents(dTaskId)).toHaveLength(1);

    // Legal transition delegated -> delivered must persist status='delivered' even though legacy dispatch row says 'running'
    const deliveredPayload = {
      protocolVersion: A2A_PROTOCOL_VERSION,
      eventId: id(),
      kind: "delivered",
      taskId: dTaskId,
      parentTaskId: rootTaskId,
      rootTaskId,
      sender: { kind: "session", id: leadKey, role: "把关" },
      receiver: { kind: "bot", id: bot, role: "把关" },
      role: "把关",
      fromStatus: "delegated",
      toStatus: "delivered",
      version: 2,
      expectedVersion: 1,
      idempotencyKey: "ev-deliver-1",
      summary: "已完成初版交付",
      reason: "worker_done",
      contextSummaryRef: { kind: "handover", refId: "d1", digest: "sha256:1" },
      occurredAt: 20_500,
    };
    const evOk = coordinator.recordEvent(deliveredPayload);
    expect(evOk.idempotent).toBe(false);
    expect(evOk.envelope.status).toBe("delivered");
    expect(coordinator.resolveEnvelope(dTaskId).status).toBe("delivered");

    // Replaying same idempotencyKey with altered summary / occurredAt must trigger idempotency_conflict
    try {
      coordinator.recordEvent({
        ...deliveredPayload,
        eventId: id(),
        summary: "篡改摘要",
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("idempotency_conflict");
    }
    try {
      coordinator.recordEvent({
        ...deliveredPayload,
        eventId: id(),
        occurredAt: 99_999,
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("idempotency_conflict");
    }
  });

  it("integrates external agent.delegate with unified A2A state and prevents duplicate external delivery", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "a2a-ext-test-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: randomUUID(),
      identity: false,
      hostDevice: false,
      memoryRuntime: false,
      listen: false,
      serviceOrigin: "http://127.0.0.1:8080",
    });
    cleanup.push(() => app.close());
    app.store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
    vi.spyOn(app.runtime, "kick").mockImplementation(() => {});

    const senderBot = app.store.createBot("Alpha");
    const extBot = app.store.createBot("GrokExt");
    app.store.insert("external_bots", {
      bot_id: extBot,
      platform: "grok",
      ...app.store.scope(),
      token_hash: hash(randomUUID()),
      created_at: now(),
      updated_at: now(),
    });

    const convId = app.store.createConversation(senderBot, "外部委派");
    const parentTaskId = app.store.accept(convId, "请求外部助手协助", `msg-${id()}`, app.store.session, testModel(app.store));
    const parentTask = app.store.get("SELECT * FROM tasks WHERE id=?", parentTaskId)!;
    const taskRunId = seedTaskRun(app.store, parentTaskId, convId, senderBot, String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId)!.id));

    let externalCalls = 0;
    app.runtime.delegateExternal = async (req) => {
      externalCalls += 1;
      return {
        agentId: req.targetBotId,
        name: "GrokExt",
        external: true,
        platform: "grok",
        status: "succeeded",
        result: "外部助手已完成分析",
      };
    };

    const insertCall = (callId: string) => {
      const argsJson = JSON.stringify({ action: "agent.delegate", botId: extBot, message: "分析日志", idempotencyKey: "ext-idem-1" });
      app.store.insert("tool_calls", {
        id: callId,
        task_id: parentTaskId,
        run_id: taskRunId,
        ...app.store.scope(),
        conversation_id: convId,
        bot_id: senderBot,
        runtime_session_id: String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId)!.id),
        assistant_entry_id: id(),
        provider_tool_call_id: callId,
        tool_name: "agent.delegate",
        tool_version: "1",
        target_kind: "memory",
        target_id: extBot,
        arguments_json: argsJson,
        canonical_envelope: canonical({ callId }),
        argument_hash: hash(argsJson),
        status: "ready",
        created_at: now(),
      });
      return app.store.get("SELECT * FROM tool_calls WHERE id=?", callId)!;
    };

    const mockWorker = {
      child: { killed: false } as unknown as Parameters<TaskRuntime["delegate"]>[2]["child"],
      taskId: parentTaskId,
      runId: id(),
      runtimeId: id(),
      generation: Number(parentTask.run_generation),
      model: { provider: "openai", model: "fixture" } as Parameters<TaskRuntime["delegate"]>[2]["model"],
      waitingCalls: new Set<string>(),
      finished: false,
      streaming: "",
      rawStreamLen: 0,
      streamBoundaries: new Map(),
      maskSeen: new Map(),
      maskUnion: [],
      controller: new AbortController(),
    } as Parameters<TaskRuntime["delegate"]>[2];

    const call1 = insertCall(id());
    await app.runtime.delegate(call1, { botId: extBot, message: "分析日志", idempotencyKey: "ext-idem-1" }, mockWorker);
    expect(externalCalls).toBe(1);

    const extEnv = app.runtime.a2a.resolveEnvelope(`ext:${String(call1.id)}`);
    expect(extEnv.parentTaskId).toBe(parentTaskId);
    expect(extEnv.receiver.kind).toBe("external_bot");
    expect(extEnv.status).toBe("accepted");
    expect(app.runtime.a2a.listEvents(extEnv.taskId).map((e) => e.kind)).toEqual(["delegated", "delivered", "accepted"]);

    // Second external delegate with identical idempotencyKey must NOT call delegateExternal again
    const call2 = insertCall(id());
    await app.runtime.delegate(call2, { botId: extBot, message: "分析日志", idempotencyKey: "ext-idem-1" }, mockWorker);
    expect(externalCalls).toBe(1);
    const settledCall2 = app.store.get("SELECT status, result_json FROM tool_calls WHERE id=?", call2.id)!;
    expect(settledCall2.status).toBe("succeeded");
    expect(JSON.parse(String(settledCall2.result_json))).toMatchObject({ idempotent: true, external: true, status: "succeeded" });

    // Reusing the same idempotencyKey with different requiredCapabilities must reject
    const call3 = insertCall(id());
    await app.runtime.delegate(
      call3,
      { botId: extBot, message: "分析日志", idempotencyKey: "ext-idem-1", requiredCapabilities: ["review"] },
      mockWorker,
    );
    expect(externalCalls).toBe(1);
    const failedCall3 = app.store.get("SELECT status, result_json FROM tool_calls WHERE id=?", call3.id)!;
    expect(failedCall3.status).toBe("failed");
    expect(JSON.parse(String(failedCall3.result_json))).toMatchObject({ code: "idempotency_conflict" });
  });

  it("isolates stale Bot delegation completions after handoff and rejects forged teamCall handoff / unverified targets", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "a2a-team-auth-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: randomUUID(),
      identity: false,
      hostDevice: false,
      memoryRuntime: false,
      listen: false,
      serviceOrigin: "http://127.0.0.1:8080",
    });
    cleanup.push(() => app.close());
    app.store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
    const { store, cliTeams, a2a } = app;

    // 1. Stale Bot delegation completion isolation + persisted status precedence over cancelled old link
    const botA = store.createBot("Bot-A");
    const botB = store.createBot("Bot-B");
    const botC = store.createBot("Bot-C");
    const parentTaskId = seedBotTask(store, botA, "分析问题");
    const parentConv = String(store.get("SELECT conversation_id FROM tasks WHERE id=?", parentTaskId)!.conversation_id);
    const parentRuntime = String(store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", parentConv)!.id);
    const parentRunId = seedTaskRun(store, parentTaskId, parentConv, botA, parentRuntime);
    store.insert("tool_calls", {
      id: "call-1",
      task_id: parentTaskId,
      run_id: parentRunId,
      ...store.scope(),
      conversation_id: parentConv,
      bot_id: botA,
      runtime_session_id: parentRuntime,
      assistant_entry_id: id(),
      provider_tool_call_id: "call-1",
      tool_name: "agent.delegate",
      tool_version: "1",
      target_kind: "memory",
      target_id: botB,
      arguments_json: JSON.stringify({ action: "agent.delegate", botId: botB }),
      canonical_envelope: canonical({ callId: "call-1" }),
      argument_hash: hash(JSON.stringify({ action: "agent.delegate", botId: botB })),
      status: "ready",
      created_at: now(),
    });
    const childConv = store.createConversation(botB, "来自 Bot-A 的委派");
    const childTaskId = store.accept(childConv, "处理分析子任务", "a2a:call-1", store.session, testModel(store));
    const linkId = id();
    store.insert("a2a_messages", {
      id: linkId,
      call_id: "call-1",
      parent_task_id: parentTaskId,
      sender_bot_id: botA,
      receiver_bot_id: botB,
      child_conversation_id: childConv,
      child_task_id: childTaskId,
      root_task_id: parentTaskId,
      depth: 1,
      status: "running",
      payload: "分析问题并给出建议",
      created_at: now(),
    });
    const guard = a2a.checkBotDelegation({
      callId: "call-1",
      parentTaskId,
      senderBotId: botA,
      targetBotId: botB,
      message: "分析问题并给出建议",
      idempotencyKey: "del-1",
      requiredCapabilities: ["workspace:read"],
    });
    if (guard.kind === "allow") {
      a2a.recordBotDelegationCreated({
        link: store.get("SELECT * FROM a2a_messages WHERE id=?", linkId)!,
        idempotencyKey: guard.idempotencyKey,
        ancestry: guard.ancestry,
        requiredCapabilities: guard.requiredCapabilities,
      });
    }

    // Same idempotencyKey with different requiredCapabilities must conflict
    expect(() =>
      a2a.checkBotDelegation({
        callId: "call-2",
        parentTaskId,
        senderBotId: botA,
        targetBotId: botB,
        message: "分析问题并给出建议",
        idempotencyKey: "del-1",
        requiredCapabilities: ["workspace:write"],
      }),
    ).toThrow(A2AProtocolError);

    const handed = a2a.handoff({
      taskId: childTaskId,
      expectedVersion: 1,
      idempotencyKey: "bot-b-to-bot-c",
      from: { kind: "bot", id: botB, role: "执行" },
      to: { kind: "bot", id: botC, role: "把关" },
      targetRole: "把关",
      requiredCapabilities: ["orchestrate", "handoff"],
    });
    expect(handed.version).toBe(2);
    // Even though old a2a_messages link was marked cancelled during handoff, childTaskId stays 'delegated' (not cancelled)
    expect(mapBotDelegationToA2AEnvelope(store, childTaskId).status).toBe("delegated");

    const lateSettle = a2a.settleBotDelegation({
      linkId,
      assignmentId: "call-1",
      outcome: "succeeded",
      resultJson: JSON.stringify({ ok: true }),
    });
    expect(lateSettle.applied).toBe(false);
    expect(lateSettle.reason).toBe("stale_assignment");
    expect(a2a.resolveEnvelope(childTaskId).receiver.id).toBe(botC);

    // 2. teamCall("handoff") authentication + unknown/forged target rejection
    const runId = `team_${id()}`;
    const workerId = id();
    const teamTaskId = id();
    const realLeadKey = "dev1:claude:lead-real" as const;
    const attackerLeadKey = "dev1:codex:lead-other" as const;
    const validTargetLeadKey = "dev2:agy:lead-next" as const;
    seedCliSession(store, realLeadKey, "claude", "dev1");
    seedCliSession(store, attackerLeadKey, "codex", "dev1");
    seedVerifiedLeadSession(store, validTargetLeadKey, "agy", "dev2");

    store.insert("cli_team_runs", {
      id: runId,
      lead_key: realLeadKey,
      device_id: "dev1",
      title: "鉴权测试",
      cwd: "/repo/a2a",
      limits_json: JSON.stringify({ maxWorkers: 2 }),
      status: "active",
      limit_hit: null,
      summary: null,
      created_at: now(),
      updated_at: now(),
      finished_at: null,
    });
    store.insert("cli_team_workers", {
      id: workerId,
      run_id: runId,
      name: "codex-1",
      engine: "codex",
      device_id: "dev1",
      session_key: "dev1:codex:w1",
      workbench_id: null,
      cwd: "/repo/a2a",
      base_ref: null,
      role: "实现",
      title: "实现",
      permissions: "default",
      model: null,
      effort: null,
      status: "active",
      created_at: now(),
      updated_at: now(),
    });
    const meta = a2a.buildTeamTaskLaunchMeta({
      taskId: teamTaskId,
      runId,
      leadKey: realLeadKey,
      workerId,
      workerName: "codex-1",
      engine: "codex",
      deviceId: "dev1",
      role: "实现",
      permissions: "default",
    });
    store.insert("cli_team_tasks", {
      id: teamTaskId,
      run_id: runId,
      worker_id: workerId,
      role: "实现",
      title: "实现",
      spec: store.encrypt("安全鉴权测试"),
      launch_json: JSON.stringify({ engine: "codex", inTarget: "here", permissions: "default", a2a: meta }),
      after_json: "[]",
      status: "running",
      rounds: 1,
      result: null,
      created_at: now(),
      updated_at: now(),
    });
    a2a.recordTeamTaskStarted(teamTaskId);

    // Non-owner session forging args.request.from = realLeadKey must fail with not_owner
    const forgedFromRes = await cliTeams.handleCall("dev1", "codex:lead-other", "handoff", {
      request: {
        taskId: teamTaskId,
        expectedVersion: 1,
        idempotencyKey: "forged-from-1",
        from: { kind: "session", id: realLeadKey, role: "把关", sessionKey: realLeadKey },
        to: { kind: "session", id: validTargetLeadKey, role: "把关", engine: "agy", sessionKey: validTargetLeadKey },
        targetRole: "把关",
        requiredCapabilities: ["orchestrate"],
      },
    });
    expect(forgedFromRes.ok).toBe(false);
    expect(forgedFromRes.error).toBeTruthy();

    // Unknown target session must be rejected (not_found)
    const unknownTargetRes = await cliTeams.handleCall("dev1", "claude:lead-real", "handoff", {
      taskId: teamTaskId,
      expectedVersion: 1,
      idempotencyKey: "unknown-target-1",
      to: { kind: "session", id: "dev9:codex:nonexistent", role: "把关", engine: "codex", sessionKey: "dev9:codex:nonexistent" },
      targetRole: "把关",
      requiredCapabilities: ["orchestrate"],
    });
    expect(unknownTargetRes.ok).toBe(false);
    expect(unknownTargetRes.error).toBeTruthy();

    // Forged capabilities on a verified session must be rejected (permission_mismatch)
    const forgedCapRes = await cliTeams.handleCall("dev1", "claude:lead-real", "handoff", {
      taskId: teamTaskId,
      expectedVersion: 1,
      idempotencyKey: "forged-cap-1",
      to: {
        kind: "session",
        id: validTargetLeadKey,
        role: "把关",
        engine: "agy",
        sessionKey: validTargetLeadKey,
        capabilities: ["orchestrate", "super:root"],
      },
      targetRole: "把关",
      requiredCapabilities: ["orchestrate"],
    });
    expect(forgedCapRes.ok).toBe(false);
    expect(forgedCapRes.error).toBeTruthy();

    // Authentic caller + valid verified session succeeds
    const validRes = a2a.handoff({
      taskId: teamTaskId,
      expectedVersion: 1,
      idempotencyKey: "valid-team-handoff",
      from: { kind: "session", id: realLeadKey, role: "把关", sessionKey: realLeadKey },
      to: { kind: "session", id: validTargetLeadKey, role: "把关", engine: "agy", deviceId: "dev2", sessionKey: validTargetLeadKey },
      targetRole: "把关",
      requiredCapabilities: ["orchestrate", "handoff"],
    });
    expect(validRes.envelope.receiver.engine).toBe("agy");
  });

  it("guards worker ask, escalate, and note against ended dispatches, follow-up mismatches, and handoffs", () => {
    const store = createTestStore();
    const a2a = new A2ATaskCoordinator(store);
    const now = Date.now();
    store.run("INSERT INTO cli_team_runs(id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES('r-guard','dev:agy:lead','dev','协作','/repo',?,'active',?,?)", JSON.stringify({ maxWorkers: 2 }), now, now);
    store.run("INSERT INTO cli_team_workers(id,run_id,name,engine,device_id,cwd,title,permissions,status,created_at,updated_at) VALUES('w-guard','r-guard','codex-1','codex','dev','/repo','实现','full','active',?,?)", now, now);
    store.run("INSERT INTO cli_team_tasks(id,run_id,worker_id,role,title,spec,launch_json,status,rounds,created_at,updated_at) VALUES('t-guard','r-guard','w-guard','实现','实现功能','spec',?,'running',1,?,?)", JSON.stringify({ engine: "codex" }), now, now);
    store.insert("cli_team_dispatches", {
      id: "d-r1", task_id: "t-guard", worker_id: "w-guard", status: "running", created_at: now, updated_at: now, settled_at: null,
    });

    const loadTask = () => store.get(
      `SELECT t.*, d.id AS assignment_id, d.status AS assignment_status, d.followup_spec
       FROM cli_team_tasks t LEFT JOIN cli_team_dispatches d ON d.task_id=t.id AND d.worker_id=t.worker_id
       WHERE t.id='t-guard' ORDER BY d.created_at DESC LIMIT 1`,
    );

    // Round 1 running: allows omitted or exact match; rejects wrong/empty assignmentId.
    expect(a2a.guardTeamWorkerAction({ command: "ask", workerId: "w-guard", workerName: "codex-1", task: loadTask(), hasReviewGate: false })).toMatchObject({ action: "allow", assignmentId: "d-r1" });
    expect(a2a.guardTeamWorkerAction({ command: "escalate", workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "d-r1", hasReviewGate: false })).toMatchObject({ action: "allow", assignmentId: "d-r1" });
    expect(a2a.guardTeamWorkerAction({ command: "ask", workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "wrong", hasReviewGate: false }).action).toBe("reject");
    expect(a2a.guardTeamWorkerAction({ command: "note", workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "", hasReviewGate: false }).action).toBe("reject");

    // Reported dispatch on still-active run: rejects late ask, escalate, and note even with d-r1.
    store.run("UPDATE cli_team_dispatches SET status='reported', settled_at=? WHERE id='d-r1'", now + 1);
    for (const command of ["ask", "escalate", "note"] as const) {
      expect(a2a.guardTeamWorkerAction({ command, workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "d-r1", hasReviewGate: false }).action).toBe("reject");
    }

    // Gated Round 1 note without assignmentId is rejected (only single-round ungated allows omission).
    expect(a2a.guardTeamWorkerAction({ command: "note", workerId: "w-guard", workerName: "codex-1", task: { ...loadTask()!, assignment_status: "running" }, hasReviewGate: true })).toMatchObject({
      action: "reject",
      code: "stale_assignment",
    });

    // Round 2 follow-up: ask, escalate, and note all require d-r2 explicitly and reject missing or stale d-r1.
    store.run("UPDATE cli_team_tasks SET rounds=2, updated_at=? WHERE id='t-guard'", now + 2);
    store.insert("cli_team_dispatches", {
      id: "d-r2", task_id: "t-guard", worker_id: "w-guard", status: "running", created_at: now + 2, updated_at: now + 2, settled_at: null,
    });
    expect(a2a.guardTeamWorkerAction({ command: "ask", workerId: "w-guard", workerName: "codex-1", task: loadTask(), hasReviewGate: false }).action).toBe("reject");
    expect(a2a.guardTeamWorkerAction({ command: "note", workerId: "w-guard", workerName: "codex-1", task: loadTask(), hasReviewGate: false })).toMatchObject({
      action: "reject",
      code: "stale_assignment",
    });
    expect(a2a.guardTeamWorkerAction({ command: "escalate", workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "d-r1", hasReviewGate: false }).action).toBe("reject");
    expect(a2a.guardTeamWorkerAction({ command: "ask", workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "d-r2", hasReviewGate: false })).toMatchObject({ action: "allow", assignmentId: "d-r2" });
    expect(a2a.guardTeamWorkerAction({ command: "note", workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "d-r1", hasReviewGate: false }).action).toBe("reject");
    expect(a2a.guardTeamWorkerAction({ command: "note", workerId: "w-guard", workerName: "codex-1", task: loadTask(), assignmentId: "d-r2", hasReviewGate: false })).toMatchObject({ action: "allow", assignmentId: "d-r2" });

    // Reported dispatch replay vs outcome/verdict idempotency_conflict parity.
    store.run("UPDATE cli_team_dispatches SET status='reported', settled_at=? WHERE id='d-r2'", now + 3);
    const reportedTask = loadTask()!;
    expect(a2a.guardTeamReport({
      runId: "r-guard",
      workerId: "w-guard",
      workerName: "codex-1",
      task: reportedTask,
      assignmentId: "d-r2",
      outcome: "succeeded",
      verdict: "fail",
      hasReviewGate: true,
      priorResult: { outcome: "succeeded", verdict: "fail" },
    })).toMatchObject({ action: "idempotent", assignmentId: "d-r2" });
    expect(a2a.guardTeamReport({
      runId: "r-guard",
      workerId: "w-guard",
      workerName: "codex-1",
      task: reportedTask,
      assignmentId: "d-r2",
      outcome: "succeeded",
      verdict: "pass",
      hasReviewGate: true,
      priorResult: { outcome: "succeeded", verdict: "fail" },
    })).toMatchObject({ action: "reject", code: "idempotency_conflict" });
    expect(a2a.guardTeamReport({
      runId: "r-guard",
      workerId: "w-guard",
      workerName: "codex-1",
      task: reportedTask,
      assignmentId: "d-r2",
      outcome: "succeeded",
      hasReviewGate: true,
      priorResult: { outcome: "succeeded", verdict: "fail" },
    })).toMatchObject({ action: "reject", code: "idempotency_conflict" });
    expect(a2a.guardTeamReport({
      runId: "r-guard",
      workerId: "w-guard",
      workerName: "codex-1",
      task: reportedTask,
      assignmentId: "d-r2",
      outcome: "failed",
      hasReviewGate: false,
      priorResult: { outcome: "succeeded" },
    })).toMatchObject({ action: "reject", code: "idempotency_conflict" });
    expect(a2a.guardTeamReport({
      runId: "r-guard",
      workerId: "w-guard",
      workerName: "codex-1",
      task: reportedTask,
      assignmentId: "d-r2",
      outcome: "succeeded",
      verdict: "pass",
      hasReviewGate: false,
      priorResult: { outcome: "succeeded" },
    })).toMatchObject({ action: "reject", code: "idempotency_conflict" });
  });

  it("enforces atomic external delegate claim under concurrency, unknown recovery without faking succeeded, and late reply A2A writeback", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "a2a-ext-recovery-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const openApp = () =>
      createPersonalApp({
        dir,
        key: randomBytes(32),
        token: randomUUID(),
        identity: false,
        hostDevice: false,
        memoryRuntime: false,
        listen: false,
        serviceOrigin: "http://127.0.0.1:8080",
      });

    const fixedKey = randomBytes(32);
    const openWithFixedKey = () =>
      createPersonalApp({
        dir,
        key: fixedKey,
        token: randomUUID(),
        identity: false,
        hostDevice: false,
        memoryRuntime: false,
        listen: false,
        serviceOrigin: "http://127.0.0.1:8080",
      });

    const app1 = await openWithFixedKey();
    app1.store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
    vi.spyOn(app1.runtime, "kick").mockImplementation(() => {});
    const senderBot = app1.store.createBot("Alpha");
    const extBot = app1.store.createBot("MuseExt");
    app1.store.insert("external_bots", {
      bot_id: extBot,
      platform: "muse",
      ...app1.store.scope(),
      token_hash: hash(randomUUID()),
      created_at: now(),
      updated_at: now(),
    });
    const convId = app1.store.createConversation(senderBot, "并发与恢复");
    const parentTaskId = app1.store.accept(convId, "请求外部助手核对", `msg-${id()}`, app1.store.session, testModel(app1.store));
    const parentTask = app1.store.get("SELECT * FROM tasks WHERE id=?", parentTaskId)!;
    const rtSessionId = String(app1.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId)!.id);
    const taskRunId = seedTaskRun(app1.store, parentTaskId, convId, senderBot, rtSessionId);

    const makeCall = (callId: string, argsObj: Record<string, unknown>, status = "ready") => {
      const argsJson = JSON.stringify({ action: "agent.delegate", botId: extBot, ...argsObj });
      app1.store.insert("tool_calls", {
        id: callId,
        task_id: parentTaskId,
        run_id: taskRunId,
        ...app1.store.scope(),
        conversation_id: convId,
        bot_id: senderBot,
        runtime_session_id: rtSessionId,
        assistant_entry_id: id(),
        provider_tool_call_id: callId,
        tool_name: "agent.delegate",
        tool_version: "1",
        target_kind: "memory",
        target_id: extBot,
        arguments_json: argsJson,
        canonical_envelope: canonical({ callId }),
        argument_hash: hash(argsJson),
        status,
        created_at: now(),
      });
      return app1.store.get("SELECT * FROM tool_calls WHERE id=?", callId)!;
    };
    const makeWorker = () =>
      ({
        child: { killed: false, kill: vi.fn() } as unknown as Parameters<TaskRuntime["delegate"]>[2]["child"],
        taskId: parentTaskId,
        runId: id(),
        runtimeId: id(),
        generation: Number(parentTask.run_generation),
        model: { provider: "openai", model: "fixture" } as Parameters<TaskRuntime["delegate"]>[2]["model"],
        waitingCalls: new Set<string>(),
        finished: false,
        streaming: "",
        rawStreamLen: 0,
        streamBoundaries: new Map(),
        maskSeen: new Map(),
        maskUnion: [],
        controller: new AbortController(),
      }) as Parameters<TaskRuntime["delegate"]>[2];

    // 1. Concurrent calls with the same idempotencyKey must invoke delegateExternal at most once
    let externalCalls = 0;
    let releaseExternal!: (res: Record<string, unknown>) => void;
    app1.runtime.delegateExternal = () => {
      externalCalls += 1;
      return new Promise((resolve) => {
        releaseExternal = resolve;
      });
    };

    const c1 = makeCall(id(), { message: "并发测试", idempotencyKey: "conc-key" });
    const c2 = makeCall(id(), { message: "并发测试", idempotencyKey: "conc-key" });
    const c3Conflict = makeCall(id(), { message: "并发测试", idempotencyKey: "conc-key", requiredCapabilities: ["review"] });
    const w1 = makeWorker();
    const w2 = makeWorker();
    const w3 = makeWorker();

    const p1 = app1.runtime.delegate(c1, { botId: extBot, message: "并发测试", idempotencyKey: "conc-key" }, w1);
    const p2 = app1.runtime.delegate(c2, { botId: extBot, message: "并发测试", idempotencyKey: "conc-key" }, w2);
    const p3 = app1.runtime.delegate(
      c3Conflict,
      { botId: extBot, message: "并发测试", idempotencyKey: "conc-key", requiredCapabilities: ["review"] },
      w3,
    );
    expect(externalCalls).toBe(1);

    await p3;
    expect(app1.store.get("SELECT status, result_json FROM tool_calls WHERE id=?", c3Conflict.id)!.status).toBe("failed");
    expect(JSON.parse(String(app1.store.get("SELECT result_json FROM tool_calls WHERE id=?", c3Conflict.id)!.result_json))).toMatchObject({
      code: "idempotency_conflict",
    });

    releaseExternal({
      agentId: extBot,
      name: "MuseExt",
      external: true,
      platform: "muse",
      status: "succeeded",
      result: "并发成功结果",
    });
    await Promise.all([p1, p2]);
    expect(externalCalls).toBe(1);
    expect(app1.store.get("SELECT status FROM tool_calls WHERE id=?", c1.id)!.status).toBe("succeeded");
    expect(app1.store.get("SELECT status FROM tool_calls WHERE id=?", c2.id)!.status).toBe("succeeded");
    expect(JSON.parse(String(app1.store.get("SELECT result_json FROM tool_calls WHERE id=?", c2.id)!.result_json))).toMatchObject({
      idempotent: true,
      status: "succeeded",
    });

    // 2. Restart while external delegate is in_progress (delivered to external inbox, waiting for DM reply)
    //    must NEVER mark tool_calls='succeeded'; instead mark 'unknown' + A2A 'blocked', then late DM reply settles both.
    const crashCallId = id();
    const crashCall = makeCall(crashCallId, { message: "重启恢复检查", idempotencyKey: "crash-key" }, "ready");
    const deliveredMsgId = id();
    app1.store.transaction(() => {
      app1.a2a.claimExternalDelegation({
        callId: crashCallId,
        parentTaskId,
        senderBotId: senderBot,
        targetBotId: extBot,
        message: "重启恢复检查",
        idempotencyKey: "crash-key",
        maxDepth: 3,
      });
      app1.store.run("UPDATE tool_calls SET status='executing' WHERE id=?", crashCall.id);
      app1.store.insert("agent_messages", {
        ...app1.store.scope(),
        id: deliveredMsgId,
        bot_id: extBot,
        seq: 999,
        conversation_id: convId,
        role: "user",
        kind: "message",
        content: "重启恢复检查",
        source_key: `ext-a2a:${extBot}:${crashCallId}`,
        created_at: now(),
      });
      const msgSeq = Number(app1.store.get("SELECT seq FROM agent_messages WHERE id=?", deliveredMsgId)!.seq);
      app1.store.run("UPDATE agent_inboxes SET next_seq=? WHERE bot_id=?", msgSeq + 1, extBot);
      app1.store.insert("external_bot_delegations", {
        call_id: crashCallId,
        bot_id: extBot,
        sender_id: senderBot,
        conversation_id: convId,
        session_id: app1.store.session,
        message_id: deliveredMsgId,
        message_seq: msgSeq,
        created_at: now(),
      });
    });
    await app1.close();

    const app2 = await openWithFixedKey();
    app2.store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
    cleanup.push(() => app2.close());
    vi.spyOn(app2.runtime, "kick").mockImplementation(() => {});
    let restartedExternalCalls = 0;
    app2.runtime.delegateExternal = async () => {
      restartedExternalCalls += 1;
      return { status: "succeeded" };
    };

    // Startup recovery must mark call 'unknown' and task 'needs_reconciliation', A2A 'blocked'
    expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", crashCallId)!.status).toBe("unknown");
    expect(app2.store.get("SELECT status FROM tasks WHERE id=?", parentTaskId)!.status).toBe("needs_reconciliation");
    expect(app2.a2a.resolveEnvelope(`ext:${crashCallId}`).status).toBe("blocked");
    const crashReceipt = app2.store.get(
      "SELECT result_json FROM command_receipts WHERE workspace_id=? AND actor_user_id=? AND command_type='a2a.delegate' AND idempotency_key=?",
      app2.store.workspace,
      app2.store.owner,
      `${parentTaskId}:crash-key`,
    )!;
    expect(JSON.parse(String(crashReceipt.result_json))).toMatchObject({ status: "unknown", recoverable: true });

    // Re-invoking delegate() after restart must NOT re-send externally or fake succeeded
    const replayWorker = makeWorker();
    replayWorker.taskId = parentTaskId;
    await app2.runtime.delegate(
      app2.store.get("SELECT * FROM tool_calls WHERE id=?", crashCallId)!,
      { botId: extBot, message: "重启恢复检查", idempotencyKey: "crash-key" },
      replayWorker,
    );
    expect(restartedExternalCalls).toBe(0);
    expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", crashCallId)!.status).toBe("unknown");

    // External bot DM reply later arrives -> settles A2A to 'accepted', tool_calls to 'succeeded', and wakes task
    app2.externalBots.sendMessage(
      { bot_id: extBot, bot_name: "MuseExt" },
      "dm",
      { text: "迟到但正确的外部回复", replyTo: deliveredMsgId, opKey: `op-${id()}` },
    );
    expect(app2.a2a.resolveEnvelope(`ext:${crashCallId}`).status).toBe("accepted");
    expect(app2.a2a.listEvents(`ext:${crashCallId}`).map((e) => e.kind)).toEqual(["delegated", "blocked", "delivered", "accepted"]);
    expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", crashCallId)!.status).toBe("succeeded");
    expect(app2.store.get("SELECT status FROM tasks WHERE id=?", parentTaskId)!.status).toBe("queued");
    void openApp;
  });

  it("rejects ordinary/worker session role forgery, enforces allowedTools, checks transition version+idempotency, and fences recordEvent participants/assignments", () => {
    const store = createTestStore();
    let clockMs = 50_000;
    const coordinator = new A2ATaskCoordinator(store, () => clockMs++);

    const botA = store.createBot("Bot-Auth");
    const rootTaskId = seedBotTask(store, botA, "安全与状态转移校验");

    // Scoped Bot B allowing only memory.read
    const botB = store.createBot("Bot-Scoped");
    store.run("UPDATE bot_policies SET policy_json=? WHERE bot_id=?", JSON.stringify({ inheritDefaults: false, tools: ["memory.read", "agent.delegate"] }), botB);

    const leadKey = "dev1:codex:lead-main";
    const ordinarySessionKey = "dev2:agy:ordinary-user";
    const workerSessionKey = "dev2:codex:worker-only";
    const liveLeadKey = "dev3:claude:live-lead";
    seedCliSession(store, leadKey, "codex", "dev1");
    seedCliSession(store, ordinarySessionKey, "agy", "dev2");
    seedCliSession(store, workerSessionKey, "codex", "dev2");
    seedCliSession(store, liveLeadKey, "claude", "dev3");

    coordinator.registerLiveSessionResolver((key) => {
      if (key === liveLeadKey) {
        return {
          key,
          engine: "claude",
          deviceId: "dev3",
          online: true,
          state: "idle",
          permissions: "default",
          role: "把关",
          capabilities: ["workspace:read", "workspace:write", "orchestrate", "handoff", "review"],
          allowedTools: ["memory.read", "device.read"],
        };
      }
      return null;
    });

    const dispatchId = id();
    store.insert("bot_cli_dispatches", {
      id: dispatchId,
      bot_id: botA,
      session_key: leadKey,
      conversation_id: null,
      session_id: store.session,
      title: "Dispatch Transition",
      done_when_json: "[]",
      team_runs_json: "[]",
      status: "running",
      rework_count: 0,
      after_turn: 0,
      base_turn: 0,
      base_ended_at: null,
      prompt_hash: null,
      sent_at: clockMs,
      created_at: clockMs,
      updated_at: clockMs,
    });
    coordinator.recordBotDispatchCreated({
      dispatchId,
      botId: botA,
      sessionKey: leadKey,
      parentTaskId: rootTaskId,
      title: "Dispatch Transition",
      criteria: [],
      createdAt: clockMs,
    });

    // P1-4 + P1-5: recordBotDispatchTransition without bumpVersion MUST advance v1 -> v2, check expectedVersion, and enforce command_receipts
    const dTaskId = `dispatch:${dispatchId}`;
    const tr1 = coordinator.recordBotDispatchTransition({
      dispatchId,
      kind: "review_requested",
      toStatus: "review_requested",
      idempotencyKey: "disp-tr-1",
      reason: "初版完成",
    });
    expect(tr1?.version).toBe(2);
    expect(coordinator.resolveEnvelope(dTaskId).version).toBe(2);
    const eventsAfterTr1 = coordinator.listEvents(dTaskId);
    expect(eventsAfterTr1.map((e) => e.version)).toEqual([1, 2]);
    expect(eventsAfterTr1[1]?.expectedVersion).toBe(1);

    // Exact replay (even at newer clock tick) must replay idempotently without appending event or advancing version
    clockMs += 100;
    const tr1Replay = coordinator.recordBotDispatchTransition({
      dispatchId,
      kind: "review_requested",
      toStatus: "review_requested",
      idempotencyKey: "disp-tr-1",
      reason: "初版完成",
    });
    expect(tr1Replay?.idempotent).toBe(true);
    expect(coordinator.listEvents(dTaskId)).toHaveLength(2);
    expect(coordinator.resolveEnvelope(dTaskId).version).toBe(2);

    // Same key with different reason -> idempotency_conflict
    try {
      coordinator.recordBotDispatchTransition({
        dispatchId,
        kind: "review_requested",
        toStatus: "review_requested",
        idempotencyKey: "disp-tr-1",
        reason: "篡改原因",
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("idempotency_conflict");
    }

    // Wrong expectedVersion -> version_conflict
    try {
      coordinator.recordBotDispatchTransition({
        dispatchId,
        kind: "accepted",
        scope: "completion",
        toStatus: "accepted",
        idempotencyKey: "disp-tr-stale",
        expectedVersion: 1,
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("version_conflict");
    }

    // Seed Team Run + Worker + Team Task
    const runId = `team_${id()}`;
    const workerId = id();
    const teamTaskId = id();
    const assign1 = id();
    store.insert("cli_team_runs", {
      id: runId,
      lead_key: leadKey,
      device_id: "dev1",
      title: "Team Auth",
      cwd: "/repo/a2a",
      limits_json: JSON.stringify({ maxWorkers: 2 }),
      status: "active",
      limit_hit: null,
      summary: null,
      created_at: clockMs,
      updated_at: clockMs,
      finished_at: null,
    });
    store.insert("cli_team_workers", {
      id: workerId,
      run_id: runId,
      name: "codex-w1",
      engine: "codex",
      device_id: "dev2",
      session_key: workerSessionKey,
      workbench_id: null,
      cwd: "/repo/a2a",
      base_ref: null,
      role: "实现",
      title: "实现模块",
      permissions: "default",
      model: null,
      effort: null,
      status: "active",
      created_at: clockMs,
      updated_at: clockMs,
    });
    const launchMeta = coordinator.buildTeamTaskLaunchMeta({
      taskId: teamTaskId,
      runId,
      leadKey,
      workerId,
      workerName: "codex-w1",
      engine: "codex",
      deviceId: "dev2",
      role: "实现",
      permissions: "full",
      upstreamDispatchId: dispatchId,
    });
    store.insert("cli_team_tasks", {
      id: teamTaskId,
      run_id: runId,
      worker_id: workerId,
      role: "实现",
      title: "实现模块",
      spec: store.encrypt("实现"),
      launch_json: JSON.stringify({ engine: "codex", permissions: "full", a2a: launchMeta }),
      after_json: "[]",
      status: "running",
      rounds: 1,
      result: null,
      created_at: clockMs,
      updated_at: clockMs,
    });
    store.insert("cli_team_dispatches", {
      id: assign1,
      task_id: teamTaskId,
      worker_id: workerId,
      start_op_id: null,
      retry_of: null,
      followup_spec: null,
      failures: 0,
      status: "running",
      nudged_turn: null,
      last_action_turn: null,
      created_at: clockMs,
      updated_at: clockMs,
      settled_at: null,
    });
    coordinator.recordTeamTaskStarted(teamTaskId);

    // P1-4 + P1-5: recordTeamTaskTransition without bumpVersion advances v1 -> v2 + replays idempotently
    const tt1 = coordinator.recordTeamTaskTransition({
      taskId: teamTaskId,
      kind: "progress",
      toStatus: "in_progress",
      assignmentId: assign1,
      idempotencyKey: "team-prog-1",
    });
    expect(tt1.version).toBe(2);
    expect(tt1.event?.expectedVersion).toBe(1);
    const tt1Replay = coordinator.recordTeamTaskTransition({
      taskId: teamTaskId,
      kind: "progress",
      toStatus: "in_progress",
      assignmentId: assign1,
      idempotencyKey: "team-prog-1",
    });
    expect(tt1Replay.idempotent).toBe(true);
    expect(coordinator.listEvents(teamTaskId)).toHaveLength(2);
    expect(() =>
      coordinator.recordTeamTaskTransition({
        taskId: teamTaskId,
        kind: "progress",
        toStatus: "in_progress",
        assignmentId: assign1,
        idempotencyKey: "team-prog-1",
        reason: "diff",
      }),
    ).toThrow(/不可提交不同参数/);

    // P2-1: recordEvent stranger participant & missing/wrong assignmentId on active task must reject
    expect(() =>
      coordinator.recordEvent({
        protocolVersion: A2A_PROTOCOL_VERSION,
        eventId: id(),
        kind: "progress",
        taskId: teamTaskId,
        parentTaskId: launchMeta.parentTaskId,
        rootTaskId: launchMeta.rootTaskId,
        assignmentId: assign1,
        sender: { kind: "session", id: "dev9:codex:stranger", role: "把关" },
        receiver: { kind: "session", id: leadKey, role: "把关" },
        role: "实现",
        fromStatus: "in_progress",
        toStatus: "in_progress",
        version: 3,
        expectedVersion: 2,
        idempotencyKey: "ev-stranger",
        occurredAt: clockMs,
      }),
    ).toThrow(/不是任务/);

    expect(() =>
      coordinator.recordEvent({
        protocolVersion: A2A_PROTOCOL_VERSION,
        eventId: id(),
        kind: "progress",
        taskId: teamTaskId,
        parentTaskId: launchMeta.parentTaskId,
        rootTaskId: launchMeta.rootTaskId,
        sender: { kind: "worker", id: workerId, role: "实现" },
        receiver: { kind: "session", id: leadKey, role: "把关" },
        role: "实现",
        fromStatus: "in_progress",
        toStatus: "in_progress",
        version: 3,
        expectedVersion: 2,
        idempotencyKey: "ev-no-assign",
        occurredAt: clockMs,
      }),
    ).toThrow(/必须提供 assignmentId/);

    // Valid participant + active assignmentId succeeds (v2 -> v3)
    const evValid = coordinator.recordEvent({
      protocolVersion: A2A_PROTOCOL_VERSION,
      eventId: id(),
      kind: "progress",
      taskId: teamTaskId,
      parentTaskId: launchMeta.parentTaskId,
      rootTaskId: launchMeta.rootTaskId,
      assignmentId: assign1,
      sender: { kind: "worker", id: workerId, role: "实现" },
      receiver: { kind: "session", id: leadKey, role: "把关" },
      role: "实现",
      fromStatus: "in_progress",
      toStatus: "in_progress",
      version: 3,
      expectedVersion: 2,
      idempotencyKey: "ev-valid-prog",
      occurredAt: clockMs,
    });
    expect(evValid.envelope.version).toBe(3);

    // P1-3: ordinary session without trusted controller role cannot claim role='把关' or gain orchestrate/handoff
    try {
      coordinator.handoff({
        taskId: teamTaskId,
        expectedVersion: 3,
        idempotencyKey: "ordinary-elevate-1",
        from: { kind: "session", id: leadKey, role: "把关", sessionKey: leadKey },
        to: { kind: "session", id: ordinarySessionKey, role: "把关", engine: "agy", sessionKey: ordinarySessionKey },
        targetRole: "把关",
        requiredCapabilities: ["orchestrate", "handoff"],
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("permission_mismatch");
    }

    // Worker session with persisted role='实现' also cannot escalate to '把关'
    try {
      coordinator.handoff({
        taskId: teamTaskId,
        expectedVersion: 3,
        idempotencyKey: "worker-elevate-1",
        from: { kind: "session", id: leadKey, role: "把关", sessionKey: leadKey },
        to: { kind: "session", id: workerSessionKey, role: "把关", engine: "codex", sessionKey: workerSessionKey },
        targetRole: "把关",
        requiredCapabilities: ["orchestrate"],
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("permission_mismatch");
    }

    // P2-1/P2-2: scoped Bot target missing tool AND non-full current task missing allowedTools are both rejected even if target has the tool
    try {
      coordinator.handoff({
        taskId: dTaskId,
        expectedVersion: 2,
        idempotencyKey: "tool-mismatch-bot",
        from: { kind: "session", id: leadKey, role: "把关", sessionKey: leadKey },
        to: { kind: "bot", id: botB, role: "审查" },
        targetRole: "审查",
        requiredCapabilities: ["review"],
        requiredPermissions: { mode: "readonly", allowedTools: ["device.exec"] },
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("permission_mismatch");
    }

    try {
      coordinator.handoff({
        taskId: dTaskId,
        expectedVersion: 2,
        idempotencyKey: "default-missing-current-tools",
        from: { kind: "session", id: leadKey, role: "把关", sessionKey: leadKey },
        to: { kind: "session", id: liveLeadKey, role: "把关", engine: "claude", deviceId: "dev3", sessionKey: liveLeadKey },
        targetRole: "把关",
        requiredCapabilities: ["orchestrate"],
        requiredPermissions: { allowedTools: ["device.read"] },
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("permission_mismatch");
    }

    const okLiveHandoff = coordinator.handoff({
      taskId: teamTaskId,
      expectedVersion: 3,
      idempotencyKey: "live-lead-handoff-ok",
      from: { kind: "session", id: leadKey, role: "把关", sessionKey: leadKey },
      to: { kind: "session", id: liveLeadKey, role: "把关", engine: "claude", deviceId: "dev3", sessionKey: liveLeadKey },
      targetRole: "把关",
      requiredCapabilities: ["orchestrate", "handoff"],
      requiredPermissions: { allowedTools: ["device.read"] },
    });
    expect(okLiveHandoff.version).toBe(4);
    expect(okLiveHandoff.envelope.permissions.allowedTools).toEqual(["device.read"]);

    // Superseded assign1 after handoff must be rejected in recordEvent
    try {
      coordinator.recordEvent({
        protocolVersion: A2A_PROTOCOL_VERSION,
        eventId: id(),
        kind: "progress",
        taskId: teamTaskId,
        parentTaskId: launchMeta.parentTaskId,
        rootTaskId: launchMeta.rootTaskId,
        assignmentId: assign1,
        sender: { kind: "worker", id: workerId, role: "实现" },
        receiver: { kind: "session", id: liveLeadKey, role: "把关" },
        role: "把关",
        fromStatus: "delegated",
        toStatus: "in_progress",
        version: 5,
        expectedVersion: 4,
        idempotencyKey: "ev-superseded-after-handoff",
        occurredAt: clockMs,
      });
      expect.unreachable();
    } catch (error) {
      expect(["stale_assignment", "not_owner"]).toContain((error as A2AProtocolError).code);
    }
  });

  it("downgrades permissions on handoff to trusted readonly target (P1-1) and rejects differing fromStatusHint on transition replay (P2-2)", () => {
    const store = createTestStore();
    let clockMs = 60_000;
    const coordinator = new A2ATaskCoordinator(store, () => clockMs++);
    const bot = store.createBot("Bot-Full");
    const rootTaskId = seedBotTask(store, bot, "权限降级与 hint 校验");

    const roBot = store.createBot("Bot-Readonly");
    store.run("UPDATE bot_policies SET policy_json=? WHERE bot_id=?", JSON.stringify({ inheritDefaults: false, tools: ["memory.read", "agent.delegate"] }), roBot);

    const leadKey = "dev1:codex:lead-full";
    const writeKey = "dev1:claude:lead-write";
    seedVerifiedLeadSession(store, leadKey, "codex", "dev1");
    seedVerifiedLeadSession(store, writeKey, "claude", "dev1");

    const dispatchId = id();
    store.insert("bot_cli_dispatches", {
      id: dispatchId,
      bot_id: bot,
      session_key: leadKey,
      conversation_id: null,
      session_id: store.session,
      title: "Full Dispatch",
      done_when_json: "[]",
      team_runs_json: "[]",
      status: "running",
      rework_count: 0,
      after_turn: 0,
      base_turn: 0,
      base_ended_at: null,
      prompt_hash: null,
      sent_at: clockMs,
      created_at: clockMs,
      updated_at: clockMs,
    });
    coordinator.recordBotDispatchCreated({
      dispatchId,
      botId: bot,
      sessionKey: leadKey,
      parentTaskId: rootTaskId,
      title: "Full Dispatch",
      criteria: [],
      createdAt: clockMs,
    });

    // P2-2: recordBotDispatchTransition hash includes fromStatusHint
    coordinator.recordBotDispatchTransition({
      dispatchId,
      kind: "progress",
      toStatus: "in_progress",
      idempotencyKey: "disp-hint-key",
      fromStatusHint: "delegated",
    });
    expect(() =>
      coordinator.recordBotDispatchTransition({
        dispatchId,
        kind: "progress",
        toStatus: "in_progress",
        idempotencyKey: "disp-hint-key",
        fromStatusHint: "blocked",
      }),
    ).toThrow(/不可提交不同参数/);

    // P1-1: full team task handed off to a trusted readonly worker MUST downgrade permissions.mode to 'readonly'
    const runId = `team_${id()}`;
    const roWorkerId = id();
    const teamTaskId = id();
    const roWorkerKey = "dev1:agy:worker-ro";
    seedCliSession(store, roWorkerKey, "agy", "dev1");

    store.insert("cli_team_runs", {
      id: runId,
      lead_key: leadKey,
      device_id: "dev1",
      title: "P1-1 Downgrade",
      cwd: "/repo/a2a",
      limits_json: JSON.stringify({ maxWorkers: 2 }),
      status: "active",
      limit_hit: null,
      summary: null,
      created_at: clockMs,
      updated_at: clockMs,
      finished_at: null,
    });
    store.insert("cli_team_workers", {
      id: roWorkerId,
      run_id: runId,
      name: "agy-ro",
      engine: "agy",
      device_id: "dev1",
      session_key: roWorkerKey,
      workbench_id: null,
      cwd: "/repo/a2a",
      base_ref: null,
      role: "审查",
      title: "只读审查",
      permissions: "readonly",
      model: null,
      effort: null,
      status: "active",
      created_at: clockMs,
      updated_at: clockMs,
    });
    const launchMeta = coordinator.buildTeamTaskLaunchMeta({
      taskId: teamTaskId,
      runId,
      leadKey,
      workerId: roWorkerId,
      workerName: "agy-ro",
      engine: "agy",
      deviceId: "dev1",
      role: "把关",
      permissions: "full",
      upstreamDispatchId: dispatchId,
    });
    store.insert("cli_team_tasks", {
      id: teamTaskId,
      run_id: runId,
      worker_id: roWorkerId,
      role: "把关",
      title: "权限降级任务",
      spec: store.encrypt("检查权限"),
      launch_json: JSON.stringify({ engine: "agy", permissions: "full", a2a: launchMeta }),
      after_json: "[]",
      status: "running",
      rounds: 1,
      result: null,
      created_at: clockMs,
      updated_at: clockMs,
    });
    store.insert("cli_team_dispatches", {
      id: id(),
      task_id: teamTaskId,
      worker_id: roWorkerId,
      start_op_id: null,
      retry_of: null,
      followup_spec: null,
      failures: 0,
      status: "running",
      nudged_turn: null,
      last_action_turn: null,
      created_at: clockMs,
      updated_at: clockMs,
      settled_at: null,
    });
    coordinator.recordTeamTaskStarted(teamTaskId);

    // P2-2: recordTeamTaskTransition hash includes fromStatusHint
    coordinator.recordTeamTaskTransition({
      taskId: teamTaskId,
      kind: "progress",
      toStatus: "in_progress",
      idempotencyKey: "team-hint-key",
      fromStatusHint: "delegated",
    });
    expect(() =>
      coordinator.recordTeamTaskTransition({
        taskId: teamTaskId,
        kind: "progress",
        toStatus: "in_progress",
        idempotencyKey: "team-hint-key",
        fromStatusHint: "blocked",
      }),
    ).toThrow(/不可提交不同参数/);

    // Handoff from full -> trusted readonly bot (no requiredPermissions.mode specified) must downgrade nextPermissions.mode
    const downgraded = coordinator.handoff({
      taskId: teamTaskId,
      expectedVersion: 2,
      idempotencyKey: "downgrade-full-to-readonly",
      from: { kind: "session", id: leadKey, role: "把关", sessionKey: leadKey },
      to: { kind: "bot", id: roBot, role: "把关" },
      targetRole: "把关",
      requiredCapabilities: ["workspace:read", "handoff"],
    });
    expect(downgraded.envelope.permissions.mode).toBe("readonly");
    expect(downgraded.envelope.permissions.capabilities).not.toContain("workspace:write");
    expect(downgraded.envelope.permissions.capabilities).not.toContain("workspace:exec");

    // Subsequent handoff from the downgraded readonly envelope requesting default/write must fail closed
    try {
      coordinator.handoff({
        taskId: teamTaskId,
        expectedVersion: 3,
        idempotencyKey: "re-escalate-after-readonly",
        from: downgraded.envelope.receiver,
        to: { kind: "session", id: writeKey, role: "把关", engine: "claude", deviceId: "dev1", sessionKey: writeKey },
        targetRole: "把关",
        requiredCapabilities: ["workspace:write"],
        requiredPermissions: { mode: "default" },
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("permission_mismatch");
    }
  });

  it("claims local Bot->Bot agent.delegate atomically inside one transaction and replays/conflicts without duplicate child tasks (P1-3)", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "a2a-local-atomic-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: randomUUID(),
      identity: false,
      hostDevice: false,
      memoryRuntime: false,
      listen: false,
      serviceOrigin: "http://127.0.0.1:8080",
    });
    cleanup.push(() => app.close());
    app.store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
    vi.spyOn(app.runtime, "kick").mockImplementation(() => {});

    const senderBot = app.store.createBot("LocalSender");
    const targetBot = app.store.createBot("LocalTarget");
    const convId = app.store.createConversation(senderBot, "本地原子幂等测试");
    const parentTaskId = app.store.accept(convId, "请求本地助手协作", `msg-${id()}`, app.store.session, testModel(app.store));
    const parentTask = app.store.get("SELECT * FROM tasks WHERE id=?", parentTaskId)!;
    const rtSessionId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId)!.id);
    const taskRunId = seedTaskRun(app.store, parentTaskId, convId, senderBot, rtSessionId);

    const makeCall = (callId: string, argsObj: Record<string, unknown>) => {
      const argsJson = JSON.stringify({ action: "agent.delegate", botId: targetBot, ...argsObj });
      app.store.insert("tool_calls", {
        id: callId,
        task_id: parentTaskId,
        run_id: taskRunId,
        ...app.store.scope(),
        conversation_id: convId,
        bot_id: senderBot,
        runtime_session_id: rtSessionId,
        assistant_entry_id: id(),
        provider_tool_call_id: callId,
        tool_name: "agent.delegate",
        tool_version: "1",
        target_kind: "memory",
        target_id: targetBot,
        arguments_json: argsJson,
        canonical_envelope: canonical({ callId }),
        argument_hash: hash(argsJson),
        status: "ready",
        created_at: now(),
      });
      return app.store.get("SELECT * FROM tool_calls WHERE id=?", callId)!;
    };
    const makeWorker = () =>
      ({
        child: { killed: false, kill: vi.fn() } as unknown as Parameters<TaskRuntime["delegate"]>[2]["child"],
        taskId: parentTaskId,
        runId: id(),
        runtimeId: id(),
        generation: Number(parentTask.run_generation),
        model: { provider: "openai", model: "fixture" } as Parameters<TaskRuntime["delegate"]>[2]["model"],
        waitingCalls: new Set<string>(),
        finished: false,
        streaming: "",
        rawStreamLen: 0,
        streamBoundaries: new Map(),
        maskSeen: new Map(),
        maskUnion: [],
        controller: new AbortController(),
      }) as Parameters<TaskRuntime["delegate"]>[2];

    const lc1 = makeCall(id(), { message: "本地委派并发", idempotencyKey: "local-conc-1" });
    const lc2 = makeCall(id(), { message: "本地委派并发", idempotencyKey: "local-conc-1" });
    const lc3Conflict = makeCall(id(), {
      message: "本地委派并发",
      idempotencyKey: "local-conc-1",
      requiredCapabilities: ["workspace:write"],
    });

    await Promise.all([
      app.runtime.delegate(lc1, { botId: targetBot, message: "本地委派并发", idempotencyKey: "local-conc-1" }, makeWorker()),
      app.runtime.delegate(lc2, { botId: targetBot, message: "本地委派并发", idempotencyKey: "local-conc-1" }, makeWorker()),
      app.runtime.delegate(
        lc3Conflict,
        { botId: targetBot, message: "本地委派并发", idempotencyKey: "local-conc-1", requiredCapabilities: ["workspace:write"] },
        makeWorker(),
      ),
    ]);

    const links = app.store.all("SELECT * FROM a2a_messages WHERE parent_task_id=?", parentTaskId);
    expect(links).toHaveLength(1);
    const singleChildTaskId = String(links[0]!.child_task_id);
    expect(app.store.get("SELECT status FROM tool_calls WHERE id=?", lc1.id)!.status).toBe("executing");
    expect(app.store.get("SELECT status FROM tool_calls WHERE id=?", lc2.id)!.status).toBe("succeeded");
    expect(JSON.parse(String(app.store.get("SELECT result_json FROM tool_calls WHERE id=?", lc2.id)!.result_json))).toMatchObject({
      taskId: singleChildTaskId,
      idempotent: true,
    });
    expect(app.store.get("SELECT status FROM tool_calls WHERE id=?", lc3Conflict.id)!.status).toBe("failed");
    expect(JSON.parse(String(app.store.get("SELECT result_json FROM tool_calls WHERE id=?", lc3Conflict.id)!.result_json))).toMatchObject({
      code: "idempotency_conflict",
    });

    // Claiming placeholder left in receipt also blocks duplicate child creation with idempotency_conflict
    const claimingCall = makeCall(id(), { message: "占位重入检查", idempotencyKey: "local-claiming-1" });
    const c1Claim = app.a2a.claimBotDelegation({
      callId: String(claimingCall.id),
      parentTaskId,
      senderBotId: senderBot,
      targetBotId: targetBot,
      message: "占位重入检查",
      idempotencyKey: "local-claiming-1",
      maxDepth: 3,
    });
    expect(c1Claim.kind).toBe("allow");
    expect(() =>
      app.a2a.claimBotDelegation({
        callId: id(),
        parentTaskId,
        senderBotId: senderBot,
        targetBotId: targetBot,
        message: "占位重入检查",
        idempotencyKey: "local-claiming-1",
        maxDepth: 3,
      }),
    ).toThrow(/正在创建中/);
  });

  it("settles all duplicate unknown external tool_calls sharing (parentTaskId, idempotencyKey) on late reply and timeout (P1-2)", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "a2a-ext-dup-recovery-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const fixedKey = randomBytes(32);
    const openWithFixedKey = () =>
      createPersonalApp({
        dir,
        key: fixedKey,
        token: randomUUID(),
        identity: false,
        hostDevice: false,
        memoryRuntime: false,
        listen: false,
        serviceOrigin: "http://127.0.0.1:8080",
      });

    const app1 = await openWithFixedKey();
    app1.store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
    vi.spyOn(app1.runtime, "kick").mockImplementation(() => {});
    const senderBot = app1.store.createBot("AlphaDup");
    const extBot = app1.store.createBot("MuseExtDup");
    app1.store.insert("external_bots", {
      bot_id: extBot,
      platform: "muse",
      ...app1.store.scope(),
      token_hash: hash(randomUUID()),
      created_at: now(),
      updated_at: now(),
    });
    const convId = app1.store.createConversation(senderBot, "外部重复恢复");
    const parentTaskId = app1.store.accept(convId, "检查重复外部委派恢复", `msg-${id()}`, app1.store.session, testModel(app1.store));
    const rtSessionId = String(app1.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId)!.id);
    const taskRunId = seedTaskRun(app1.store, parentTaskId, convId, senderBot, rtSessionId);

    const seedDupPair = (reqKey: string, text: string) => {
      const primaryId = id();
      const dupId = id();
      const msgId = id();
      const argsJson = JSON.stringify({ action: "agent.delegate", botId: extBot, message: text, idempotencyKey: reqKey });
      for (const cid of [primaryId, dupId]) {
        app1.store.insert("tool_calls", {
          id: cid,
          task_id: parentTaskId,
          run_id: taskRunId,
          ...app1.store.scope(),
          conversation_id: convId,
          bot_id: senderBot,
          runtime_session_id: String(app1.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId)!.id),
          assistant_entry_id: id(),
          provider_tool_call_id: cid,
          tool_name: "agent.delegate",
          tool_version: "1",
          target_kind: "memory",
          target_id: extBot,
          arguments_json: argsJson,
          canonical_envelope: canonical({ callId: cid }),
          argument_hash: hash(argsJson),
          status: "executing",
          created_at: now(),
        });
      }
      app1.store.transaction(() => {
        app1.a2a.claimExternalDelegation({
          callId: primaryId,
          parentTaskId,
          senderBotId: senderBot,
          targetBotId: extBot,
          message: text,
          idempotencyKey: reqKey,
          maxDepth: 3,
        });
        app1.store.insert("agent_messages", {
          ...app1.store.scope(),
          id: msgId,
          bot_id: extBot,
          seq: Number(app1.store.get("SELECT COALESCE(MAX(seq),0)+1 AS next_seq FROM agent_messages WHERE bot_id=?", extBot)?.next_seq ?? 1),
          conversation_id: convId,
          role: "user",
          kind: "message",
          content: text,
          source_key: `ext-a2a:${extBot}:${primaryId}`,
          created_at: now(),
        });
        const msgSeq = Number(app1.store.get("SELECT seq FROM agent_messages WHERE id=?", msgId)!.seq);
        app1.store.run("UPDATE agent_inboxes SET next_seq=? WHERE bot_id=?", msgSeq + 1, extBot);
        app1.store.insert("external_bot_delegations", {
          call_id: primaryId,
          bot_id: extBot,
          sender_id: senderBot,
          conversation_id: convId,
          session_id: app1.store.session,
          message_id: msgId,
          message_seq: msgSeq,
          created_at: now(),
        });
      });
      return { primaryId, dupId, msgId };
    };

    const replyPair = seedDupPair("dup-reply-key", "需要迟到回复");
    const timeoutPair = seedDupPair("dup-timeout-key", "需要超时关闭");
    await app1.close();

    const app2 = await openWithFixedKey();
    app2.store.saveConfig({ provider: "openai", endpoint: "https://fixture.example/v1", model: "fixture-model", apiKey: "synthetic-key" });
    cleanup.push(() => app2.close());
    vi.spyOn(app2.runtime, "kick").mockImplementation(() => {});

    // Startup recovery must mark ALL duplicate calls unknown and parent needs_reconciliation
    for (const cid of [replyPair.primaryId, replyPair.dupId, timeoutPair.primaryId, timeoutPair.dupId]) {
      expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", cid)!.status).toBe("unknown");
    }
    expect(app2.store.get("SELECT status FROM tasks WHERE id=?", parentTaskId)!.status).toBe("needs_reconciliation");

    // 1. Late external reply arrives for replyPair -> settles BOTH replyPair calls, leaves parent waiting only on timeoutPair
    app2.externalBots.sendMessage(
      { bot_id: extBot, bot_name: "MuseExtDup" },
      "dm",
      { text: "迟到但完整", replyTo: replyPair.msgId, opKey: `op-${id()}` },
    );
    expect(app2.a2a.resolveEnvelope(`ext:${replyPair.primaryId}`).status).toBe("accepted");
    expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", replyPair.primaryId)!.status).toBe("succeeded");
    expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", replyPair.dupId)!.status).toBe("succeeded");
    expect(JSON.parse(String(app2.store.get("SELECT result_json FROM tool_calls WHERE id=?", replyPair.dupId)!.result_json))).toMatchObject({
      status: "succeeded",
      idempotent: true,
    });
    // timeoutPair is still unknown, so parent MUST remain needs_reconciliation until timeoutPair also settles
    expect(app2.store.get("SELECT status FROM tasks WHERE id=?", parentTaskId)!.status).toBe("needs_reconciliation");

    // 2. 24h timeout closes timeoutPair -> settles BOTH timeoutPair calls and wakes parentTaskId to queued
    app2.store.run("UPDATE external_bot_delegations SET closed_at=? WHERE call_id=?", now(), timeoutPair.primaryId);
    app2.runtime.completeExternalDelegations();
    expect(app2.a2a.resolveEnvelope(`ext:${timeoutPair.primaryId}`).status).toBe("failed");
    expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", timeoutPair.primaryId)!.status).toBe("failed");
    expect(app2.store.get("SELECT status FROM tool_calls WHERE id=?", timeoutPair.dupId)!.status).toBe("failed");
    expect(JSON.parse(String(app2.store.get("SELECT result_json FROM tool_calls WHERE id=?", timeoutPair.dupId)!.result_json))).toMatchObject({
      status: "failed",
      idempotent: true,
    });
    expect(app2.store.get("SELECT status FROM tasks WHERE id=?", parentTaskId)!.status).toBe("queued");
  });
});
