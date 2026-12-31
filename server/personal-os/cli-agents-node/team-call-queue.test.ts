import { afterEach, describe, expect, it, vi } from "vitest";
import type { CliSessionRef } from "../../../shared/cli-agents.ts";
import type { HookTeamResult } from "./hooks.ts";
import {
  TeamCallQueue,
  buildTeamNotSentResult,
  buildTeamUnknownResult,
  isOfflineStageableTeamCommand,
  snapshotTeamArgs,
} from "./team-call-queue.ts";

const REF_A: CliSessionRef = "claude:00000000-0000-4000-8000-000000000001";
const REF_B: CliSessionRef = "codex:019a0000-0000-7000-8000-000000000002";

afterEach(() => {
  vi.useRealTimers();
});

describe("isOfflineStageableTeamCommand", () => {
  it("accepts only safe managed collaboration submissions", () => {
    for (const command of ["report", "ask", "escalate", "note", "reply"] as const) {
      expect(isOfflineStageableTeamCommand(command, {})).toBe(true);
    }
    const target = { worker: "codex-1", body: "hi", runId: "run", workerId: "worker", assignmentId: "assignment" };
    expect(isOfflineStageableTeamCommand("send", target)).toBe(true);
    expect(isOfflineStageableTeamCommand("send", { ...target, mode: "queue" })).toBe(true);
    expect(isOfflineStageableTeamCommand("send", { ...target, mode: "steer" })).toBe(false);
    for (const field of ["runId", "workerId", "assignmentId"]) {
      for (const value of [undefined, null, "", " ", 1]) {
        expect(isOfflineStageableTeamCommand("send", { ...target, [field]: value })).toBe(false);
      }
    }
  });

  it("rejects side-effecting commands, steer sends, read-only commands, and native calls", () => {
    for (const command of ["start", "approve", "stop", "decide", "done"] as const) {
      expect(isOfflineStageableTeamCommand(command, {})).toBe(false);
    }
    expect(isOfflineStageableTeamCommand("send", { worker: "codex-1", body: "now", mode: "steer" })).toBe(false);
    expect(isOfflineStageableTeamCommand("send", { worker: "codex-1", body: "now", steer: true })).toBe(false);
    for (const command of ["status", "inbox", "read", "task", "devices", "agents", "models", "guide", "pull", "pull-ack"] as const) {
      expect(isOfflineStageableTeamCommand(command, {})).toBe(false);
    }
    for (const command of ["report", "ask", "escalate", "note", "reply", "send"] as const) {
      expect(isOfflineStageableTeamCommand(command, { body: "x" }, { native: true })).toBe(false);
    }
  });
});

describe("TeamCallQueue", () => {
  it("rejects delayed short-name sends and stores only the original receipt key after a lost ACK", () => {
    const queue = new TeamCallQueue();
    const input = {
      scopeKey: "scope", scopeEpoch: 1, ref: REF_A, command: "send",
      args: { worker: "codex-1", body: "private", mode: "queue" }, requestId: "req",
      verifiedLiveAtEnqueue: true, deadlineAt: Date.now() + 10_000, resolve: () => {},
    };
    expect(queue.enqueue({ ...input, deliveryState: "not_sent" })).toEqual({ ok: false, reason: "invalid_args" });
    expect(queue.enqueue({ ...input, deliveryState: "ack_lost", requestId: undefined }).ok).toBe(false);
    expect(queue.enqueue({ ...input, deliveryState: "ack_lost" }).ok).toBe(true);
    expect(queue.take(queue.snapshot()[0]!.seq)?.args).toEqual({ _receiptOnly: true });
    expect(queue.enqueue({ ...input, deliveryState: "ack_lost", command: "report",
      args: { _teamBinding: "original", body: "private" } }).ok).toBe(true);
    expect(queue.take(queue.snapshot()[0]!.seq)?.args).toEqual({ _receiptOnly: true, _teamBinding: "original" });
  });

  it("enforces bounded total, per-session, and byte limits without evicting older entries", () => {
    vi.useFakeTimers();
    const now = 1_000_000;
    const queue = new TeamCallQueue({ maxTotal: 3, maxPerSession: 2, maxBytes: 1024, now: () => now });
    const resolved: HookTeamResult[] = [];

    // Per-session cap = 2
    const r1 = queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "note",
      args: { body: "first" },
      requestId: "req-1",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: (res) => resolved.push(res),
    });
    const r2 = queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "note",
      args: { body: "second" },
      requestId: "req-2",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: (res) => resolved.push(res),
    });
    const r3 = queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "note",
      args: { body: "third" },
      requestId: "req-3",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: (res) => resolved.push(res),
    });
    expect(r1.ok).toBe(true);
    expect(r2.ok).toBe(true);
    expect(r3).toEqual({ ok: false, reason: "session_full" });

    // Total cap = 3 across sessions
    const r4 = queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_B,
      command: "report",
      args: { brief: "ok" },
      requestId: "req-4",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: (res) => resolved.push(res),
    });
    expect(r4.ok).toBe(true);
    const r5 = queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_B,
      command: "report",
      args: { brief: "overflow" },
      requestId: "req-5",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: (res) => resolved.push(res),
    });
    expect(r5).toEqual({ ok: false, reason: "queue_full" });

    // Earlier entries remain intact and unresolved
    expect(queue.size).toBe(3);
    expect(queue.snapshot().map((e) => e.requestId)).toEqual(["req-1", "req-2", "req-4"]);
    expect(resolved).toHaveLength(0);

    // Byte cap enforced (minimum configured maxBytes is 1024)
    const byteQueue = new TeamCallQueue({ maxTotal: 10, maxPerSession: 10, maxBytes: 1024, now: () => now });
    const big = byteQueue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "note",
      args: { body: "x".repeat(1200) },
      requestId: "req-big",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: () => {},
    });
    expect(big).toEqual({ ok: false, reason: "bytes_full" });

    // Non-serializable args rejected cleanly
    const circular: Record<string, unknown> = {};
    circular.self = circular;
    expect(snapshotTeamArgs(circular)).toBeNull();
    const invalid = byteQueue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "note",
      args: circular,
      requestId: "req-bad",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: () => {},
    });
    expect(invalid).toEqual({ ok: false, reason: "invalid_args" });

    queue.cancelAll({ notSentError: "cleanup", unknownError: "cleanup" });
    byteQueue.cancelAll({ notSentError: "cleanup", unknownError: "cleanup" });
  });

  it("keeps strict ascending seq order when an ack_lost call is re-queued ahead of newer not_sent calls", () => {
    vi.useFakeTimers();
    const now = 1_000_000;
    const queue = new TeamCallQueue({ now: () => now });

    const seq1 = queue.nextSeq();
    const seq2 = queue.nextSeq();
    const enq2 = queue.enqueue({
      seq: seq2,
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "note",
      args: { body: "second" },
      requestId: "req-2",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: () => {},
    });
    const enq1 = queue.enqueue({
      seq: seq1,
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "report",
      args: { brief: "first" },
      requestId: "req-1",
      deliveryState: "ack_lost",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: () => {},
    });
    expect(enq1.ok && enq2.ok).toBe(true);
    expect(queue.snapshot().map((e) => [e.seq, e.requestId, e.deliveryState])).toEqual([
      [seq1, "req-1", "ack_lost"],
      [seq2, "req-2", "not_sent"],
    ]);

    // Deep snapshot prevents caller mutations from changing staged payload
    const mutableArgs: Record<string, unknown> = { body: "immutable", nested: { v: 1 } };
    const enq3 = queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_B,
      command: "ask",
      args: mutableArgs,
      requestId: "req-3",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 10_000,
      resolve: () => {},
    });
    mutableArgs.body = "mutated";
    (mutableArgs.nested as { v: number }).v = 999;
    expect(enq3.ok).toBe(true);
    if (enq3.ok) {
      expect(enq3.entry.args).toEqual({ body: "immutable", nested: { v: 1 } });
    }

    queue.cancelAll({ notSentError: "cleanup", unknownError: "cleanup" });
  });

  it("distinguishes timeout and abort semantics between not_sent and ack_lost without leaking sensitive body", () => {
    vi.useFakeTimers();
    let now = 1_000_000;
    const queue = new TeamCallQueue({ now: () => now });
    const secretBody = "TOP_SECRET_CREDENTIAL_BODY_999";

    const notSentResults: HookTeamResult[] = [];
    const ackLostResults: HookTeamResult[] = [];
    queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "note",
      args: { body: secretBody },
      requestId: "req-timeout-ns",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 1000,
      resolve: (res) => notSentResults.push(res),
    });
    queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_B,
      command: "report",
      args: { brief: secretBody },
      requestId: "req-timeout-al",
      deliveryState: "ack_lost",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 1000,
      resolve: (res) => ackLostResults.push(res),
    });

    now += 1000;
    vi.advanceTimersByTime(1000);

    expect(queue.size).toBe(0);
    expect(queue.totalBytes).toBe(0);
    expect(notSentResults).toHaveLength(1);
    expect(notSentResults[0]).toMatchObject({
      ok: false,
      requestId: "req-timeout-ns",
      data: { notSent: true, timedOut: true },
    });
    expect(notSentResults[0]!.status).toBeUndefined();
    expect(notSentResults[0]!.uncertain).toBeUndefined();
    expect(notSentResults[0]!.data?.retryable).toBeUndefined();
    expect(JSON.stringify(notSentResults[0])).not.toContain(secretBody);

    expect(ackLostResults).toHaveLength(1);
    expect(ackLostResults[0]).toMatchObject({
      ok: false,
      status: "unknown",
      uncertain: true,
      requestId: "req-timeout-al",
    });
    expect(ackLostResults[0]!.error).toContain("req-timeout-al");
    expect(JSON.stringify(ackLostResults[0])).not.toContain(secretBody);

    // AbortSignal cancellation also preserves not_sent vs ack_lost semantics
    const ac1 = new AbortController();
    const ac2 = new AbortController();
    const abortedNotSent: HookTeamResult[] = [];
    const abortedAckLost: HookTeamResult[] = [];
    queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_A,
      command: "ask",
      args: { text: secretBody },
      requestId: "req-abort-ns",
      deliveryState: "not_sent",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 5000,
      signal: ac1.signal,
      resolve: (res) => abortedNotSent.push(res),
    });
    queue.enqueue({
      scopeKey: "scope-1",
      scopeEpoch: 1,
      ref: REF_B,
      command: "escalate",
      args: { text: secretBody },
      requestId: "req-abort-al",
      deliveryState: "ack_lost",
      verifiedLiveAtEnqueue: true,
      deadlineAt: now + 5000,
      signal: ac2.signal,
      resolve: (res) => abortedAckLost.push(res),
    });
    ac1.abort();
    ac2.abort();
    expect(queue.size).toBe(0);
    expect(abortedNotSent[0]).toMatchObject({ ok: false, requestId: "req-abort-ns", data: { notSent: true, cancelled: true } });
    expect(abortedNotSent[0]!.uncertain).toBeUndefined();
    expect(abortedAckLost[0]).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-abort-al" });
    expect(JSON.stringify(abortedNotSent[0])).not.toContain(secretBody);
    expect(JSON.stringify(abortedAckLost[0])).not.toContain(secretBody);
  });

  it("isolates cancellations by scope, scopeEpoch, and session while preserving not_sent vs unknown", () => {
    vi.useFakeTimers();
    const now = 1_000_000;
    const queue = new TeamCallQueue({ now: () => now });
    const out: Record<string, HookTeamResult> = {};

    const add = (id: string, scopeKey: string, scopeEpoch: number, ref: CliSessionRef, deliveryState: "not_sent" | "ack_lost") => {
      queue.enqueue({
        scopeKey,
        scopeEpoch,
        ref,
        command: "note",
        args: { body: id },
        requestId: id,
        deliveryState,
        verifiedLiveAtEnqueue: true,
        deadlineAt: now + 30_000,
        resolve: (res) => { out[id] = res; },
      });
    };

    add("s1-a-ns", "scope-1", 1, REF_A, "not_sent");
    add("s1-a-al", "scope-1", 1, REF_A, "ack_lost");
    add("s1-b-ns", "scope-1", 1, REF_B, "not_sent");
    add("s2-a-ns", "scope-2", 2, REF_A, "not_sent");

    // Cancel only REF_A in scope-1
    expect(queue.cancelBySession("scope-1", REF_A, { notSentError: "session_ns", unknownError: "session_unk" })).toBe(2);
    expect(out["s1-a-ns"]).toEqual(buildTeamNotSentResult("s1-a-ns", "session_ns"));
    expect(out["s1-a-al"]).toEqual(buildTeamUnknownResult("s1-a-al", "session_unk"));
    expect(out["s1-b-ns"]).toBeUndefined();
    expect(out["s2-a-ns"]).toBeUndefined();

    // Cancel everything outside (scope-2, epoch 2)
    expect(queue.cancelExceptScope("scope-2", 2, { notSentError: "scope_ns", unknownError: "scope_unk" })).toBe(1);
    expect(out["s1-b-ns"]).toEqual(buildTeamNotSentResult("s1-b-ns", "scope_ns"));
    expect(out["s2-a-ns"]).toBeUndefined();
    expect(queue.size).toBe(1);

    // Cancel scope-2
    expect(queue.cancelByScope("scope-2", { notSentError: "s2_ns", unknownError: "s2_unk" })).toBe(1);
    expect(out["s2-a-ns"]).toEqual(buildTeamNotSentResult("s2-a-ns", "s2_ns"));
    expect(queue.size).toBe(0);
    expect(queue.totalBytes).toBe(0);
  });
});
