import { createHash, createHmac, randomUUID } from "node:crypto";
import { existsSync, lstatSync, readFileSync, statSync } from "node:fs";
import http from "node:http";
import { IdentityError, type UpstreamSession } from "./identity-provider.ts";
import type { VerifiedLoginOptions } from "./identity.ts";

export interface CanaryHandoffLogin {
  token: string;
  sessionId: `${string}-${string}-${string}-${string}-${string}`;
  expiresAt: number;
  coreId: string;
  protocol: "native-v1";
  version: 1;
  needsNickname?: boolean;
  suggestedNickname?: string;
}

export type CanaryHandoffResult =
  | { handled: false }
  | { handled: true; login: CanaryHandoffLogin };

interface HandoffConfig {
  url: URL;
  keyFile: string;
  routesFile?: string;
}

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "::1", "[::1]"]);
const CANARY_TOKEN_RE = /^(?:nxc1_|nxc2_[0-9]{4}_)[A-Za-z0-9_-]{43}$/;
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const SHA256_RE = /^[0-9a-f]{64}$/;

function sha256Hex(value: string): string {
  return createHash("sha256").update(value, "utf8").digest("hex");
}

function normalizeEmail(raw: string | undefined): string | undefined {
  if (typeof raw !== "string") return undefined;
  const trimmed = raw.trim().toLowerCase();
  return trimmed.length > 0 && trimmed.length <= 254 ? trimmed : undefined;
}

export function loadCanaryHandoffConfig(env: NodeJS.ProcessEnv = process.env): HandoffConfig | undefined {
  const rawUrl = env.NEX_RUST_CANARY_HANDOFF_URL?.trim();
  const keyFile = env.NEX_RUST_CANARY_HANDOFF_KEY_FILE?.trim();
  if (!rawUrl || !keyFile) return undefined;
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    throw new Error("Invalid NEX_RUST_CANARY_HANDOFF_URL");
  }
  if (url.protocol !== "http:" || !LOOPBACK_HOSTS.has(url.hostname)) {
    throw new Error("NEX_RUST_CANARY_HANDOFF_URL must use loopback http://127.0.0.1");
  }
  const routesFile = env.NEX_RUST_CANARY_HANDOFF_ROUTES_FILE?.trim() || undefined;
  return { url, keyFile, routesFile };
}

function readSecretKey(keyFile: string): Buffer {
  if (!existsSync(keyFile) || lstatSync(keyFile).isSymbolicLink()) {
    throw new Error("Invalid canary handoff key file");
  }
  const raw = readFileSync(keyFile, "utf8").trim();
  if (raw.length < 32) throw new Error("Canary handoff key too short");
  return /^[0-9a-f]{64,}$/i.test(raw) && raw.length % 2 === 0
    ? Buffer.from(raw, "hex")
    : Buffer.from(raw, "utf8");
}

export function createCanaryHandoffClient(
  config: HandoffConfig | undefined = loadCanaryHandoffConfig(),
  expectedCoreId?: string,
) {
  if (!config) return undefined;
  let cachedRoutesMtime = -1;
  let cachedEmailHashes = new Set<string>();

  const loadInvitedHashes = (): Set<string> => {
    if (!config.routesFile) return cachedEmailHashes;
    try {
      if (!existsSync(config.routesFile) || lstatSync(config.routesFile).isSymbolicLink()) {
        return new Set();
      }
      const mtime = statSync(config.routesFile).mtimeMs;
      if (mtime === cachedRoutesMtime) return cachedEmailHashes;
      const parsed = JSON.parse(readFileSync(config.routesFile, "utf8")) as {
        version?: unknown;
        routes?: Array<{ emailSha256?: unknown }>;
      };
      const next = new Set<string>();
      if (parsed?.version === 1 && Array.isArray(parsed.routes)) {
        for (const entry of parsed.routes) {
          if (typeof entry?.emailSha256 === "string" && SHA256_RE.test(entry.emailSha256)) {
            next.add(entry.emailSha256);
          }
        }
      }
      cachedRoutesMtime = mtime;
      cachedEmailHashes = next;
      return next;
    } catch {
      return cachedEmailHashes;
    }
  };

  const postLoopback = (rawBody: string, ts: string, sig: string, timeoutMs: number): Promise<{ status: number; text: string }> =>
    new Promise((resolve, reject) => {
      const req = http.request(
        {
          hostname: config.url.hostname,
          port: config.url.port || 80,
          path: config.url.pathname + config.url.search,
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "Content-Length": Buffer.byteLength(rawBody, "utf8"),
            "X-Canary-Handoff-Ts": ts,
            "X-Canary-Handoff-Sig": sig,
          },
          timeout: timeoutMs,
        },
        (res) => {
          const chunks: Buffer[] = [];
          let total = 0;
          res.on("data", (chunk: Buffer) => {
            total += chunk.length;
            if (total > 64 * 1024) {
              req.destroy(new Error("Canary handoff response too large"));
              return;
            }
            chunks.push(chunk);
          });
          res.on("end", () => {
            resolve({
              status: res.statusCode ?? 0,
              text: Buffer.concat(chunks).toString("utf8"),
            });
          });
        },
      );
      req.on("timeout", () => req.destroy(new Error("Canary handoff timed out")));
      req.on("error", reject);
      req.end(rawBody);
    });

  return async function tryHandoff(input: {
    issuer: string;
    upstream: UpstreamSession;
    client: { name: string; instanceHash?: string };
    loginOptions?: VerifiedLoginOptions;
    hasExistingNodeWorkspace: boolean;
  }): Promise<CanaryHandoffResult> {
    const email = normalizeEmail(input.upstream.email);
    const emailSha = email ? sha256Hex(email) : undefined;
    const invited = loadInvitedHashes();
    const mustHandoff = Boolean(emailSha && invited.has(emailSha));

    let key: Buffer;
    try {
      key = readSecretKey(config.keyFile);
    } catch (error) {
      if (mustHandoff) throw new IdentityError(503, "内测服务暂时不可用，请稍后重试");
      console.error("Canary handoff key unavailable; falling back to Node", error instanceof Error ? error.message : String(error));
      return { handled: false };
    }

    const ts = String(Date.now());
    const payload = {
      handoffId: randomUUID(),
      ts: Number(ts),
      issuer: input.issuer,
      upstream: {
        cookie: input.upstream.cookie,
        csrf: input.upstream.csrf,
        subject: input.upstream.subject,
        displayName: input.upstream.displayName,
        ...(input.upstream.email ? { email: input.upstream.email } : {}),
        expiresAt: input.upstream.expiresAt,
        ...(input.upstream.isInternal === true ? { isInternal: true } : {}),
      },
      client: {
        name: input.client.name,
        ...(input.client.instanceHash ? { instanceHash: input.client.instanceHash } : {}),
      },
      ...(input.loginOptions
        ? {
            loginOptions: {
              ...(input.loginOptions.isNewAccount ? { isNewAccount: true } : {}),
              ...(input.loginOptions.suggestedNickname !== undefined
                ? { suggestedNickname: input.loginOptions.suggestedNickname }
                : {}),
            },
          }
        : {}),
    };
    const rawBody = JSON.stringify(payload);
    const sig = createHmac("sha256", key).update(`${ts}\n${rawBody}`, "utf8").digest("hex");
    const timeoutMs = mustHandoff ? 12_000 : input.hasExistingNodeWorkspace ? 3_000 : 8_000;

    let response: { status: number; text: string };
    try {
      response = await postLoopback(rawBody, ts, sig, timeoutMs);
    } catch (error) {
      if (mustHandoff) throw new IdentityError(503, "内测服务暂时不可用，请稍后重试");
      console.error("Canary handoff unreachable; falling back to Node", error instanceof Error ? error.message : String(error));
      return { handled: false };
    }

    let parsed: Record<string, unknown> = {};
    try {
      parsed = JSON.parse(response.text) as Record<string, unknown>;
    } catch {
      parsed = {};
    }

    if (response.status >= 400 && response.status < 500) {
      const message = typeof parsed.error === "string" && parsed.error.trim()
        ? parsed.error.trim()
        : response.status === 410
          ? "该账号已注销，请重新注册"
          : response.status === 409
            ? "登录事务已失效，请重新登录"
            : "此账号未获准访问这个 Core";
      throw new IdentityError(response.status, message);
    }

    if (response.status !== 200) {
      if (mustHandoff) throw new IdentityError(503, "内测服务暂时不可用，请稍后重试");
      console.error("Canary handoff returned unexpected status; falling back to Node", response.status);
      return { handled: false };
    }

    if (parsed.handled === false) {
      if (mustHandoff) throw new IdentityError(403, "该邀请账号暂不可用，请稍后重试");
      return { handled: false };
    }

    if (parsed.handled === true && parsed.login && typeof parsed.login === "object") {
      const login = parsed.login as Record<string, unknown>;
      const token = typeof login.token === "string" ? login.token : "";
      const sessionId = typeof login.sessionId === "string" ? login.sessionId : "";
      const coreId = typeof login.coreId === "string" ? login.coreId : "";
      const expiresAt = typeof login.expiresAt === "number" ? login.expiresAt : 0;
      const protocol = login.protocol === "native-v1" ? "native-v1" : null;
      const version = login.version === 1 ? 1 : null;
      if (
        !CANARY_TOKEN_RE.test(token) ||
        !UUID_RE.test(sessionId) ||
        !coreId ||
        (expectedCoreId && coreId !== expectedCoreId) ||
        !Number.isFinite(expiresAt) ||
        expiresAt <= Date.now() ||
        !protocol ||
        !version
      ) {
        throw new IdentityError(503, "内测服务返回了无效的登录凭据");
      }
      return {
        handled: true,
        login: {
          token,
          sessionId: sessionId as `${string}-${string}-${string}-${string}-${string}`,
          expiresAt,
          coreId,
          protocol,
          version,
          ...(login.needsNickname === true ? { needsNickname: true } : {}),
          ...(typeof login.suggestedNickname === "string" ? { suggestedNickname: login.suggestedNickname } : {}),
        },
      };
    }

    if (mustHandoff) throw new IdentityError(503, "内测服务返回了无效响应");
    return { handled: false };
  };
}
