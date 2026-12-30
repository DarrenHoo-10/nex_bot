// Wire protocol, bounded event ring buffer, and per-scope endpoint layout
// for the detached local STDIO-RPC proxy host (`stdio-proxy-host`).
//
// `agy acp`, `zcode app-server`, and `pi --mode rpc` all speak line-delimited
// JSON over stdin/stdout. Hosting them inside a detached per-scope proxy lets
// NexBot Client hot-update (`desktop-daemon` swap + Electron restart) without
// interrupting running turns or dropping buffered events during the handoff gap.
import { createHash, randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

export type StdioProxyEngine = "agy" | "zcode" | "pi";

export const STDIO_PROXY_PROTOCOL_VERSION = 1;
export const STDIO_PROXY_MAX_FRAME_BYTES = 16 * 1024 * 1024;
export const STDIO_PROXY_MAX_BUFFER_LINES = 4096;
export const STDIO_PROXY_MAX_BUFFER_BYTES = 16 * 1024 * 1024;
export const STDIO_PROXY_IDLE_EXIT_MS = 60_000;
export const STDIO_PROXY_EXITED_RETENTION_MS = 5 * 60_000;

export interface StdioProxyPaths {
  stateDir: string;
  endpointHash: string;
  endpoint: string;
  tokenPath: string;
  statePath: string;
}

export interface StdioProxyStateFile {
  version: number;
  pid: number;
  processCreateTime: string | null;
  endpoint: string;
  scopeKey: string;
  hostHash: string;
  startedAt: number;
}

export interface StdioProxyProcSummary {
  id: string;
  engine: StdioProxyEngine;
  pid: number | null;
  processCreateTime: string | null;
  exited: boolean;
  exitCode: number | null;
  signal: string | null;
  lastSeq: number;
  lastAckSeq: number;
  bufferedCount: number;
  metadata: Record<string, unknown>;
}

export interface StdioProxySpawnParams {
  engine: StdioProxyEngine;
  command: string;
  args: string[];
  cwd: string;
  env: Record<string, string | undefined>;
  metadata?: Record<string, unknown>;
}

export type StdioProxyRequest =
  | { id: number; op: "hello"; token: string; protocolVersion: number; scopeKey: string }
  | { id: number; op: "ping" }
  | { id: number; op: "list"; engine?: StdioProxyEngine }
  | { id: number; op: "spawn"; procId?: string; params: StdioProxySpawnParams }
  | { id: number; op: "attach"; procId: string; afterSeq?: number }
  | { id: number; op: "detach_proc"; procId: string }
  | { id: number; op: "write"; procId: string; line: string }
  | { id: number; op: "ack"; procId: string; seq: number; exitAck?: boolean }
  | { id: number; op: "update_meta"; procId: string; metadata: Record<string, unknown> }
  | { id: number; op: "kill"; procId: string; graceMs?: number }
  | { id: number; op: "shutdown" };

export type StdioProxyResponse =
  | { id: number; ok: true; data: Record<string, unknown> }
  | { id: number; ok: false; error: string; code?: string };

export type StdioProxyEvent =
  | { event: "line"; procId: string; seq: number; line: string }
  | { event: "exit"; procId: string; code: number | null; signal: string | null; lastSeq: number; stderr?: string };

export function resolveStdioProxyPaths(
  dir: string,
  scopeKey: string,
  platform: NodeJS.Platform = process.platform,
): StdioProxyPaths {
  const api = platform === "win32" ? path.win32 : path.posix;
  const resolvedDir = api.resolve(dir || ".");
  const normalizedDir = platform === "win32" ? resolvedDir.toLowerCase() : resolvedDir;
  const endpointHash = createHash("sha256")
    .update(`nexbot-stdio-proxy-v1\0${normalizedDir}\0${scopeKey}`)
    .digest("hex")
    .slice(0, 24);
  const stateDir = api.join(resolvedDir, "stdio-proxy");
  const tokenPath = api.join(stateDir, `${endpointHash}.token`);
  const statePath = api.join(stateDir, `${endpointHash}.json`);
  let endpoint: string;
  if (platform === "win32") {
    endpoint = `\\\\.\\pipe\\nexbot-acp-${endpointHash}`;
  } else {
    const localSock = api.join(stateDir, `${endpointHash}.sock`);
    // macOS sun_path limit is 104 bytes; fall back to tmpdir when nested deep.
    endpoint = Buffer.byteLength(localSock) <= 96
      ? localSock
      : api.join(os.tmpdir(), `nexbot-acp-${endpointHash}.sock`);
  }
  return { stateDir, endpointHash, endpoint, tokenPath, statePath };
}

export function ensureStdioProxyToken(paths: StdioProxyPaths): string {
  mkdirSync(paths.stateDir, { recursive: true, mode: 0o700 });
  if (existsSync(paths.tokenPath)) {
    const existing = readFileSync(paths.tokenPath, "utf8").trim();
    if (/^[0-9a-f]{64}$/i.test(existing)) return existing;
  }
  const token = randomBytes(32).toString("hex");
  writeFileSync(paths.tokenPath, `${token}\n`, { mode: 0o600 });
  try { chmodSync(paths.tokenPath, 0o600); } catch { /* Windows ignores POSIX mode */ }
  return token;
}

export function readStdioProxyToken(tokenPath: string): string | null {
  try {
    const raw = readFileSync(tokenPath, "utf8").trim();
    return /^[0-9a-f]{64}$/i.test(raw) ? raw : null;
  } catch {
    return null;
  }
}

export function readStdioProxyState(statePath: string): StdioProxyStateFile | null {
  try {
    const parsed = JSON.parse(readFileSync(statePath, "utf8")) as Partial<StdioProxyStateFile>;
    if (
      parsed.version !== STDIO_PROXY_PROTOCOL_VERSION ||
      typeof parsed.pid !== "number" ||
      !Number.isInteger(parsed.pid) ||
      parsed.pid <= 1 ||
      typeof parsed.endpoint !== "string" ||
      !parsed.endpoint ||
      typeof parsed.scopeKey !== "string" ||
      !parsed.scopeKey
    ) {
      return null;
    }
    return {
      version: parsed.version,
      pid: parsed.pid,
      processCreateTime: typeof parsed.processCreateTime === "string" ? parsed.processCreateTime : null,
      endpoint: parsed.endpoint,
      scopeKey: parsed.scopeKey,
      hostHash: typeof parsed.hostHash === "string" ? parsed.hostHash : "",
      startedAt: typeof parsed.startedAt === "number" ? parsed.startedAt : 0,
    };
  } catch {
    return null;
  }
}

/**
 * Classifies whether a child stdout NDJSON line is protocol-critical (RPC responses,
 * inbound permission/elicitation requests, turn completion notifications) so buffer
 * eviction under heavy streaming preferentially drops routine intermediate chunks.
 */
export function isCriticalStdioLine(engine: StdioProxyEngine, line: string): boolean {
  if (!line.startsWith("{")) return false;
  let parsed: Record<string, unknown>;
  try {
    const value: unknown = JSON.parse(line);
    if (!value || typeof value !== "object" || Array.isArray(value)) return false;
    parsed = value as Record<string, unknown>;
  } catch {
    return false;
  }
  if (engine === "pi") {
    const type = parsed.type;
    return (
      type === "response" ||
      type === "extension_ui_request" ||
      type === "agent_end" ||
      type === "agent_settled" ||
      type === "compaction_end" ||
      type === "auto_retry_end" ||
      type === "message_end" ||
      type === "turn_end" ||
      type === "auto_compaction_end"
    );
  }
  const hasMethod = typeof parsed.method === "string";
  const hasId = typeof parsed.id === "number" || typeof parsed.id === "string";
  // JSON-RPC / NDJSON response (no method, has id) OR inbound server->client request (method + id).
  if ((!hasMethod && hasId) || (hasMethod && hasId)) return true;
  if (engine === "zcode" && hasMethod) {
    const method = parsed.method as string;
    if (method === "session/event" && parsed.params && typeof parsed.params === "object" && !Array.isArray(parsed.params)) {
      const eventType = (parsed.params as Record<string, unknown>).type;
      return (
        eventType === "turn.completed" ||
        eventType === "turn.failed" ||
        eventType === "session.titleUpdated"
      );
    }
    return (
      method === "turn/completed" ||
      method === "turn/failed" ||
      method === "turn/cancelled" ||
      method === "session/updated" ||
      method === "session/status"
    );
  }
  return false;
}

export interface BufferedStdioLine {
  seq: number;
  line: string;
  bytes: number;
  critical: boolean;
}

/**
 * Monotonic, bounded NDJSON line ring buffer preserving protocol-critical frames
 * (responses, inbound requests, turn ends) when streaming bursts exceed capacity.
 */
export class BoundedLineBuffer {
  private entries: BufferedStdioLine[] = [];
  private totalBytes = 0;
  private seq = 0;
  private ackSeq = 0;

  constructor(
    private readonly engine: StdioProxyEngine,
    private readonly maxLines = STDIO_PROXY_MAX_BUFFER_LINES,
    private readonly maxBytes = STDIO_PROXY_MAX_BUFFER_BYTES,
  ) {}

  get lastSeq(): number { return this.seq; }
  get lastAckSeq(): number { return this.ackSeq; }
  get size(): number { return this.entries.length; }
  get bytes(): number { return this.totalBytes; }

  push(line: string): BufferedStdioLine {
    const entry: BufferedStdioLine = {
      seq: ++this.seq,
      line,
      bytes: Buffer.byteLength(line, "utf8"),
      critical: isCriticalStdioLine(this.engine, line),
    };
    this.entries.push(entry);
    this.totalBytes += entry.bytes;
    this.trim();
    return entry;
  }

  since(afterSeq: number): BufferedStdioLine[] {
    if (this.entries.length === 0) return [];
    const out: BufferedStdioLine[] = [];
    for (const entry of this.entries) {
      if (entry.seq > afterSeq) out.push(entry);
    }
    return out;
  }

  ack(seq: number): void {
    if (seq > this.ackSeq) this.ackSeq = seq;
    if (this.entries.length === 0) return;
    let drop = 0;
    while (drop < this.entries.length && this.entries[drop]!.seq <= this.ackSeq) {
      this.totalBytes -= this.entries[drop]!.bytes;
      drop += 1;
    }
    if (drop > 0) this.entries.splice(0, drop);
  }

  private trim(): void {
    while (this.entries.length > this.maxLines || this.totalBytes > this.maxBytes) {
      const idx = this.entries.findIndex((e) => !e.critical);
      const removeAt = idx >= 0 ? idx : 0;
      const [removed] = this.entries.splice(removeAt, 1);
      if (!removed) break;
      this.totalBytes -= removed.bytes;
    }
  }
}
