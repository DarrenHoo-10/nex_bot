// The Codex daemon client against a fake JSON-RPC peer. No real daemon, proxy or Codex
// process is involved: the connector hands back an in-memory peer that plays the server.
import { EventEmitter } from "node:events";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { replacementGuidance } from "./regeneration.ts";
import { CodexDaemons, DaemonError, prepareCodexThread, proxyConnector, type DaemonPeer } from "./codex-daemon.ts";

const THREAD = "019a1b2c-0000-7000-8000-000000000001";
const OTHER = "019a1b2c-0000-7000-8000-000000000002";
const HOME = "/home/user/.codex";

type Rec = Record<string, unknown>;

class FakeServer {
  readonly received: Rec[] = [];
  readonly events = new EventEmitter();
  loaded: string[] = [THREAD];
  pages = false;
  latestTurn: Rec | null = null;
  failMethods = new Set<string>();
  silentMethods = new Set<string>();
  private lineListener: (line: string) => void = () => {};
  private closeListener: () => void = () => {};
  closed = false;

  readonly peer: DaemonPeer = {
    send: (line) => {
      if (this.closed) return false;
      const message = JSON.parse(line) as Rec;
      this.received.push(message);
      queueMicrotask(() => this.handle(message));
      return true;
    },
    close: () => {
      this.drop();
    },
    onLine: (listener) => {
      this.lineListener = listener;
    },
    onClose: (listener) => {
      this.closeListener = listener;
    },
  };

  drop(): void {
    if (this.closed) return;
    this.closed = true;
    this.closeListener();
  }

  push(message: Rec): void {
    this.lineListener(JSON.stringify(message));
  }

  methods(): string[] {
    return this.received.filter((m) => typeof m.method === "string").map((m) => m.method as string);
  }

  find(method: string): Rec | undefined {
    return this.received.find((m) => m.method === method);
  }

  private reply(id: unknown, result: Rec): void {
    this.push({ id, result });
  }

  private handle(message: Rec): void {
    const method = message.method as string | undefined;
    const id = message.id;
    if (method === undefined || id === undefined) return;
    if (this.silentMethods.has(method)) return;
    if (this.failMethods.has(method)) {
      this.push({ id, error: { code: -32600, message: method === "turn/steer" ? "no active turn to steer" : `${method} refused` } });
      return;
    }
    if (this.events.emit(method, message)) return;
    const params = (message.params ?? {}) as Rec;
    switch (method) {
      case "initialize":
        this.reply(id, { userAgent: "fake" });
        break;
      case "thread/loaded/list":
        if (this.pages && !params.cursor) this.reply(id, { data: this.loaded.slice(0, 1), nextCursor: "c2" });
        else if (this.pages) this.reply(id, { data: this.loaded.slice(1), nextCursor: null });
        else this.reply(id, { data: this.loaded, nextCursor: null });
        break;
      case "thread/resume":
        this.reply(id, { thread: { id: params.threadId } });
        break;
      case "thread/turns/list":
        this.reply(id, { data: this.latestTurn ? [this.latestTurn] : [], nextCursor: null, backwardsCursor: null });
        break;
      case "thread/queue/list":
        this.reply(id, { data: [], nextCursor: null });
        break;
      case "turn/interrupt":
        this.latestTurn = { ...this.latestTurn, status: "interrupted" };
        this.push({ method: "turn/completed", params: { threadId: params.threadId, turn: this.latestTurn } });
        this.reply(id, { status: "applied" });
        break;
      case "turn/start":
        this.reply(id, { turn: { id: "turn-new", status: "inProgress" } });
        break;
      case "turn/steer":
        this.reply(id, { turnId: params.expectedTurnId });
        break;
      default:
        this.push({ id, error: { code: -32601, message: "unknown method" } });
    }
  }
}

function setup(configure?: (server: FakeServer) => void, extra: Partial<ConstructorParameters<typeof CodexDaemons>[0]> = {}) {
  const server = new FakeServer();
  configure?.(server);
  const emitted: DeviceCliMessage[] = [];
  const connect = vi.fn(async () => server.peer);
  const lost: string[] = [];
  const daemons = new CodexDaemons({
    connect,
    detect: async () => true,
    emit: (message) => {
      emitted.push(message);
      return true;
    },
    onLost: (home) => lost.push(home),
    retryMs: 60_000,
    listEveryMs: 0,
    rpcTimeoutMs: 400,
    ...extra,
  });
  return { server, emitted, connect, lost, daemons };
}

const open: CodexDaemons[] = [];
afterEach(() => {
  for (const daemons of open.splice(0)) daemons.close();
  vi.useRealTimers();
});

function track<T extends { daemons: CodexDaemons }>(value: T): T {
  open.push(value.daemons);
  return value;
}

async function tick(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 5));
}

describe("joining the daemon", () => {
  it("initializes, sends the initialized notification and lists the loaded threads", async () => {
    const { server, daemons, connect } = track(setup());
    expect(daemons.threads(HOME)).toBeUndefined();
    await daemons.refresh(HOME);
    expect(connect).toHaveBeenCalledWith(HOME);
    expect(server.methods()).toEqual(["initialize", "initialized", "thread/loaded/list"]);
    const init = server.find("initialize")?.params as Rec;
    expect((init.clientInfo as Rec).name).toBe("nexbot");
    expect(init.capabilities).toEqual({ experimentalApi: true });
    expect(server.received.every((m) => !("jsonrpc" in m))).toBe(true);
    expect([...(daemons.threads(HOME) ?? [])]).toEqual([THREAD]);
  });

  it("falls back to capabilities: null on a fresh connection when an older daemon rejects experimentalApi and disconnects asynchronously", async () => {
    const servers: FakeServer[] = [];
    const connect = vi.fn(async () => {
      const s = new FakeServer();
      servers.push(s);
      s.events.on("initialize", (message: Rec) => {
        const params = (message.params ?? {}) as Rec;
        if (params.capabilities) {
          s.push({ id: message.id, error: { code: -32602, message: "unsupported capabilities" } });
          // Simulate an older daemon that returns an error first and drops the peer on the next tick.
          setTimeout(() => s.drop(), 0);
        } else {
          s.push({ id: message.id, result: { userAgent: "legacy" } });
        }
      });
      return s.peer;
    });
    const { daemons } = track(setup(undefined, { connect }));
    await daemons.refresh(HOME);
    await tick();
    expect(connect).toHaveBeenCalledTimes(2);
    expect(servers).toHaveLength(2);
    expect(servers[0]!.closed).toBe(true);
    expect(servers[1]!.closed).toBe(false);
    expect((servers[0]!.find("initialize")?.params as Rec | undefined)?.capabilities).toEqual({ experimentalApi: true });
    expect((servers[1]!.find("initialize")?.params as Rec | undefined)?.capabilities).toBeNull();
    expect([...(daemons.threads(HOME) ?? [])]).toEqual([THREAD]);
  });

  it("ignores retired thread/prediction/updated events", async () => {
    const { server, daemons, emitted } = track(setup());
    await daemons.refresh(HOME);
    server.push({
      method: "thread/prediction/updated",
      params: { threadId: THREAD, sourceTurnId: "turn-1", result: { type: "completed", text: "  运行测试\n验证修复  " } },
    });
    server.push({
      method: "thread/prediction/updated",
      params: { threadId: THREAD, sourceTurnId: "turn-2", result: { type: "completed", text: null } },
    });
    server.push({
      method: "thread/prediction/updated",
      params: { threadId: THREAD, sourceTurnId: "turn-3", result: { type: "failed" } },
    });
    expect(emitted).toEqual([]);
  });

  it("follows the pages of the thread list and ignores malformed ids", async () => {
    const { server, daemons } = track(
      setup((s) => {
        s.pages = true;
        s.loaded = [THREAD, OTHER, "../bad id"];
      }),
    );
    await daemons.refresh(HOME);
    expect([...(daemons.threads(HOME) ?? [])].sort()).toEqual([THREAD, OTHER].sort());
    expect(server.received.filter((m) => m.method === "thread/loaded/list")).toHaveLength(2);
  });

  it("reuses one connection across refreshes", async () => {
    const { daemons, connect, server } = track(setup());
    await daemons.refresh(HOME);
    await daemons.refresh(HOME);
    expect(connect).toHaveBeenCalledTimes(1);
    expect(server.received.filter((m) => m.method === "thread/loaded/list")).toHaveLength(2);
  });

  it("does not connect when there is no control socket", async () => {
    const { daemons, connect } = track(setup(undefined, { detect: async () => false }));
    await daemons.refresh(HOME);
    expect(connect).not.toHaveBeenCalled();
    expect(daemons.threads(HOME)).toBeUndefined();
  });

  it("backs off after a failed connection instead of retrying every scan", async () => {
    let now = 1000;
    const connect = vi.fn(async () => {
      throw new DaemonError("stopped", "no daemon");
    });
    const daemons = new CodexDaemons({ connect, detect: async () => true, emit: () => true, retryMs: 10_000, now: () => now });
    open.push(daemons);
    await daemons.refresh(HOME);
    await daemons.refresh(HOME);
    expect(connect).toHaveBeenCalledTimes(1);
    now += 10_001;
    await daemons.refresh(HOME);
    expect(connect).toHaveBeenCalledTimes(2);
    expect(daemons.threads(HOME)).toBeUndefined();
  });

  it("treats a refused initialize as no daemon", async () => {
    const { daemons, server } = track(setup((s) => s.failMethods.add("initialize")));
    await daemons.refresh(HOME);
    expect(daemons.threads(HOME)).toBeUndefined();
    expect(server.closed).toBe(true);
  });

  it("forgets the threads and reports the loss when the connection drops", async () => {
    const { daemons, server, lost } = track(setup());
    await daemons.refresh(HOME);
    server.drop();
    expect(daemons.threads(HOME)).toBeUndefined();
    expect(lost).toEqual([HOME]);
  });

  it("closing the pool ends the proxy connection only", async () => {
    const { daemons, server } = track(setup());
    await daemons.refresh(HOME);
    daemons.close();
    expect(server.closed).toBe(true);
    expect(server.methods()).not.toContain("thread/archive");
  });
});

describe("sending through the daemon", () => {
  it("resumes the thread without turns and starts a turn when none is running", async () => {
    const { daemons, server } = track(setup());
    await daemons.refresh(HOME);
    const result = await daemons.send(HOME, THREAD, "hello");
    expect(result).toEqual({ steered: false });
    const resume = server.find("thread/resume")?.params as Rec;
    expect(resume).toEqual({ threadId: THREAD, excludeTurns: true });
    const start = server.find("turn/start")?.params as Rec;
    expect(start.threadId).toBe(THREAD);
    expect(start.input).toEqual([{ type: "text", text: "hello", text_elements: [] }]);
    expect(server.find("turn/steer")).toBeUndefined();
  });

  it("starts one ordinary turn for explicit guidance after completion", async () => {
    const { daemons, server } = track(setup());
    await expect(daemons.steer(HOME, THREAD, "补充")).resolves.toEqual({ accepted: true, started: true });
    expect(server.methods().filter(method => method === "turn/start")).toHaveLength(1);
  });

  it("joins a thread only once", async () => {
    const { daemons, server } = track(setup());
    await daemons.send(HOME, THREAD, "one");
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: { id: "turn-new", status: "completed" } } });
    await daemons.send(HOME, THREAD, "two");
    expect(server.received.filter((m) => m.method === "thread/resume")).toHaveLength(1);
    expect(server.received.filter((m) => m.method === "turn/start")).toHaveLength(2);
  });

  it("steers the turn that is in progress when the thread is joined", async () => {
    const { daemons, server } = track(setup((s) => (s.latestTurn = { id: "turn-7", status: "inProgress" })));
    const result = await daemons.send(HOME, THREAD, "also this");
    expect(result).toEqual({ steered: true });
    const steer = server.find("turn/steer")?.params as Rec;
    expect(steer.expectedTurnId).toBe("turn-7");
    expect(steer.threadId).toBe(THREAD);
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("tracks turn/started and turn/completed notifications", async () => {
    const { daemons, server } = track(setup());
    await daemons.refresh(HOME);
    await daemons.join(HOME, THREAD);
    server.push({ method: "turn/started", params: { threadId: THREAD, turn: { id: "turn-9", status: "inProgress" } } });
    await daemons.send(HOME, THREAD, "steer me");
    expect((server.find("turn/steer")?.params as Rec | undefined)?.expectedTurnId).toBe("turn-9");
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: { id: "turn-9", status: "completed" } } });
    await daemons.send(HOME, THREAD, "fresh");
    expect(server.find("turn/start")).toBeDefined();
  });

  it.each(["ended", "wrong ack", "expired", "replaced"])("does not convert a guarded answer to a new turn: %s", async scenario => {
    const { daemons, server } = track(setup(s => {
      s.latestTurn = { id: "turn-7", status: "inProgress" };
      if (scenario === "ended") s.failMethods.add("turn/steer");
    }));
    if (scenario === "wrong ack") server.events.once("turn/steer", ({ id }) => server.push({ id, result: { turnId: "turn-8" } }));
    const check = (turn?: string) => {
      if (scenario === "expired") throw new DaemonError("not_found", "closed");
      if (scenario === "replaced" && turn !== "original") throw new DaemonError("turn_changed", "replaced");
    };
    await expect(daemons.steer(HOME, THREAD, "answer", check)).rejects.toMatchObject({
      code: scenario === "wrong ack" ? "unknown" : scenario === "expired" ? "not_found" : "turn_changed",
    });
    expect(server.methods().filter(method => method === "turn/steer")).toHaveLength(scenario === "expired" || scenario === "replaced" ? 0 : 1);
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("starts a turn when steering fails because the turn ended meanwhile", async () => {
    const { daemons, server } = track(
      setup((s) => {
        s.latestTurn = { id: "turn-7", status: "inProgress" };
        s.failMethods.add("turn/steer");
      }),
    );
    const result = await daemons.send(HOME, THREAD, "late");
    expect(result).toEqual({ steered: false });
    expect(server.find("turn/start")).toBeDefined();
  });

  it.each(["approval", "new turn"])("does not start a turn when a refused steer raced a %s", async scenario => {
    const { daemons, server } = track(setup(s => { s.latestTurn = { id: "turn-7", status: "inProgress" }; }));
    server.events.once("turn/steer", ({ id }) => {
      if (scenario === "approval") server.push({ id: "p", method: "item/fileChange/requestApproval", params: { threadId: THREAD, turnId: "turn-7" } });
      else server.push({ method: "turn/started", params: { threadId: THREAD, turn: { id: "turn-8" } } });
      server.push({ id, error: { code: -32600, message: "no active turn to steer" } });
    });
    await expect(daemons.steer(HOME, THREAD, "update")).rejects.toMatchObject({ code: "read_only" });
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("does not submit a second copy if steering times out with the connection open", async () => {
    const { daemons, server } = track(setup(s => {
      s.latestTurn = { id: "turn-7", status: "inProgress" };
      s.silentMethods.add("turn/steer");
    }));
    await expect(daemons.send(HOME, THREAD, "补充")).rejects.toMatchObject({ code: "unknown" });
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("reports a refused start with the daemon's message", async () => {
    const { daemons } = track(setup((s) => s.failMethods.add("turn/start")));
    await expect(daemons.send(HOME, THREAD, "x")).rejects.toMatchObject({ name: "DaemonError", code: "unknown", message: expect.stringContaining("turn/start refused") });
  });

  it("times out a daemon that does not answer", async () => {
    const { daemons } = track(setup((s) => s.silentMethods.add("turn/start")));
    await expect(daemons.send(HOME, THREAD, "x")).rejects.toMatchObject({ code: "unknown" });
  });

  it("fails as stopped when the daemon is gone", async () => {
    const connect = vi.fn(async () => {
      throw new Error("ENOENT");
    });
    const daemons = new CodexDaemons({ connect, emit: () => true });
    open.push(daemons);
    await expect(daemons.send(HOME, THREAD, "x")).rejects.toMatchObject({ code: "stopped" });
  });

  it("reports turn completion notifications with normalized reasons", async () => {
    const completed: Array<{ ref: string; reason: string; endedAt: number; error?: string; turnId?: string; hasErrorDetail?: boolean }> = [];
    const { daemons, server } = track(setup(undefined, {
      now: () => 12_345,
      onTurnCompleted: (ref, reason, endedAt, error, turnId, hasErrorDetail) =>
        completed.push({ ref, reason, endedAt, ...(error && { error }), ...(turnId && { turnId }), ...(hasErrorDetail !== undefined && { hasErrorDetail }) }),
    }));
    await daemons.refresh(HOME);
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: { id: "turn-1", status: "completed" } } });
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: { id: "turn-1b", status: "completed", error: {} } } });
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: { id: "turn-2", status: "interrupted" } } });
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: { id: "turn-3", status: "failed" } } });
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: {
      id: "turn-4", status: "failed", error: { message: "failed to load workspace requirements: invalid data" },
    } } });
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: {
      id: "turn-5", status: "completed", error: { message: "sandbox timed out 500", codexErrorInfo: "sandboxError" },
    } } });
    await tick();
    expect(completed).toEqual([
      { ref: `codex:${THREAD}`, reason: "end", endedAt: 12_345, turnId: "turn-1", hasErrorDetail: false },
      { ref: `codex:${THREAD}`, reason: "end", endedAt: 12_345, turnId: "turn-1b", hasErrorDetail: false },
      { ref: `codex:${THREAD}`, reason: "interrupted", endedAt: 12_345, turnId: "turn-2", hasErrorDetail: false },
      { ref: `codex:${THREAD}`, reason: "error", endedAt: 12_345, error: "Codex 执行失败", turnId: "turn-3", hasErrorDetail: false },
      { ref: `codex:${THREAD}`, reason: "error", endedAt: 12_345, error: "Codex 无法加载工作区要求", turnId: "turn-4", hasErrorDetail: true },
      { ref: `codex:${THREAD}`, reason: "error", endedAt: 12_345, error: "Codex 沙箱执行失败", turnId: "turn-5", hasErrorDetail: true },
    ]);
  });
});

describe("native compaction on the connected daemon", () => {
  it("only uses an already loaded idle thread and never starts a second writer", async () => {
    const { daemons, server, connect } = track(setup());
    const guard = vi.fn(async () => {});
    expect(await daemons.compactLoaded(HOME, THREAD, guard)).toBe(false);
    expect(connect).not.toHaveBeenCalled();
    server.latestTurn = { id: "turn-7", status: "completed" };
    server.events.on("thread/compact/start", ({ id }) => server.push({ id, result: {} }));
    await daemons.refresh(HOME);
    expect(await daemons.compactLoaded(HOME, THREAD, guard)).toBe(true);
    expect(guard).toHaveBeenCalledOnce();
    expect(server.find("thread/compact/start")?.params).toEqual({ threadId: THREAD });
    expect(server.methods()).not.toContain("thread/resume");
    expect(server.methods()).not.toContain("turn/start");
  });

  it("does not submit after the thread changes or fall back after a lost reply", async () => {
    const { daemons, server } = track(setup());
    server.latestTurn = { id: "turn-7", status: "completed" };
    await daemons.refresh(HOME);
    await expect(daemons.compactLoaded(HOME, THREAD, async () => {
      server.push({ method: "thread/queue/changed", params: { threadId: THREAD } });
    })).rejects.toMatchObject({ code: "busy" });
    expect(server.find("thread/compact/start")).toBeUndefined();
    // The fake peer reports method-not-found until a handler is installed.
    expect(await daemons.compactLoaded(HOME, THREAD, async () => {})).toBe(false);
    server.events.on("thread/compact/start", () => server.drop());
    await expect(daemons.compactLoaded(HOME, THREAD, async () => {})).rejects.toMatchObject({ code: "unknown" });
  });
});

describe("regenerating on the connected daemon", () => {
  const prompt = { type: "userMessage", content: [{ type: "text", text: "原文" }] };
  const running = { id: "turn-7", status: "inProgress", itemsView: "full", items: [prompt, { type: "agentMessage", text: "部分回答" }] };

  async function ready() {
    const context = track(setup(s => { s.latestTurn = running; }));
    await context.daemons.refresh(HOME);
    return context;
  }

  it("pins the active prompt, confirms interruption and starts exactly once without deleting history", async () => {
    const { server, daemons, connect } = await ready();
    await daemons.regenerate(HOME, THREAD, replacementGuidance("修改后"), "原文", "turn-7");
    expect(connect).toHaveBeenCalledTimes(1);
    expect(server.methods().slice(3)).toEqual([
      "thread/loaded/list", "thread/queue/list", "thread/turns/list", "turn/interrupt",
      "thread/loaded/list", "thread/queue/list", "thread/turns/list", "turn/start",
    ]);
    expect(server.find("thread/turns/list")?.params).toEqual({ threadId: THREAD, limit: 1, sortDirection: "desc", itemsView: "full" });
    expect(server.find("turn/interrupt")?.params).toEqual({ threadId: THREAD, turnId: "turn-7" });
    expect(server.find("turn/start")?.params).toEqual({ threadId: THREAD, input: [{ type: "text", text: expect.stringMatching(/^\[NexAgent revision v1\].*\n---\n修改后$/), text_elements: [] }] });
  });

  it("guides again from a previous revision without stacking instructions or altering history", async () => {
    const { server, daemons } = await ready();
    server.latestTurn = { ...running, items: [{ ...prompt, content: [{ type: "text", text: replacementGuidance("原文") }] }] };
    const guidance = replacementGuidance("再次修订");
    await daemons.regenerate(HOME, THREAD, guidance, "原文", "turn-7", () => true, async () => {});
    expect(server.find("turn/start")?.params).toMatchObject({ input: [{ text: guidance }] });
    expect(server.methods().filter(method => ["turn/interrupt", "thread/revert", "thread/fork", "thread/resume", "turn/start"].includes(method)))
      .toEqual(["turn/interrupt", "turn/start"]);
  });

  it("does not send guidance if the managed terminal changed during interruption", async () => {
    const { server, daemons } = await ready();
    const owner = vi.fn(async () => {}).mockResolvedValueOnce(undefined).mockRejectedValueOnce(new DaemonError("turn_changed", "owner lost"));
    await expect(daemons.regenerate(HOME, THREAD, replacementGuidance("修改后"), "原文", "turn-7", () => true, owner))
      .rejects.toMatchObject({ code: "turn_changed" });
    expect(server.find("turn/interrupt")).toBeDefined();
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("never connects, resumes or takes over a thread that is not loaded here", async () => {
    const { daemons, connect, server } = track(setup());
    await expect(daemons.regenerate(undefined, THREAD, "新", "原文")).rejects.toMatchObject({ code: "read_only" });
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "read_only" });
    expect(connect).not.toHaveBeenCalled();
    await daemons.refresh(HOME);
    server.latestTurn = running;
    server.loaded = [];
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "turn_changed" });
    expect(server.find("thread/resume")).toBeUndefined();
    expect(server.find("turn/interrupt")).toBeUndefined();
  });

  it.each([
    { status: "completed" }, { status: "interrupted" }, { id: "another-turn" }, { id: "" }, { itemsView: "summary" },
    { items: [] }, { items: [prompt, prompt] }, { items: [{ ...prompt, content: [...prompt.content, { type: "image" }] }] },
    { items: [{ ...prompt, content: [{ type: "text", text: "原文 " }] }] },
  ])("does not interrupt an unverifiable target: %j", async override => {
    const { daemons, server } = await ready();
    server.latestTurn = { ...running, ...override };
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文", "turn-7")).rejects.toMatchObject({ code: "turn_changed" });
    expect(server.find("turn/interrupt")).toBeUndefined();
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("uses the daemon's exact turn ID when the caller has only the prompt, and waits for interrupted history", async () => {
    const { daemons, server } = await ready();
    server.events.once("turn/interrupt", ({ id }) => {
      server.push({ id, result: {} });
      server.events.once("thread/turns/list", message => {
        server.push({ id: message.id, result: { data: [running] } });
        server.latestTurn = { ...running, status: "interrupted" };
      });
    });
    await daemons.regenerate(HOME, THREAD, "新", "原文");
    expect(server.find("turn/interrupt")?.params).toEqual({ threadId: THREAD, turnId: "turn-7" });
    expect(server.methods().filter(m => m === "thread/turns/list")).toHaveLength(3);
    expect(server.methods().filter(m => m === "turn/start")).toHaveLength(1);
  });

  it.each([
    { status: "completed" }, { status: "failed" }, { status: "interrupted", id: "turn-8" },
    { status: "interrupted", items: [prompt, prompt] },
  ])("does not restart when the tip changes during interruption: %j", async override => {
    const { daemons, server } = await ready();
    server.events.once("turn/interrupt", ({ id }) => {
      server.latestTurn = { ...running, ...override };
      server.push({ id, result: { status: "applied" } });
    });
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "turn_changed" });
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("rejects an unavailable target even when history says interrupted", async () => {
    const { daemons, server } = await ready();
    server.events.once("turn/interrupt", ({ id }) => {
      server.latestTurn = { ...running, status: "interrupted" };
      server.push({ id, result: { status: "targetUnavailable" } });
    });
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "turn_changed" });
    expect(server.find("turn/start")).toBeUndefined();
  });

  it.each(["turn/started", "thread/reverted", "thread/queue/changed"])("honors a racing %s notification even if the final turn list is stale", async method => {
    const { daemons, server } = await ready();
    server.events.once("turn/interrupt", ({ id }) => {
      server.push({ id, result: {} });
      server.events.once("thread/turns/list", message => {
        server.push({ id: message.id, result: { data: [{ ...running, status: "interrupted" }] } });
        server.push({ method, params: { threadId: THREAD, ...(method === "turn/started" ? { turn: { id: "turn-8" } } : {}) } });
      });
    });
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "turn_changed" });
    expect(server.find("turn/start")).toBeUndefined();
  });

  it("refuses to interrupt if a queued message could start instead", async () => {
    const { daemons, server } = await ready();
    server.events.once("thread/queue/list", ({ id }) => server.push({ id, result: { data: [{ id: "queued" }] } }));
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "busy" });
    expect(server.find("turn/interrupt")).toBeUndefined();
  });

  it("excludes concurrent retries and sends on the same thread", async () => {
    const { daemons, server } = await ready();
    const first = daemons.regenerate(HOME, THREAD, "新", "原文");
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "busy" });
    await expect(daemons.send(HOME, THREAD, "其他")).rejects.toMatchObject({ code: "busy" });
    await first;
    expect(server.methods().filter(m => m === "turn/interrupt")).toHaveLength(1);
    expect(server.methods().filter(m => m === "turn/start")).toHaveLength(1);
  });

  it.each(["thread/queue/list", "thread/turns/list", "turn/interrupt", "turn/start"])("never falls back after a rejected %s", async method => {
    const { daemons, server } = await ready();
    server.failMethods.add(method);
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "unknown" });
    expect(server.methods().filter(m => m === "turn/start")).toHaveLength(method === "turn/start" ? 1 : 0);
    expect(server.find("turn/steer")).toBeUndefined();
    expect(server.find("thread/resume")).toBeUndefined();
  });

  it("does not submit after the caller loses the link during the interrupt", async () => {
    const { daemons, server } = await ready();
    let connected = true;
    server.events.once("turn/interrupt", ({ id }) => {
      server.latestTurn = { ...running, status: "interrupted" };
      connected = false;
      server.push({ id, result: { status: "applied" } });
    });
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文", "turn-7", () => connected)).rejects.toMatchObject({ code: "turn_changed" });
    expect(server.find("turn/start")).toBeUndefined();
  });

  it.each(["turn/interrupt", "turn/start"])("fails closed on a malformed %s receipt", async method => {
    const { daemons, server } = await ready();
    server.events.once(method, ({ id }) => {
      server.latestTurn = { ...running, status: "interrupted" };
      server.push({ id });
    });
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "unknown" });
    expect(server.methods().filter(m => m === "turn/start")).toHaveLength(method === "turn/start" ? 1 : 0);
  });

  it("does not retry a start after a dropped connection", async () => {
    const { daemons, server, connect } = await ready();
    server.events.once("turn/start", () => server.drop());
    await expect(daemons.regenerate(HOME, THREAD, "新", "原文")).rejects.toMatchObject({ code: "unknown" });
    expect(connect).toHaveBeenCalledTimes(1);
    expect(server.methods().filter(m => m === "turn/start")).toHaveLength(1);
  });
});

describe("approvals", () => {
  async function ready() {
    const context = track(setup());
    await context.daemons.refresh(HOME);
    return context;
  }

  function requests(emitted: DeviceCliMessage[]) {
    return emitted.filter((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request");
  }

  it("maps a command approval to a cli.request and accepts it", async () => {
    const { server, emitted, daemons } = await ready();
    server.push({
      id: "srv-1",
      method: "item/commandExecution/requestApproval",
      params: { threadId: THREAD, turnId: "t", itemId: "i", command: "rm -rf build", cwd: "/work", reason: "clean" },
    });
    const [request] = requests(emitted);
    expect(request.kind).toBe("permission");
    expect(request.tool).toBe("shell");
    expect(request.summary).toBe("rm -rf build");
    expect(request.ref).toContain(THREAD);
    expect(request.expiresAt).toBeGreaterThan(Date.now());
    expect(daemons.owns(request.id)).toBe(true);
    expect(daemons.refOf(request.id)).toBe(request.ref);
    // repeating the same (home, rpcId) does not open a duplicate card
    server.push({
      id: "srv-1",
      method: "item/commandExecution/requestApproval",
      params: { threadId: THREAD, turnId: "t", itemId: "i", command: "rm -rf build", cwd: "/work", reason: "clean" },
    });
    expect(requests(emitted)).toHaveLength(1);
    expect(daemons.answer({ id: request.id, decision: "allow" })).toBe("ok");
    expect(server.received.at(-1)).toEqual({ id: "srv-1", result: { decision: "accept" } });
    expect(daemons.owns(request.id)).toBe(false);
    expect(emitted.some((m) => m.type === "cli.request.resolved")).toBe(false);
  });

  it("retires only the matching turn's approvals and never answers a closed thread", async () => {
    const { server, emitted, daemons } = await ready();
    for (const id of ["one", "two"]) server.push({ id, method: "item/fileChange/requestApproval", params: { threadId: THREAD, turnId: id } });
    const [one, two] = requests(emitted);
    server.push({ method: "turn/completed", params: { threadId: THREAD, turn: { id: "one" } } });
    expect(daemons.owns(one.id)).toBe(false);
    expect(daemons.owns(two.id)).toBe(true);
    await expect(daemons.send(HOME, THREAD, "held")).rejects.toMatchObject({ code: "read_only" });
    expect(server.find("turn/start")).toBeUndefined();
    server.push({ method: "thread/closed", params: { threadId: THREAD } });
    expect(() => daemons.answer({ id: two.id, decision: "allow" })).toThrow();
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: two.id, by: "gone" });
  });

  it("declines a file-change approval", async () => {
    const { server, emitted, daemons } = await ready();
    server.push({ id: 5, method: "item/fileChange/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "i", reason: "needs write", grantRoot: "/work" } });
    const [request] = requests(emitted);
    expect(request.tool).toBe("apply_patch");
    expect(request.summary).toBe("needs write");
    daemons.answer({ id: request.id, decision: "deny" });
    expect(server.received.at(-1)).toEqual({ id: 5, result: { decision: "decline" } });
  });

  it("grants the requested permissions, or none when denied", async () => {
    const { server, emitted, daemons } = await ready();
    const permissions = { fileSystem: { write: ["/work"] }, network: { enabled: true } };
    server.push({ id: "p1", method: "item/permissions/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "i", cwd: "/work", permissions, reason: "net" } });
    server.push({ id: "p2", method: "item/permissions/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "j", cwd: "/work", permissions } });
    const [first, second] = requests(emitted);
    expect(first.tool).toBe("permissions");
    expect(JSON.parse(first.detail!)).toEqual({ scope: "turn", permissions, cwd: "/work", reason: "net" });
    expect(second.summary).toBe("/work");
    daemons.answer({ id: first.id, decision: "allow" });
    expect(server.received.at(-1)).toEqual({ id: "p1", result: { permissions, scope: "turn" } });
    daemons.answer({ id: second.id, decision: "deny" });
    expect(server.received.at(-1)).toEqual({ id: "p2", result: { permissions: {}, scope: "turn" } });
  });

  it("clips a long command and ignores other server requests", async () => {
    const { server, emitted } = await ready();
    server.push({ id: 1, method: "item/commandExecution/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "i", command: "x".repeat(5000) } });
    server.push({ id: 2, method: "item/tool/requestUserInput", params: { threadId: THREAD } });
    server.push({ id: 3, method: "item/fileChange/requestApproval", params: { turnId: "t" } });
    const found = requests(emitted);
    expect(found).toHaveLength(1);
    expect(found[0].summary.length).toBeLessThanOrEqual(1000);
  });

  it("asks request_user_input as a question card and files each answer under its id", async () => {
    const { server, emitted, daemons } = await ready();
    server.push({
      id: "q1",
      method: "item/tool/requestUserInput",
      params: {
        threadId: THREAD, turnId: "t", itemId: "i",
        questions: [
          { id: "scope", header: "范围", question: "这次改哪些端？", isOther: true, options: [{ label: "四端", description: "全部" }, { label: "仅 Web" }] },
          { id: "when", header: "时间", question: "什么时候发？", options: [] },
        ],
      },
    });
    const [request] = requests(emitted);
    expect(request.kind).toBe("question");
    expect(request.tool).toBe("request_user_input");
    expect(request.questions).toEqual([
      { question: "这次改哪些端？", header: "范围", options: [{ label: "四端", description: "全部" }, { label: "仅 Web" }] },
      { question: "什么时候发？", header: "时间", options: [] },
    ]);
    expect(() => daemons.answer({ id: request.id, decision: "allow", answers: { "这次改哪些端？": "四端" } })).toThrow();
    expect(daemons.answer({ id: request.id, decision: "allow", answers: { "这次改哪些端？": "四端", "什么时候发？": "今晚" } })).toBe("ok");
    expect(server.received.at(-1)).toEqual({ id: "q1", result: { answers: { scope: { answers: ["四端"] }, when: { answers: ["今晚"] } } } });
  });

  it("answers no question when the card is dismissed, and leaves a question without ids to the other clients", async () => {
    const { server, emitted, daemons } = await ready();
    server.push({ id: "q2", method: "item/tool/requestUserInput", params: { threadId: THREAD, turnId: "t", itemId: "i", questions: [{ question: "没有 id？", options: [] }] } });
    expect(requests(emitted)).toHaveLength(0);
    server.push({ id: "q3", method: "item/tool/requestUserInput", params: { threadId: THREAD, turnId: "t", itemId: "j", questions: [{ id: "a", question: "继续吗？", options: [{ label: "继续" }] }] } });
    const [request] = requests(emitted);
    daemons.answer({ id: request.id, decision: "deny" });
    expect(server.received.at(-1)).toEqual({ id: "q3", result: { answers: {} } });
  });

  it("closes the request as terminal when the daemon says another client resolved it", async () => {
    const { server, emitted, daemons } = await ready();
    server.push({ id: "srv-2", method: "item/commandExecution/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "i", command: "ls" } });
    const [request] = requests(emitted);
    server.push({ method: "serverRequest/resolved", params: { threadId: THREAD, requestId: "srv-2" } });
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "terminal" });
    expect(() => daemons.answer({ id: request.id, decision: "allow" })).toThrowError(expect.objectContaining({ code: "not_found" }));
  });

  it("closes open requests as gone when the connection drops", async () => {
    const { server, emitted } = await ready();
    server.push({ id: "srv-3", method: "item/commandExecution/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "i", command: "ls" } });
    const [request] = requests(emitted);
    server.drop();
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "gone" });
  });

  it("times a request out", async () => {
    vi.useFakeTimers();
    const context = track(setup(undefined, { ttlMs: 5000, listEveryMs: 1_000_000 }));
    const refreshing = context.daemons.refresh(HOME);
    await vi.advanceTimersByTimeAsync(10);
    await refreshing;
    context.server.push({ id: "srv-4", method: "item/commandExecution/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "i", command: "ls" } });
    const [request] = requests(context.emitted);
    await vi.advanceTimersByTimeAsync(5001);
    expect(context.emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: request.id, by: "timeout" });
    expect(context.daemons.owns(request.id)).toBe(false);
  });

  it("announces open requests again after Core reconnects", async () => {
    const { server, emitted, daemons } = await ready();
    server.push({ id: "srv-5", method: "item/commandExecution/requestApproval", params: { threadId: THREAD, turnId: "t", itemId: "i", command: "ls" } });
    const before = requests(emitted).length;
    daemons.relink();
    const after = requests(emitted);
    expect(after).toHaveLength(before + 1);
    expect(after.at(-1)?.id).toBe(after[0].id);
  });

  it("refuses an unknown request id", async () => {
    const { daemons } = await ready();
    expect(daemons.owns("nope")).toBe(false);
    expect(() => daemons.answer({ id: "nope", decision: "allow" })).toThrowError(DaemonError);
  });
});

describe("the proxy connector", () => {
  function fakeChild() {
    const child = new EventEmitter() as EventEmitter & Record<string, unknown>;
    const stdout = new EventEmitter() as EventEmitter & { setEncoding: (e: string) => void };
    stdout.setEncoding = () => {};
    const written: string[] = [];
    child.stdout = stdout;
    child.stderr = new EventEmitter();
    child.stdin = Object.assign(new EventEmitter(), {
      destroyed: false,
      write: (text: string) => written.push(text),
      end: () => queueMicrotask(() => child.emit("close")),
    });
    child.kill = vi.fn(() => {
      queueMicrotask(() => child.emit("close"));
    });
    return { child, stdout, written };
  }

  async function coldStart() {
    vi.useFakeTimers();
    const { child, stdout, written } = fakeChild();
    const spawnFn = vi.fn(() => {
      queueMicrotask(() => child.emit("spawn"));
      return child;
    });
    const started = prepareCodexThread({ executable: "/bin/codex", home: HOME, cwd: "/repo" }, { platform: "darwin", spawnFn: spawnFn as never });
    const methods = () => written.map((line) => JSON.parse(line).method);
    const reply = (id: number, result: Rec) => stdout.emit("data", JSON.stringify({ id, result }) + "\n");
    await vi.advanceTimersByTimeAsync(0);
    reply(1, {});
    await vi.advanceTimersByTimeAsync(0);
    expect(methods()).toEqual(["initialize", "initialized", "thread/start"]);
    return { started, methods, reply };
  }

  it("persists a slow cold start once even when Codex needs more than six seconds", async () => {
    const { started, methods, reply } = await coldStart();
    await vi.advanceTimersByTimeAsync(6_954);
    reply(2, { thread: { id: THREAD } });
    await vi.advanceTimersByTimeAsync(0);
    expect(methods()).toEqual(["initialize", "initialized", "thread/start", "thread/name/set"]);
    reply(3, {});
    await expect(started).resolves.toBe(THREAD);
  });

  it("closes an unresponsive cold start without creating a second thread", async () => {
    const { started, methods } = await coldStart();
    const failed = expect(started).rejects.toMatchObject({ name: "DaemonError", code: "unknown" });
    await vi.advanceTimersByTimeAsync(15_001);
    await failed;
    expect(methods()).toEqual(["initialize", "initialized", "thread/start"]);
  });

  it("runs `codex app-server proxy` with CODEX_HOME and no socket argument", async () => {
    const { child, stdout, written } = fakeChild();
    const spawnFn = vi.fn(() => {
      queueMicrotask(() => child.emit("spawn"));
      return child;
    });
    const connect = proxyConnector({ codexPath: async () => "/usr/bin/codex", env: { PATH: "/bin" }, platform: "linux", spawnFn: spawnFn as never });
    const peer = await connect("/home/u/.codex");
    const [command, args, options] = spawnFn.mock.calls[0] as unknown as [string, string[], { env: Record<string, string> }];
    expect(command).toBe("/usr/bin/codex");
    expect(args).toEqual(["app-server", "proxy"]);
    expect(options.env.CODEX_HOME).toBe("/home/u/.codex");
    expect(args.some((arg) => arg.includes("--sock"))).toBe(false);

    const lines: string[] = [];
    let closed = 0;
    peer.onLine((line) => lines.push(line));
    peer.onClose(() => closed++);
    expect(peer.send('{"id":1}')).toBe(true);
    expect(written).toEqual(['{"id":1}\n']);
    stdout.emit("data", '{"a":1}\n{"b"');
    stdout.emit("data", ":2}\n");
    expect(lines).toEqual(['{"a":1}', '{"b":2}']);
    peer.close();
    await tick();
    expect(closed).toBe(1);
    expect(peer.send("{}")).toBe(false);
  });

  it("goes through cmd.exe for a Windows shim and refuses a path with shell characters", async () => {
    const { child } = fakeChild();
    const spawnFn = vi.fn(() => {
      queueMicrotask(() => child.emit("spawn"));
      return child;
    });
    const connect = proxyConnector({ codexPath: async () => "C:\\npm\\codex.cmd", env: { ComSpec: "C:\\Windows\\System32\\cmd.exe" }, platform: "win32", spawnFn: spawnFn as never });
    await connect("C:\\Users\\u\\.codex");
    const [command, args, options] = spawnFn.mock.calls[0] as unknown as [string, string[], { windowsVerbatimArguments: boolean }];
    expect(command).toBe("C:\\Windows\\System32\\cmd.exe");
    expect(args.slice(0, 3)).toEqual(["/d", "/s", "/c"]);
    expect(args[3]).toContain("app-server proxy");
    expect(options.windowsVerbatimArguments).toBe(true);

    const unsafe = proxyConnector({ codexPath: async () => "C:\\a&b\\codex.cmd", platform: "win32", spawnFn: spawnFn as never });
    await expect(unsafe("C:\\h")).rejects.toMatchObject({ code: "cli_missing" });
  });

  it("ends the whole cmd.exe tree when a Windows shim peer closes", async () => {
    const { child } = fakeChild();
    child.pid = 4242;
    child.exitCode = null;
    const spawnFn = vi.fn(() => {
      queueMicrotask(() => child.emit("spawn"));
      return child;
    });
    const killTreeFn = vi.fn();
    const connect = proxyConnector({ codexPath: async () => "C:\\npm\\codex.cmd", env: { ComSpec: "C:\\Windows\\System32\\cmd.exe" }, platform: "win32", spawnFn: spawnFn as never, killTreeFn });
    const peer = await connect("C:\\Users\\u\\.codex");
    peer.close();
    expect(killTreeFn).toHaveBeenCalledWith(4242);
    expect(child.kill).not.toHaveBeenCalled();
  });

  it("fails as cli_missing when Codex is not installed", async () => {
    const connect = proxyConnector({ codexPath: async () => null });
    await expect(connect("/h")).rejects.toMatchObject({ code: "cli_missing" });
  });

  it("rejects when the process cannot be spawned", async () => {
    const { child } = fakeChild();
    const spawnFn = vi.fn(() => {
      queueMicrotask(() => child.emit("error", new Error("spawn ENOENT")));
      return child;
    });
    const connect = proxyConnector({ codexPath: async () => "/nope/codex", platform: "linux", spawnFn: spawnFn as never });
    await expect(connect("/h")).rejects.toMatchObject({ code: "stopped" });
  });
});
