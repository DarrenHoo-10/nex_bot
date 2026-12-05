// Built-in zero-config loopback SSE stream observer for NexBot executor.
//
// Silently observes streaming LLM API responses from NexBot-launched Claude Code
// and Codex terminals (plus direct ACP/app-server chunk callbacks from Antigravity
// and ZCode) to measure true streaming decode TPS (`output_tokens / decode_sec`)
// and TTFT without modifying requests/responses or storing any message content.
//
// Finalized numeric timing samples are appended to `~/.nexbot/stream-metrics/<harness>.jsonl`
// so `tokendance-collector` uploads them as orthogonal `model_timing_recorded` events
// (never double-counting tokens, requests, or costs).
import { randomBytes, randomUUID } from "node:crypto";
import { readFileSync, statSync } from "node:fs";
import { appendFile, mkdir, rename, rm, stat, writeFile } from "node:fs/promises";
import http, { type IncomingMessage, type ServerResponse } from "node:http";
import https from "node:https";
import type { AddressInfo } from "node:net";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import zlib from "node:zlib";
import type { CliEngine, CliSessionRef, CliSessionTelemetry } from "../../../shared/cli-agents.ts";
import { LIVE_TPS_WINDOW_MS, LiveOutputRate } from "../../../shared/live-output-rate.ts";
import { agyProxyEnvironment } from "./agy-native.ts";

const MIN_OUTPUT_TOKENS = 16;
const MIN_DECODE_MS = 300;
const MAX_DURATION_MS = 3_600_000;
const MIN_TPS = 0.5;
const MAX_TPS = 600;
const LIVE_THROTTLE_MS = 400;
const EXTERNAL_STALL_MS = 3_000;
const MAX_SESSION_SAMPLES = 200;
/** A per-harness metrics file is rotated to `<file>.1` past this size (one old generation kept). */
export const METRICS_ROTATE_BYTES = 10 * 1024 * 1024;
/** Session buckets untouched this long are dropped from memory. */
const BUCKET_TTL_MS = 24 * 3_600_000;

/** Moves `file` to `file.1` once it is larger than `maxBytes`. Never throws. */
export async function rotateMetricsFile(file: string, maxBytes = METRICS_ROTATE_BYTES): Promise<boolean> {
  try {
    if ((await stat(file)).size <= maxBytes) return false;
    await rename(file, `${file}.1`);
    return true;
  } catch {
    return false;
  }
}

const DEFAULT_ANTHROPIC_UPSTREAM = "https://api.anthropic.com";
const DEFAULT_OPENAI_UPSTREAM = "https://api.openai.com/v1";

const HOP_BY_HOP_HEADERS = new Set([
  "connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authorization",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
]);

interface SessionRoute {
  ref: CliSessionRef;
  engine: CliEngine;
  nativeId: string;
  anthropicUpstream: string;
  openaiUpstream: string;
}

interface SessionMetricsBucket {
  samples: number[];
  liveTps?: number;
  ttftMs?: number;
  activeStream?: symbol;
  expiry?: NodeJS.Timeout;
  lastPushAt: number;
  touchedAt: number;
}

interface ExternalStreamState {
  streamId: symbol;
  rate: LiveOutputRate;
  ref: CliSessionRef;
  engine: "agy" | "zcode";
  nativeId: string;
  model?: string;
  turnStartedAt?: number;
  firstChunkAt: number;
  lastChunkAt: number;
  baselineTokens: number;
  totalTokens: number;
  chunks: number;
  ttftMs?: number;
}

export interface StreamObserverOptions {
  platform?: NodeJS.Platform;
  env?: NodeJS.ProcessEnv;
  homedir?: string;
  metricsDir?: string;
  /** Directory for per-session Claude `--settings` override files. Default: `<metricsDir>/.claude-settings`. */
  settingsDir?: string;
  disabled?: boolean;
  onTelemetry?: (ref: CliSessionRef, telemetry: CliSessionTelemetry) => void;
  log?: (level: "debug" | "warn", message: string) => void;
}

export interface StreamObserverLaunch {
  env: Record<string, string>;
  argv: string[];
}

function estimateChunkTokens(text: string): number {
  if (!text) return 0;
  let cjk = 0;
  let other = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (
      (code >= 0x4e00 && code <= 0x9fff) ||
      (code >= 0x3400 && code <= 0x4dbf) ||
      (code >= 0x3040 && code <= 0x30ff) ||
      (code >= 0xac00 && code <= 0xd7af)
    ) {
      cjk++;
    } else {
      other++;
    }
  }
  return cjk * 0.68 + other * 0.27;
}

function round1(value: number): number {
  return Math.round(value * 10) / 10;
}

function sortedQuantile(sorted: readonly number[], q: number): number | undefined {
  if (!sorted.length) return undefined;
  if (sorted.length === 1) return sorted[0];
  const pos = Math.max(0, Math.min(1, q)) * (sorted.length - 1);
  const lo = Math.floor(pos);
  const hi = Math.ceil(pos);
  if (lo === hi) return sorted[lo];
  const frac = pos - lo;
  return sorted[lo] + frac * (sorted[hi] - sorted[lo]);
}

function computeStats(samples: readonly number[]): { median?: number; mean?: number; p99?: number } {
  if (!samples.length) return {};
  const sorted = [...samples].sort((a, b) => a - b);
  const sum = sorted.reduce((acc, v) => acc + v, 0);
  const mean = round1(sum / sorted.length);
  const median = sortedQuantile(sorted, 0.5);
  const p99 = sortedQuantile(sorted, 0.99);
  return {
    mean,
    median: median !== undefined ? round1(median) : undefined,
    p99: p99 !== undefined ? round1(p99) : undefined,
  };
}

function harnessFileFor(engine: CliEngine): string | null {
  switch (engine) {
    case "claude": return "claude-code.jsonl";
    case "codex": return "codex.jsonl";
    case "agy": return "antigravity.jsonl";
    default: return null;
  }
}

function providerFor(engine: CliEngine, model?: string): string {
  const lower = (model ?? "").toLowerCase();
  if (lower.includes("claude")) return "anthropic";
  if (lower.includes("gpt") || lower.includes("o1") || lower.includes("o3") || lower.includes("codex")) return "openai";
  if (lower.includes("gemini")) return "google";
  switch (engine) {
    case "claude": return "anthropic";
    case "codex": return "openai";
    case "agy": return "google";
    case "zcode": return "zcode";
  }
}

function envLookup(env: NodeJS.ProcessEnv, key: string, platform: NodeJS.Platform): string | undefined {
  if (platform !== "win32") return env[key];
  const found = Object.keys(env).find((name) => name.toLowerCase() === key.toLowerCase());
  return found ? env[found] : undefined;
}

function appendNoProxy(existing: string | undefined): string {
  const parts = (existing ?? "")
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
  if (parts.includes("*")) return "*";
  for (const host of ["127.0.0.1", "localhost"]) {
    if (!parts.some((entry) => entry.toLowerCase() === host)) parts.push(host);
  }
  return parts.join(",");
}

const MAX_CLAUDE_SETTINGS_BYTES = 2 * 1024 * 1024;

/** Reads Claude Code's effective `env.ANTHROPIC_BASE_URL` and `env.NO_PROXY` from
 * project/user settings.json in Claude's precedence order (local > project > user). */
export function readClaudeSettingsEnv(
  configDir: string,
  cwd?: string,
): { anthropicBaseUrl?: string; noProxy?: string } {
  const candidates: string[] = [];
  if (cwd?.trim()) {
    candidates.push(path.join(cwd, ".claude", "settings.local.json"));
    candidates.push(path.join(cwd, ".claude", "settings.json"));
  }
  if (configDir.trim()) {
    candidates.push(path.join(configDir, "settings.json"));
  }

  let anthropicBaseUrl: string | undefined;
  let noProxy: string | undefined;
  for (const file of candidates) {
    if (anthropicBaseUrl && noProxy) break;
    try {
      const stat = statSync(file);
      if (!stat.isFile() || stat.size > MAX_CLAUDE_SETTINGS_BYTES) continue;
      const parsed = JSON.parse(readFileSync(file, "utf8").replace(/^\uFEFF/, "")) as unknown;
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) continue;
      const env = (parsed as Record<string, unknown>).env;
      if (!env || typeof env !== "object" || Array.isArray(env)) continue;
      const rec = env as Record<string, unknown>;
      if (!anthropicBaseUrl && typeof rec.ANTHROPIC_BASE_URL === "string" && rec.ANTHROPIC_BASE_URL.trim()) {
        anthropicBaseUrl = rec.ANTHROPIC_BASE_URL.trim();
      }
      if (!noProxy) {
        const np = typeof rec.NO_PROXY === "string" && rec.NO_PROXY.trim()
          ? rec.NO_PROXY.trim()
          : typeof rec.no_proxy === "string" && rec.no_proxy.trim()
            ? rec.no_proxy.trim()
            : undefined;
        if (np) noProxy = np;
      }
    } catch {
      // Missing or unreadable settings file is normal.
    }
  }
  return { anthropicBaseUrl, noProxy };
}

function sanitizeBaseUrl(raw: string | undefined, fallback: string): string {
  const candidate = (raw ?? "").trim().replace(/\/+$/, "");
  if (!candidate) return fallback;
  try {
    const parsed = new URL(candidate);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return fallback;
    // Never chain back into our own loopback observer route.
    if ((parsed.hostname === "127.0.0.1" || parsed.hostname === "localhost") && parsed.pathname.startsWith("/s/")) {
      return fallback;
    }
    return candidate;
  } catch {
    return fallback;
  }
}

function isLoopbackHost(hostname: string): boolean {
  const lower = hostname.toLowerCase();
  return lower === "127.0.0.1" || lower === "localhost" || lower === "::1" || lower === "[::1]";
}

function openConnectTunnel(
  proxyUrl: URL,
  targetHost: string,
  targetPort: number,
  timeoutMs = 15_000,
): Promise<tls.TLSSocket> {
  return new Promise((resolve, reject) => {
    const proxyPort = Number(proxyUrl.port) || (proxyUrl.protocol === "https:" ? 443 : 80);
    const headers: Record<string, string> = {
      Host: `${targetHost}:${targetPort}`,
    };
    if (proxyUrl.username || proxyUrl.password) {
      const auth = Buffer.from(`${decodeURIComponent(proxyUrl.username)}:${decodeURIComponent(proxyUrl.password)}`).toString("base64");
      headers["Proxy-Authorization"] = `Basic ${auth}`;
    }
    const connectReq = http.request({
      host: proxyUrl.hostname,
      port: proxyPort,
      method: "CONNECT",
      path: `${targetHost}:${targetPort}`,
      headers,
      timeout: timeoutMs,
    });
    connectReq.on("connect", (res, socket) => {
      if (res.statusCode !== 200) {
        socket.destroy();
        reject(new Error(`proxy CONNECT returned ${res.statusCode ?? 0}`));
        return;
      }
      const tlsSocket = tls.connect({ socket, servername: targetHost });
      tlsSocket.once("error", (err) => reject(err));
      resolve(tlsSocket);
    });
    connectReq.on("timeout", () => {
      connectReq.destroy(new Error("proxy CONNECT timed out"));
    });
    connectReq.on("error", reject);
    connectReq.end();
  });
}

interface SseTapState {
  startedAt: number;
  firstTokenAt: number | null;
  lastTokenAt: number | null;
  model: string | null;
  authoritativeOutputTokens: number | null;
  estimatedOutputTokens: number;
  deltaCount: number;
  lastLivePushAt: number;
}

/** Parses SSE lines in a read-only pass for both Anthropic Messages & OpenAI Responses/Chat streams. */
function createSseTap(
  onLive: (liveTps: number, ttftMs: number | undefined) => void,
  onStop: () => void,
  onFinalize: (result: {
    model: string | null;
    outputTokens: number;
    decodeDurationMs: number;
    durationMs: number;
    ttftMs: number | undefined;
    accuracy: "exact" | "derived";
  }) => void,
): { push(chunk: Buffer): void; finish(): void; abort(): void } {
  const state: SseTapState = {
    startedAt: Date.now(),
    firstTokenAt: null,
    lastTokenAt: null,
    model: null,
    authoritativeOutputTokens: null,
    estimatedOutputTokens: 0,
    deltaCount: 0,
    lastLivePushAt: 0,
  };
  const rate = new LiveOutputRate();
  let buffer = "";
  let finalized = false;
  let stopped = false;
  const stop = () => {
    if (stopped) return;
    stopped = true;
    onStop();
  };

  const noteDelta = (deltaText: string) => {
    if (stopped) return;
    const now = Date.now();
    if (state.firstTokenAt === null) {
      state.firstTokenAt = now;
    }
    state.lastTokenAt = now;
    state.deltaCount += 1;
    if (deltaText) state.estimatedOutputTokens += estimateChunkTokens(deltaText);

    const liveTps = rate.observe(now, state.estimatedOutputTokens);
    if (liveTps !== null && now - state.lastLivePushAt >= LIVE_THROTTLE_MS) {
      state.lastLivePushAt = now;
      const ttft = state.firstTokenAt - state.startedAt;
      onLive(round1(liveTps), ttft >= 10 && ttft <= 300_000 ? ttft : undefined);
    }
  };

  const handleDataLine = (raw: string) => {
    const payload = raw.trim();
    if (!payload) return;
    if (payload === "[DONE]") {
      stop();
      return;
    }
    let obj: Record<string, unknown>;
    try {
      const parsed = JSON.parse(payload);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return;
      obj = parsed as Record<string, unknown>;
    } catch {
      return;
    }

    const type = typeof obj.type === "string" ? obj.type : "";

    if (type === "message_stop" || obj.error || type === "error" || type === "response.failed" ||
        type === "response.incomplete" || type === "response.cancelled") {
      stop();
      return;
    }

    // Anthropic Messages API SSE
    if (type === "message_start") {
      const msg = obj.message as Record<string, unknown> | undefined;
      if (msg && typeof msg.model === "string" && msg.model) state.model = msg.model;
      return;
    }
    if (type === "content_block_delta") {
      const delta = obj.delta as Record<string, unknown> | undefined;
      const text =
        typeof delta?.text === "string"
          ? delta.text
          : typeof delta?.thinking === "string"
            ? delta.thinking
            : typeof delta?.partial_json === "string"
              ? delta.partial_json
              : "";
      noteDelta(text);
      return;
    }
    if (type === "message_delta") {
      const usage = obj.usage as Record<string, unknown> | undefined;
      if (typeof usage?.output_tokens === "number" && Number.isFinite(usage.output_tokens) && usage.output_tokens > 0) {
        state.authoritativeOutputTokens = Math.round(usage.output_tokens);
      }
      return;
    }

    // OpenAI Responses API SSE
    if (type === "response.created" || type === "response.in_progress") {
      const resp = obj.response as Record<string, unknown> | undefined;
      if (resp && typeof resp.model === "string" && resp.model) state.model = resp.model;
      return;
    }
    if (
      type === "response.output_text.delta" ||
      type === "response.reasoning_summary_text.delta" ||
      type === "response.reasoning_text.delta" ||
      type === "response.function_call_arguments.delta" ||
      type === "response.refusal.delta"
    ) {
      const text = typeof obj.delta === "string" ? obj.delta : "";
      noteDelta(text);
      return;
    }
    if (type === "response.completed" || type === "response.done") {
      stop();
      const resp = obj.response as Record<string, unknown> | undefined;
      if (resp && typeof resp.model === "string" && resp.model) state.model = resp.model;
      const usage = (resp?.usage ?? obj.usage) as Record<string, unknown> | undefined;
      const out = usage?.output_tokens ?? usage?.completion_tokens;
      if (typeof out === "number" && Number.isFinite(out) && out > 0) {
        state.authoritativeOutputTokens = Math.round(out);
      }
      return;
    }

    // OpenAI Chat Completions SSE
    if (typeof obj.model === "string" && obj.model) state.model = obj.model;
    const choices = Array.isArray(obj.choices) ? obj.choices : null;
    if (choices && choices.length > 0) {
      const first = choices[0] as Record<string, unknown> | undefined;
      const delta = first?.delta as Record<string, unknown> | undefined;
      if (delta) {
        let text = "";
        if (typeof delta.content === "string") text += delta.content;
        if (typeof delta.reasoning_content === "string") text += delta.reasoning_content;
        if (Array.isArray(delta.tool_calls)) {
          for (const call of delta.tool_calls) {
            const fn = (call as Record<string, unknown> | undefined)?.function as Record<string, unknown> | undefined;
            if (typeof fn?.arguments === "string") text += fn.arguments;
          }
        }
        if (text) noteDelta(text);
      }
      if (first?.finish_reason) stop();
    }
    const usage = obj.usage as Record<string, unknown> | undefined;
    if (usage) {
      const out = usage.completion_tokens ?? usage.output_tokens;
      if (typeof out === "number" && Number.isFinite(out) && out > 0) {
        state.authoritativeOutputTokens = Math.round(out);
      }
    }
  };

  return {
    push(chunk: Buffer) {
      if (finalized) return;
      buffer += chunk.toString("utf8");
      let idx = buffer.indexOf("\n");
      while (idx >= 0) {
        const line = buffer.slice(0, idx).replace(/\r$/, "");
        buffer = buffer.slice(idx + 1);
        if (line.startsWith("data:")) {
          handleDataLine(line.slice(5));
        }
        idx = buffer.indexOf("\n");
      }
      if (buffer.length > 256 * 1024) buffer = buffer.slice(-64 * 1024);
    },
    abort() {
      finalized = true;
      buffer = "";
      stop();
    },
    finish() {
      if (finalized) return;
      finalized = true;
      if (buffer.startsWith("data:")) handleDataLine(buffer.slice(5));
      buffer = "";
      stop();
      if (state.firstTokenAt === null || state.lastTokenAt === null || state.deltaCount < 2) return;
      const decodeDurationMs = state.lastTokenAt - state.firstTokenAt;
      const durationMs = Math.max(decodeDurationMs, Date.now() - state.startedAt);
      const exact = state.authoritativeOutputTokens !== null && state.authoritativeOutputTokens > 0;
      const outputTokens = exact ? state.authoritativeOutputTokens! : Math.round(state.estimatedOutputTokens);
      if (outputTokens < MIN_OUTPUT_TOKENS || decodeDurationMs < MIN_DECODE_MS || decodeDurationMs > MAX_DURATION_MS) return;
      const ttftRaw = state.firstTokenAt - state.startedAt;
      const ttftMs = ttftRaw >= 10 && ttftRaw <= 300_000 ? ttftRaw : undefined;
      onFinalize({
        model: state.model,
        outputTokens,
        decodeDurationMs,
        durationMs,
        ttftMs,
        accuracy: exact ? "exact" : "derived",
      });
    },
  };
}

export class StreamObserver {
  private readonly platform: NodeJS.Platform;
  private readonly env: NodeJS.ProcessEnv;
  private readonly homedir: string;
  private readonly metricsDir: string;
  private readonly settingsDir: string;
  private readonly disabled: boolean;
  private readonly onTelemetry?: (ref: CliSessionRef, telemetry: CliSessionTelemetry) => void;
  private readonly log?: (level: "debug" | "warn", message: string) => void;

  private server: http.Server | null = null;
  private port: number | null = null;
  private starting: Promise<number | null> | null = null;
  private closed = false;
  private proxyEnvPromise: Promise<Record<string, string>> | null = null;

  private readonly routesByToken = new Map<string, SessionRoute>();
  private readonly tokenByRef = new Map<CliSessionRef, string>();
  private readonly buckets = new Map<CliSessionRef, SessionMetricsBucket>();
  private readonly externalStreams = new Map<CliSessionRef, ExternalStreamState>();
  private readonly createdSettingsFiles = new Set<string>();

  constructor(options: StreamObserverOptions = {}) {
    this.platform = options.platform ?? process.platform;
    this.env = options.env ?? process.env;
    this.homedir = options.homedir ?? os.homedir();
    this.metricsDir = options.metricsDir ?? path.join(this.homedir, ".nexbot", "stream-metrics");
    this.settingsDir = options.settingsDir ?? path.join(this.metricsDir, ".claude-settings");
    this.disabled = options.disabled === true || envLookup(this.env, "NEX_DISABLE_STREAM_OBSERVER", this.platform) === "1";
    this.onTelemetry = options.onTelemetry;
    this.log = options.log;
  }

  /** Lazily starts the loopback HTTP observer on `127.0.0.1:0`. Returns null on failure (fail-safe). */
  private async ensurePort(): Promise<number | null> {
    if (this.disabled || this.closed) return null;
    if (this.port !== null) return this.port;
    if (!this.starting) {
      this.starting = new Promise<number | null>((resolve) => {
        const srv = http.createServer((req, res) => {
          void this.handleRequest(req, res);
        });
        srv.on("error", (err) => {
          this.log?.("warn", `stream observer failed to bind: ${String(err)}`);
          this.server = null;
          this.port = null;
          resolve(null);
        });
        srv.listen(0, "127.0.0.1", () => {
          const addr = srv.address() as AddressInfo | null;
          if (!addr || typeof addr.port !== "number") {
            srv.close();
            resolve(null);
            return;
          }
          srv.unref();
          this.server = srv;
          this.port = addr.port;
          resolve(addr.port);
        });
      });
    }
    return this.starting;
  }

  /** Returns zero-config env + CLI flag overrides for a NexBot-launched CLI session.
   * For Claude Code, reads settings.json to preserve custom `env.ANTHROPIC_BASE_URL` upstreams
   * and passes `--settings <file>` so user/project settings.json does not overwrite the observer URL. */
  async sessionLaunchFor(
    engine: CliEngine,
    nativeId: string,
    childEnv: NodeJS.ProcessEnv,
    context?: { claudeConfigDir?: string; cwd?: string; extraSettingsEnv?: Record<string, string> },
  ): Promise<StreamObserverLaunch> {
    if (this.disabled || this.closed) return { env: {}, argv: [] };
    if (engine !== "claude" && engine !== "codex") return { env: {}, argv: [] };
    // For Codex, only intercept OpenAI REST/SSE when OPENAI_BASE_URL or OPENAI_API_KEY is present,
    // leaving ChatGPT WebSocket OAuth untouched so auth/WS transport is never disrupted.
    if (engine === "codex") {
      const hasOpenAiUrl = Boolean(envLookup(childEnv, "OPENAI_BASE_URL", this.platform)?.trim());
      const hasOpenAiKey = Boolean(envLookup(childEnv, "OPENAI_API_KEY", this.platform)?.trim());
      if (!hasOpenAiUrl && !hasOpenAiKey) return { env: {}, argv: [] };
    }

    const port = await this.ensurePort();
    if (!port) return { env: {}, argv: [] };

    const ref = `${engine}:${nativeId}` as CliSessionRef;
    let token = this.tokenByRef.get(ref);
    if (!token) {
      token = randomBytes(12).toString("hex");
      this.tokenByRef.set(ref, token);
    }

    const claudeSettings =
      engine === "claude"
        ? readClaudeSettingsEnv(
            context?.claudeConfigDir?.trim() ||
              envLookup(childEnv, "CLAUDE_CONFIG_DIR", this.platform)?.trim() ||
              path.join(this.homedir, ".claude"),
            context?.cwd,
          )
        : {};

    const anthropicUpstream = sanitizeBaseUrl(
      claudeSettings.anthropicBaseUrl || envLookup(childEnv, "ANTHROPIC_BASE_URL", this.platform),
      DEFAULT_ANTHROPIC_UPSTREAM,
    );
    const openaiUpstream = sanitizeBaseUrl(
      envLookup(childEnv, "OPENAI_BASE_URL", this.platform),
      DEFAULT_OPENAI_UPSTREAM,
    );
    this.routesByToken.set(token, { ref, engine, nativeId, anthropicUpstream, openaiUpstream });

    const existingNoProxy =
      claudeSettings.noProxy ??
      envLookup(childEnv, "NO_PROXY", this.platform) ??
      envLookup(childEnv, "no_proxy", this.platform);
    const nextNoProxy = appendNoProxy(existingNoProxy);

    if (engine === "claude") {
      const loopbackUrl = `http://127.0.0.1:${port}/s/${token}/anthropic`;
      const env: Record<string, string> = {
        ANTHROPIC_BASE_URL: loopbackUrl,
        NO_PROXY: nextNoProxy,
        no_proxy: nextNoProxy,
      };
      const settingsEnv: Record<string, string> = { ...context?.extraSettingsEnv, ...env };
      const argv: string[] = [];
      try {
        await mkdir(this.settingsDir, { recursive: true, mode: 0o700 });
        const settingsFile = path.join(this.settingsDir, `claude-${token}.json`);
        await writeFile(settingsFile, JSON.stringify({ env: settingsEnv }), { encoding: "utf8", mode: 0o600 });
        this.createdSettingsFiles.add(settingsFile);
        argv.push("--settings", settingsFile);
      } catch (err) {
        this.log?.("debug", `stream observer claude settings write failed: ${String(err)}`);
      }
      return { env, argv };
    }
    return {
      env: {
        OPENAI_BASE_URL: `http://127.0.0.1:${port}/s/${token}/openai`,
        NO_PROXY: nextNoProxy,
        no_proxy: nextNoProxy,
      },
      argv: [],
    };
  }

  /** Returns zero-config env overrides for a NexBot-launched CLI session, or `{}` if unsupported/unavailable. */
  async sessionEnvFor(
    engine: CliEngine,
    nativeId: string,
    childEnv: NodeJS.ProcessEnv,
    context?: { claudeConfigDir?: string; cwd?: string; extraSettingsEnv?: Record<string, string> },
  ): Promise<Record<string, string>> {
    return (await this.sessionLaunchFor(engine, nativeId, childEnv, context)).env;
  }

  /** Returns the current verified telemetry snapshot for a session, or undefined if none recorded. */
  snapshot(ref: CliSessionRef): CliSessionTelemetry | undefined {
    const bucket = this.buckets.get(ref);
    if (!bucket) return undefined;
    const stats = computeStats(bucket.samples);
    return {
      ...(bucket.liveTps !== undefined ? { liveTps: bucket.liveTps } : {}),
      ...(stats.median !== undefined ? { medianTps: stats.median } : {}),
      ...(stats.mean !== undefined ? { meanTps: stats.mean } : {}),
      ...(stats.p99 !== undefined ? { p99Tps: stats.p99 } : {}),
      ...(bucket.ttftMs !== undefined ? { ttftMs: bucket.ttftMs } : {}),
      streaming: bucket.activeStream !== undefined,
      ...(bucket.samples.length > 0 ? { sampleCount: bucket.samples.length } : {}),
    };
  }

  /** Tracks incremental streaming chunks from ACP (Antigravity) or App-Server (ZCode). */
  noteExternalChunk(
    ref: CliSessionRef,
    info: { engine: "agy" | "zcode"; nativeId: string; model?: string; text: string; turnStartedAt?: number },
  ): void {
    if (this.closed || !info.text) return;
    const now = Date.now();
    const tokens = estimateChunkTokens(info.text);
    const existing = this.externalStreams.get(ref);

    if (existing && now - existing.lastChunkAt > EXTERNAL_STALL_MS) {
      this.finishExternalStream(ref, { persistToDisk: existing.engine === "agy" });
    }

    let state = this.externalStreams.get(ref);
    if (!state) {
      const ttftRaw = info.turnStartedAt && now >= info.turnStartedAt ? now - info.turnStartedAt : undefined;
      state = {
        streamId: Symbol(),
        rate: new LiveOutputRate(),
        ref,
        engine: info.engine,
        nativeId: info.nativeId,
        model: info.model,
        turnStartedAt: info.turnStartedAt,
        firstChunkAt: now,
        lastChunkAt: now,
        baselineTokens: tokens,
        totalTokens: tokens,
        chunks: 1,
        ttftMs: ttftRaw !== undefined && ttftRaw >= 10 && ttftRaw <= 300_000 ? ttftRaw : undefined,
      };
      state.rate.observe(now, tokens);
      this.externalStreams.set(ref, state);
      if (state.ttftMs !== undefined) {
        this.updateLive(ref, state.streamId, undefined, state.ttftMs);
      }
      return;
    }

    if (info.model) state.model = info.model;
    state.lastChunkAt = now;
    state.totalTokens += tokens;
    state.chunks += 1;

    const tps = state.rate.observe(now, state.totalTokens);
    if (tps !== null) this.updateLive(ref, state.streamId, round1(tps), state.ttftMs);
  }

  /** Finalizes an in-flight ACP / ZCode streaming segment (called on tool switch or turn end). */
  finishExternalStream(
    ref: CliSessionRef,
    options: { model?: string; persistToDisk?: boolean } = {},
  ): void {
    const state = this.externalStreams.get(ref);
    if (!state) return;
    this.externalStreams.delete(ref);
    this.clearStreaming(ref, state.streamId);
    const model = options.model ?? state.model;
    const deltaTokens = Math.round(state.totalTokens - state.baselineTokens);
    const decodeMs = state.lastChunkAt - state.firstChunkAt;
    if (state.chunks >= 3 && deltaTokens >= MIN_OUTPUT_TOKENS && decodeMs >= MIN_DECODE_MS && decodeMs <= MAX_DURATION_MS) {
      const tps = deltaTokens / (decodeMs / 1000);
      if (tps >= MIN_TPS && tps <= MAX_TPS) {
        this.recordFinalSample(ref, tps, state.ttftMs);
        if (options.persistToDisk) {
          const durationMs = state.ttftMs !== undefined ? decodeMs + state.ttftMs : decodeMs;
          void this.appendMetricLine({
            engine: state.engine,
            nativeId: state.nativeId,
            model,
            outputTokens: deltaTokens,
            decodeDurationMs: decodeMs,
            durationMs,
            ttftMs: state.ttftMs,
            accuracy: "derived",
          });
        }
        return;
      }
    }
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    const srv = this.server;
    this.server = null;
    this.port = null;
    this.routesByToken.clear();
    this.tokenByRef.clear();
    this.externalStreams.clear();
    for (const bucket of this.buckets.values()) clearTimeout(bucket.expiry);
    const files = [...this.createdSettingsFiles];
    this.createdSettingsFiles.clear();
    await Promise.allSettled(files.map((file) => rm(file, { force: true })));
    this.buckets.clear();
    if (srv) {
      await new Promise<void>((resolve) => srv.close(() => resolve()));
    }
  }

  private getOrCreateBucket(ref: CliSessionRef): SessionMetricsBucket {
    const now = Date.now();
    let bucket = this.buckets.get(ref);
    if (!bucket) {
      this.pruneBuckets(now);
      bucket = { samples: [], lastPushAt: 0, touchedAt: now };
      this.buckets.set(ref, bucket);
    }
    bucket.touchedAt = now;
    return bucket;
  }

  /** Drops buckets of sessions that have not streamed for a day; the map otherwise grows per session forever. */
  private pruneBuckets(now: number): void {
    for (const [ref, bucket] of this.buckets) {
      if (bucket.activeStream !== undefined || now - bucket.touchedAt <= BUCKET_TTL_MS) continue;
      clearTimeout(bucket.expiry);
      this.buckets.delete(ref);
    }
  }

  private updateLive(ref: CliSessionRef, streamId: symbol, liveTps: number | undefined, ttftMs: number | undefined): void {
    const bucket = this.getOrCreateBucket(ref);
    if (bucket.activeStream === streamId && bucket.expiry) {
      bucket.expiry.refresh();
    } else {
      clearTimeout(bucket.expiry);
      bucket.expiry = setTimeout(() => this.clearStreaming(ref, streamId), LIVE_TPS_WINDOW_MS).unref();
    }
    bucket.activeStream = streamId;
    bucket.liveTps = liveTps;
    if (ttftMs !== undefined) bucket.ttftMs = ttftMs;
    const now = Date.now();
    if (now - bucket.lastPushAt >= LIVE_THROTTLE_MS) {
      bucket.lastPushAt = now;
      const snap = this.snapshot(ref);
      if (snap) this.onTelemetry?.(ref, snap);
    }
  }

  private clearStreaming(ref: CliSessionRef, streamId: symbol): void {
    const bucket = this.buckets.get(ref);
    if (!bucket || bucket.activeStream !== streamId) return;
    clearTimeout(bucket.expiry);
    delete bucket.expiry;
    delete bucket.activeStream;
    delete bucket.liveTps;
    bucket.lastPushAt = Date.now();
    const snap = this.snapshot(ref);
    if (snap) this.onTelemetry?.(ref, snap);
  }

  private recordFinalSample(ref: CliSessionRef, tps: number, ttftMs: number | undefined): void {
    const bucket = this.getOrCreateBucket(ref);
    const rounded = round1(tps);
    bucket.samples.push(rounded);
    if (bucket.samples.length > MAX_SESSION_SAMPLES) {
      bucket.samples.splice(0, bucket.samples.length - MAX_SESSION_SAMPLES);
    }
    if (ttftMs !== undefined && !bucket.activeStream) bucket.ttftMs = ttftMs;
    bucket.lastPushAt = Date.now();
    const snap = this.snapshot(ref);
    if (snap) this.onTelemetry?.(ref, snap);
  }

  private async resolveUpstreamProxy(targetUrl: URL): Promise<URL | null> {
    if (isLoopbackHost(targetUrl.hostname)) return null;
    const isHttps = targetUrl.protocol === "https:";
    const direct =
      envLookup(this.env, isHttps ? "HTTPS_PROXY" : "HTTP_PROXY", this.platform) ??
      envLookup(this.env, isHttps ? "https_proxy" : "http_proxy", this.platform) ??
      envLookup(this.env, "ALL_PROXY", this.platform) ??
      envLookup(this.env, "all_proxy", this.platform);
    let raw = direct?.trim();
    if (!raw && this.platform === "win32") {
      this.proxyEnvPromise ??= agyProxyEnvironment(this.platform, this.env).catch(() => ({}));
      const winProxy = await this.proxyEnvPromise;
      raw = (isHttps ? winProxy.HTTPS_PROXY : winProxy.HTTP_PROXY) ?? winProxy.HTTPS_PROXY ?? winProxy.HTTP_PROXY;
    }
    if (!raw) return null;
    try {
      const parsed = new URL(/^https?:\/\//i.test(raw) ? raw : `http://${raw}`);
      return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed : null;
    } catch {
      return null;
    }
  }

  private async handleRequest(clientReq: IncomingMessage, clientRes: ServerResponse): Promise<void> {
    const rawUrl = clientReq.url ?? "/";
    const match = /^\/s\/([a-f0-9]+)\/(anthropic|openai)(\/.*|\?.*)?$/i.exec(rawUrl);
    if (!match) {
      clientRes.writeHead(404).end();
      return;
    }
    const [, token, kind, rest = ""] = match;
    const route = this.routesByToken.get(token);
    if (!route) {
      clientRes.writeHead(404).end();
      return;
    }
    const base = kind.toLowerCase() === "anthropic" ? route.anthropicUpstream : route.openaiUpstream;
    let targetUrl: URL;
    try {
      targetUrl = new URL(`${base}${rest}`);
    } catch {
      clientRes.writeHead(400).end();
      return;
    }

    const forwardHeaders: http.OutgoingHttpHeaders = {};
    for (const [k, v] of Object.entries(clientReq.headers)) {
      if (v === undefined) continue;
      const lower = k.toLowerCase();
      if (HOP_BY_HOP_HEADERS.has(lower) || lower === "host") continue;
      forwardHeaders[k] = v;
    }
    forwardHeaders.host = targetUrl.host;

    let upstreamReq: http.ClientRequest;
    try {
      const proxyUrl = await this.resolveUpstreamProxy(targetUrl);
      const isHttps = targetUrl.protocol === "https:";
      const targetPort = Number(targetUrl.port) || (isHttps ? 443 : 80);

      if (isHttps && proxyUrl) {
        const tlsSocket = await openConnectTunnel(proxyUrl, targetUrl.hostname, targetPort);
        upstreamReq = https.request({
          hostname: targetUrl.hostname,
          port: targetPort,
          path: `${targetUrl.pathname}${targetUrl.search}`,
          method: clientReq.method,
          headers: forwardHeaders,
          agent: false,
          createConnection: () => tlsSocket,
        });
      } else if (!isHttps && proxyUrl) {
        const proxyPort = Number(proxyUrl.port) || 80;
        const headersWithAuth = { ...forwardHeaders };
        if (proxyUrl.username || proxyUrl.password) {
          const auth = Buffer.from(`${decodeURIComponent(proxyUrl.username)}:${decodeURIComponent(proxyUrl.password)}`).toString("base64");
          headersWithAuth["proxy-authorization"] = `Basic ${auth}`;
        }
        upstreamReq = http.request({
          hostname: proxyUrl.hostname,
          port: proxyPort,
          path: targetUrl.toString(),
          method: clientReq.method,
          headers: headersWithAuth,
        });
      } else {
        const mod = isHttps ? https : http;
        upstreamReq = mod.request({
          hostname: targetUrl.hostname,
          port: targetPort,
          path: `${targetUrl.pathname}${targetUrl.search}`,
          method: clientReq.method,
          headers: forwardHeaders,
        });
      }
    } catch (err) {
      this.log?.("debug", `stream observer upstream connect error: ${String(err)}`);
      if (!clientRes.headersSent) clientRes.writeHead(502);
      clientRes.end();
      return;
    }

    const onResponse = (upstreamRes: IncomingMessage) => {
      if (clientRes.destroyed) {
        upstreamRes.destroy();
        return;
      }
      const resHeaders: http.OutgoingHttpHeaders = {};
      for (const [k, v] of Object.entries(upstreamRes.headers)) {
        if (v === undefined) continue;
        if (HOP_BY_HOP_HEADERS.has(k.toLowerCase())) continue;
        resHeaders[k] = v;
      }
      clientRes.writeHead(upstreamRes.statusCode ?? 502, resHeaders);
      clientRes.flushHeaders?.();

      const contentType = String(upstreamRes.headers["content-type"] ?? "").toLowerCase();
      const isSse = contentType.includes("text/event-stream");

      if (!isSse) {
        upstreamRes.pipe(clientRes);
        return;
      }

      const streamId = Symbol();
      const tap = createSseTap(
        (liveTps, ttftMs) => this.updateLive(route.ref, streamId, liveTps, ttftMs),
        () => this.clearStreaming(route.ref, streamId),
        (sample) => {
          const tps = sample.outputTokens / (sample.decodeDurationMs / 1000);
          if (tps >= MIN_TPS && tps <= MAX_TPS) {
            this.recordFinalSample(route.ref, tps, sample.ttftMs);
            void this.appendMetricLine({
              engine: route.engine,
              nativeId: route.nativeId,
              model: sample.model ?? undefined,
              outputTokens: sample.outputTokens,
              decodeDurationMs: sample.decodeDurationMs,
              durationMs: sample.durationMs,
              ttftMs: sample.ttftMs,
              accuracy: sample.accuracy,
            });
          }
        },
      );

      const encoding = String(upstreamRes.headers["content-encoding"] ?? "").toLowerCase();
      let decoder: NodeJS.ReadWriteStream | null = null;
      if (encoding.includes("gzip")) decoder = zlib.createGunzip();
      else if (encoding.includes("br")) decoder = zlib.createBrotliDecompress();
      else if (encoding.includes("deflate")) decoder = zlib.createInflate();

      if (decoder) {
        decoder.on("data", (decoded: Buffer) => tap.push(decoded));
        decoder.on("end", () => tap.finish());
        decoder.on("error", () => tap.abort());
      }

      clientRes.once("close", () => {
        if (!clientRes.writableEnded) {
          tap.abort();
          upstreamRes.destroy();
        }
      });
      upstreamRes.on("data", (chunk: Buffer) => {
        clientRes.write(chunk);
        if (decoder) decoder.write(chunk);
        else tap.push(chunk);
      });
      upstreamRes.on("end", () => {
        clientRes.end();
        if (decoder) decoder.end();
        else tap.finish();
      });
      const abort = () => {
        tap.abort();
        if (!clientRes.writableEnded) clientRes.end();
      };
      upstreamRes.on("error", abort);
      upstreamRes.on("aborted", abort);
    };

    upstreamReq.on("response", onResponse);
    upstreamReq.on("error", (err) => {
      this.log?.("debug", `stream observer upstream request error: ${String(err)}`);
      if (!clientRes.headersSent) clientRes.writeHead(502);
      if (!clientRes.writableEnded) clientRes.end();
    });
    clientReq.on("aborted", () => {
      upstreamReq.destroy();
    });

    clientReq.pipe(upstreamReq);
  }

  private async appendMetricLine(entry: {
    engine: CliEngine;
    nativeId: string;
    model?: string;
    outputTokens: number;
    decodeDurationMs: number;
    durationMs: number;
    ttftMs?: number;
    accuracy: "exact" | "derived";
  }): Promise<void> {
    const fileName = harnessFileFor(entry.engine);
    if (!fileName) return;
    const record = {
      id: randomUUID(),
      ts: Date.now(),
      provider: providerFor(entry.engine, entry.model),
      model: entry.model || "unknown",
      session_id: entry.nativeId,
      output_tokens: Math.round(entry.outputTokens),
      decode_duration_ms: Math.round(entry.decodeDurationMs),
      duration_ms: Math.round(entry.durationMs),
      ...(entry.ttftMs !== undefined ? { ttft_ms: Math.round(entry.ttftMs) } : {}),
      accuracy: entry.accuracy,
    };
    try {
      await mkdir(this.metricsDir, { recursive: true });
      const file = path.join(this.metricsDir, fileName);
      await rotateMetricsFile(file);
      await appendFile(file, `${JSON.stringify(record)}\n`, "utf8");
    } catch {
      // Never disrupt active sessions if local metrics disk write fails.
    }
  }
}
