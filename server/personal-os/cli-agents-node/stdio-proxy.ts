// Client for the detached per-scope STDIO-RPC proxy (`stdio-proxy-host`).
// Handles staging, spawning detached host, authenticating, spawning/attaching
// managed `agy` / `zcode` / `pi` child processes, buffering replay on reclaim,
// detaching without killing on hot-update handoff, and verified shutdown on stop.
import { spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { StringDecoder } from "node:string_decoder";
import { fileURLToPath } from "node:url";
import { stagedRuntimeRoot } from "./hc.ts";
import { endVerifiedProcessTree, verifyProcessTreeExited } from "./ownership.ts";
import {
  STDIO_PROXY_MAX_FRAME_BYTES,
  STDIO_PROXY_PROTOCOL_VERSION,
  ensureStdioProxyToken,
  readStdioProxyState,
  readStdioProxyToken,
  resolveStdioProxyPaths,
  type StdioProxyEngine,
  type StdioProxyEvent,
  type StdioProxyPaths,
  type StdioProxyProcSummary,
  type StdioProxyRequest,
  type StdioProxyResponse,
  type StdioProxySpawnParams,
} from "./stdio-proxy-protocol.ts";

export interface LocateStdioProxyHostOptions {
  moduleUrl?: string;
  env?: NodeJS.ProcessEnv;
}

export function locateStdioProxyHost(options: LocateStdioProxyHostOptions = {}): string | null {
  const env = options.env ?? process.env;
  const override = env.NEX_STDIO_PROXY_HOST_PATH?.trim();
  if (override && existsSync(override)) return path.resolve(override);
  const here = path.dirname(fileURLToPath(options.moduleUrl ?? import.meta.url));
  for (const name of ["stdio-proxy-host.js", "stdio-proxy-host.ts"]) {
    const candidate = path.join(here, name);
    if (existsSync(candidate)) return candidate;
  }
  return null;
}

/**
 * Stages a packaged `stdio-proxy-host.js` into a hash-keyed runtime directory so
 * an in-place app update (e.g. macOS `.app` swap) never overwrites the running
 * script. Development `.ts` files run directly from the checkout.
 */
export function stageStdioProxyHost(
  scriptPath: string,
  options: { platform?: NodeJS.Platform; env?: NodeJS.ProcessEnv; homedir?: string } = {},
): { scriptPath: string; hostHash: string } {
  const resolved = path.resolve(scriptPath);
  const bytes = readFileSync(resolved);
  const hostHash = createHash("sha256").update(bytes).digest("hex").slice(0, 16);
  if (!resolved.endsWith(".js")) {
    return { scriptPath: resolved, hostHash };
  }
  const platform = options.platform ?? process.platform;
  const env = options.env ?? process.env;
  const homedir = options.homedir ?? os.homedir();
  // On Windows the executor already runs from `%LOCALAPPDATA%\NexBotClient\runtime\executor-<ver>-<hash>`,
  // which is never modified during NSIS overwrite, but staging into a shared hash-keyed folder keeps
  // Windows and macOS identical and frees old executor directories for cleanup once idle.
  const base = path.resolve(stagedRuntimeRoot(platform, env, homedir), "..", "stdio-proxy");
  const targetDir = path.join(base, hostHash);
  const targetFile = path.join(targetDir, "stdio-proxy-host.js");
  try {
    mkdirSync(targetDir, { recursive: true, mode: 0o700 });
    if (!existsSync(targetFile)) {
      copyFileSync(resolved, targetFile);
      const pkg = path.join(targetDir, "package.json");
      if (!existsSync(pkg)) {
        // Esbuild outputs ESM; ensure Node resolves the staged file as ESM regardless of parent folders.
        try { writeFileSync(pkg, '{"type":"module","private":true}\n', { flag: "wx" }); } catch { /* ignore race */ }
      }
    }
    return { scriptPath: targetFile, hostHash };
  } catch {
    return { scriptPath: resolved, hostHash };
  }
}

export interface ProxiedProcessHandlers {
  onBound?: (proc: ProxiedProcess) => void;
  onLine: (line: string, seq: number) => void;
  onExit: (code: number | null, signal: string | null, stderr?: string) => void;
  onTransportClosed: () => void;
}

export class ProxiedProcess {
  private detached = false;
  private exited: boolean;
  private _lastSeq: number;
  private _pid: number | null;
  private _processCreateTime: string | null;

  constructor(
    private readonly client: StdioProxyClient,
    readonly procId: string,
    readonly engine: StdioProxyEngine,
    pid: number | null,
    processCreateTime: string | null,
    initialMetadata: Record<string, unknown>,
    exited: boolean,
    lastSeq: number,
  ) {
    this._pid = pid;
    this._processCreateTime = processCreateTime;
    this.metadata = initialMetadata;
    this.exited = exited;
    this._lastSeq = lastSeq;
  }

  metadata: Record<string, unknown>;

  get id(): string { return this.procId; }
  get pid(): number | null { return this._pid; }
  get processCreateTime(): string | null { return this._processCreateTime; }
  get isExited(): boolean { return this.exited; }
  get isDetached(): boolean { return this.detached; }
  get lastSeq(): number { return this._lastSeq; }

  /** Internal hook called when spawn metadata resolves. */
  _applySummary(summary: StdioProxyProcSummary): void {
    this._pid = summary.pid;
    this._processCreateTime = summary.processCreateTime;
    this.exited = summary.exited;
    if (summary.lastSeq > this._lastSeq) this._lastSeq = summary.lastSeq;
  }

  /** Internal hook called by StdioProxyClient when a line arrives. */
  _noteSeq(seq: number): void {
    if (seq > this._lastSeq) this._lastSeq = seq;
  }

  /** Internal hook called by StdioProxyClient when the child exits. */
  _noteExited(lastSeq: number): void {
    this.exited = true;
    if (lastSeq > this._lastSeq) this._lastSeq = lastSeq;
  }

  async writeLine(line: string): Promise<void> {
    if (this.detached || this.exited) throw new Error("Proxied process is closed");
    await this.client.writeLine(this.procId, line);
  }

  ack(seq: number, exitAck = false): void {
    if (this.detached) return;
    this.client.ack(this.procId, seq, exitAck);
  }

  async updateMetadata(metadata: Record<string, unknown>): Promise<void> {
    this.metadata = { ...metadata };
    if (this.detached) return;
    await this.client.updateMetadata(this.procId, this.metadata);
  }

  /** Detaches controller without terminating the child process in `stdio-proxy-host`. */
  async detach(): Promise<void> {
    if (this.detached) return;
    this.detached = true;
    await this.client.detachProc(this.procId, this).catch(() => {});
  }

  /** Explicitly kills the child process tree in `stdio-proxy-host`. */
  async kill(graceMs = 750): Promise<boolean> {
    this.detached = true;
    return await this.client.killProc(this.procId, graceMs);
  }
}

type DistributiveOmit<T, K extends PropertyKey> = T extends unknown ? Omit<T, K> : never;
type StdioProxyRequestBody = DistributiveOmit<StdioProxyRequest, "id">;

interface PendingRpc {
  resolve: (data: Record<string, unknown>) => void;
  reject: (err: Error) => void;
  timer: NodeJS.Timeout;
}

export interface StdioProxyClientOptions {
  dir: string;
  scopeKey: string;
  platform?: NodeJS.Platform;
  env?: NodeJS.ProcessEnv;
  homedir?: string;
  nodePath?: string;
  hostScriptPath?: string;
}

export class StdioProxyClient {
  readonly paths: StdioProxyPaths;
  private readonly platform: NodeJS.Platform;
  private readonly env: NodeJS.ProcessEnv;
  private readonly homedir: string;
  private readonly nodePath: string;
  private readonly hostScriptOverride?: string;

  private socket: net.Socket | null = null;
  private connecting: Promise<void> | null = null;
  private probing?: Promise<boolean>;
  private generation = 0;

  get connectionGeneration(): number { return this.generation; }
  private nextId = 0;
  private readonly pending = new Map<number, PendingRpc>();
  private readonly handlers = new Map<string, { proc: ProxiedProcess; callbacks: ProxiedProcessHandlers }>();
  private hostPid: number | null = null;
  private hostCreateTime: string | null = null;

  constructor(private readonly options: StdioProxyClientOptions) {
    this.platform = options.platform ?? process.platform;
    this.env = options.env ?? process.env;
    this.homedir = options.homedir ?? os.homedir();
    this.nodePath = options.nodePath ?? process.execPath;
    this.hostScriptOverride = options.hostScriptPath;
    this.paths = resolveStdioProxyPaths(options.dir, options.scopeKey, this.platform);
  }

  get scopeKey(): string { return this.options.scopeKey; }
  get pid(): number | null { return this.hostPid; }
  get hostIdentity(): string | undefined {
    return this.hostPid && this.hostCreateTime ? [this.hostPid, this.hostCreateTime].join(":") : undefined;
  }

  isConnected(): boolean {
    return this.socket !== null && !this.socket.destroyed && this.socket.writable;
  }

  /** Connects to an already running proxy for this scope without spawning one. */
  async connectIfRunning(): Promise<boolean> {
    if (this.connecting) {
      await this.connecting;
      return this.isConnected();
    }
    if (this.probing) return this.probing;
    if (this.isConnected()) return true;
    const probe = this.probeExisting();
    this.probing = probe;
    try { return await probe; }
    finally { if (this.probing === probe) this.probing = undefined; }
  }

  private async probeExisting(): Promise<boolean> {
    const state = readStdioProxyState(this.paths.statePath);
    const token = readStdioProxyToken(this.paths.tokenPath);
    if (!state || !token || state.scopeKey !== this.options.scopeKey) return false;
    try {
      await this.openAndAuthenticate(state.endpoint, token, 2_000);
      return true;
    } catch {
      return false;
    }
  }

  async ensureConnected(): Promise<void> {
    if (this.connecting) return await this.connecting;
    if (this.probing && await this.probing) return;
    if (this.connecting) return await this.connecting;
    if (this.isConnected()) return;
    this.connecting = this.connectOrSpawn().finally(() => {
      this.connecting = null;
    });
    return await this.connecting;
  }

  private async connectOrSpawn(): Promise<void> {
    if (await this.probeExisting()) return;
    const rawScript = this.hostScriptOverride ?? locateStdioProxyHost({ env: this.env });
    if (!rawScript) throw new Error("stdio-proxy-host script not found");
    const { scriptPath, hostHash } = stageStdioProxyHost(rawScript, {
      platform: this.platform,
      env: this.env,
      homedir: this.homedir,
    });
    const token = ensureStdioProxyToken(this.paths);
    const args = [
      scriptPath,
      "--endpoint", this.paths.endpoint,
      "--token-path", this.paths.tokenPath,
      "--state-path", this.paths.statePath,
      "--scope-key", this.options.scopeKey,
      "--host-hash", hostHash,
    ];
    const spawnEnv: NodeJS.ProcessEnv = { ...this.env };
    // Never inherit ELECTRON_RUN_AS_NODE=0; when spawned from Electron binary, ensure Node mode.
    if (path.basename(this.nodePath).toLowerCase().includes("electron")) {
      spawnEnv.ELECTRON_RUN_AS_NODE = "1";
    }
    const child = spawn(this.nodePath, args, {
      cwd: this.paths.stateDir,
      env: spawnEnv,
      detached: true,
      stdio: "ignore",
      windowsHide: true,
    });
    child.unref();

    const deadline = Date.now() + 8_000;
    let lastErr: unknown;
    while (Date.now() < deadline) {
      try {
        await this.openAndAuthenticate(this.paths.endpoint, token, 1_500);
        return;
      } catch (err) {
        lastErr = err;
        await new Promise((resolve) => setTimeout(resolve, 60));
      }
    }
    throw new Error(
      `Failed to connect to stdio-proxy-host: ${lastErr instanceof Error ? lastErr.message : String(lastErr)}`,
    );
  }

  private async openAndAuthenticate(endpoint: string, token: string, timeoutMs: number): Promise<void> {
    const socket = await new Promise<net.Socket>((resolve, reject) => {
      const s = net.createConnection(endpoint);
      const timer = setTimeout(() => {
        s.destroy();
        reject(new Error("stdio-proxy connect timeout"));
      }, timeoutMs);
      timer.unref();
      s.once("connect", () => {
        clearTimeout(timer);
        resolve(s);
      });
      s.once("error", (err) => {
        clearTimeout(timer);
        s.destroy();
        reject(err);
      });
    });

    this.attachSocket(socket);
    try {
      const hello = await this.rpc(
        {
          op: "hello",
          token,
          protocolVersion: STDIO_PROXY_PROTOCOL_VERSION,
          scopeKey: this.options.scopeKey,
        },
        timeoutMs,
      );
      this.hostPid = typeof hello.pid === "number" ? hello.pid : null;
      this.hostCreateTime = typeof hello.processCreateTime === "string" ? hello.processCreateTime : null;
    } catch (err) {
      this.dropSocket(socket, err instanceof Error ? err : new Error(String(err)));
      throw err;
    }
  }

  private attachSocket(socket: net.Socket): void {
    this.generation++;
    this.socket = socket;
    const decoder = new StringDecoder("utf8");
    let partial = "";
    let bytes = 0;
    socket.on("data", (chunk: Buffer) => {
      if (this.socket !== socket) return;
      let start = 0;
      while (start < chunk.length) {
        const lf = chunk.indexOf(10, start);
        const end = lf === -1 ? chunk.length : lf;
        bytes += end - start;
        if (bytes > STDIO_PROXY_MAX_FRAME_BYTES) {
          this.dropSocket(socket, new Error("stdio-proxy frame too large"));
          return;
        }
        partial += decoder.write(chunk.subarray(start, end));
        if (lf < 0) break;
        const line = partial + decoder.end();
        partial = "";
        bytes = 0;
        this.onFrame(line.endsWith("\r") ? line.slice(0, -1) : line);
        start = lf + 1;
      }
    });
    socket.on("error", (err) => {
      if (this.socket === socket) this.dropSocket(socket, err);
    });
    socket.on("close", () => {
      if (this.socket === socket) this.dropSocket(socket, new Error("stdio-proxy disconnected"));
    });
  }

  private dropSocket(socket: net.Socket, err: Error): void {
    try { socket.destroy(); } catch { /* ignore */ }
    if (this.socket !== socket) return;
    this.socket = null;
    for (const [id, pending] of this.pending) {
      clearTimeout(pending.timer);
      this.pending.delete(id);
      pending.reject(err);
    }
    const attached = [...this.handlers.values()];
    this.handlers.clear();
    for (const { proc, callbacks } of attached) {
      if (!proc.isDetached) callbacks.onTransportClosed();
    }
  }

  private onFrame(line: string): void {
    if (!line) return;
    let frame: StdioProxyResponse | StdioProxyEvent;
    try {
      frame = JSON.parse(line) as StdioProxyResponse | StdioProxyEvent;
    } catch {
      return;
    }
    if ("id" in frame && typeof frame.id === "number") {
      const pending = this.pending.get(frame.id);
      if (!pending) return;
      this.pending.delete(frame.id);
      clearTimeout(pending.timer);
      if (frame.ok) pending.resolve(frame.data);
      else pending.reject(new Error(frame.error || "stdio-proxy error"));
      return;
    }
    if ("event" in frame) {
      const entry = this.handlers.get(frame.procId);
      if (!entry || entry.proc.isDetached) return;
      if (frame.event === "line") {
        entry.proc._noteSeq(frame.seq);
        entry.callbacks.onLine(frame.line, frame.seq);
      } else if (frame.event === "exit") {
        entry.proc._noteExited(frame.lastSeq);
        this.handlers.delete(frame.procId);
        entry.callbacks.onExit(frame.code, frame.signal, frame.stderr);
      }
    }
  }

  private rpc(
    body: StdioProxyRequestBody,
    timeoutMs = 10_000,
  ): Promise<Record<string, unknown>> {
    const socket = this.socket;
    if (!socket || socket.destroyed || !socket.writable) {
      return Promise.reject(new Error("stdio-proxy not connected"));
    }
    const id = ++this.nextId;
    return new Promise<Record<string, unknown>>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`stdio-proxy ${body.op} timeout`));
      }, timeoutMs);
      timer.unref();
      this.pending.set(id, { resolve, reject, timer });
      try {
        socket.write(`${JSON.stringify({ ...body, id })}\n`, (err) => {
          if (err) {
            const p = this.pending.get(id);
            if (p) {
              clearTimeout(p.timer);
              this.pending.delete(id);
              p.reject(err);
            }
          }
        });
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(err instanceof Error ? err : new Error(String(err)));
      }
    });
  }

  async list(engine?: StdioProxyEngine): Promise<StdioProxyProcSummary[]> {
    if (!this.isConnected()) return [];
    const data = await this.rpc(engine ? { op: "list", engine } : { op: "list" });
    if (!Array.isArray(data.procs)) throw new Error("invalid stdio-proxy process list");
    return data.procs as StdioProxyProcSummary[];
  }

  async spawn(params: StdioProxySpawnParams, callbacks: ProxiedProcessHandlers): Promise<ProxiedProcess> {
    await this.ensureConnected();
    const procId = randomUUID();
    const proc = new ProxiedProcess(
      this,
      procId,
      params.engine,
      null,
      null,
      params.metadata ? { ...params.metadata } : {},
      false,
      0,
    );
    // Bind and register handler BEFORE rpc so early stdout lines emitted right after spawn are never dropped.
    callbacks.onBound?.(proc);
    this.handlers.set(procId, { proc, callbacks });
    try {
      const data = await this.rpc({ op: "spawn", procId, params }, 15_000);
      const summary = data.proc as StdioProxyProcSummary;
      proc._applySummary(summary);
      return proc;
    } catch (err) {
      this.handlers.delete(procId);
      throw err;
    }
  }

  async attach(
    summary: StdioProxyProcSummary,
    callbacks: ProxiedProcessHandlers,
    afterSeq?: number,
  ): Promise<ProxiedProcess> {
    if (summary.engine === "agy") {
      if (!this.isConnected()) throw new Error("stdio-proxy disconnected during discovery");
    } else {
      await this.ensureConnected();
    }
    const proc = new ProxiedProcess(
      this,
      summary.id,
      summary.engine,
      summary.pid,
      summary.processCreateTime,
      summary.metadata ?? {},
      summary.exited,
      summary.lastSeq,
    );
    // An old attach must never replace a newer controller's callbacks.
    const socket = this.socket;
    if (summary.engine === "agy" && this.handlers.has(summary.id)) throw new Error("stdio-proxy process already attached");
    callbacks.onBound?.(proc);
    this.handlers.set(summary.id, { proc, callbacks });
    try {
      const data = await this.rpc(
        afterSeq !== undefined
          ? { op: "attach", procId: summary.id, afterSeq }
          : { op: "attach", procId: summary.id },
      );
      // The host writes the attach reply BEFORE replay frames. Its next
      // response on this same socket is a fence even across TCP chunks.
      if (this.socket !== socket) throw new Error("stdio-proxy connection changed");
      if (summary.engine === "agy" && (Number(data.replayCount) > 0 || (data.proc as StdioProxyProcSummary | undefined)?.exited)) {
        await this.rpc({ op: "ping" }, 3_000);
      }
      if (this.socket !== socket || (!proc.isExited && this.handlers.get(summary.id)?.proc !== proc)) {
        throw new Error("stdio-proxy attachment changed");
      }
      return proc;
    } catch (err) {
      if (this.handlers.get(summary.id)?.proc === proc) this.handlers.delete(summary.id);
      throw err;
    }
  }

  async writeLine(procId: string, line: string): Promise<void> {
    await this.rpc({ op: "write", procId, line }, 10_000);
  }

  ack(procId: string, seq: number, exitAck = false): void {
    if (!this.isConnected()) return;
    void this.rpc({ op: "ack", procId, seq, ...(exitAck ? { exitAck: true } : {}) }, 5_000).catch(() => {});
  }

  async updateMetadata(procId: string, metadata: Record<string, unknown>): Promise<void> {
    if (!this.isConnected()) return;
    await this.rpc({ op: "update_meta", procId, metadata }, 5_000);
  }

  async detachProc(procId: string, owner?: ProxiedProcess): Promise<void> {
    if (owner && this.handlers.get(procId)?.proc !== owner) return;
    this.handlers.delete(procId);
    if (!this.isConnected()) return;
    await this.rpc({ op: "detach_proc", procId }, 3_000);
  }

  async killProc(procId: string, graceMs = 750): Promise<boolean> {
    this.handlers.delete(procId);
    if (!this.isConnected()) return false;
    const data = await this.rpc({ op: "kill", procId, graceMs }, graceMs + 5_000);
    return data.exited === true;
  }

  /**
   * Disconnects this client from `stdio-proxy-host` WITHOUT killing the host or
   * any managed child processes (used for update handoff & normal daemon detach).
   */
  detach(): void {
    this.handlers.clear();
    const socket = this.socket;
    this.socket = null;
    for (const [id, pending] of this.pending) {
      clearTimeout(pending.timer);
      this.pending.delete(id);
      pending.reject(new Error("stdio-proxy detached"));
    }
    if (socket) {
      try { socket.end(); socket.destroy(); } catch { /* ignore */ }
    }
  }

  /**
   * Stops all managed child processes AND shuts down `stdio-proxy-host` itself
   * (used during explicit stop-all / logout / revoke).
   */
  async shutdown(): Promise<{ ok: boolean; unverifiedPids: number[] }> {
    const stateBefore = readStdioProxyState(this.paths.statePath);
    const unverifiedPids: number[] = [];
    let hostPid = this.hostPid ?? stateBefore?.pid ?? null;
    let hostCreateTime = this.hostCreateTime ?? stateBefore?.processCreateTime ?? null;

    if (await this.connectIfRunning()) {
      hostPid = this.hostPid ?? hostPid;
      hostCreateTime = this.hostCreateTime ?? hostCreateTime;
      try {
        const res = await this.rpc({ op: "shutdown" }, 10_000);
        if (Array.isArray(res.unverifiedPids)) {
          for (const p of res.unverifiedPids) {
            if (typeof p === "number") unverifiedPids.push(p);
          }
        }
      } catch { /* fall through to verified PID termination */ }
      this.detach();
    }

    if (hostPid && hostCreateTime) {
      const deadline = Date.now() + 2_500;
      let exited = false;
      while (Date.now() < deadline) {
        const status = await verifyProcessTreeExited(hostPid, {
          platform: this.platform,
          expectedCreateTime: hostCreateTime,
        }).catch(() => "alive_or_unverified" as const);
        if (status === "exited") { exited = true; break; }
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
      if (!exited) {
        await endVerifiedProcessTree(hostPid, {
          platform: this.platform,
          expectedCreateTime: hostCreateTime,
        }).catch(() => {});
        const after = await verifyProcessTreeExited(hostPid, {
          platform: this.platform,
          expectedCreateTime: hostCreateTime,
        }).catch(() => "alive_or_unverified" as const);
        if (after !== "exited") unverifiedPids.push(hostPid);
      }
    }

    try { rmSync(this.paths.statePath, { force: true }); } catch { /* ignore */ }
    return { ok: unverifiedPids.length === 0, unverifiedPids };
  }
}
