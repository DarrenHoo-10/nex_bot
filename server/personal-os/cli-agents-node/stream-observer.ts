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
import { BlockList, isIPv4, type AddressInfo } from "node:net";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import zlib from "node:zlib";
import type { CliEngine, CliSessionRef, CliSessionTelemetry } from "../../../shared/cli-agents.ts";
import { LIVE_TPS_WINDOW_MS, LiveOutputRate } from "../../../shared/live-output-rate.ts";
import { agyProxyEnvironment } from "./agy-native.ts";
import { quietPortCandidates, systemPortRanges, type SystemPortRanges } from "./quiet-port.ts";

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
  /** The loopback port this session's CLI was launched with. */
  port: number;
  /** When the session was last launched through this relay. */
  at: number;
  /** Actual `--settings` file written for this Claude route (may live in an API account's folder). */
  settingsFile?: string;
  /** Where this Claude session's own settings are, for the proxy they name. */
  claudeConfigDir?: string;
  cwd?: string;
}

/** A session's CLI keeps the loopback address it was launched with for its whole life, and its herdr-core
 * terminal outlives the client: so the port and every route are saved, and a restarted client serves the
 * same address again instead of a fresh random one that no running session knows. */
interface RelayState {
  version: 1;
  scopeKey?: string;
  port?: number;
  routes: Record<string, SessionRoute>;
}

/** Routes of sessions not launched for this long are forgotten (with their `--settings` file). */
const ROUTE_TTL_MS = 30 * 24 * 3_600_000;
const MAX_ROUTES = 500;
/** A restart retries the saved port while the previous process may still hold it, then takes another one. */
const REBIND_DELAYS_MS = [0, 250, 500, 1000, 2000, 3000];
/** macOS says nothing when the system proxy changes, so a reading is only trusted this long. */
const MAC_PROXY_TTL_MS = 10_000;
const CONNECT_TIMEOUT_MS = 15_000;
/** Quiet ports tried before settling for one the system hands out. */
const QUIET_PORT_TRIES = 12;

/** `ok`: a CLI launched on that port reaches this relay with its route. `stale`: it does not (another port,
 * a forgotten route, or no relay). `pending`: the relay is still binding. */
export type RelayRouteState = "ok" | "stale" | "pending";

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
  engine: "agy" | "zcode" | "pi";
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
  /** Saves the port and the session routes here so a restart serves the same address. Without it both
   * live only as long as this object. */
  stateFile?: string;
  /** Authenticated scopeKey binding this relay state; mismatched/unowned relay.json files are ignored (P1.07). */
  scopeKey?: string;
  /** Pauses before each try of the saved port (tests shorten them). */
  rebindDelaysMs?: readonly number[];
  /** The system's dynamic and reserved port ranges, which a new port avoids (tests pass their own). */
  portRanges?: () => Promise<SystemPortRanges>;
  /** Override the system-proxy lookup (the bridge applies its network setting; tests inject changes, R09). */
  resolveSystemProxy?: () => Promise<Record<string, string>>;
  /** Sets both limits on an upstream that stays silent: until it is connected (default 15 s) and until it starts to
   * answer. The second has no default short of an hour: Anthropic sends its headers with the first token, which a long
   * prompt can delay past any short limit, and the CLI gives up by itself. */
  upstreamTimeoutMs?: number;
  disabled?: boolean;
  onTelemetry?: (ref: CliSessionRef, telemetry: CliSessionTelemetry) => void;
  log?: (level: "debug" | "warn", message: string) => void;
}

export interface ObserverLaunchContext {
  claudeConfigDir?: string;
  cwd?: string;
  extraSettingsEnv?: Record<string, string>;
  /** The endpoint of an API account, which wins over every settings file. */
  anthropicBaseUrl?: string;
  /** Where the `--settings` file goes. An API account keeps the ones holding its key in its own folder. */
  settingsDir?: string;
}

export interface StreamObserverLaunch {
  env: Record<string, string>;
  argv: string[];
  /** The relay port the CLI is pointed at; absent when it talks to its upstream directly. */
  port?: number;
}

export interface StreamObserverEndpointStatus {
  enabled: boolean;
  listening: boolean;
  expectedPort: number | null;
  actualPort: number | null;
  expectedAddress: string | null;
  actualAddress: string | null;
  reclaimed: boolean;
  hasPersistedRoutes: boolean;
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
    case "pi": return "pi.jsonl";
    case "agy": return "antigravity.jsonl";
    default: return null;
  }
}

function providerFor(engine: CliEngine, model?: string): string {
  if (engine === "pi") return model?.split("/", 1)[0] || "pi";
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

/** The `env` of every settings.json Claude Code reads for a session, strongest first (local > project > user). */
function claudeSettingsEnvs(configDir: string, cwd?: string): Record<string, unknown>[] {
  const candidates: string[] = [];
  if (cwd?.trim()) {
    candidates.push(path.join(cwd, ".claude", "settings.local.json"));
    candidates.push(path.join(cwd, ".claude", "settings.json"));
  }
  if (configDir.trim()) {
    candidates.push(path.join(configDir, "settings.json"));
  }
  const envs: Record<string, unknown>[] = [];
  for (const file of candidates) {
    try {
      const stat = statSync(file);
      if (!stat.isFile() || stat.size > MAX_CLAUDE_SETTINGS_BYTES) continue;
      const parsed = JSON.parse(readFileSync(file, "utf8").replace(/^\uFEFF/, "")) as unknown;
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) continue;
      const env = (parsed as Record<string, unknown>).env;
      if (env && typeof env === "object" && !Array.isArray(env)) envs.push(env as Record<string, unknown>);
    } catch {
      // Missing or unreadable settings file is normal.
    }
  }
  return envs;
}

/** Reads Claude Code's effective `env.ANTHROPIC_BASE_URL` and `env.NO_PROXY` from
 * project/user settings.json in Claude's precedence order (local > project > user). */
export function readClaudeSettingsEnv(
  configDir: string,
  cwd?: string,
): { anthropicBaseUrl?: string; noProxy?: string } {
  let anthropicBaseUrl: string | undefined;
  let noProxy: string | undefined;
  for (const env of claudeSettingsEnvs(configDir, cwd)) {
    if (!anthropicBaseUrl && typeof env.ANTHROPIC_BASE_URL === "string" && env.ANTHROPIC_BASE_URL.trim()) {
      anthropicBaseUrl = env.ANTHROPIC_BASE_URL.trim();
    }
    if (!noProxy) {
      noProxy = [env.NO_PROXY, env.no_proxy].find((value): value is string => typeof value === "string" && value.trim() !== "")?.trim();
    }
  }
  return { anthropicBaseUrl, noProxy };
}

type ProxyVars = Partial<Record<"HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY", string>>;

/** The proxy variables in effect, each from the first source that names it. An empty value counts: it turns one off. */
function effectiveProxyVars(sources: readonly Record<string, unknown>[]): ProxyVars {
  const vars: ProxyVars = {};
  for (const source of sources) {
    const own: ProxyVars = {};
    for (const [key, value] of Object.entries(source)) {
      const name = key.toUpperCase();
      if (typeof value !== "string" || !/^(?:HTTPS?|ALL|NO)_PROXY$/.test(name)) continue;
      // The two spellings of one source can differ; one that is set wins over an empty one.
      own[name as keyof ProxyVars] ||= value.trim();
    }
    Object.assign(vars, { ...own, ...vars });
  }
  return vars;
}

function parseProxyUrl(raw: string | undefined): URL | null {
  if (!raw) return null;
  try {
    const parsed = new URL(/^[a-z][a-z\d+.-]*:\/\//i.test(raw) ? raw : `http://${raw}`);
    return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed : null;
  } catch {
    return null;
  }
}

/** Whether NO_PROXY names this host: `*`, a host, a domain with its subdomains, `host:port` or an IPv4 block. */
export function bypassesProxy(target: URL, noProxy: string | undefined): boolean {
  const host = target.hostname.toLowerCase().replace(/^\[|\]$/g, "");
  const port = target.port || (target.protocol === "https:" ? "443" : "80");
  return (noProxy ?? "").toLowerCase().split(/[\s,]+/).filter(Boolean).some((entry) => {
    if (entry === "*") return true;
    const block = /^([\d.]+)\/(\d{1,2})$/.exec(entry);
    if (block) {
      if (!isIPv4(host) || !isIPv4(block[1]) || Number(block[2]) > 32) return false;
      const list = new BlockList();
      list.addSubnet(block[1], Number(block[2]), "ipv4");
      return list.check(host, "ipv4");
    }
    const [, name, only] = /^(?:\*?\.)?(.*?)(?::(\d+))?$/.exec(entry)!;
    if (entry === host) return true;
    return name !== "" && (!only || only === port) && (host === name || host.endsWith(`.${name}`));
  });
}

function isSessionRoute(value: unknown): value is SessionRoute {
  if (!value || typeof value !== "object") return false;
  const route = value as Record<string, unknown>;
  return typeof route.ref === "string" && route.ref.startsWith(`${String(route.engine)}:`) &&
    (route.engine === "claude" || route.engine === "codex") && typeof route.nativeId === "string" &&
    typeof route.anthropicUpstream === "string" && typeof route.openaiUpstream === "string" &&
    Number.isInteger(route.port) && Number.isFinite(route.at) &&
    [route.settingsFile, route.claudeConfigDir, route.cwd].every((value) => value === undefined || typeof value === "string");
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
  timeoutMs: number,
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
      const deadline = setTimeout(() => tlsSocket.destroy(new Error("TLS handshake through the proxy timed out")), timeoutMs);
      tlsSocket.once("close", () => { clearTimeout(deadline); reject(new Error("proxy closed the tunnel")); });
      tlsSocket.once("error", reject);
      tlsSocket.once("secureConnect", () => { clearTimeout(deadline); resolve(tlsSocket); });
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
  private readonly stateFile?: string;
  private readonly scopeKey?: string;
  private readonly rebindDelaysMs: readonly number[];
  private readonly portRanges: () => Promise<SystemPortRanges>;
  private readonly resolveSystemProxy: () => Promise<Record<string, string>>;
  private readonly connectTimeoutMs: number;
  private readonly responseTimeoutMs: number;
  private readonly disabled: boolean;
  private readonly onTelemetry?: (ref: CliSessionRef, telemetry: CliSessionTelemetry) => void;
  private readonly log?: (level: "debug" | "warn", message: string) => void;

  private server: http.Server | null = null;
  private port: number | null = null;
  /** The port saved by an earlier run, tried first so running sessions keep reaching this relay. */
  private savedPort: number | null = null;
  /** Original port loaded from `relay.json` at startup (never overwritten by fallback bind, R09). */
  private initialSavedPort: number | null = null;
  private starting: Promise<number | null> | null = null;
  private closed = false;
  private proxyEnvPromise: Promise<Record<string, string>> | null = null;
  private proxyCacheEpoch = 0;
  private proxyReadAt = 0;
  private saving: Promise<void> = Promise.resolve();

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
    this.stateFile = options.stateFile;
    this.scopeKey = options.scopeKey;
    this.rebindDelaysMs = options.rebindDelaysMs ?? REBIND_DELAYS_MS;
    this.portRanges = options.portRanges ?? (() => systemPortRanges(this.platform));
    this.resolveSystemProxy = options.resolveSystemProxy ?? (() => agyProxyEnvironment(this.platform, this.env));
    this.connectTimeoutMs = options.upstreamTimeoutMs ?? CONNECT_TIMEOUT_MS;
    this.responseTimeoutMs = options.upstreamTimeoutMs ?? MAX_DURATION_MS;
    this.disabled = options.disabled === true || envLookup(this.env, "NEX_DISABLE_STREAM_OBSERVER", this.platform) === "1";
    this.onTelemetry = options.onTelemetry;
    this.log = options.log;
    if (!this.disabled) this.loadState();
  }

  /** Whether launches go through this relay at all. */
  get enabled(): boolean {
    return !this.disabled;
  }

  /** Effective directory where finalized timing metrics are appended. */
  getMetricsDir(): string {
    return this.metricsDir;
  }

  /** Invalidates cached system proxy settings so subsequent NEW requests re-read the OS proxy (R09).
   * Never disturbs already-connected in-flight upstream requests or SSE streams. */
  invalidateProxyCache(): void {
    this.proxyCacheEpoch += 1;
    this.proxyEnvPromise = null;
  }

  /** Starts serving now (on the saved port when it can) instead of at the first launch: sessions that
   * outlived the previous client are already calling it. Resolves to the port, or null without a relay. */
  listen(): Promise<number | null> {
    return this.ensurePort();
  }

  /** Reports whether this observer reclaimed its persisted `relay.json` endpoint for surviving terminals (R09). */
  endpointStatus(): StreamObserverEndpointStatus {
    if (this.disabled) {
      return {
        enabled: false,
        listening: false,
        expectedPort: null,
        actualPort: null,
        expectedAddress: null,
        actualAddress: null,
        reclaimed: true,
        hasPersistedRoutes: false,
      };
    }
    const listening = this.server !== null && this.port !== null && !this.closed;
    const expectedPort = this.initialSavedPort;
    const actualPort = listening ? this.port : null;
    const reclaimed = expectedPort !== null ? listening && actualPort === expectedPort : listening;
    return {
      enabled: true,
      listening,
      expectedPort,
      actualPort,
      expectedAddress: expectedPort !== null ? `http://127.0.0.1:${expectedPort}` : null,
      actualAddress: actualPort !== null ? `http://127.0.0.1:${actualPort}` : null,
      reclaimed,
      hasPersistedRoutes: this.routesByToken.size > 0,
    };
  }

  /** Whether a CLI launched for `ref` against `port` still reaches its upstream through this relay. */
  routeState(ref: CliSessionRef, port: number): RelayRouteState {
    if (this.disabled || this.closed) return "stale";
    if (this.port === null) return this.starting ? "pending" : "stale";
    const token = this.tokenByRef.get(ref);
    return this.port === port && token !== undefined && this.routesByToken.has(token) ? "ok" : "stale";
  }

  /** Returns the Claude `--settings` file recorded for `ref`, if any. */
  settingsFileFor(ref: CliSessionRef): string | undefined {
    const token = this.tokenByRef.get(ref);
    if (!token) return undefined;
    const route = this.routesByToken.get(token);
    if (!route || route.engine !== "claude") return undefined;
    return this.routeSettingsFile(token, route);
  }

  private routeSettingsFile(token: string, route: SessionRoute): string {
    if (route.settingsFile && path.basename(route.settingsFile) === `claude-${token}.json`) {
      return route.settingsFile;
    }
    return path.join(this.settingsDir, `claude-${token}.json`);
  }

  private sameFilePath(a: string, b: string): boolean {
    if (this.platform === "win32") {
      return path.win32.resolve(a).toLowerCase() === path.win32.resolve(b).toLowerCase();
    }
    return path.resolve(a) === path.resolve(b);
  }

  private async ensurePort(): Promise<number | null> {
    if (this.disabled || this.closed) return null;
    if (this.port !== null) return this.port;
    this.starting ??= this.bind().then((port) => {
      // a failed bind is tried again by the next launch
      if (port === null) this.starting = null;
      return port;
    });
    return this.starting;
  }

  /** Binds the saved port (waiting out a previous process that still holds it), else any free one.
   * Null when nothing can be bound: launches then talk to their upstream directly. */
  private async bind(): Promise<number | null> {
    const saved = this.savedPort;
    if (saved !== null) {
      for (const delay of this.rebindDelaysMs) {
        if (delay) await new Promise((resolve) => setTimeout(resolve, delay).unref?.());
        if (this.closed) return null;
        const attempt = await this.listenOn(saved);
        if ("server" in attempt) return this.adopt(attempt.server, saved);
        if (attempt.code !== "EADDRINUSE") break;
      }
      this.log?.("warn", `stream observer could not take back port ${saved}; sessions launched on it restart at their next message`);
    }
    // A port kept for good is chosen where outgoing connections and system reservations do not reach.
    if (this.stateFile) {
      const ranges = await this.portRanges().catch(() => null);
      for (const port of ranges ? quietPortCandidates(ranges, QUIET_PORT_TRIES) : []) {
        if (this.closed) return null;
        const attempt = await this.listenOn(port);
        if ("server" in attempt) return this.adopt(attempt.server, port);
      }
    }
    if (this.closed) return null;
    const attempt = await this.listenOn(0);
    if (!("server" in attempt)) {
      this.log?.("warn", `stream observer failed to bind: ${attempt.code}`);
      return null;
    }
    const address = attempt.server.address() as AddressInfo | null;
    if (!address || typeof address.port !== "number") {
      attempt.server.close();
      return null;
    }
    return this.adopt(attempt.server, address.port);
  }

  private listenOn(port: number): Promise<{ server: http.Server } | { code: string }> {
    return new Promise((resolve) => {
      const server = http.createServer((req, res) => {
        void this.handleRequest(req, res);
      });
      const onError = (error: NodeJS.ErrnoException) => resolve({ code: error.code ?? String(error) });
      server.once("error", onError);
      server.listen(port, "127.0.0.1", () => {
        server.off("error", onError);
        server.on("error", (error) => this.log?.("warn", `stream observer error: ${String(error)}`));
        resolve({ server });
      });
    });
  }

  private adopt(server: http.Server, port: number): number | null {
    if (this.closed) {
      server.close();
      return null;
    }
    server.unref();
    this.server = server;
    this.port = port;
    if (this.savedPort !== port) {
      this.savedPort = port;
      this.saveState();
    }
    return port;
  }

  private loadState(): void {
    if (!this.stateFile) return;
    let state: RelayState;
    try {
      state = JSON.parse(readFileSync(this.stateFile, "utf8")) as RelayState;
    } catch {
      return; // first run, or unreadable: start empty
    }
    if (!state || typeof state !== "object" || state.version !== 1) return;
    if (this.scopeKey && state.scopeKey !== this.scopeKey) {
      this.log?.("warn", "ignored stream observer relay state belonging to a different or unverified scope");
      return;
    }
    if (Number.isInteger(state.port) && (state.port as number) > 0 && (state.port as number) < 65536) {
      this.savedPort = state.port as number;
      this.initialSavedPort = state.port as number;
    }
    const cutoff = Date.now() - ROUTE_TTL_MS;
    const routes = Object.entries(state.routes && typeof state.routes === "object" ? state.routes : {})
      .filter(([token, route]) => /^[a-f0-9]+$/.test(token) && isSessionRoute(route))
      .sort((a, b) => b[1].at - a[1].at);
    const forgotten: Array<[string, SessionRoute]> = [];
    for (const [index, [token, route]] of routes.entries()) {
      if (route.at < cutoff || index >= MAX_ROUTES || this.tokenByRef.has(route.ref)) {
        forgotten.push([token, route]);
        continue;
      }
      this.routesByToken.set(token, route);
      this.tokenByRef.set(route.ref, token);
    }
    if (forgotten.length) {
      this.saving = this.saving.then(async () => {
        await Promise.allSettled(forgotten.map(([token, route]) => rm(this.routeSettingsFile(token, route), { force: true })));
      });
      this.saveState();
    }
  }

  /** Writes the port and routes atomically, one write at a time. Never throws. */
  private saveState(): void {
    const file = this.stateFile;
    if (!file || this.disabled) return;
    const state: RelayState = {
      version: 1,
      ...(this.scopeKey ? { scopeKey: this.scopeKey } : {}),
      ...(this.savedPort !== null ? { port: this.savedPort } : {}),
      routes: Object.fromEntries(this.routesByToken),
    };
    const body = JSON.stringify(state);
    this.saving = this.saving.then(async () => {
      const temp = `${file}.${process.pid}.tmp`;
      try {
        await mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
        await writeFile(temp, body, { encoding: "utf8", mode: 0o600 });
        await rename(temp, file);
      } catch (error) {
        this.log?.("warn", `stream observer could not save its routes: ${String(error)}`);
        await rm(temp, { force: true }).catch(() => undefined);
      }
    });
  }

  /** Returns zero-config env + CLI flag overrides for a NexBot-launched CLI session.
   * For Claude Code, reads settings.json to preserve custom `env.ANTHROPIC_BASE_URL` upstreams
   * and passes `--settings <file>` so user/project settings.json does not overwrite the observer URL. */
  async sessionLaunchFor(
    engine: CliEngine,
    nativeId: string,
    childEnv: NodeJS.ProcessEnv,
    context?: ObserverLaunchContext,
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
    const existingToken = this.tokenByRef.get(ref);
    const previousRoute = existingToken ? this.routesByToken.get(existingToken) : undefined;
    const previousSettingsFile = existingToken && previousRoute?.engine === "claude"
      ? this.routeSettingsFile(existingToken, previousRoute)
      : undefined;
    const token = existingToken ?? randomBytes(12).toString("hex");

    const claudeConfigDir = context?.claudeConfigDir?.trim() ||
      envLookup(childEnv, "CLAUDE_CONFIG_DIR", this.platform)?.trim() ||
      path.join(this.homedir, ".claude");
    const claudeSettings = engine === "claude" ? readClaudeSettingsEnv(claudeConfigDir, context?.cwd) : {};

    const anthropicUpstream = sanitizeBaseUrl(
      context?.anthropicBaseUrl || claudeSettings.anthropicBaseUrl || envLookup(childEnv, "ANTHROPIC_BASE_URL", this.platform),
      DEFAULT_ANTHROPIC_UPSTREAM,
    );
    const openaiUpstream = sanitizeBaseUrl(
      envLookup(childEnv, "OPENAI_BASE_URL", this.platform),
      DEFAULT_OPENAI_UPSTREAM,
    );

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
      let settingsFile: string | undefined;
      try {
        const settingsDir = context?.settingsDir ?? this.settingsDir;
        await mkdir(settingsDir, { recursive: true, mode: 0o700 });
        const targetFile = path.join(settingsDir, `claude-${token}.json`);
        await writeFile(targetFile, JSON.stringify({ env: settingsEnv }), { encoding: "utf8", mode: 0o600 });
        settingsFile = targetFile;
        this.createdSettingsFiles.add(targetFile);
        argv.push("--settings", targetFile);
      } catch (err) {
        // Without its settings file an API account would quietly run on the signed-in one.
        if (context?.anthropicBaseUrl) throw err;
        this.log?.("debug", `stream observer claude settings write failed: ${String(err)}`);
      }
      if (previousSettingsFile && (!settingsFile || !this.sameFilePath(previousSettingsFile, settingsFile))) {
        this.createdSettingsFiles.delete(previousSettingsFile);
        await rm(previousSettingsFile, { force: true }).catch(() => undefined);
      }
      this.tokenByRef.set(ref, token);
      this.routesByToken.set(token, {
        ref,
        engine,
        nativeId,
        anthropicUpstream,
        openaiUpstream,
        port,
        at: Date.now(),
        ...(settingsFile ? { settingsFile } : {}),
        claudeConfigDir,
        ...(context?.cwd ? { cwd: context.cwd } : {}),
      });
      this.saveState();
      return { env, argv, port };
    }
    this.tokenByRef.set(ref, token);
    this.routesByToken.set(token, { ref, engine, nativeId, anthropicUpstream, openaiUpstream, port, at: Date.now() });
    this.saveState();
    return {
      env: {
        OPENAI_BASE_URL: `http://127.0.0.1:${port}/s/${token}/openai`,
        NO_PROXY: nextNoProxy,
        no_proxy: nextNoProxy,
      },
      argv: [],
      port,
    };
  }

  /** Returns zero-config env overrides for a NexBot-launched CLI session, or `{}` if unsupported/unavailable. */
  async sessionEnvFor(
    engine: CliEngine,
    nativeId: string,
    childEnv: NodeJS.ProcessEnv,
    context?: ObserverLaunchContext,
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
    info: { engine: "agy" | "zcode" | "pi"; nativeId: string; model?: string; text: string; turnStartedAt?: number },
  ): void {
    if (this.closed || !info.text) return;
    const now = Date.now();
    const tokens = estimateChunkTokens(info.text);
    const existing = this.externalStreams.get(ref);

    if (existing && now - existing.lastChunkAt > EXTERNAL_STALL_MS) {
      this.finishExternalStream(ref, { persistToDisk: existing.engine === "agy" || existing.engine === "pi" });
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

  /** Stops serving. With a state file the routes and each Claude `--settings` file stay: the sessions keep
   * running in their terminals and the next client serves them again. */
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
    const files = this.stateFile ? [] : [...this.createdSettingsFiles];
    this.createdSettingsFiles.clear();
    await Promise.allSettled(files.map((file) => rm(file, { force: true })));
    await this.saving;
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

  private async systemProxy(): Promise<Record<string, string>> {
    if (this.platform !== "win32" && this.platform !== "darwin") return {};
    if (this.platform === "darwin" && Date.now() - this.proxyReadAt > MAC_PROXY_TTL_MS) this.invalidateProxyCache();
    const epoch = this.proxyCacheEpoch;
    let pending = this.proxyEnvPromise;
    if (!pending) {
      pending = Promise.resolve()
        .then(() => this.resolveSystemProxy())
        .catch(() => ({}));
      this.proxyReadAt = Date.now();
      if (this.proxyCacheEpoch === epoch) this.proxyEnvPromise = pending;
    }
    const proxy = await pending;
    if (this.proxyCacheEpoch !== epoch && this.proxyEnvPromise === pending) this.proxyEnvPromise = null;
    return proxy;
  }

  /** The proxy this session's CLI would use without the relay. Its request reaches us over loopback, so whatever it was
   * told is lost unless read here, in the CLI's own order: the system proxy a launch passes with `--settings`, then its
   * settings files, then the environment. */
  private async resolveUpstreamProxy(targetUrl: URL, route: SessionRoute): Promise<URL | null> {
    if (isLoopbackHost(targetUrl.hostname)) return null;
    const vars = effectiveProxyVars([
      await this.systemProxy(),
      ...(route.engine === "claude" ? claudeSettingsEnvs(route.claudeConfigDir ?? path.join(this.homedir, ".claude"), route.cwd) : []),
      this.env,
    ]);
    if (bypassesProxy(targetUrl, vars.NO_PROXY)) return null;
    const named = targetUrl.protocol === "https:"
      ? [vars.HTTPS_PROXY, vars.ALL_PROXY, vars.HTTP_PROXY]
      : [vars.HTTP_PROXY, vars.ALL_PROXY];
    return named.map(parseProxyUrl).find((proxy) => proxy !== null) ?? null;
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
      const proxyUrl = await this.resolveUpstreamProxy(targetUrl, route);
      const isHttps = targetUrl.protocol === "https:";
      const targetPort = Number(targetUrl.port) || (isHttps ? 443 : 80);

      if (isHttps && proxyUrl) {
        const tlsSocket = await openConnectTunnel(proxyUrl, targetUrl.hostname, targetPort, this.connectTimeoutMs);
        upstreamReq = https.request({
          hostname: targetUrl.hostname,
          port: targetPort,
          path: `${targetUrl.pathname}${targetUrl.search}`,
          method: clientReq.method,
          headers: forwardHeaders,
          // No `agent`, not even `false`: Node then makes its own and connects directly, past the tunnel.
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
      this.invalidateProxyCache();
      this.log?.("debug", `stream observer upstream connect error: ${String(err)}`);
      if (!clientRes.headersSent) clientRes.writeHead(502);
      clientRes.end();
      return;
    }

    let gotResponse = false;
    const onResponse = (upstreamRes: IncomingMessage) => {
      gotResponse = true;
      upstreamReq.setTimeout(0);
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
        (liveTps, ttftMs) => {
          if (this.closed) return;
          this.updateLive(route.ref, streamId, liveTps, ttftMs);
        },
        () => {
          if (this.closed) return;
          this.clearStreaming(route.ref, streamId);
        },
        (sample) => {
          // Guard in-flight SSE responses against emitting telemetry or appending metrics after close/scope switch (P1.11).
          if (this.closed) return;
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

    const connecting = setTimeout(() => upstreamReq.destroy(new Error("upstream connect timed out")), this.connectTimeoutMs);
    upstreamReq.once("socket", (socket) => {
      // A tunnel and a kept-alive socket are connected already.
      if (!socket.connecting) clearTimeout(connecting);
      else socket.once(targetUrl.protocol === "https:" ? "secureConnect" : "connect", () => clearTimeout(connecting));
    });
    upstreamReq.once("close", () => clearTimeout(connecting));
    // The CLI gave up or was stopped before the first word.
    clientRes.once("close", () => { if (!clientRes.writableEnded) upstreamReq.destroy(); });

    upstreamReq.setTimeout(this.responseTimeoutMs, () => {
      if (!gotResponse) {
        this.invalidateProxyCache();
        upstreamReq.destroy(new Error("upstream request timed out"));
      }
    });
    upstreamReq.on("response", onResponse);
    upstreamReq.on("error", (err) => {
      if (!gotResponse) this.invalidateProxyCache();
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
    if (this.closed) return;
    const fileName = harnessFileFor(entry.engine);
    if (!fileName) return;
    const targetMetricsDir = this.metricsDir;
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
      ...(this.scopeKey ? { scope_key: this.scopeKey } : {}),
    };
    try {
      if (this.closed) return;
      await mkdir(targetMetricsDir, { recursive: true });
      const file = path.join(targetMetricsDir, fileName);
      await rotateMetricsFile(file);
      if (this.closed) return;
      await appendFile(file, `${JSON.stringify(record)}\n`, "utf8");
    } catch {
      // Never disrupt active sessions if local metrics disk write fails.
    }
  }
}
