import { createServer, type IncomingHttpHeaders, type IncomingMessage, type ServerResponse } from "node:http";
import { randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { chmod, mkdir, readFile } from "node:fs/promises";
import path from "node:path";
import { Transform, type TransformCallback } from "node:stream";
import { pipeline } from "node:stream/promises";
import { EnvHttpProxyAgent, request } from "undici";
import { cliAgyPoolGatewayUrl } from "../../../shared/cli-accounts.ts";
import { writeFileAtomicIfChanged } from "../../atomic.ts";
import { getEnvVar } from "./account-env.ts";
import { systemProxyEnvironment } from "./system-proxy.ts";

const BODY_LIMIT = 64 * 1024 * 1024;
const CONTROL_BODY_LIMIT = 64 * 1024;
const CONTROL_TIMEOUT_MS = 15_000;
const HEARTBEAT_TIMEOUT_MS = 10_000;
const DEFAULT_FORWARD_HEADERS_TIMEOUT_MS = 10 * 60_000;
const DEFAULT_TARGET_HOST = "daily-cloudcode-pa.googleapis.com";
const LOOPBACK_NO_PROXY = ["localhost", "127.0.0.1", "::1"];

const DROP_REQUEST_HEADERS = new Set([
  "connection",
  "proxy-connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authorization",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "host",
  "content-length",
  "authorization",
  "cookie",
  "origin",
  "forwarded",
  "x-real-ip",
]);

const DROP_RESPONSE_HEADERS = new Set([
  "connection",
  "proxy-connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authorization",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "content-length",
]);

export type AgyPoolFailure = "revoked" | "unreachable" | "exhausted";

export class AgyPoolError extends Error {
  constructor(
    readonly failure: AgyPoolFailure | "invalid" | "not_pool" | "disabled",
    message: string,
  ) {
    super(message);
  }
}

export interface AgyPoolRegistration {
  gatewayUrl: string;
  machineId: string;
  machineToken: string;
}

export interface AgyPoolRequestOptions {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  proxyEnv?: Record<string, string>;
  systemProxy?: (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) => Promise<Record<string, string>>;
  timeoutMs?: number;
  signal?: AbortSignal;
}

export interface AgyPoolProxyOptions extends AgyPoolRequestOptions {
  /** Response-header timeout for forwarded requests (stream body itself has no total timeout). */
  headersTimeoutMs?: number;
  /** Interval for background machine heartbeats (0 disables periodic heartbeats). */
  heartbeatIntervalMs?: number;
  onError?: (error: AgyPoolError) => void;
  onRecovered?: () => void;
}

class BodyTooLargeError extends Error {
  constructor() {
    super("请求体超过 64 MB");
  }
}

class BoundedBodyTransform extends Transform {
  private total = 0;

  constructor(private readonly maxBytes: number) {
    super();
  }

  override _transform(chunk: Buffer | Uint8Array | string, encoding: BufferEncoding, callback: TransformCallback): void {
    const buf = typeof chunk === "string" ? Buffer.from(chunk, encoding) : chunk;
    this.total += buf.byteLength;
    if (this.total > this.maxBytes) {
      callback(new BodyTooLargeError());
      return;
    }
    callback(null, buf);
  }
}

function poolError(status: number, message = "账号池请求失败"): AgyPoolError {
  if (status === 401) return new AgyPoolError("revoked", "账号池令牌已失效，请重新接入");
  if (status === 429) return new AgyPoolError("exhausted", "账号池额度已用尽，请稍后重试");
  return new AgyPoolError("unreachable", message);
}

function endpoint(base: string, suffix: string): string {
  return `${base.replace(/\/+$/, "")}${suffix}`;
}

function connectionListedHeaders(headers: IncomingHttpHeaders | Record<string, string | string[] | undefined>): Set<string> {
  const drop = new Set<string>();
  const raw = headers.connection ?? headers.Connection;
  const list = Array.isArray(raw) ? raw : raw ? [raw] : [];
  for (const value of list) {
    for (const part of value.split(",")) {
      const name = part.trim().toLowerCase();
      if (name) drop.add(name);
    }
  }
  return drop;
}

function hasBrowserHeaders(headers: IncomingHttpHeaders): boolean {
  for (const key of Object.keys(headers)) {
    const lower = key.toLowerCase();
    if (lower === "origin" || lower.startsWith("sec-fetch-")) return true;
  }
  return false;
}

function isLoopbackHost(hostHeader: string | undefined, expectedPort: number): boolean {
  if (!hostHeader) return false;
  const trimmed = hostHeader.trim().toLowerCase();
  const match = /^(\[::1\]|127\.0\.0\.1|localhost)(?::(\d{1,5}))?$/.exec(trimmed);
  if (!match) return false;
  if (match[2] !== undefined && Number(match[2]) !== expectedPort) return false;
  return true;
}

function sanitizeForwardRequestHeaders(
  incoming: IncomingHttpHeaders,
  token: string,
  sessionId: string,
  targetHost: string,
  targetPath: string,
): Record<string, string | string[]> {
  const connDrop = connectionListedHeaders(incoming);
  const out: Record<string, string | string[]> = {};
  for (const [key, value] of Object.entries(incoming)) {
    if (value === undefined) continue;
    const lower = key.toLowerCase();
    if (
      DROP_REQUEST_HEADERS.has(lower)
      || connDrop.has(lower)
      || lower.startsWith("sec-fetch-")
      || lower.startsWith("x-agy-")
      || lower.startsWith("x-forwarded-")
    ) {
      continue;
    }
    out[lower] = Array.isArray(value) ? [...value] : value;
  }
  out.authorization = `Bearer ${token}`;
  out["x-agy-session"] = sessionId;
  out["x-agy-target-host"] = targetHost;
  out["x-agy-target-path"] = targetPath;
  return out;
}

function sanitizeForwardResponseHeaders(
  upstream: Record<string, string | string[] | undefined>,
): Record<string, string | string[]> {
  const connDrop = connectionListedHeaders(upstream);
  const out: Record<string, string | string[]> = {};
  for (const [key, value] of Object.entries(upstream)) {
    if (value === undefined) continue;
    const lower = key.toLowerCase();
    if (DROP_RESPONSE_HEADERS.has(lower) || connDrop.has(lower)) continue;
    out[lower] = Array.isArray(value) ? [...value] : value;
  }
  return out;
}

function mergeNoProxy(raw: string | undefined): string {
  const items = new Set<string>(LOOPBACK_NO_PROXY);
  if (raw) {
    for (const part of raw.split(",")) {
      const trimmed = part.trim();
      if (trimmed) items.add(trimmed);
    }
  }
  return [...items].join(",");
}

function httpProxyUrl(raw: string | undefined): string | undefined {
  const trimmed = raw?.trim();
  if (!trimmed) return undefined;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed.href : undefined;
  } catch {
    return undefined;
  }
}

async function resolveProxyConfig(opts: AgyPoolRequestOptions): Promise<{
  httpProxy?: string;
  httpsProxy?: string;
  noProxy: string;
}> {
  const platform = opts.platform ?? process.platform;
  const env = opts.env ?? process.env;
  const explicitHttp = httpProxyUrl(getEnvVar(env, "HTTP_PROXY", platform));
  const explicitHttps = httpProxyUrl(getEnvVar(env, "HTTPS_PROXY", platform));
  const explicitAll = httpProxyUrl(getEnvVar(env, "ALL_PROXY", platform));
  const explicitNoProxy = getEnvVar(env, "NO_PROXY", platform)?.trim() || undefined;

  let httpProxy = explicitHttp ?? explicitAll;
  let httpsProxy = explicitHttps ?? explicitAll ?? explicitHttp;
  let noProxy = explicitNoProxy;

  if (!httpProxy && !httpsProxy) {
    const resolved = opts.proxyEnv ?? await (opts.systemProxy ?? systemProxyEnvironment)(platform, env).catch(() => ({}));
    httpProxy = httpProxyUrl(getEnvVar(resolved, "HTTP_PROXY", platform));
    httpsProxy = httpProxyUrl(getEnvVar(resolved, "HTTPS_PROXY", platform)) ?? httpProxy;
    noProxy = getEnvVar(resolved, "NO_PROXY", platform)?.trim() || noProxy;
  }
  return {
    ...(httpProxy ? { httpProxy } : {}),
    ...(httpsProxy ? { httpsProxy } : {}),
    noProxy: mergeNoProxy(noProxy),
  };
}

async function createPoolDispatcher(
  opts: AgyPoolRequestOptions,
  timeouts: { headersTimeout: number; bodyTimeout: number },
): Promise<EnvHttpProxyAgent> {
  const proxy = await resolveProxyConfig(opts);
  return new EnvHttpProxyAgent({
    httpProxy: proxy.httpProxy,
    httpsProxy: proxy.httpsProxy,
    noProxy: proxy.noProxy,
    headersTimeout: timeouts.headersTimeout,
    bodyTimeout: timeouts.bodyTimeout,
  });
}

async function readBoundedText(body: AsyncIterable<Buffer | Uint8Array>, max = CONTROL_BODY_LIMIT): Promise<string> {
  const chunks: Buffer[] = [];
  let total = 0;
  for await (const raw of body) {
    const buf = Buffer.isBuffer(raw) ? raw : Buffer.from(raw);
    total += buf.byteLength;
    if (total > max) throw new AgyPoolError("invalid", "账号池响应过大");
    chunks.push(buf);
  }
  return Buffer.concat(chunks, total).toString("utf8");
}

function normalizeRequestOptions(arg?: NodeJS.ProcessEnv | AgyPoolRequestOptions): AgyPoolRequestOptions {
  if (!arg) return {};
  const rec = arg as Record<string, unknown>;
  if (
    "env" in rec
    || "platform" in rec
    || "proxyEnv" in rec
    || "systemProxy" in rec
    || "timeoutMs" in rec
    || "signal" in rec
  ) {
    return arg as AgyPoolRequestOptions;
  }
  return { env: arg as NodeJS.ProcessEnv };
}

export function validateAgyPoolGatewayUrl(value: string): string {
  const parsed = cliAgyPoolGatewayUrl(value);
  if (!parsed) throw new AgyPoolError("invalid", "账号池地址必须是 HTTPS，本机回环地址可使用 HTTP");
  return parsed;
}

async function controlRequest(
  url: string,
  init: { method: "GET" | "POST"; headers?: Record<string, string>; body?: string },
  opts: AgyPoolRequestOptions,
  defaultTimeoutMs = CONTROL_TIMEOUT_MS,
  sharedDispatcher?: EnvHttpProxyAgent,
): Promise<{ statusCode: number; text: string }> {
  const timeoutMs = opts.timeoutMs ?? defaultTimeoutMs;
  const dispatcher = sharedDispatcher ?? await createPoolDispatcher(opts, { headersTimeout: timeoutMs, bodyTimeout: timeoutMs });
  try {
    const response = await request(url, {
      method: init.method,
      headers: init.headers,
      body: init.body,
      dispatcher,
      headersTimeout: timeoutMs,
      bodyTimeout: timeoutMs,
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
    if (response.statusCode >= 300 && response.statusCode < 400) {
      await response.body.dump().catch(() => {});
      throw new AgyPoolError("unreachable", "账号池地址不支持重定向");
    }
    const text = await readBoundedText(response.body);
    return { statusCode: response.statusCode, text };
  } catch (error) {
    if (error instanceof AgyPoolError) throw error;
    throw new AgyPoolError("unreachable", "账号池无法连接");
  } finally {
    if (!sharedDispatcher) await dispatcher.close().catch(() => {});
  }
}

export async function checkAgyPoolGateway(
  gatewayUrl: string,
  envOrOpts?: NodeJS.ProcessEnv | AgyPoolRequestOptions,
): Promise<void> {
  const opts = normalizeRequestOptions(envOrOpts);
  const base = validateAgyPoolGatewayUrl(gatewayUrl);
  const response = await controlRequest(
    endpoint(base, "/gateway/v1/health"),
    { method: "GET", headers: { accept: "application/json" } },
    opts,
  );
  if (response.statusCode === 404) throw new AgyPoolError("not_pool", "这个地址不是账号池");
  if (response.statusCode === 403) throw new AgyPoolError("disabled", "账号池未开启远程网关");
  if (response.statusCode < 200 || response.statusCode >= 300) {
    throw poolError(response.statusCode, "账号池无法连接");
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(response.text);
  } catch {
    throw new AgyPoolError("not_pool", "这个地址不是账号池");
  }
  const row = parsed && typeof parsed === "object" && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : null;
  if (!row || row.ok !== true) throw new AgyPoolError("not_pool", "这个地址不是账号池");
  if (row.remote === false) throw new AgyPoolError("disabled", "账号池未开启远程网关");
}

export async function checkAgyPoolRegistration(
  registration: AgyPoolRegistration,
  envOrOpts?: NodeJS.ProcessEnv | AgyPoolRequestOptions,
  sharedDispatcher?: EnvHttpProxyAgent,
): Promise<void> {
  const opts = normalizeRequestOptions(envOrOpts);
  const base = validateAgyPoolGatewayUrl(registration.gatewayUrl);
  const response = await controlRequest(
    endpoint(base, "/gateway/v1/heartbeat"),
    {
      method: "POST",
      headers: {
        authorization: `Bearer ${registration.machineToken}`,
        "content-type": "application/json",
        accept: "application/json",
      },
      body: JSON.stringify({ machine_id: registration.machineId }),
    },
    opts,
    HEARTBEAT_TIMEOUT_MS,
    sharedDispatcher,
  );
  if (response.statusCode < 200 || response.statusCode >= 300) {
    throw poolError(response.statusCode, "账号池无法连接");
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(response.text);
  } catch {
    throw new AgyPoolError("invalid", "账号池返回格式无效");
  }
  const row = parsed && typeof parsed === "object" && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : null;
  if (!row || row.ok !== true) throw new AgyPoolError("unreachable", "账号池心跳校验失败");
  if (typeof row.machine_id === "string" && row.machine_id && row.machine_id !== registration.machineId) {
    throw new AgyPoolError("revoked", "账号池机器身份不匹配，请重新接入");
  }
}

export async function registerAgyPool(
  gatewayUrl: string,
  accessCode: string,
  name: string,
  envOrOpts?: NodeJS.ProcessEnv | AgyPoolRequestOptions,
): Promise<AgyPoolRegistration> {
  const opts = normalizeRequestOptions(envOrOpts);
  const base = validateAgyPoolGatewayUrl(gatewayUrl);
  await checkAgyPoolGateway(base, opts);
  const response = await controlRequest(
    endpoint(base, "/gateway/v1/register"),
    {
      method: "POST",
      headers: { "content-type": "application/json", accept: "application/json" },
      body: JSON.stringify({ token: accessCode, name }),
    },
    opts,
  );
  if (response.statusCode === 404 || response.statusCode === 403) {
    throw new AgyPoolError("disabled", "账号池未开启远程网关");
  }
  if (response.statusCode === 401) {
    throw new AgyPoolError("invalid", "接入码无效或已使用");
  }
  if (response.statusCode < 200 || response.statusCode >= 300) {
    throw poolError(response.statusCode, "接入码无效或已使用");
  }
  let body: unknown;
  try {
    body = JSON.parse(response.text);
  } catch {
    throw new AgyPoolError("invalid", "账号池返回格式无效");
  }
  const row = body && typeof body === "object" && !Array.isArray(body) ? (body as Record<string, unknown>) : {};
  if (typeof row.machine_id !== "string" || typeof row.machine_token !== "string" || !row.machine_id || !row.machine_token) {
    throw new AgyPoolError("invalid", "账号池返回格式无效");
  }
  return { gatewayUrl: base, machineId: row.machine_id, machineToken: row.machine_token };
}

function stripUtf8Bom(text: string): string {
  return text.replace(/^\uFEFF/, "");
}

/** Read-only inspection of `~/.config/agy-rotate-client/` on this machine. Never mutates it. */
export async function readImportedAgyPool(home: string): Promise<AgyPoolRegistration | null> {
  const root = path.join(home, ".config", "agy-rotate-client");
  try {
    const raw = JSON.parse(stripUtf8Bom(await readFile(path.join(root, "config.json"), "utf8"))) as Record<string, unknown>;
    const gatewayUrl = validateAgyPoolGatewayUrl(typeof raw.server === "string" ? raw.server : "");
    const machineId = typeof raw.machine_id === "string" ? raw.machine_id.trim() : "";
    const machineToken = stripUtf8Bom(await readFile(path.join(root, "machine.token"), "utf8")).trim();
    if (!machineId || !machineToken) return null;
    return { gatewayUrl, machineId, machineToken };
  } catch {
    return null;
  }
}

export async function saveAgyPoolToken(file: string, registration: AgyPoolRegistration): Promise<void> {
  await mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
  writeFileAtomicIfChanged(file, JSON.stringify(registration), { mode: 0o600 });
  if (process.platform !== "win32") await chmod(file, 0o600).catch(() => {});
}

export async function loadAgyPoolToken(file: string): Promise<AgyPoolRegistration | null> {
  try {
    const value = JSON.parse(stripUtf8Bom(await readFile(file, "utf8"))) as Record<string, unknown>;
    if (typeof value.gatewayUrl !== "string" || typeof value.machineId !== "string" || typeof value.machineToken !== "string") return null;
    return {
      gatewayUrl: validateAgyPoolGatewayUrl(value.gatewayUrl),
      machineId: value.machineId,
      machineToken: value.machineToken,
    };
  } catch {
    return null;
  }
}

export class AgyPoolProxy {
  private readonly server = createServer((req, res) => void this.forward(req, res));
  private readonly pathToken = randomBytes(16).toString("hex");
  private readonly pathTokenBuf = Buffer.from(this.pathToken, "utf8");
  private readonly opts: AgyPoolProxyOptions;
  private dispatcher?: EnvHttpProxyAgent;
  private port = 0;
  private heartbeat?: NodeJS.Timeout;
  private closed = false;
  private _lastError?: AgyPoolError;

  constructor(
    private readonly registration: AgyPoolRegistration,
    private sessionId: string,
    envOrOpts: NodeJS.ProcessEnv | AgyPoolProxyOptions = process.env,
  ) {
    this.opts = normalizeRequestOptions(envOrOpts) as AgyPoolProxyOptions;
  }

  setSessionId(sessionId: string): void {
    if (sessionId) this.sessionId = sessionId;
  }

  lastError(): AgyPoolError | undefined {
    return this._lastError;
  }

  clearLastError(): void {
    this._lastError = undefined;
  }

  private recordError(error: AgyPoolError): void {
    this._lastError = error;
    this.opts.onError?.(error);
    if (this.server.listenerCount("agyPoolError") > 0) {
      this.server.emit("agyPoolError", error);
    }
  }

  private recordRecovered(): void {
    const hadError = this._lastError !== undefined;
    this._lastError = undefined;
    if (hadError) this.opts.onRecovered?.();
  }

  async listen(): Promise<string> {
    const headersTimeout = this.opts.headersTimeoutMs ?? DEFAULT_FORWARD_HEADERS_TIMEOUT_MS;
    this.dispatcher = await createPoolDispatcher(this.opts, { headersTimeout, bodyTimeout: 0 });
    await new Promise<void>((resolve, reject) => {
      this.server.once("error", reject);
      this.server.listen(0, "127.0.0.1", () => {
        this.server.removeListener("error", reject);
        this.port = (this.server.address() as { port: number }).port;
        this.server.unref();
        resolve();
      });
    });
    const intervalMs = this.opts.heartbeatIntervalMs ?? 60_000;
    if (intervalMs > 0) {
      this.heartbeat = setInterval(() => void this.sendHeartbeat(), intervalMs);
      this.heartbeat.unref();
      void this.sendHeartbeat();
    }
    return `http://127.0.0.1:${this.port}/p/${this.pathToken}`;
  }

  private async sendHeartbeat(): Promise<void> {
    if (this.closed || !this.dispatcher) return;
    try {
      await checkAgyPoolRegistration(this.registration, this.opts, this.dispatcher);
      this.recordRecovered();
    } catch (error) {
      if (error instanceof AgyPoolError) this.recordError(error);
    }
  }

  private stripAuthorizedPath(rawUrl: string | undefined): string | null {
    if (!rawUrl || !rawUrl.startsWith("/p/")) return null;
    const afterPrefix = rawUrl.slice(3);
    const sepIndex = afterPrefix.search(/[/?]/);
    const candidate = sepIndex === -1 ? afterPrefix : afterPrefix.slice(0, sepIndex);
    const candidateBuf = Buffer.from(candidate, "utf8");
    if (candidateBuf.length !== this.pathTokenBuf.length || !timingSafeEqual(candidateBuf, this.pathTokenBuf)) {
      return null;
    }
    if (sepIndex === -1) return "/";
    const rest = afterPrefix.slice(sepIndex);
    return rest.startsWith("/") ? rest : `/${rest}`;
  }

  private async forward(req: IncomingMessage, res: ServerResponse): Promise<void> {
    if (this.closed || !this.dispatcher) {
      res.writeHead(503).end();
      return;
    }
    if (hasBrowserHeaders(req.headers) || !isLoopbackHost(req.headers.host, this.port)) {
      res.writeHead(403, { "content-type": "application/json; charset=utf-8" }).end(JSON.stringify({ error: "forbidden" }));
      return;
    }
    const targetPath = this.stripAuthorizedPath(req.url);
    if (!targetPath) {
      res.writeHead(403, { "content-type": "application/json; charset=utf-8" }).end(JSON.stringify({ error: "forbidden" }));
      return;
    }
    const declaredLength = req.headers["content-length"] ? Number(req.headers["content-length"]) : NaN;
    if (Number.isFinite(declaredLength) && declaredLength > BODY_LIMIT) {
      res.writeHead(413, { "content-type": "text/plain; charset=utf-8" }).end("请求体超过 64 MB");
      req.resume();
      return;
    }

    const controller = new AbortController();
    let clientGone = false;
    const abort = () => {
      if (clientGone) return;
      clientGone = true;
      controller.abort();
    };
    const onResClose = () => {
      if (!res.writableFinished) abort();
    };
    req.once("aborted", abort);
    res.once("close", onResClose);
    if (res.destroyed && !res.writableFinished) abort();

    const limiter = new BoundedBodyTransform(BODY_LIMIT);
    let tooLarge = false;
    const onPipeError = (error: unknown) => {
      if (error instanceof BodyTooLargeError) {
        tooLarge = true;
        abort();
        if (!res.headersSent) res.writeHead(413, { "content-type": "text/plain; charset=utf-8" }).end(error.message);
        req.destroy();
      }
    };
    limiter.on("error", onPipeError);
    req.on("error", (error) => {
      if (!limiter.destroyed) limiter.destroy(error);
    });
    req.pipe(limiter);

    try {
      const headers = sanitizeForwardRequestHeaders(
        req.headers,
        this.registration.machineToken,
        this.sessionId,
        DEFAULT_TARGET_HOST,
        targetPath,
      );
      const headersTimeout = this.opts.headersTimeoutMs ?? DEFAULT_FORWARD_HEADERS_TIMEOUT_MS;
      const upstream = await request(endpoint(this.registration.gatewayUrl, "/gateway/v1/forward"), {
        method: "POST",
        headers,
        body: limiter,
        dispatcher: this.dispatcher,
        headersTimeout,
        bodyTimeout: 0,
        signal: controller.signal,
      });

      if (upstream.statusCode >= 300 && upstream.statusCode < 400) {
        await upstream.body.dump().catch(() => {});
        const err = new AgyPoolError("unreachable", "账号池地址不支持重定向");
        this.recordError(err);
        if (!res.headersSent) res.writeHead(502, { "content-type": "text/plain; charset=utf-8" }).end(err.message);
        return;
      }

      if (upstream.statusCode === 401) {
        this.recordError(new AgyPoolError("revoked", "账号池令牌已失效，请重新接入"));
      } else if (upstream.statusCode === 429) {
        this.recordError(new AgyPoolError("exhausted", "账号池额度已用尽，请稍后重试"));
      } else if (upstream.statusCode >= 502 && upstream.statusCode <= 504) {
        this.recordError(new AgyPoolError("unreachable", "账号池无法连接"));
      } else if (upstream.statusCode >= 200 && upstream.statusCode < 300) {
        this.recordRecovered();
      }

      const outHeaders = sanitizeForwardResponseHeaders(upstream.headers);
      if (clientGone || res.destroyed) {
        upstream.body.destroy();
        return;
      }
      res.writeHead(upstream.statusCode, outHeaders);
      res.flushHeaders();
      await pipeline(upstream.body, res);
    } catch (error) {
      if (tooLarge || clientGone) return;
      if (error instanceof BodyTooLargeError) {
        if (!res.headersSent) res.writeHead(413, { "content-type": "text/plain; charset=utf-8" }).end(error.message);
        return;
      }
      const poolErr = error instanceof AgyPoolError ? error : new AgyPoolError("unreachable", "账号池无法连接");
      this.recordError(poolErr);
      if (res.headersSent || res.writableEnded) {
        res.destroy();
        return;
      }
      const status = poolErr.failure === "revoked" ? 401 : poolErr.failure === "exhausted" ? 429 : 502;
      res.writeHead(status, { "content-type": "text/plain; charset=utf-8" }).end(poolErr.message);
    } finally {
      req.off("aborted", abort);
      res.off("close", onResClose);
      limiter.off("error", onPipeError);
      if (!limiter.destroyed) limiter.destroy();
    }
  }

  async close(): Promise<void> {
    this.closed = true;
    if (this.heartbeat) clearInterval(this.heartbeat);
    this.server.closeAllConnections?.();
    await new Promise<void>((resolve) => this.server.close(() => resolve()));
    const d = this.dispatcher;
    this.dispatcher = undefined;
    if (d) await d.destroy().catch(() => {});
  }
}

export interface AgyPoolSessionProxy {
  endpoint: string;
  setSessionId?(sessionId: string): void;
  lastError?(): AgyPoolError | undefined;
  clearLastError?(): void;
  close(): Promise<void>;
}

export function agyPoolSessionId(accountId: string, nativeId?: string): string {
  return nativeId || `${accountId}:${randomUUID()}`;
}
