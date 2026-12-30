// Self-contained outbound SSRF/network policy guard for the standalone Rust Core pi-runner.
// Source semantics: server/personal-os/net-guard.ts.
// Avoids any top-level dependency on `undici`: uses `undici` lazily when present, and falls back
// to Node built-in `node:http` / `node:https` with the exact same DNS-pinned connect-time lookup.
import { lookup as dnsLookup } from "node:dns/promises";
import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { isIP, type LookupFunction } from "node:net";
import { Readable } from "node:stream";
import { createBrotliDecompress, createGunzip, createInflate } from "node:zlib";

export type HostLookup = (hostname: string) => Promise<Array<{ address: string; family?: number }>>;

const DEFAULT_DNS_TIMEOUT_MS = 10_000;
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);

/** Tagged error raised by SSRF / outbound network policy so callers can preserve it through transport error wrapping. */
export class PublicNetGuardError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "PublicNetGuardError";
  }
}

function unwrapGuardError(error: unknown): PublicNetGuardError | undefined {
  let current: unknown = error;
  for (let depth = 0; depth < 6 && current; depth++) {
    if (current instanceof PublicNetGuardError) return current;
    if (typeof current === "object" && "cause" in current) {
      current = (current as { cause?: unknown }).cause;
    } else {
      break;
    }
  }
  return undefined;
}

function parseIpv4(raw: string): [number, number, number, number] | undefined {
  if (isIP(raw) !== 4) return undefined;
  const parts = raw.split(".");
  if (parts.length !== 4) return undefined;
  const octets: number[] = [];
  for (const part of parts) {
    if (!/^(?:0|[1-9]\d{0,2})$/.test(part)) return undefined;
    const value = Number(part);
    if (value < 0 || value > 255) return undefined;
    octets.push(value);
  }
  return [octets[0]!, octets[1]!, octets[2]!, octets[3]!];
}

function parseIpv6Words(raw: string): number[] | undefined {
  if (!raw || raw.includes("%") || isIP(raw) !== 6) return undefined;
  const lower = raw.toLowerCase();
  const doubleColon = lower.indexOf("::");
  if (doubleColon !== -1 && lower.indexOf("::", doubleColon + 2) !== -1) return undefined;

  const parseSide = (side: string, allowIpv4Tail: boolean): number[] | undefined => {
    if (!side) return [];
    const tokens = side.split(":");
    const words: number[] = [];
    for (let i = 0; i < tokens.length; i++) {
      const token = tokens[i]!;
      if (allowIpv4Tail && i === tokens.length - 1 && token.includes(".")) {
        const ipv4 = parseIpv4(token);
        if (!ipv4) return undefined;
        words.push((ipv4[0] << 8) | ipv4[1], (ipv4[2] << 8) | ipv4[3]);
      } else {
        if (!/^[0-9a-f]{1,4}$/.test(token)) return undefined;
        words.push(Number.parseInt(token, 16));
      }
    }
    return words;
  };

  if (doubleColon === -1) {
    const words = parseSide(lower, true);
    return words && words.length === 8 ? words : undefined;
  }
  const left = parseSide(lower.slice(0, doubleColon), false);
  const right = parseSide(lower.slice(doubleColon + 2), true);
  if (!left || !right || left.length + right.length >= 8) return undefined;
  const missing = 8 - left.length - right.length;
  return [...left, ...Array.from({ length: missing }, () => 0), ...right];
}

function unwrapIpv4Mapped(words: readonly number[]): [number, number, number, number] | undefined {
  if (words[0] === 0 && words[1] === 0 && words[2] === 0 && words[3] === 0 && words[4] === 0 && words[5] === 0xffff) {
    return [words[6]! >> 8, words[6]! & 0xff, words[7]! >> 8, words[7]! & 0xff];
  }
  return undefined;
}

/** Formats an 8-word IPv6 address strictly per RFC 5952 (matching Go netip.Addr.String). */
function formatIpv6Canonical(words: readonly number[]): string {
  let bestStart = -1;
  let bestLen = 0;
  let runStart = -1;
  let runLen = 0;
  for (let i = 0; i < 8; i++) {
    if (words[i] === 0) {
      if (runStart === -1) runStart = i;
      runLen++;
      if (runLen > bestLen) {
        bestStart = runStart;
        bestLen = runLen;
      }
    } else {
      runStart = -1;
      runLen = 0;
    }
  }
  if (bestLen < 2) return words.map((w) => w.toString(16)).join(":");
  const left = words.slice(0, bestStart).map((w) => w.toString(16)).join(":");
  const right = words.slice(bestStart + bestLen).map((w) => w.toString(16)).join(":");
  return `${left}::${right}`;
}

function isPrivateOrReservedIpv4(octets: readonly [number, number, number, number]): boolean {
  const [a, b, c] = octets;
  if (a === 0) return true; // 0.0.0.0/8
  if (a === 10) return true; // 10.0.0.0/8
  if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10
  if (a === 127) return true; // 127.0.0.0/8
  if (a === 169 && b === 254) return true; // 169.254.0.0/16
  if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12
  if (a === 192 && b === 0 && c === 0) return true; // 192.0.0.0/24
  if (a === 192 && b === 0 && c === 2) return true; // 192.0.2.0/24
  if (a === 192 && b === 88 && c === 99) return true; // 192.88.99.0/24
  if (a === 192 && b === 168) return true; // 192.168.0.0/16
  if (a === 198 && (b === 18 || b === 19)) return true; // 198.18.0.0/15
  if (a === 198 && b === 51 && c === 100) return true; // 198.51.100.0/24
  if (a === 203 && b === 0 && c === 113) return true; // 203.0.113.0/24
  if (a >= 224) return true; // 224.0.0.0/4 multicast + 240.0.0.0/4 reserved/broadcast
  return false;
}

/**
 * Parses and normalizes an IPv4 or IPv6 literal into its canonical RFC 5952 form
 * (unwrapping ::ffff:0:0/96 IPv4-mapped IPv6 to IPv4).
 */
export function canonicalIp(raw: string | undefined): string | undefined {
  if (typeof raw !== "string") return undefined;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 64 || /[\s[\]%/]/.test(trimmed)) return undefined;
  const ipv4 = parseIpv4(trimmed);
  if (ipv4) return `${ipv4[0]}.${ipv4[1]}.${ipv4[2]}.${ipv4[3]}`;
  const words = parseIpv6Words(trimmed);
  if (!words) return undefined;
  const mapped = unwrapIpv4Mapped(words);
  if (mapped) return `${mapped[0]}.${mapped[1]}.${mapped[2]}.${mapped[3]}`;
  return formatIpv6Canonical(words);
}

/** True when `ip` is a valid IPv4/IPv6 address in any private, loopback, link-local, multicast or reserved range. */
export function isPrivateOrReservedIp(ip: string): boolean {
  const bare = ip.trim().replace(/^\[|\]$/g, "");
  if (!bare) return false;
  const zoneIdx = bare.indexOf("%");
  if (zoneIdx !== -1) {
    // Any IPv6 with an interface zone identifier is link/interface-local, never public.
    return isIP(bare.slice(0, zoneIdx)) === 6;
  }
  const ipv4 = parseIpv4(bare);
  if (ipv4) return isPrivateOrReservedIpv4(ipv4);
  const words = parseIpv6Words(bare);
  if (!words) return false;

  const mapped = unwrapIpv4Mapped(words);
  if (mapped) return isPrivateOrReservedIpv4(mapped);

  // Anything outside global unicast 2000::/3 (covers ::, ::1, ::/96, 64:ff9b::/96, 100::/64, fc00::/7, fe80::/10, fec0::/10, ff00::/8).
  const w0 = words[0]!;
  const w1 = words[1]!;
  const w2 = words[2]!;
  if ((w0 & 0xe000) !== 0x2000) return true;
  // Special-purpose allocations within 2000::/3:
  if (w0 === 0x2001 && w1 === 0x0db8) return true; // 2001:db8::/32 documentation
  if (w0 === 0x2001 && w1 === 0x0000) return true; // 2001::/32 Teredo
  if (w0 === 0x2001 && w1 === 0x0002 && w2 === 0x0000) return true; // 2001:2::/48 benchmarking
  if (w0 === 0x2001 && ((w1 & 0xfff0) === 0x0010 || (w1 & 0xfff0) === 0x0020)) return true; // ORCHID / ORCHIDv2
  if (w0 === 0x2002) return true; // 2002::/16 6to4
  if (w0 === 0x3fff && (w1 & 0xf000) === 0x0000) return true; // 3fff::/20 documentation (RFC 9637)
  return false;
}

/** True when `hostname` refers to localhost, internal/local suffixes, single-label hosts, or any non-public IP literal. */
export function isPrivateHostname(hostname: string): boolean {
  const trimmed = hostname.trim();
  if (!trimmed) return true;
  const bare = trimmed.replace(/^\[|\]$/g, "").toLowerCase();
  if (!bare || bare.includes("%")) return true;
  if (isIP(bare) !== 0) return isPrivateOrReservedIp(bare);

  const host = bare.replace(/\.+$/, "");
  if (!host) return true;
  if (isIP(host) !== 0) return isPrivateOrReservedIp(host);

  // Catch non-canonical numeric IPv4 encodings (octal/hex/integer forms like 0177.0.0.1 or 2130706433).
  if (/^(?:0[0-7]+|0x[0-9a-f]+|\d+)(?:\.(?:0[0-7]+|0x[0-9a-f]+|\d+)){0,3}$/i.test(host)) {
    try {
      const normalized = new URL(`http://${host}`).hostname.replace(/^\[|\]$/g, "");
      return isIP(normalized) !== 0 ? isPrivateOrReservedIp(normalized) : true;
    } catch {
      return true;
    }
  }

  if (
    host === "localhost"
    || host.endsWith(".localhost")
    || host.endsWith(".local")
    || host.endsWith(".internal")
    || host.endsWith(".home.arpa")
    || host.endsWith(".localdomain")
  ) {
    return true;
  }
  // Reject single-label hostnames (no dot).
  if (!host.includes(".")) return true;
  return false;
}

/** Synchronous URL policy validation: scheme, no embedded credentials, and non-private hostname/IP literal. */
export function assertPublicUrlSync(rawUrl: string, options?: { allowHttp?: boolean }): URL {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    throw new PublicNetGuardError("地址格式无效");
  }
  const allowHttp = options?.allowHttp === true;
  if (allowHttp ? (parsed.protocol !== "http:" && parsed.protocol !== "https:") : parsed.protocol !== "https:") {
    throw new PublicNetGuardError(allowHttp ? "仅支持 http:// 或 https:// 协议" : "仅支持 HTTPS 地址");
  }
  if (parsed.username || parsed.password) {
    throw new PublicNetGuardError("地址不允许包含用户名或密码");
  }
  const bareHost = parsed.hostname.replace(/^\[|\]$/g, "");
  if (isPrivateHostname(bareHost)) {
    throw new PublicNetGuardError("不允许访问本机或私有网络地址");
  }
  return parsed;
}

/**
 * Parses a comma/whitespace-separated list (or array) of exact public DNS hostnames that are
 * explicitly exempted from private-IP DNS rejection (for example, an operator-run relay domain
 * routed over split-DNS). Rejects IP literals, single-label hosts, local/internal suffixes,
 * wildcards, ports, paths, and schemes.
 */
export function parseAllowedPrivateHosts(raw: string | readonly string[] | undefined): string[] {
  if (!raw) return [];
  const entries = typeof raw === "string" ? raw.split(/[\s,]+/) : raw;
  const accepted = new Set<string>();
  for (const entry of entries) {
    if (typeof entry !== "string") continue;
    const host = entry.trim().toLowerCase().replace(/\.+$/, "");
    if (!host || host.length > 253 || /[^a-z0-9.-]/.test(host)) continue;
    if (isIP(host) !== 0 || isPrivateHostname(host)) continue;
    accepted.add(host);
  }
  return [...accepted].sort();
}

function normalizeAllowedHostSet(hosts: readonly string[] | undefined): ReadonlySet<string> | undefined {
  if (!hosts || hosts.length === 0) return undefined;
  const parsed = parseAllowedPrivateHosts(hosts);
  return parsed.length > 0 ? new Set(parsed) : undefined;
}

const defaultHostLookup: HostLookup = (host: string) => dnsLookup(host, { all: true, verbatim: true });

async function resolvePublicAddresses(
  hostname: string,
  lookup: HostLookup,
  timeoutMs = DEFAULT_DNS_TIMEOUT_MS,
  allowPrivateHosts?: ReadonlySet<string>,
): Promise<Array<{ address: string; family: 4 | 6 }>> {
  const bare = hostname.replace(/^\[|\]$/g, "");
  if (isPrivateHostname(bare)) {
    throw new PublicNetGuardError("不允许访问本机或私有网络地址");
  }
  if (isIP(bare) !== 0) {
    const canonical = canonicalIp(bare);
    if (!canonical || isPrivateOrReservedIp(bare)) {
      throw new PublicNetGuardError("不允许访问本机或私有网络地址");
    }
    return [{ address: canonical, family: isIP(canonical) === 6 ? 6 : 4 }];
  }
  const normalizedHost = bare.toLowerCase().replace(/\.+$/, "");
  const allowPrivateForHost = allowPrivateHosts?.has(normalizedHost) === true;
  let timer: NodeJS.Timeout | undefined;
  let records: Array<{ address: string; family?: number }>;
  try {
    const timed = timeoutMs > 0
      ? new Promise<never>((_resolve, reject) => {
          timer = setTimeout(() => reject(new PublicNetGuardError("域名解析超时")), timeoutMs);
          timer.unref();
        })
      : undefined;
    records = await (timed ? Promise.race([lookup(bare), timed]) : lookup(bare));
  } catch (error) {
    if (error instanceof PublicNetGuardError) throw error;
    throw new PublicNetGuardError("无法解析目标域名");
  } finally {
    if (timer) clearTimeout(timer);
  }
  if (!Array.isArray(records) || records.length === 0) {
    throw new PublicNetGuardError("无法解析目标域名");
  }
  const vetted: Array<{ address: string; family: 4 | 6 }> = [];
  for (const record of records) {
    const canonical = canonicalIp(record.address);
    if (!canonical || (!allowPrivateForHost && isPrivateOrReservedIp(record.address))) {
      throw new PublicNetGuardError("不允许访问本机或私有网络地址");
    }
    vetted.push({ address: canonical, family: isIP(canonical) === 6 ? 6 : 4 });
  }
  return vetted;
}

/**
 * Node `net.connect`/`tls.connect` compatible lookup function that resolves DNS at TCP connect time,
 * vets every returned IP against private/reserved ranges, and hands only vetted IPs directly to the socket
 * while preserving the original hostname for TLS SNI and certificate verification.
 */
export function createPublicLookup(options?: { lookup?: HostLookup; timeoutMs?: number; allowPrivateHosts?: readonly string[] }): LookupFunction {
  const lookup = options?.lookup ?? defaultHostLookup;
  const timeoutMs = options?.timeoutMs ?? DEFAULT_DNS_TIMEOUT_MS;
  const allowPrivateHosts = normalizeAllowedHostSet(options?.allowPrivateHosts);
  return (hostname, lookupOptions, callback) => {
    const familyHint = typeof lookupOptions === "number" ? lookupOptions : lookupOptions?.family;
    const wantAll = typeof lookupOptions === "object" && lookupOptions !== null && lookupOptions.all === true;
    const cb = callback as (err: NodeJS.ErrnoException | null, address: string | Array<{ address: string; family: 4 | 6 }>, family?: number) => void;
    let settled = false;
    const finishError = (error: Error) => {
      if (settled) return;
      settled = true;
      cb(error as NodeJS.ErrnoException, "");
    };
    void resolvePublicAddresses(hostname, lookup, timeoutMs, allowPrivateHosts).then((vetted) => {
      if (settled) return;
      const matching = familyHint === 4 || familyHint === 6
        ? vetted.filter((entry) => entry.family === familyHint)
        : vetted;
      if (matching.length === 0) {
        finishError(new PublicNetGuardError("无法解析目标域名"));
        return;
      }
      settled = true;
      if (wantAll) {
        cb(null, matching);
      } else {
        cb(null, matching[0]!.address, matching[0]!.family);
      }
    }, (error: unknown) => {
      finishError(error instanceof Error ? error : new PublicNetGuardError("无法解析目标域名"));
    });
  };
}

interface UndiciAgentLike {
  close(): Promise<void>;
  compose?(factory: (dispatch: (request: Record<string, unknown>, handler: unknown) => unknown) => (request: Record<string, unknown>, handler: unknown) => unknown): UndiciAgentLike;
}

interface UndiciModuleLike {
  Agent: new (options: { connect: { lookup: LookupFunction } }) => UndiciAgentLike;
  fetch: (input: string, init: Record<string, unknown>) => Promise<unknown>;
}

let undiciPromise: Promise<UndiciModuleLike | null> | undefined;
let sharedPublicAgent: UndiciAgentLike | undefined;
const allowlistAgents = new Map<string, UndiciAgentLike>();

async function loadUndici(): Promise<UndiciModuleLike | null> {
  if (!undiciPromise) {
    const specifier = "undici";
    undiciPromise = (import(specifier) as Promise<UndiciModuleLike>).catch(() => null);
  }
  return undiciPromise;
}

function getPublicAgent(undici: UndiciModuleLike, allowPrivateHosts?: readonly string[]): UndiciAgentLike {
  const normalized = allowPrivateHosts?.length ? parseAllowedPrivateHosts(allowPrivateHosts) : [];
  if (normalized.length === 0) {
    sharedPublicAgent ??= new undici.Agent({
      connect: { lookup: createPublicLookup({ timeoutMs: DEFAULT_DNS_TIMEOUT_MS }) },
    });
    return sharedPublicAgent;
  }
  const key = normalized.join(",");
  let agent = allowlistAgents.get(key);
  if (!agent) {
    agent = new undici.Agent({
      connect: { lookup: createPublicLookup({ timeoutMs: DEFAULT_DNS_TIMEOUT_MS, allowPrivateHosts: normalized }) },
    });
    allowlistAgents.set(key, agent);
  }
  return agent;
}

function patientDispatcher(dispatcher: UndiciAgentLike): UndiciAgentLike {
  if (typeof dispatcher.compose !== "function") return dispatcher;
  return dispatcher.compose((dispatch) => (request, handler) => dispatch({ ...request, headersTimeout: 0, bodyTimeout: 0 }, handler));
}

async function builtinPublicFetch(
  parsed: URL,
  method: string | undefined,
  headers: Array<[string, string]> | undefined,
  body: RequestInit["body"] | undefined,
  redirect: "error" | "manual",
  signal: AbortSignal | undefined,
  options?: PublicFetchOptions,
): Promise<Response> {
  const requestMethod = (method ?? "GET").toUpperCase();
  const headerObj: Record<string, string | string[]> = {};
  if (headers) {
    for (const [key, value] of headers) {
      const existing = headerObj[key];
      if (existing === undefined) headerObj[key] = value;
      else if (Array.isArray(existing)) existing.push(value);
      else headerObj[key] = [existing, value];
    }
  }
  const lookup = createPublicLookup({
    lookup: options?.lookup,
    timeoutMs: options?.timeoutMs ?? DEFAULT_DNS_TIMEOUT_MS,
    allowPrivateHosts: options?.allowPrivateHosts,
  });
  const bareHost = parsed.hostname.replace(/^\[|\]$/g, "");
  const isHttps = parsed.protocol === "https:";

  return new Promise<Response>((resolve, reject) => {
    let settled = false;
    const fail = (error: unknown) => {
      if (settled) return;
      settled = true;
      reject(unwrapGuardError(error) ?? error);
    };

    // Disable `globalAgent` so Node 24's `NODE_USE_ENV_PROXY=1` cannot route around
    // our connect-time `lookup` SSRF guard and keep-alive sockets are never shared
    // across distinct `allowPrivateHosts` policies.
    const req = isHttps
      ? httpsRequest(parsed, {
          agent: false,
          method: requestMethod,
          headers: headerObj,
          lookup,
          ...(isIP(bareHost) === 0 ? { servername: bareHost } : {}),
          ...(signal ? { signal } : {}),
        })
      : httpRequest(parsed, {
          agent: false,
          method: requestMethod,
          headers: headerObj,
          lookup,
          ...(signal ? { signal } : {}),
        });

    req.once("error", fail);
    req.once("response", (res) => {
      if (settled) {
        res.destroy();
        return;
      }
      const status = res.statusCode ?? 0;
      if (redirect === "error" && REDIRECT_STATUSES.has(status)) {
        res.destroy();
        fail(new TypeError("unexpected redirect"));
        return;
      }

      const responseHeaders = new Headers();
      for (const [key, value] of Object.entries(res.headers)) {
        if (value === undefined) continue;
        if (Array.isArray(value)) {
          for (const item of value) responseHeaders.append(key, item);
        } else {
          responseHeaders.append(key, value);
        }
      }

      const noBody = status === 204 || status === 205 || status === 304 || requestMethod === "HEAD";
      if (noBody) {
        res.resume();
        settled = true;
        resolve(new Response(null, { status, statusText: res.statusMessage ?? "", headers: responseHeaders }));
        return;
      }

      let stream: NodeJS.ReadableStream = res;
      const encoding = (responseHeaders.get("content-encoding") ?? "").trim().toLowerCase();
      if (encoding === "gzip" || encoding === "x-gzip") {
        const gunzip = createGunzip();
        res.pipe(gunzip);
        res.once("error", (err) => gunzip.destroy(err));
        stream = gunzip;
        responseHeaders.delete("content-encoding");
        responseHeaders.delete("content-length");
      } else if (encoding === "deflate") {
        const inflate = createInflate();
        res.pipe(inflate);
        res.once("error", (err) => inflate.destroy(err));
        stream = inflate;
        responseHeaders.delete("content-encoding");
        responseHeaders.delete("content-length");
      } else if (encoding === "br") {
        const brotli = createBrotliDecompress();
        res.pipe(brotli);
        res.once("error", (err) => brotli.destroy(err));
        stream = brotli;
        responseHeaders.delete("content-encoding");
        responseHeaders.delete("content-length");
      }

      settled = true;
      const webBody = Readable.toWeb(stream as Readable) as unknown as ReadableStream<Uint8Array>;
      resolve(new Response(webBody, { status, statusText: res.statusMessage ?? "", headers: responseHeaders }));
    });

    if (body === undefined || body === null) {
      req.end();
      return;
    }
    if (typeof body === "string") {
      req.end(body);
      return;
    }
    if (body instanceof Uint8Array) {
      req.end(body);
      return;
    }
    if (body instanceof ArrayBuffer) {
      req.end(Buffer.from(body));
      return;
    }
    if (ArrayBuffer.isView(body)) {
      req.end(Buffer.from(body.buffer, body.byteOffset, body.byteLength));
      return;
    }
    if (typeof body === "object" && "getReader" in body) {
      const reader = (body as ReadableStream<Uint8Array>).getReader();
      void (async () => {
        try {
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            if (value) req.write(value);
          }
          req.end();
        } catch (err) {
          req.destroy(err instanceof Error ? err : new Error(String(err)));
          fail(err);
        }
      })();
      return;
    }
    if (body instanceof URLSearchParams) {
      req.end(body.toString());
      return;
    }
    req.destroy(new TypeError("Unsupported request body"));
  });
}

export interface PublicFetchOptions {
  allowHttp?: boolean;
  /** Only the signal of the request ends it, however long the answer takes. */
  patient?: boolean;
  timeoutMs?: number;
  lookup?: HostLookup;
  allowPrivateHosts?: readonly string[];
  /** Test hook: bypass optional `undici` and exercise the built-in `node:http`/`node:https` implementation. */
  preferBuiltin?: boolean;
}

/**
 * Outbound `fetch` with connect-time DNS vetting that rejects private/reserved IPs to prevent
 * TOCTOU DNS rebinding while preserving the original hostname for TLS SNI.
 */
export async function publicFetch(
  input: string | URL | Request,
  init?: RequestInit,
  options?: PublicFetchOptions,
): Promise<Response> {
  const isReq = typeof Request !== "undefined" && input instanceof Request;
  const rawUrl = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
  const parsed = assertPublicUrlSync(rawUrl, { allowHttp: options?.allowHttp });

  const requestedRedirect = init?.redirect ?? (isReq ? input.redirect : undefined);
  if (requestedRedirect === "follow") {
    throw new PublicNetGuardError("受限公网请求不允许自动跟随重定向");
  }
  const redirect: "error" | "manual" = requestedRedirect === "manual" ? "manual" : "error";

  const baseSignal = init?.signal ?? (isReq ? input.signal : undefined) ?? undefined;
  const signal = options?.timeoutMs && options.timeoutMs > 0
    ? (baseSignal ? AbortSignal.any([baseSignal, AbortSignal.timeout(options.timeoutMs)]) : AbortSignal.timeout(options.timeoutMs))
    : baseSignal;
  if (signal?.aborted) {
    throw signal.reason ?? new Error("请求已取消");
  }

  const method = init?.method ?? (isReq ? input.method : undefined);
  const rawHeaders = init?.headers ?? (isReq ? input.headers : undefined);
  const headers = rawHeaders ? [...new Headers(rawHeaders).entries()] : undefined;
  const body = init?.body !== undefined
    ? init.body
    : (isReq && method !== "GET" && method !== "HEAD" ? input.body : undefined);

  const undici = options?.preferBuiltin ? null : await loadUndici();
  if (!undici) {
    return builtinPublicFetch(parsed, method, headers, body, redirect, signal, options);
  }

  const customAgent = options?.lookup
    ? new undici.Agent({
        connect: {
          lookup: createPublicLookup({
            lookup: options.lookup,
            timeoutMs: options.timeoutMs ?? DEFAULT_DNS_TIMEOUT_MS,
            allowPrivateHosts: options.allowPrivateHosts,
          }),
        },
      })
    : undefined;
  const agent = customAgent ?? getPublicAgent(undici, options?.allowPrivateHosts);
  const dispatcher = options?.patient ? patientDispatcher(agent) : agent;

  const undiciInit: Record<string, unknown> = {
    ...(method ? { method } : {}),
    ...(headers ? { headers } : {}),
    ...(body !== undefined && body !== null ? { body } : {}),
    ...(body && typeof body === "object" && "getReader" in body ? { duplex: "half" } : {}),
    redirect,
    ...(signal ? { signal } : {}),
    dispatcher,
  };

  try {
    return (await undici.fetch(parsed.href, undiciInit)) as Response;
  } catch (error) {
    const guardError = unwrapGuardError(error);
    if (guardError) throw guardError;
    throw error;
  } finally {
    if (customAgent) {
      // Graceful close waits for the returned response body to finish reading without aborting it.
      void customAgent.close().catch(() => {});
    }
  }
}
