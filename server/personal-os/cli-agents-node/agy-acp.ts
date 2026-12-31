// AGY's public stdio ACP transport. Authentication and settings stay with the
// user's CLI profile. The client never forwards raw subprocess diagnostics.
// Supports both direct child spawning (tests/fallback) and detached proxy
// hosting (`StdioProxyClient`) so running AGY turns survive NexBot hot-updates.
import { StringDecoder } from "node:string_decoder";
import { killCliTree, spawnCli } from "../../procs.ts";
import { agyRecord, agyString, type AgyRecord } from "./agy-native.ts";
import type { AgyPoolSessionProxy } from "./agy-pool.ts";
import type { ProxiedProcess, StdioProxyClient } from "./stdio-proxy.ts";
import type { StdioProxyProcSummary } from "./stdio-proxy-protocol.ts";

type RpcId = string | number;
type Inbound = (method: string, params: AgyRecord, id: RpcId | undefined) => void;
type Pending = {
  resolve: (value: AgyRecord) => void;
  reject: (error: AgyAcpError) => void;
  timer: NodeJS.Timeout;
  isPrompt: boolean;
};

const MAX_LINE = 8 * 1024 * 1024;
const PROMPT_IDLE = 15 * 60_000;

export class AgyAcpError extends Error {
  constructor(readonly rpcCode: number | undefined, message: string) {
    super(message);
  }
}

export interface AgyProxiedSpawnOptions {
  executable: string;
  cwd: string;
  env: NodeJS.ProcessEnv;
  profileArgs?: string[];
  metadata?: Record<string, unknown>;
}

export interface AgyProxiedAttachState {
  nextRpcId?: number;
  capabilities?: AgyRecord;
}

interface InternalProxiedInit {
  kind: "proxied";
  proxy: StdioProxyClient;
  summary?: StdioProxyProcSummary;
  proc?: ProxiedProcess;
  initialId: number;
  capabilities: AgyRecord;
}

export class AgyAcp {
  /** Dispose process-local files only after confirmed exit, never on detach. */
  onClosed?: () => Promise<void>;
  private readonly child?: ReturnType<typeof spawnCli>;
  private proc?: ProxiedProcess;
  private readonly proxyClient?: StdioProxyClient;
  private readonly attachSummary?: StdioProxyProcSummary;
  private readonly ownedPoolProxy?: AgyPoolSessionProxy;
  private readonly decoder = new StringDecoder("utf8");
  private readonly pending = new Map<number, Pending>();
  private readonly exited: Promise<void>;
  private resolveExited?: () => void;
  private buffer = "";
  private id = 0;
  private stopped: Promise<void> | undefined;
  private closed = false;
  private detachedForHandoff = false;
  private transportLost = false;
  private handledSeq = 0;
  private boundHost?: string;

  /** Only an authoritative listing from the original host proves removal. */
  confirmMissing(proxy: StdioProxyClient): void {
    if (!this.needsReattach || this.proxyClient !== proxy || !this.proc ||
        !this.boundHost || this.boundHost !== proxy.hostIdentity) return;
    this.proc._noteExited(this.handledSeq);
    this.fail("原 Antigravity CLI 已退出");
    this.resolveExited?.();
  }

  get needsReattach(): boolean { return this.transportLost && !this.closed; }

  belongsTo(proxy: StdioProxyClient | undefined): boolean {
    return !this.isProxied || this.proxyClient === proxy;
  }

  /** A reconnect preserves the original pending RPCs. Never resend a prompt. */
  async reattach(proxy: StdioProxyClient, summary: StdioProxyProcSummary): Promise<void> {
    const old = this.proc;
    if (!old || !this.needsReattach || proxy !== this.proxyClient || summary.id !== old.procId ||
        summary.engine !== "agy" || old.pid !== summary.pid ||
        (this.boundHost && this.boundHost !== proxy.hostIdentity) ||
        (old.processCreateTime && old.processCreateTime !== summary.processCreateTime)) {
      throw new AgyAcpError(undefined, "无法确认原 Antigravity 进程");
    }
    try {
      const proc = await proxy.attach(summary, this.proxiedCallbacks(), this.handledSeq);
      if (this.proc !== proc || !proxy.isConnected() || this.transportLost) {
        throw new AgyAcpError(undefined, "接管期间连接已变更");
      }
    } catch (error) {
      this.transportLost = true;
      throw error;
    }
  }
  capabilities: AgyRecord = {};

  constructor(
    executable: string | InternalProxiedInit,
    cwd: string,
    env: NodeJS.ProcessEnv,
    private readonly inbound: Inbound,
    private readonly disconnected: () => void,
    profileArgs: string[] = [],
    poolProxy?: AgyPoolSessionProxy,
  ) {
    if (typeof executable !== "string") {
      this.proxyClient = executable.proxy;
      this.proc = executable.proc;
      this.attachSummary = executable.summary;
      this.handledSeq = executable.summary?.lastAckSeq ?? 0;
      this.id = executable.initialId;
      this.capabilities = { ...executable.capabilities };
      this.exited = new Promise((resolve) => { this.resolveExited = resolve; });
      return;
    }
    this.child = spawnCli(executable, ["acp", ...profileArgs], {
      cwd, env: { ...env, AGY_CLI_DISABLE_AUTO_UPDATE: "true" }, stdio: ["pipe", "pipe", "pipe"],
    });
    this.child.stderr.resume();
    this.child.stdout.on("data", (chunk: Buffer) => this.receive(this.decoder.write(chunk)));
    this.child.on("error", () => this.fail("无法启动 Antigravity CLI"));
    this.exited = new Promise((resolve) => this.child!.once("close", () => {
      this.fail("Antigravity CLI 已断开");
      resolve();
    }));
    this.ownedPoolProxy = poolProxy;
  }

  static async spawnProxied(
    proxy: StdioProxyClient,
    options: AgyProxiedSpawnOptions,
    inbound: Inbound,
    disconnected: () => void,
  ): Promise<AgyAcp> {
    const instance = new AgyAcp(
      { kind: "proxied", proxy, initialId: 0, capabilities: {} },
      options.cwd,
      options.env,
      inbound,
      disconnected,
    );
    try {
      const env: Record<string, string | undefined> = {
        ...options.env,
        AGY_CLI_DISABLE_AUTO_UPDATE: "true",
      };
      const proc = await proxy.spawn(
        {
          engine: "agy",
          command: options.executable,
          args: ["acp", ...(options.profileArgs ?? [])],
          cwd: options.cwd,
          env,
          metadata: options.metadata,
        },
        instance.proxiedCallbacks(),
      );
      instance.proc = proc;
      return instance;
    } catch (error) {
      await instance.close().catch(() => {});
      throw error;
    }
  }

  static spawnDirect(
    executable: string,
    cwd: string,
    env: NodeJS.ProcessEnv,
    inbound: Inbound,
    disconnected: () => void,
    profileArgs: string[] = [],
    poolProxy?: AgyPoolSessionProxy,
  ): AgyAcp {
    try {
      return new AgyAcp(executable, cwd, env, inbound, disconnected, profileArgs, poolProxy);
    } catch (error) {
      if (poolProxy) void poolProxy.close().catch(() => {});
      throw error;
    }
  }

  /**
   * Creates an AgyAcp bound to an existing proxied process without starting replay yet.
   * Call `reattachPrompt(rpcId)` for any in-flight prompts, then `await startAttach()`.
   */
  static createAttached(
    proxy: StdioProxyClient,
    summary: StdioProxyProcSummary,
    state: AgyProxiedAttachState,
    inbound: Inbound,
    disconnected: () => void,
  ): AgyAcp {
    return new AgyAcp(
      {
        kind: "proxied",
        proxy,
        summary,
        initialId: typeof state.nextRpcId === "number" && Number.isFinite(state.nextRpcId) ? state.nextRpcId : 0,
        capabilities: state.capabilities ? { ...state.capabilities } : {},
      },
      "",
      {},
      inbound,
      disconnected,
    );
  }

  async startAttach(): Promise<void> {
    if (!this.proxyClient || !this.attachSummary || this.proc) return;
    try {
      this.proc = await this.proxyClient.attach(this.attachSummary, this.proxiedCallbacks());
    } catch (error) {
      this.proc = undefined;
      throw error;
    }
  }

  private proxiedCallbacks() {
    let bound: ProxiedProcess | undefined;
    return {
      onBound: (proc: ProxiedProcess) => {
        if (this.closed) throw new AgyAcpError(undefined, "会话已关闭");
        bound = this.proc = proc;
        this.boundHost = this.proxyClient?.hostIdentity;
        this.transportLost = false;
      },
      onLine: (line: string, seq: number) => {
        if (this.closed || !bound || this.proc !== bound) return;
        if (seq <= this.handledSeq) { bound.ack(seq); return; }
        this.handledSeq = seq;
        const trimmed = line.trim();
        if (trimmed.startsWith("{")) this.message(trimmed);
        this.proc?.ack(seq);
      },
      onExit: () => {
        if (!bound || this.proc !== bound) return;
        bound.ack(this.handledSeq, true);
        // A final response and exit can share a frame batch. Let the
        // already-resolved prompt settle before failing unanswered RPCs.
        void Promise.resolve().then(() => {
          if (this.proc !== bound) return;
          this.fail("Antigravity CLI 已断开");
          this.resolveExited?.();
        });
      },
      onTransportClosed: () => {
        if (this.closed || this.detachedForHandoff || !bound || this.proc !== bound) return;
        // Socket loss is not process exit. Keep the promise map and sequence
        // watermark so even a buffered final response settles exactly once.
        this.transportLost = true;
        this.disconnected();
      },
    };
  }

  get pid(): number | undefined {
    if (this.proc) return this.proc.pid ?? undefined;
    if (this.attachSummary?.pid) return this.attachSummary.pid;
    return this.child?.pid;
  }

  get isProxied(): boolean {
    return Boolean(this.proxyClient);
  }

  get procId(): string | undefined {
    return this.proc?.procId ?? this.attachSummary?.id;
  }

  get nextRpcId(): number {
    return this.id;
  }

  get hasPendingRequests(): boolean {
    return this.pending.size > 0;
  }

  get poolProxy(): AgyPoolSessionProxy | undefined {
    return this.ownedPoolProxy;
  }

  async updateMetadata(metadata: Record<string, unknown>): Promise<void> {
    if (this.closed || this.transportLost || !this.proc) return;
    await this.proc.updateMetadata(metadata).catch(() => {});
  }

  /** Re-registers an in-flight `session/prompt` RPC id before `startAttach()` replays buffered events. */
  reattachPrompt(rpcId: number): Promise<AgyRecord> {
    if (rpcId > this.id) this.id = rpcId;
    return new Promise<AgyRecord>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(rpcId);
        reject(new AgyAcpError(undefined, "Antigravity CLI 响应超时"));
      }, PROMPT_IDLE);
      timer.unref();
      this.pending.set(rpcId, { resolve, reject, timer, isPrompt: true });
    });
  }

  async initialize(): Promise<void> {
    const response = await this.request("initialize", {
      protocolVersion: 1,
      clientInfo: { name: "nexagent", title: "NexAgent", version: "1" },
      clientCapabilities: { elicitation: { form: {} } },
    });
    if (response.protocolVersion !== 1) throw new AgyAcpError(undefined, "Antigravity CLI 的 ACP 版本不兼容");
    this.capabilities = agyRecord(response.agentCapabilities);
  }

  call(method: string, params: AgyRecord, timeout = 8000): { id: number; written: Promise<void>; result: Promise<AgyRecord> } {
    const id = ++this.id;
    const result = new Promise<AgyRecord>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new AgyAcpError(undefined, "Antigravity CLI 响应超时"));
      }, timeout);
      timer.unref();
      this.pending.set(id, { resolve, reject, timer, isPrompt: method === "session/prompt" });
    });
    const written = this.write({ jsonrpc: "2.0", id, method, params }).catch((error: AgyAcpError) => {
      if (!(this.needsReattach && method === "session/prompt")) this.complete(id)?.reject(error);
      throw error;
    });
    // Both promises may reject before the caller can await the other one.
    void written.catch(() => {});
    void result.catch(() => {});
    return { id, written, result };
  }

  async request(method: string, params: AgyRecord, timeout?: number): Promise<AgyRecord> {
    const { written, result } = this.call(method, params, timeout);
    await written;
    return result;
  }

  prompt(params: AgyRecord): ReturnType<AgyAcp["call"]> {
    return this.call("session/prompt", params, PROMPT_IDLE);
  }

  cancel(sessionId: string): Promise<void> {
    return this.write({ jsonrpc: "2.0", method: "session/cancel", params: { sessionId } });
  }

  respond(id: RpcId, result: unknown): Promise<void> {
    return this.write({ jsonrpc: "2.0", id, result });
  }

  refuse(id: RpcId, code = -32601): Promise<void> {
    return this.write({ jsonrpc: "2.0", id, error: { code, message: "Unsupported ACP request" } });
  }

  /** Detaches controller without terminating the proxied `agy acp` process (for hot-update handoff). */
  async detach(): Promise<void> {
    if (!this.proxyClient) {
      await this.close();
      return;
    }
    this.detachedForHandoff = true;
    this.closed = true;
    for (const pending of this.pending.values()) clearTimeout(pending.timer);
    this.pending.clear();
    if (this.proc) await this.proc.detach();
    this.resolveExited?.();
  }

  close(): Promise<void> {
    if (!this.stopped) {
      const attempt = this.stop().then(() => this.onClosed?.());
      let result!: Promise<void>;
      result = attempt.catch((error) => {
        if (this.stopped === result) this.stopped = undefined;
        throw error;
      });
      this.stopped = result;
    }
    return this.stopped;
  }

  private async stop(): Promise<void> {
    this.fail("Antigravity CLI 已断开");
    try {
      if (this.proc) {
        const exited = this.proc.isExited || await this.proc.kill(750);
        this.resolveExited?.();
        if (!exited) throw new AgyAcpError(undefined, "Antigravity CLI 仍在退出");
      } else if (this.child) {
        this.child.stdin.end();
        let timer: NodeJS.Timeout | undefined;
        await Promise.race([this.exited, new Promise<void>((resolve) => {
          timer = setTimeout(resolve, 750);
          timer.unref();
        })]);
        clearTimeout(timer);
        if (!await killCliTree(this.child, 1000)) throw new AgyAcpError(undefined, "Antigravity CLI 仍在退出");
      }
    } finally {
      await this.ownedPoolProxy?.close().catch(() => {});
    }
  }

  private write(message: AgyRecord): Promise<void> {
    if (this.closed || this.needsReattach) return Promise.reject(new AgyAcpError(undefined, "Antigravity CLI 已断开"));
    if (this.proc) {
      return this.proc.writeLine(JSON.stringify(message)).catch(() => {
        throw new AgyAcpError(undefined, "写入 Antigravity CLI 的结果未知");
      });
    }
    if (!this.child) return Promise.reject(new AgyAcpError(undefined, "Antigravity CLI 已断开"));
    const child = this.child;
    return new Promise((resolve, reject) => {
      child.stdin.write(JSON.stringify(message) + "\n", (error) => {
        if (error) reject(new AgyAcpError(undefined, "写入 Antigravity CLI 的结果未知"));
        else resolve();
      });
    });
  }

  private receive(text: string): void {
    if (this.closed) return;
    this.buffer += text;
    let newline: number;
    while ((newline = this.buffer.indexOf("\n")) >= 0) {
      if (newline > MAX_LINE) { void this.close().catch(() => {}); return; }
      const line = this.buffer.slice(0, newline).trim();
      this.buffer = this.buffer.slice(newline + 1);
      if (line.startsWith("{")) this.message(line);
    }
    if (this.buffer.length > MAX_LINE) void this.close().catch(() => {});
  }

  private message(line: string): void {
    let message: AgyRecord;
    try { message = agyRecord(JSON.parse(line)); } catch { return; }
    if (message.jsonrpc !== "2.0") return;
    if (typeof message.method === "string") {
      if (message.method === "session/update") {
        for (const pending of this.pending.values()) if (pending.isPrompt) pending.timer.refresh();
      }
      const id = typeof message.id === "number" || typeof message.id === "string" ? message.id : undefined;
      this.inbound(message.method, agyRecord(message.params), id);
      return;
    }
    if (typeof message.id !== "number") return;
    const pending = this.complete(message.id);
    if (!pending) return;
    if (message.error) {
      const error = agyRecord(message.error);
      const base = agyString(error.message);
      const dataText = typeof error.data === "string"
        ? error.data
        : agyString(agyRecord(error.data).message) || agyString(agyRecord(error.data).details) || agyString(agyRecord(error.data).error);
      const detail = dataText && !base.includes(dataText) ? (base ? `${base}: ${dataText}` : dataText) : base;
      pending.reject(new AgyAcpError(typeof error.code === "number" ? error.code : undefined, detail || "Antigravity CLI 请求失败"));
    } else pending.resolve(agyRecord(message.result));
  }

  private complete(id: number): Pending | undefined {
    const pending = this.pending.get(id);
    if (pending) {
      clearTimeout(pending.timer);
      this.pending.delete(id);
    }
    return pending;
  }

  private fail(message: string): void {
    if (this.closed) return;
    this.closed = true;
    for (const id of this.pending.keys()) this.complete(id)?.reject(new AgyAcpError(undefined, message));
    this.disconnected();
  }
}
