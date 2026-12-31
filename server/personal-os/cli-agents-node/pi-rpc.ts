import { StringDecoder } from "node:string_decoder";
import type { CliErrorCode } from "../../../shared/cli-agents.ts";
import { killCliTree, spawnCli } from "../../procs.ts";
import type { ProxiedProcess, StdioProxyClient } from "./stdio-proxy.ts";
import type { StdioProxyProcSummary } from "./stdio-proxy-protocol.ts";

export class PiError extends Error {
  constructor(readonly code: CliErrorCode, message: string) { super(message); }
}

const MAX_STDERR_TAIL = 2048;

function formatPiExit(code: number | null, signal: string | null, stderr?: string): string {
  const base = `Pi RPC 已退出 (${code ?? signal ?? "signal"})`;
  const detail = (stderr ?? "")
    .trim()
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(Boolean)
    .slice(-3)
    .join(" | ")
    .slice(0, 300);
  return detail ? `${base}: ${detail}` : base;
}

export type PiObject = Record<string, unknown>;
export const object = (value: unknown): PiObject =>
  value && typeof value === "object" && !Array.isArray(value) ? value as PiObject : {};
export const string = (value: unknown): string => typeof value === "string" ? value : "";
export const list = (value: unknown): PiObject[] => Array.isArray(value) ? value.map(object) : [];

// Pi only frames on LF. Unicode line and paragraph separators are valid JSON data.
export class PiLines {
  private decoder = new StringDecoder("utf8");
  private partial = "";
  private bytes = 0;

  constructor(private readonly receive: (line: string) => void, private readonly limit = 16 * 1024 * 1024) {}

  push(buffer: Buffer) {
    let start = 0;
    while (start < buffer.length) {
      const lf = buffer.indexOf(10, start);
      const end = lf === -1 ? buffer.length : lf;
      this.bytes += end - start;
      if (this.bytes > this.limit) throw new Error("Pi RPC 响应过大");
      this.partial += this.decoder.write(buffer.subarray(start, end));
      if (lf < 0) break;
      const line = this.partial + this.decoder.end();
      this.partial = "";
      this.bytes = 0;
      this.receive(line.endsWith("\r") ? line.slice(0, -1) : line);
      start = lf + 1;
    }
  }
}

interface Pending {
  resolve(data: PiObject): void;
  reject(error: Error): void;
  timer: NodeJS.Timeout;
}

const PROXIED_TOKEN = Symbol("pi-rpc-proxied");

export class PiRpcClient {
  private readonly child?: ReturnType<typeof spawnCli>;
  private proxied?: ProxiedProcess;
  private readonly proxyClient?: StdioProxyClient;
  private readonly pendingAttach?: StdioProxyProcSummary;
  private readonly pending = new Map<string, Pending>();
  private sequence = 0;
  private stopped = false;
  private detached = false;
  private closing?: Promise<void>;
  private readonly exit: Promise<void>;

  constructor(
    executable: string | typeof PROXIED_TOKEN,
    args: string[],
    cwd: string,
    env: NodeJS.ProcessEnv,
    private readonly event: (value: PiObject) => void,
    private readonly lost: (error: Error) => void,
    proxiedOpts?: {
      proxy: StdioProxyClient;
      summary?: StdioProxyProcSummary;
      sequence?: number;
    },
  ) {
    if (executable === PROXIED_TOKEN && proxiedOpts) {
      this.proxyClient = proxiedOpts.proxy;
      this.pendingAttach = proxiedOpts.summary;
      this.sequence = proxiedOpts.sequence ?? 0;
      this.exit = Promise.resolve();
      return;
    }
    const child = this.child = spawnCli(executable as string, args, { stdio: "pipe", env, cwd });
    this.exit = new Promise(resolve => child.once("close", () => resolve()));
    const lines = new PiLines(line => this.receive(line));
    let stderrTail = "";
    const stderrDecoder = new StringDecoder("utf8");
    child.stderr.on("data", (chunk: Buffer) => {
      stderrTail = (stderrTail + stderrDecoder.write(chunk)).slice(-MAX_STDERR_TAIL);
    });
    child.stderr.on("error", () => {});
    child.stdout.on("data", (chunk: Buffer) => {
      try { lines.push(chunk); } catch (e) { this.fail(e as Error); void this.close(); }
    });
    child.once("error", e => this.fail(new PiError("stopped", e.message || "Pi 启动失败")));
    child.once("close", (code, signal) => this.fail(new PiError("stopped", formatPiExit(code, signal, stderrTail + stderrDecoder.end()))));
    child.stdin.on("error", e => this.fail(e));
    child.stdout.on("error", e => this.fail(e));
  }

  static async spawnProxied(
    proxy: StdioProxyClient,
    params: {
      executable: string;
      args: string[];
      cwd: string;
      env: NodeJS.ProcessEnv;
      metadata?: Record<string, unknown>;
    },
    event: (value: PiObject) => void,
    lost: (error: Error) => void,
  ): Promise<PiRpcClient> {
    const client = new PiRpcClient(PROXIED_TOKEN, [], params.cwd, params.env, event, lost, { proxy });
    const proc = await proxy.spawn(
      {
        engine: "pi",
        command: params.executable,
        args: params.args,
        cwd: params.cwd,
        env: params.env,
        metadata: params.metadata,
      },
      client.proxiedCallbacks(),
    );
    client.proxied = proc;
    return client;
  }

  static createAttached(
    proxy: StdioProxyClient,
    summary: StdioProxyProcSummary,
    opts: { sequence?: number },
    event: (value: PiObject) => void,
    lost: (error: Error) => void,
  ): PiRpcClient {
    return new PiRpcClient(PROXIED_TOKEN, [], "", {}, event, lost, {
      proxy,
      summary,
      sequence: opts.sequence ?? 0,
    });
  }

  async startAttach(afterSeq?: number): Promise<void> {
    if (!this.proxyClient || !this.pendingAttach || this.proxied) return;
    try {
      const proc = await this.proxyClient.attach(
        this.pendingAttach,
        this.proxiedCallbacks(),
        afterSeq,
      );
      this.proxied = proc;
    } catch (error) {
      this.proxied = undefined;
      throw error;
    }
  }

  private proxiedCallbacks() {
    return {
      onBound: (proc: ProxiedProcess) => {
        this.proxied = proc;
      },
      onLine: (line: string, seq: number) => {
        try {
          this.receive(line);
        } finally {
          this.proxied?.ack(seq);
        }
      },
      onExit: (code: number | null, signal: string | null, stderr?: string) => {
        if (this.proxied) this.proxied.ack(this.proxied.lastSeq, true);
        if (!this.detached) this.fail(new PiError("stopped", formatPiExit(code, signal, stderr)));
      },
      onTransportClosed: () => {
        if (!this.detached) this.fail(new PiError("stopped", "Pi RPC 代理连接已断开"));
      },
    };
  }

  get pid(): number | undefined {
    if (this.proxied) return this.proxied.pid ?? undefined;
    if (this.pendingAttach) return this.pendingAttach.pid ?? undefined;
    return this.child?.pid;
  }

  get isProxied(): boolean {
    return this.proxyClient !== undefined;
  }

  get procId(): string | undefined {
    return this.proxied?.id ?? this.pendingAttach?.id;
  }

  get currentSequence(): number {
    return this.sequence;
  }

  async updateMetadata(metadata: Record<string, unknown>): Promise<void> {
    if (!this.proxied || this.stopped || this.detached) return;
    await this.proxied.updateMetadata(metadata).catch(() => {});
  }

  private receive(line: string) {
    if (this.stopped || this.detached || !line) return;
    let data: PiObject;
    try { data = object(JSON.parse(line)); } catch { return; } // extension diagnostics
    if (data.type !== "response") { this.event(data); return; }
    const id = string(data.id), pending = this.pending.get(id);
    if (!pending) return;
    this.pending.delete(id);
    clearTimeout(pending.timer);
    if (data.success === true) pending.resolve(object(data.data));
    else pending.reject(new PiError("invalid", string(data.error) || "Pi RPC 请求失败"));
  }

  private fail(error: Error) {
    if (this.stopped) return;
    this.stopped = true;
    for (const request of this.pending.values()) {
      clearTimeout(request.timer);
      request.reject(error);
    }
    this.pending.clear();
    if (!this.detached) this.lost(error);
  }

  request(type: string, fields: PiObject = {}, timeout = 15_000): Promise<PiObject> {
    if (this.stopped) return Promise.reject(new Error("Pi RPC 已关闭"));
    const id = `req-${++this.sequence}`;
    const payload = JSON.stringify({ ...fields, type, id });
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`Pi ${type} 超时`));
      }, timeout);
      timer.unref();
      this.pending.set(id, { resolve, reject, timer });
      if (this.proxied) {
        void this.proxied.writeLine(payload).catch((e) => {
          const p = this.pending.get(id);
          if (p) {
            this.pending.delete(id);
            clearTimeout(p.timer);
            p.reject(e instanceof Error ? e : new Error(String(e)));
          }
          if (!this.detached) this.fail(e instanceof Error ? e : new Error(String(e)));
        });
      } else if (this.child) {
        try { this.child.stdin.write(payload + "\n"); }
        catch (e) { this.fail(e as Error); }
      } else {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(new Error("Pi RPC 未连接"));
      }
    });
  }

  respond(id: string, response: PiObject) {
    if (this.stopped) return;
    const payload = JSON.stringify({ type: "extension_ui_response", id, ...response });
    if (this.proxied) {
      void this.proxied.writeLine(payload).catch((e) => {
        if (!this.detached) this.fail(e instanceof Error ? e : new Error(String(e)));
      });
    } else if (this.child) {
      try { this.child.stdin.write(payload + "\n"); }
      catch (e) { this.fail(e as Error); }
    }
  }

  /** Detaches from the proxy without killing the underlying Pi process (used for update handoff). */
  async detach(): Promise<void> {
    if (this.detached) return;
    this.detached = true;
    this.stopped = true;
    for (const request of this.pending.values()) {
      clearTimeout(request.timer);
      request.reject(new Error("Pi RPC 已交接"));
    }
    this.pending.clear();
    if (this.proxied) {
      await this.proxied.detach().catch(() => {});
    }
  }

  close(): Promise<void> {
    return this.closing ??= (async () => {
      if (this.proxied) {
        this.fail(new Error("Pi RPC 已关闭"));
        await this.proxied.kill(750).catch(() => {});
        return;
      }
      if (!this.child) {
        this.fail(new Error("Pi RPC 已关闭"));
        return;
      }
      this.child.stdin.end();
      let timer: NodeJS.Timeout | undefined;
      await Promise.race([this.exit, new Promise(resolve => { timer = setTimeout(resolve, 750); })]);
      clearTimeout(timer);
      if (this.child.exitCode === null && this.child.signalCode === null) await killCliTree(this.child);
      this.fail(new Error("Pi RPC 已关闭"));
    })();
  }
}
