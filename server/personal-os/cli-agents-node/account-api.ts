// API accounts: a CLI pointed at a custom endpoint with a key instead of a sign-in.
// The key lives in one private file on this computer. The database, Core and other devices only see the
// endpoint, the model and the key's last characters.
import { readFileSync } from "node:fs";
import { lstat, mkdir, readdir, rm } from "node:fs/promises";
import path from "node:path";
import { isCliModel, supportsCliApi, type CliAccountApi, type CliAccountEngine } from "../../../shared/cli-agents.ts";
import { writeFileAtomicIfChanged } from "../../atomic.ts";
import { readBoundedBody } from "../cli-oss.ts";

export interface AccountApiSecret {
  key: string;
  /** Also send the key as `x-api-key`, for endpoints that do not read `Authorization`. */
  header?: boolean;
  /** Claude Code settings the user's alias set next to the key, such as timeouts and model names. */
  env?: Record<string, string>;
}

const SECRET_FILE = "api.json";
const BUSY_FS_ERROR_CODES = new Set(["EPERM", "EBUSY", "EACCES"]);
/** Short backoff delays for transient Windows file locks (antivirus / search indexer). Total: 1350ms. */
const REMOVE_RETRY_DELAYS_MS = [50, 100, 200, 400, 600] as const;
const CHECK_TIMEOUT_MS = 6_000;
const CHECK_BODY_LIMIT = 1024 * 1024;
const MAX_MODELS = 100;
const CLAUDE_MODEL_NAMES = ["FABLE", "OPUS", "SONNET", "HAIKU"] as const;

export interface RemoveFileOptions {
  /** Test seam for removing a file; defaults to `rm(file, { force: true })`. */
  removeFile?: (file: string) => Promise<void>;
  /** Backoff delays in ms between retries on EPERM / EBUSY / EACCES. */
  retryDelaysMs?: readonly number[];
}

export function isBusyFsError(error: unknown): boolean {
  const code = (error as NodeJS.ErrnoException | null)?.code;
  return typeof code === "string" && BUSY_FS_ERROR_CODES.has(code);
}

function waitMs(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function removeFileWithRetry(file: string, opts?: RemoveFileOptions): Promise<void> {
  const remove = opts?.removeFile ?? ((target: string) => rm(target, { force: true }));
  const delays = opts?.retryDelaysMs ?? REMOVE_RETRY_DELAYS_MS;
  for (let attempt = 0; ; attempt += 1) {
    try {
      await remove(file);
      return;
    } catch (error) {
      if (!isBusyFsError(error) || attempt >= delays.length) throw error;
      await waitMs(delays[attempt]!);
    }
  }
}

export function accountKeyHint(key: string): string {
  return key.length >= 12 ? key.slice(-4) : "";
}

export function readApiSecret(dir: string): AccountApiSecret | null {
  try {
    const value = JSON.parse(readFileSync(path.join(dir, SECRET_FILE), "utf8")) as AccountApiSecret;
    return typeof value?.key === "string" && value.key ? value : null;
  } catch {
    return null;
  }
}

export async function writeApiSecret(dir: string, secret: AccountApiSecret): Promise<void> {
  await mkdir(dir, { recursive: true, mode: 0o700 });
  writeFileAtomicIfChanged(path.join(dir, SECRET_FILE), JSON.stringify(secret), { mode: 0o600 });
}

/** Removes the key and every launch file made from it. Never follows links or enters a CLI's own folder. */
export async function removeApiFiles(dir: string, opts?: RemoveFileOptions): Promise<void> {
  let info;
  try {
    info = await lstat(dir);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException | null)?.code;
    if (code === "ENOENT" || code === "ENOTDIR") return;
    throw error;
  }
  if (!info.isDirectory()) return;
  const files = (await readdir(dir, { withFileTypes: true }))
    .filter((entry) => entry.isFile() && entry.name.endsWith(".json"))
    .map((entry) => entry.name)
    .sort((a, b) => Number(a === SECRET_FILE) - Number(b === SECRET_FILE));
  for (const name of files) {
    await removeFileWithRetry(path.join(dir, name), opts);
  }
}

/** Removes cached Claude launch settings (`claude-*.json` / `claude-launch-*.json`) while keeping `api.json`
 * and any file still referenced by an active session. Never follows links. */
export async function removeClaudeLaunchFiles(dir: string, keepFiles?: ReadonlySet<string>): Promise<void> {
  const info = await lstat(dir).catch(() => null);
  if (!info?.isDirectory()) return;
  const norm = (file: string) => (process.platform === "win32" ? path.resolve(file).toLowerCase() : path.resolve(file));
  const kept = keepFiles && keepFiles.size > 0 ? new Set([...keepFiles].map(norm)) : null;
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    if (!entry.isFile()) continue;
    if (!entry.name.startsWith("claude-") || !entry.name.endsWith(".json")) continue;
    const full = path.join(dir, entry.name);
    if (kept?.has(norm(full))) continue;
    await rm(full, { force: true });
  }
}

/** Codex reads its key from `auth.json` in the account's own home. */
export function writeCodexApiKey(home: string, key: string): void {
  writeFileAtomicIfChanged(path.join(home, "auth.json"), JSON.stringify({ auth_mode: "apikey", OPENAI_API_KEY: key }), { mode: 0o600 });
}

export async function removeCodexApiKey(home: string, opts?: RemoveFileOptions): Promise<void> {
  await removeFileWithRetry(path.join(home, "auth.json"), opts);
}

/** Handed to Claude Code as command-line settings: the user's own settings.json `env` wins over the process
 * environment, so an endpoint saved there would otherwise take this account's place. */
export function claudeApiSettings(api: CliAccountApi, secret: AccountApiSecret): Record<string, string> {
  const extra = secret.env ?? {};
  // Subagents and background calls ask for Opus, Sonnet or Haiku, which another vendor's endpoint does not serve.
  const others = api.model && !/claude/i.test(api.model)
    ? Object.fromEntries(CLAUDE_MODEL_NAMES.map((name) => [`ANTHROPIC_DEFAULT_${name}_MODEL`, api.model!]))
    : {};
  return {
    ...others,
    ...extra,
    ANTHROPIC_BASE_URL: api.baseUrl,
    // A key in ANTHROPIC_API_KEY makes the terminal stop and ask whether to use it.
    ANTHROPIC_AUTH_TOKEN: secret.key,
    ANTHROPIC_API_KEY: "",
    ...(secret.header
      ? { ANTHROPIC_CUSTOM_HEADERS: [extra.ANTHROPIC_CUSTOM_HEADERS, `x-api-key: ${secret.key}`].filter(Boolean).join("\n") }
      : {}),
    ...(api.model ? { ANTHROPIC_MODEL: api.model } : {}),
  };
}

/** Keeps the built-in `openai` provider and moves only its address: Codex refuses to resume a chat under another
 * provider, and this way one chat can go between the sign-in and the key. */
export function codexApiArgs(api: CliAccountApi, options?: { omitModel?: boolean }): string[] {
  return [
    "-c", `openai_base_url=${JSON.stringify(api.baseUrl)}`,
    "-c", 'model_provider="openai"',
    "-c", 'cli_auth_credentials_store="file"',
    ...(api.model && !options?.omitModel ? ["-c", `model=${JSON.stringify(api.model)}`] : []),
  ];
}

export interface AccountApiCheck {
  /** False when the endpoint refused the key, undefined when it could not be reached. */
  ok?: boolean;
  models: string[];
}

/** Lists the endpoint's models, which uses no tokens. Endpoints without such a list still count as reachable. */
export async function checkAccountApi(
  engine: CliAccountEngine, api: CliAccountApi, secret: AccountApiSecret,
  options: { proxyEnv?: Record<string, string>; timeoutMs?: number } = {},
): Promise<AccountApiCheck> {
  if (!supportsCliApi(engine)) return { models: [] };
  // Claude Code adds /v1/messages to its address; Codex's address already ends with the version.
  const url = engine === "claude" ? `${api.baseUrl}/v1/models` : `${api.baseUrl}/models`;
  const { HTTP_PROXY: httpProxy, HTTPS_PROXY: httpsProxy, NO_PROXY: noProxy } = options.proxyEnv ?? {};
  const { EnvHttpProxyAgent, fetch } = await import("undici");
  const dispatcher = new EnvHttpProxyAgent({ httpProxy, httpsProxy, noProxy });
  try {
    const response = await fetch(url, {
      dispatcher,
      // A redirect would carry the key to another host.
      redirect: "manual",
      signal: AbortSignal.timeout(Math.min(options.timeoutMs ?? CHECK_TIMEOUT_MS, CHECK_TIMEOUT_MS)),
      headers: {
        accept: "application/json",
        authorization: `Bearer ${secret.key}`,
        ...(engine === "claude" ? { "anthropic-version": "2023-06-01", ...(secret.header ? { "x-api-key": secret.key } : {}) } : {}),
      },
    });
    if (response.status === 401) return { ok: false, models: [] };
    if (!response.ok) return { ok: true, models: [] };
    const body = await readBoundedBody(response as unknown as Response, CHECK_BODY_LIMIT)
      .then((bytes) => JSON.parse(bytes.toString("utf8")) as { data?: unknown }).catch(() => null);
    const rows: unknown[] = Array.isArray(body?.data) ? body.data : [];
    const ids = rows.map((row) => (row as { id?: unknown } | null)?.id).filter(isCliModel);
    return { ok: true, models: [...new Set(ids)].slice(0, MAX_MODELS) };
  } catch {
    return { models: [] };
  } finally {
    void dispatcher.close().catch(() => {});
  }
}
