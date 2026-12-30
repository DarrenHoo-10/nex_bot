import { describe, expect, it } from "vitest";
import {
  A2A_PROTOCOL_VERSION,
  A2AProtocolError,
  canTransitionA2ATaskStatus,
  checkA2APermissionCompatibility,
  detectA2ADelegationCycle,
  parseA2ATaskEnvelope,
  parseA2ATaskEvent,
  parseA2ATaskHandoffRequest,
} from "./a2a-task.ts";

describe("shared A2A protocol validation", () => {
  it("validates a versioned A2ATaskEnvelope and rejects unknown fields, versions, and dot segments", () => {
    const valid = parseA2ATaskEnvelope({
      protocolVersion: A2A_PROTOCOL_VERSION,
      taskId: "task-1",
      parentTaskId: "task-0",
      rootTaskId: "task-0",
      assignmentId: "assign-1",
      sender: { kind: "session", id: "dev1:codex:s1", role: "把关", engine: "codex" },
      receiver: { kind: "worker", id: "w-1", role: "实现", engine: "agy" },
      role: "实现",
      goal: "实现统一 A2A 信封\n保留上下文摘要",
      completionCriteria: ["通过静态检查"],
      permissions: { mode: "default", capabilities: ["workspace:read", "workspace:write", "execute"], allowHandoff: true },
      workspaceRef: { workspaceId: "personal", cwd: "/repo/worktree" },
      contextSummaryRef: { kind: "handover", refId: "ctx-1", digest: "sha256:abc", ancestry: ["bot:a"] },
      status: "delegated",
      version: 1,
      idempotencyKey: "req-1",
      createdAt: 1000,
      updatedAt: 1000,
    });
    expect(valid.rootTaskId).toBe("task-0");
    expect(valid.receiver.engine).toBe("agy");

    expect(() =>
      parseA2ATaskEnvelope({
        ...valid,
        protocolVersion: 99,
      }),
    ).toThrow(A2AProtocolError);

    try {
      parseA2ATaskEnvelope({ ...valid, extraField: true });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("unknown_field");
    }

    try {
      parseA2ATaskEnvelope({
        ...valid,
        workspaceRef: { workspaceId: "personal", cwd: "/repo/../escape" },
      });
      expect.unreachable();
    } catch (error) {
      expect((error as A2AProtocolError).code).toBe("invalid_path");
    }
  });

  it("enforces lifecycle event-status pairs and disambiguates accepted intake vs completion", () => {
    const intakeEvent = parseA2ATaskEvent({
      protocolVersion: A2A_PROTOCOL_VERSION,
      eventId: "ev-1",
      kind: "accepted",
      scope: "intake",
      taskId: "t-1",
      parentTaskId: null,
      rootTaskId: "t-1",
      sender: { kind: "bot", id: "bot-a", role: "把关" },
      receiver: { kind: "session", id: "dev1:codex:lead", role: "把关", engine: "codex" },
      role: "把关",
      fromStatus: "delegated",
      toStatus: "in_progress",
      version: 2,
      idempotencyKey: "ev-intake-1",
      occurredAt: 2000,
    });
    expect(intakeEvent.toStatus).toBe("in_progress");

    const completionEvent = parseA2ATaskEvent({
      protocolVersion: A2A_PROTOCOL_VERSION,
      eventId: "ev-2",
      kind: "accepted",
      scope: "completion",
      taskId: "t-1",
      parentTaskId: null,
      rootTaskId: "t-1",
      sender: { kind: "session", id: "dev1:codex:lead", role: "把关", engine: "codex" },
      receiver: { kind: "bot", id: "bot-a", role: "把关" },
      role: "把关",
      fromStatus: "review_requested",
      toStatus: "accepted",
      version: 3,
      idempotencyKey: "ev-complete-1",
      occurredAt: 3000,
    });
    expect(completionEvent.toStatus).toBe("accepted");
    expect(canTransitionA2ATaskStatus("accepted", "in_progress")).toBe(false);
    expect(canTransitionA2ATaskStatus("delegated", "review_requested")).toBe(true);
    expect(canTransitionA2ATaskStatus("blocked", "accepted")).toBe(true);

    expect(() =>
      parseA2ATaskEvent({
        protocolVersion: A2A_PROTOCOL_VERSION,
        eventId: "ev-bad",
        kind: "accepted",
        scope: "intake",
        taskId: "t-1",
        parentTaskId: null,
        rootTaskId: "t-1",
        sender: { kind: "bot", id: "bot-a", role: "把关" },
        receiver: { kind: "session", id: "dev1:codex:lead", role: "把关" },
        role: "把关",
        toStatus: "accepted",
        version: 2,
        idempotencyKey: "ev-bad",
        occurredAt: 2000,
      }),
    ).toThrow(A2AProtocolError);
  });

  it("matches cross-language Rust/TS rules: partial requiredPermissions, allowSelfParticipant, trimmed cycles, safe ints, and capability normalization", () => {
    const req = parseA2ATaskHandoffRequest({
      taskId: "t-2",
      expectedVersion: Number.MAX_SAFE_INTEGER,
      idempotencyKey: "handoff-1",
      from: { kind: "session", id: "dev1:claude:lead-a", role: "把关", engine: "claude" },
      to: { kind: "session", id: "dev1:codex:lead-b", role: "把关", engine: "codex" },
      targetRole: "把关",
      requiredCapabilities: ["  ORCHESTRATE ", "workspace:read", "orchestrate"],
      requiredPermissions: { allowHandoff: false },
    });
    expect(req.requiredCapabilities).toEqual(["orchestrate", "workspace:read"]);
    expect(req.requiredPermissions).toEqual({ allowHandoff: false });

    expect(() =>
      parseA2ATaskHandoffRequest({
        ...req,
        expectedVersion: Number.MAX_SAFE_INTEGER + 1,
      }),
    ).toThrow(A2AProtocolError);

    expect(() =>
      parseA2ATaskEnvelope({
        protocolVersion: 1,
        taskId: "t-self",
        parentTaskId: null,
        rootTaskId: "t-self",
        sender: { kind: "session", id: "lead", role: "把关" },
        receiver: { kind: "session", id: " lead ", role: "把关" },
        role: "把关",
        goal: "g",
        permissions: { mode: "default" },
        workspaceRef: { workspaceId: "personal" },
        contextSummaryRef: null,
        status: "created",
        version: 1,
        idempotencyKey: "self-pad",
        createdAt: 1,
        updatedAt: 1,
      }),
    ).toThrow(A2AProtocolError);

    // allowSelfParticipant allows legacy envelope read, never self-handed_off event
    const legacySelfEnv = parseA2ATaskEnvelope(
      {
        protocolVersion: 1,
        taskId: "t-self",
        parentTaskId: null,
        rootTaskId: "t-self",
        sender: { kind: "bot", id: "bot-a", role: "把关" },
        receiver: { kind: "bot", id: " bot-a ", role: "把关" },
        role: "把关",
        goal: "g",
        permissions: { mode: "default" },
        workspaceRef: { workspaceId: "personal" },
        contextSummaryRef: null,
        status: "created",
        version: 1,
        idempotencyKey: "self-legacy",
        createdAt: 1,
        updatedAt: 1,
      },
      { allowSelfParticipant: true },
    );
    expect(legacySelfEnv.receiver.id).toBe("bot-a");

    expect(() =>
      parseA2ATaskEvent(
        {
          protocolVersion: 1,
          eventId: "ev-self-handoff",
          kind: "handed_off",
          taskId: "t-self",
          parentTaskId: null,
          rootTaskId: "t-self",
          sender: { kind: "bot", id: "bot-a", role: "把关" },
          receiver: { kind: "bot", id: " bot-a ", role: "把关" },
          role: "把关",
          fromStatus: "in_progress",
          toStatus: "delegated",
          version: 2,
          expectedVersion: 1,
          idempotencyKey: "ev-self-handoff",
          occurredAt: 2,
        },
        { allowSelfParticipant: true },
      ),
    ).toThrow(A2AProtocolError);

    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "readonly", allowHandoff: true },
        requiredCapabilities: ["workspace:write"],
        targetAgent: { kind: "worker", id: "w-1", role: "实现", engine: "agy", capabilities: ["workspace:read", "workspace:write", "execute"] },
        targetRole: "实现",
        targetPermissions: { mode: "default" },
      }),
    ).toThrow(/高于当前任务权限/);

    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "default", allowHandoff: true },
        requiredCapabilities: [],
        targetAgent: { kind: "worker", id: "w-1", role: "实现", engine: "codex", capabilities: ["workspace:read", "workspace:write", "execute"] },
        targetRole: "审查",
      }),
    ).toThrow(/不匹配/);

    expect(() =>
      detectA2ADelegationCycle({
        ancestry: ["  bot:alpha ", "session:dev1:codex:lead"],
        from: { kind: "session", id: "dev1:agy:lead-2" },
        to: { kind: "bot", id: " alpha " },
        maxDepth: 5,
      }),
    ).toThrow(/循环委派/);
  });

  it("enforces requiredPermissions.allowedTools in non-full mode even when target granted tools are missing", () => {
    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "default", allowHandoff: true },
        requiredCapabilities: ["workspace:read"],
        requiredPermissions: { allowedTools: ["device.read"] },
        targetAgent: { kind: "bot", id: "bot-b", role: "执行", capabilities: ["workspace:read", "workspace:write", "execute"] },
        targetRole: "执行",
        targetPermissions: { mode: "default", capabilities: ["workspace:read", "workspace:write", "execute"] },
      }),
    ).toThrow(/allowedTools/);

    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "scoped", allowedTools: ["memory.read"], allowHandoff: true },
        requiredCapabilities: ["workspace:read"],
        requiredPermissions: { allowedTools: ["device.exec"] },
        targetAgent: { kind: "bot", id: "bot-b", role: "执行", capabilities: ["workspace:read"] },
        targetRole: "执行",
        targetPermissions: { mode: "scoped", allowedTools: ["memory.read", "device.exec"], capabilities: ["workspace:read"] },
      }),
    ).toThrow(/工具/);

    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "full", allowHandoff: true },
        requiredCapabilities: ["workspace:read"],
        requiredPermissions: { allowedTools: ["device.read"] },
        targetAgent: { kind: "worker", id: "w-full", role: "执行", capabilities: ["workspace:read", "workspace:write", "workspace:exec", "execute"] },
        targetRole: "执行",
        targetPermissions: { mode: "full", capabilities: ["workspace:read", "workspace:write", "workspace:exec", "execute"] },
      }),
    ).not.toThrow();

    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "scoped", allowedTools: ["memory.read", "device.read"], allowHandoff: true },
        requiredCapabilities: ["workspace:read"],
        requiredPermissions: { allowedTools: ["memory.read"] },
        targetAgent: { kind: "bot", id: "bot-b", role: "执行", capabilities: ["workspace:read"] },
        targetRole: "执行",
        targetPermissions: { mode: "readonly", allowedTools: ["memory.read"], capabilities: ["workspace:read"] },
      }),
    ).not.toThrow();

    // P2-1: scoped currentPermissions without allowedTools MUST fail closed even without requiredPermissions.allowedTools
    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "scoped", allowHandoff: true },
        requiredCapabilities: ["workspace:read"],
        targetAgent: { kind: "bot", id: "bot-ro", role: "审查", capabilities: ["workspace:read"] },
        targetRole: "审查",
        targetPermissions: { mode: "readonly", capabilities: ["workspace:read"] },
      }),
    ).toThrow(/allowedTools/);

    // P2-1: non-full currentPermissions (default/readonly) missing allowedTools MUST reject even if target has the tool
    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "default", allowHandoff: true },
        requiredCapabilities: ["workspace:read"],
        requiredPermissions: { allowedTools: ["device.read"] },
        targetAgent: { kind: "bot", id: "bot-b", role: "执行", capabilities: ["workspace:read", "workspace:write", "execute"] },
        targetRole: "执行",
        targetPermissions: { mode: "default", allowedTools: ["device.read"], capabilities: ["workspace:read", "workspace:write", "execute"] },
      }),
    ).toThrow(/allowedTools/);

    expect(() =>
      checkA2APermissionCompatibility({
        currentPermissions: { mode: "readonly", allowHandoff: true },
        requiredCapabilities: ["workspace:read"],
        requiredPermissions: { allowedTools: ["memory.read"] },
        targetAgent: { kind: "bot", id: "bot-ro", role: "审查", capabilities: ["workspace:read"] },
        targetRole: "审查",
        targetPermissions: { mode: "readonly", allowedTools: ["memory.read"], capabilities: ["workspace:read"] },
      }),
    ).toThrow(/allowedTools/);
  });

  it("rejects explicit null fields in capabilities, partial requiredPermissions, and handoff completionCriteria", () => {
    const baseHandoff = {
      taskId: "t-null",
      expectedVersion: 1,
      idempotencyKey: "k-null",
      from: { kind: "session", id: "dev1:codex:lead", role: "把关" },
      to: { kind: "session", id: "dev2:agy:lead", role: "把关" },
      targetRole: "把关",
      requiredCapabilities: ["orchestrate"],
    };

    const omittedHandoff = parseA2ATaskHandoffRequest({
      ...baseHandoff,
      requiredPermissions: { mode: "scoped" },
    });
    expect(omittedHandoff.from.capabilities).toBeUndefined();
    expect(omittedHandoff.completionCriteria).toBeUndefined();
    expect(omittedHandoff.requiredPermissions).toEqual({ mode: "scoped" });

    const emptyPatchHandoff = parseA2ATaskHandoffRequest({
      ...baseHandoff,
      requiredPermissions: {},
    });
    expect(emptyPatchHandoff.requiredPermissions).toEqual({});

    const omittedEnv = parseA2ATaskEnvelope({
      protocolVersion: 1,
      taskId: "t-perm-omitted",
      parentTaskId: null,
      rootTaskId: "t-perm-omitted",
      sender: { kind: "session", id: "lead-1", role: "把关" },
      receiver: { kind: "session", id: "lead-2", role: "把关" },
      role: "把关",
      goal: "g",
      permissions: { mode: "default" },
      workspaceRef: { workspaceId: "personal" },
      contextSummaryRef: null,
      status: "created",
      version: 1,
      idempotencyKey: "k-perm-omitted",
      createdAt: 1,
      updatedAt: 1,
    });
    expect(omittedEnv.permissions.capabilities).toBeUndefined();

    expect(() =>
      parseA2ATaskHandoffRequest({
        ...baseHandoff,
        from: { ...baseHandoff.from, capabilities: null },
      }),
    ).toThrow(A2AProtocolError);

    expect(() =>
      parseA2ATaskEnvelope({
        protocolVersion: 1,
        taskId: "t-perm-null",
        parentTaskId: null,
        rootTaskId: "t-perm-null",
        sender: { kind: "session", id: "lead-1", role: "把关" },
        receiver: { kind: "session", id: "lead-2", role: "把关" },
        role: "把关",
        goal: "g",
        permissions: { mode: "default", capabilities: null },
        workspaceRef: { workspaceId: "personal" },
        contextSummaryRef: null,
        status: "created",
        version: 1,
        idempotencyKey: "k-perm-null",
        createdAt: 1,
        updatedAt: 1,
      }),
    ).toThrow(A2AProtocolError);

    for (const key of ["mode", "capabilities", "allowedTools", "allowHandoff", "maxDepth"] as const) {
      expect(() =>
        parseA2ATaskHandoffRequest({
          ...baseHandoff,
          requiredPermissions: { [key]: null },
        }),
      ).toThrow(A2AProtocolError);
    }

    expect(() =>
      parseA2ATaskHandoffRequest({
        ...baseHandoff,
        requiredPermissions: { unknownField: true },
      }),
    ).toThrow(A2AProtocolError);

    expect(() =>
      parseA2ATaskHandoffRequest({
        ...baseHandoff,
        completionCriteria: null,
      }),
    ).toThrow(A2AProtocolError);
  });
});
