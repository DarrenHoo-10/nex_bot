// Detached local STDIO-RPC proxy daemon for `agy acp`, `zcode app-server`, and
// `pi --mode rpc`. Runs outside `desktop-daemon` so CLI sessions survive
// NexBot Client hot-updates without closing their stdin/stdout pipes.
import { randomUUID, timingSafeEqual } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import path from "node:path";
import { StringDecoder } from "node:string_decoder";
import { fileURLToPath } from "node:url";
import { writeFileAtomic } from "../../atomic.ts";
import { killCliTree, spawnCli } from "../../procs.ts";
import { readProcessCreateTime } from "./ownership.ts";
import {
  BoundedLineBuffer,
  STDIO_PROXY_EXITED_RETENTION_MS,
  STDIO_PROXY_IDLE_EXIT_MS,
  STDIO_PROXY_MAX_FRAME_BYTES,
  STDIO_PROXY_PROTOCOL_VERSION,
  readStdioProxyToken,
  type StdioProxyEngine,
  type StdioProxyEvent,
  type StdioProxyProcSummary,
  type StdioProxyRequest,
  type StdioProxyResponse,
  type StdioProxyStateFile,
} from "./stdio-proxy-protocol.ts";

interface ManagedProc {
  id: string;
  engine: StdioProxyEngine;
  child: ReturnType<typeof spawnCli>;
  pid: number | null;
  processCreateTime: string | null;
  buffer: BoundedLineBuffer;
  attached: boolean;
  exited: boolean;
  exitCode: number | null;
  signal: string | null;
  stderrTail: string;
  exitAcked: boolean;
  exitedAt: number | null;
  metadata: Record<string, unknown>;
  stopping?: Promise<boolean>;
}

export interface StdioProxyHostOptions {
  endpoint: string;
  tokenPath: string;
  statePath: string;
  scopeKey: string;
  hostHash?: string;
  idleExitMs?: number;
  exitedRetentionMs?: number;
  onExit?: (code: number) => void;
}

function safeTokenEqual(presented: string, expected: string): boolean {
  const a = Buffer.from(presented, "utf8");
  const b = Buffer.from(expected, "utf8");
  return a.length === b.length && timingSafeEqual(a, b);
}

function parseLineReader(onLine: (line: string) => void, maxBytes: number): (chunk: Buffer) => void {
  const decoder = new StringDecoder("utf8");
  let partial = "";
  let bytes = 0;
  return (chunk: Buffer) => {
    let start = 0;
    while (start < chunk.length) {
      const lf = chunk.indexOf(10, start);
      const end = lf === -1 ? chunk.length : lf;
      bytes += end - start;
      if (bytes > maxBytes) {
        partial = "";
        bytes = 0;
        if (lf < 0) return;
        start = lf + 1;
        continue;
      }
      partial += decoder.write(chunk.subarray(start, end));
      if (lf < 0) break;
      const line = partial + decoder.end();
      partial = "";
      bytes = 0;
      onLine(line.endsWith("\r") ? line.slice(0, -1) : line);
      start = lf + 1;
    }
  };
}

export class StdioProxyHost {
  private readonly procs = new Map<string, ManagedProc>();
  private readonly server: net.Server;
  private controller: net.Socket | null = null;
  private idleTimer: NodeJS.Timeout | null = null;
  private gcTimer: NodeJS.Timeout | null = null;
  private shuttingDown = false;
  private selfCreateTime: string | null = null;
  private token = "";

  constructor(private readonly options: StdioProxyHostOptions) {
    this.server = net.createServer((socket) => this.handleConnection(socket));
  }

  async start(): Promise<void> {
    const token = readStdioProxyToken(this.options.tokenPath);
    if (!token) throw new Error(`Missing or invalid stdio proxy token at ${this.options.tokenPath}`);
    this.token = token;
    this.selfCreateTime = await readProcessCreateTime(process.pid).catch(() => null);

    mkdirSync(path.dirname(this.options.statePath), { recursive: true, mode: 0o700 });
    if (process.platform !== "win32" && existsSync(this.options.endpoint)) {
      try { rmSync(this.options.endpoint, { force: true }); } catch { /* ignore */ }
    }

    await new Promise<void>((resolve, reject) => {
      const onError = (err: Error) => reject(err);
      this.server.once("error", onError);
      this.server.listen(this.options.endpoint, () => {
        this.server.off("error", onError);
        resolve();
      });
    });

    if (process.platform !== "win32") {
      try { chmodSync(this.options.endpoint, 0o600); } catch { /* ignore */ }
    }

    const state: StdioProxyStateFile = {
      version: STDIO_PROXY_PROTOCOL_VERSION,
      pid: process.pid,
      processCreateTime: this.selfCreateTime,
      endpoint: this.options.endpoint,
      scopeKey: this.options.scopeKey,
      hostHash: this.options.hostHash ?? "",
      startedAt: Date.now(),
    };
    writeFileAtomic(this.options.statePath, `${JSON.stringify(state, null, 2)}\n`, { mode: 0o600 });

    const retentionMs = this.options.exitedRetentionMs ?? STDIO_PROXY_EXITED_RETENTION_MS;
    this.gcTimer = setInterval(() => {
      const now = Date.now();
      for (const [id, proc] of this.procs) {
        if (!proc.exited) continue;
        const fullyAcked = proc.exitAcked && proc.buffer.lastAckSeq >= proc.buffer.lastSeq;
        const expired = proc.exitedAt !== null && now - proc.exitedAt >= retentionMs;
        if (fullyAcked || expired) this.procs.delete(id);
      }
      this.scheduleIdleCheck();
    }, 10_000);
    this.gcTimer.unref();
    this.scheduleIdleCheck();
  }

  private scheduleIdleCheck(): void {
    if (this.shuttingDown) return;
    if (this.idleTimer) { clearTimeout(this.idleTimer); this.idleTimer = null; }
    if (this.controller !== null) return;
    const hasPendingWork = [...this.procs.values()].some((p) => !p.exited || !p.exitAcked);
    if (hasPendingWork) return;
    const delay = this.options.idleExitMs ?? STDIO_PROXY_IDLE_EXIT_MS;
    this.idleTimer = setTimeout(() => {
      if (this.controller !== null) return;
      const busy = [...this.procs.values()].some((p) => !p.exited || !p.exitAcked);
      if (!busy) void this.shutdown(0);
    }, delay);
    this.idleTimer.unref();
  }

  private send(socket: net.Socket | null, payload: StdioProxyResponse | StdioProxyEvent): void {
    if (!socket || socket.destroyed || !socket.writable) return;
    try {
      socket.write(`${JSON.stringify(payload)}\n`);
    } catch { /* ignore broken client pipe */ }
  }

  private summarize(proc: ManagedProc): StdioProxyProcSummary {
    return {
      id: proc.id,
      engine: proc.engine,
      pid: proc.pid,
      processCreateTime: proc.processCreateTime,
      exited: proc.exited,
      exitCode: proc.exitCode,
      signal: proc.signal,
      lastSeq: proc.buffer.lastSeq,
      lastAckSeq: proc.buffer.lastAckSeq,
      bufferedCount: proc.buffer.size,
      metadata: proc.metadata,
    };
  }

  private handleConnection(socket: net.Socket): void {
    if (this.shuttingDown) {
      socket.destroy();
      return;
    }
    let authed = false;
    const authTimer = setTimeout(() => {
      if (!authed) socket.destroy();
    }, 5_000);
    authTimer.unref();

    const feed = parseLineReader((line) => {
      if (!line) return;
      let req: StdioProxyRequest;
      try {
        req = JSON.parse(line) as StdioProxyRequest;
      } catch {
        socket.destroy();
        return;
      }
      if (!req || typeof req !== "object" || typeof req.id !== "number" || typeof req.op !== "string") {
        socket.destroy();
        return;
      }
      if (!authed) {
        if (
          req.op !== "hello" ||
          req.protocolVersion !== STDIO_PROXY_PROTOCOL_VERSION ||
          req.scopeKey !== this.options.scopeKey ||
          typeof req.token !== "string" ||
          !safeTokenEqual(req.token, this.token)
        ) {
          this.send(socket, { id: req.id, ok: false, error: "unauthorized", code: "unauthorized" });
          socket.end();
          return;
        }
        authed = true;
        clearTimeout(authTimer);
        // Cleanly supersede any previous controller without disturbing managed children.
        const previous = this.controller;
        this.controller = socket;
        for (const proc of this.procs.values()) proc.attached = false;
        if (previous && previous !== socket) {
          try { previous.end(); } catch { /* ignore */ }
        }
        if (this.idleTimer) { clearTimeout(this.idleTimer); this.idleTimer = null; }
        this.send(socket, {
          id: req.id,
          ok: true,
          data: {
            pid: process.pid,
            processCreateTime: this.selfCreateTime,
            protocolVersion: STDIO_PROXY_PROTOCOL_VERSION,
            scopeKey: this.options.scopeKey,
            hostHash: this.options.hostHash ?? "",
          },
        });
        return;
      }
      void this.handleRequest(socket, req);
    }, STDIO_PROXY_MAX_FRAME_BYTES);

    socket.on("data", feed);
    socket.on("error", () => {});
    socket.on("close", () => {
      clearTimeout(authTimer);
      if (this.controller === socket) {
        this.controller = null;
        for (const proc of this.procs.values()) proc.attached = false;
        this.scheduleIdleCheck();
      }
    });
  }

  private async handleRequest(socket: net.Socket, req: StdioProxyRequest): Promise<void> {
    if (this.controller !== socket) {
      this.send(socket, { id: req.id, ok: false, error: "superseded", code: "superseded" });
      return;
    }
    try {
      switch (req.op) {
        case "ping": {
          this.send(socket, { id: req.id, ok: true, data: { pid: process.pid } });
          return;
        }
        case "list": {
          const items: StdioProxyProcSummary[] = [];
          for (const proc of this.procs.values()) {
            if (req.engine && proc.engine !== req.engine) continue;
            items.push(this.summarize(proc));
          }
          this.send(socket, { id: req.id, ok: true, data: { procs: items } });
          return;
        }
        case "spawn": {
          const { engine, command, args, cwd, env, metadata } = req.params;
          // A resume can race discovery or a controller handoff. Check the
          // native session at the last synchronous boundary before spawning.
          const session = metadata?.sessionId;
          if (engine === "agy" && typeof session === "string" && session &&
              [...this.procs.values()].some((p) => p.engine === engine && !p.exited && p.metadata.sessionId === session)) {
            this.send(socket, { id: req.id, ok: false, error: "session_busy", code: "busy" });
            return;
          }
          const cleanEnv: NodeJS.ProcessEnv = {};
          for (const [k, v] of Object.entries(env)) {
            if (typeof v === "string") cleanEnv[k] = v;
          }
          const child = spawnCli(command, args, {
            cwd,
            env: cleanEnv,
            stdio: ["pipe", "pipe", "pipe"],
          });
          const id = typeof req.procId === "string" && req.procId.length > 0 && !this.procs.has(req.procId)
            ? req.procId
            : randomUUID();
          const proc: ManagedProc = {
            id,
            engine,
            child,
            pid: typeof child.pid === "number" ? child.pid : null,
            processCreateTime: null,
            buffer: new BoundedLineBuffer(engine),
            attached: true,
            exited: false,
            exitCode: null,
            signal: null,
            stderrTail: "",
            exitAcked: false,
            exitedAt: null,
            metadata: metadata ? { ...metadata } : {},
          };
          this.procs.set(id, proc);

          if (proc.pid) {
            void readProcessCreateTime(proc.pid)
              .then((t) => { if (t) proc.processCreateTime = t; })
              .catch(() => {});
          }

          const stderrDecoder = new StringDecoder("utf8");
          child.stderr.on("data", (chunk: Buffer) => {
            proc.stderrTail = (proc.stderrTail + stderrDecoder.write(chunk)).slice(-2048);
          });
          child.stderr.on("error", () => {});
          const childFeed = parseLineReader((line) => {
            const entry = proc.buffer.push(line);
            if (proc.attached && this.controller) {
              this.send(this.controller, { event: "line", procId: id, seq: entry.seq, line: entry.line });
            }
          }, STDIO_PROXY_MAX_FRAME_BYTES);
          child.stdout.on("data", childFeed);
          child.stdout.on("error", () => {});

          const markExited = (code: number | null, signal: NodeJS.Signals | null) => {
            if (proc.exited) return;
            proc.exited = true;
            proc.exitCode = code;
            proc.signal = signal;
            proc.stderrTail = (proc.stderrTail + stderrDecoder.end()).trim().slice(-1024);
            proc.exitedAt = Date.now();
            if (proc.attached && this.controller) {
              this.send(this.controller, {
                event: "exit",
                procId: id,
                code: proc.exitCode,
                signal: proc.signal,
                lastSeq: proc.buffer.lastSeq,
                ...(proc.stderrTail ? { stderr: proc.stderrTail } : {}),
              });
            }
            this.scheduleIdleCheck();
          };
          child.once("error", () => markExited(-1, null));
          child.once("close", (code, signal) => markExited(code, signal));

          this.send(socket, {
            id: req.id,
            ok: true,
            data: { proc: this.summarize(proc) },
          });
          return;
        }
        case "attach": {
          const proc = this.procs.get(req.procId);
          if (!proc) {
            this.send(socket, { id: req.id, ok: false, error: "not_found", code: "not_found" });
            return;
          }
          const afterSeq = typeof req.afterSeq === "number" ? req.afterSeq : proc.buffer.lastAckSeq;
          const replay = proc.buffer.since(afterSeq);
          proc.attached = true;
          this.send(socket, {
            id: req.id,
            ok: true,
            data: { proc: this.summarize(proc), replayCount: replay.length },
          });
          for (const entry of replay) {
            this.send(socket, { event: "line", procId: proc.id, seq: entry.seq, line: entry.line });
          }
          if (proc.exited) {
            this.send(socket, {
              event: "exit",
              procId: proc.id,
              code: proc.exitCode,
              signal: proc.signal,
              lastSeq: proc.buffer.lastSeq,
              ...(proc.stderrTail ? { stderr: proc.stderrTail } : {}),
            });
          }
          return;
        }
        case "detach_proc": {
          const proc = this.procs.get(req.procId);
          if (proc) proc.attached = false;
          this.send(socket, { id: req.id, ok: true, data: {} });
          return;
        }
        case "write": {
          const proc = this.procs.get(req.procId);
          if (!proc || proc.exited || proc.child.stdin.destroyed) {
            this.send(socket, { id: req.id, ok: false, error: "process_closed", code: "process_closed" });
            return;
          }
          await new Promise<void>((resolve, reject) => {
            proc.child.stdin.write(`${req.line}\n`, (err) => {
              if (err) reject(err);
              else resolve();
            });
          });
          this.send(socket, { id: req.id, ok: true, data: {} });
          return;
        }
        case "ack": {
          const proc = this.procs.get(req.procId);
          if (proc) {
            proc.buffer.ack(req.seq);
            if (req.exitAck && proc.exited) proc.exitAcked = true;
            if (proc.exited && proc.exitAcked && proc.buffer.lastAckSeq >= proc.buffer.lastSeq) {
              this.procs.delete(proc.id);
              this.scheduleIdleCheck();
            }
          }
          this.send(socket, { id: req.id, ok: true, data: {} });
          return;
        }
        case "update_meta": {
          const proc = this.procs.get(req.procId);
          if (!proc) {
            this.send(socket, { id: req.id, ok: false, error: "not_found", code: "not_found" });
            return;
          }
          proc.metadata = { ...req.metadata };
          this.send(socket, { id: req.id, ok: true, data: {} });
          return;
        }
        case "kill": {
          const proc = this.procs.get(req.procId);
          if (!proc) {
            this.send(socket, { id: req.id, ok: true, data: { exited: true } });
            return;
          }
          const exited = await this.killProc(proc, req.graceMs ?? 750);
          proc.exitAcked = true;
          if (exited) this.procs.delete(proc.id);
          this.scheduleIdleCheck();
          this.send(socket, { id: req.id, ok: true, data: { exited } });
          return;
        }
        case "shutdown": {
          const unverifiedPids = await this.killAllProcs();
          this.send(socket, { id: req.id, ok: true, data: { unverifiedPids } });
          setTimeout(() => void this.shutdown(0), 25).unref();
          return;
        }
        default: {
          this.send(socket, { id: (req as { id: number }).id, ok: false, error: "unsupported_op" });
        }
      }
    } catch (error) {
      this.send(socket, {
        id: req.id,
        ok: false,
        error: error instanceof Error ? error.message : String(error),
      });
    }
  }

  private killProc(proc: ManagedProc, graceMs: number): Promise<boolean> {
    if (proc.exited) return Promise.resolve(true);
    proc.stopping ??= (async () => {
      try { proc.child.stdin.end(); } catch { /* ignore */ }
      let timer: NodeJS.Timeout | undefined;
      await Promise.race([
        new Promise<void>((resolve) => {
          if (proc.exited) { resolve(); return; }
          proc.child.once("close", () => resolve());
        }),
        new Promise<void>((resolve) => {
          timer = setTimeout(resolve, graceMs);
          timer.unref();
        }),
      ]);
      clearTimeout(timer);
      if (proc.exited) return true;
      return await killCliTree(proc.child, 1500);
    })();
    return proc.stopping;
  }

  private async killAllProcs(): Promise<number[]> {
    const unverified: number[] = [];
    const list = [...this.procs.values()];
    await Promise.allSettled(
      list.map(async (proc) => {
        const exited = await this.killProc(proc, 500);
        if (!exited && proc.pid) unverified.push(proc.pid);
        proc.exitAcked = true;
      }),
    );
    this.procs.clear();
    return unverified;
  }

  async shutdown(code = 0): Promise<void> {
    if (this.shuttingDown) return;
    this.shuttingDown = true;
    if (this.idleTimer) { clearTimeout(this.idleTimer); this.idleTimer = null; }
    if (this.gcTimer) { clearInterval(this.gcTimer); this.gcTimer = null; }
    await this.killAllProcs().catch(() => {});
    if (this.controller) {
      try { this.controller.end(); } catch { /* ignore */ }
      this.controller = null;
    }
    await new Promise<void>((resolve) => this.server.close(() => resolve()));
    try { rmSync(this.options.statePath, { force: true }); } catch { /* ignore */ }
    if (process.platform !== "win32") {
      try { rmSync(this.options.endpoint, { force: true }); } catch { /* ignore */ }
    }
    this.options.onExit?.(code);
  }
}

function parseCliFlag(argv: string[], flag: string): string {
  const idx = argv.indexOf(flag);
  if (idx >= 0 && idx + 1 < argv.length) return argv[idx + 1] ?? "";
  const prefix = `${flag}=`;
  const hit = argv.find((a) => a.startsWith(prefix));
  return hit ? hit.slice(prefix.length) : "";
}

async function main(): Promise<void> {
  const argv = process.argv.slice(2);
  const endpoint = parseCliFlag(argv, "--endpoint");
  const tokenPath = parseCliFlag(argv, "--token-path");
  const statePath = parseCliFlag(argv, "--state-path");
  const scopeKey = parseCliFlag(argv, "--scope-key");
  const hostHash = parseCliFlag(argv, "--host-hash");
  if (!endpoint || !tokenPath || !statePath || !scopeKey) {
    process.stderr.write("Usage: stdio-proxy-host --endpoint <ep> --token-path <f> --state-path <f> --scope-key <k>\n");
    process.exit(2);
  }
  // Survive controlling-terminal / parent close signals; only explicit `shutdown` stops the proxy.
  try { process.on("SIGHUP", () => {}); } catch { /* Windows */ }
  try { process.on("SIGINT", () => {}); } catch { /* ignore */ }

  const host = new StdioProxyHost({
    endpoint,
    tokenPath,
    statePath,
    scopeKey,
    hostHash,
    onExit: (code) => process.exit(code),
  });
  await host.start();
}

const isEntrypoint = (() => {
  try {
    const normalize = (p: string): string => {
      let resolved = path.resolve(p);
      try { resolved = realpathSync(resolved); } catch { /* ignore */ }
      return process.platform === "win32" || process.platform === "darwin" ? resolved.toLowerCase() : resolved;
    };
    const selfPath = normalize(fileURLToPath(import.meta.url));
    const entryPath = process.argv[1] ? normalize(process.argv[1]) : "";
    return Boolean(entryPath) && selfPath === entryPath;
  } catch {
    return false;
  }
})();

if (isEntrypoint) {
  main().catch((err) => {
    try {
      const statePath = parseCliFlag(process.argv.slice(2), "--state-path");
      if (statePath) {
        writeFileSync(`${statePath}.err`, `${err instanceof Error ? err.stack || err.message : String(err)}\n`, { mode: 0o600 });
      }
    } catch { /* ignore */ }
    process.exit(1);
  });
}
