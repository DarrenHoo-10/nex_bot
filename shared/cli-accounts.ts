// Shared contract for NexAgent per-device multi-account management,
// remote sign-in flows, and compact weekly quota snapshots.
// Pure TypeScript with no Node-only APIs.

export const CLI_ACCOUNT_ENGINES = ["codex", "claude", "agy"] as const;
export type CliAccountEngine = (typeof CLI_ACCOUNT_ENGINES)[number];

export const CLI_ACCOUNT_STATUSES = ["ok", "unauth", "missing", "conflict", "unknown"] as const;
export type CliAccountStatus = (typeof CLI_ACCOUNT_STATUSES)[number];

export const CLI_AUTH_METHODS = ["device", "browser", "oauth", "apikey"] as const;
export type CliAuthMethod = (typeof CLI_AUTH_METHODS)[number];

export const CLI_AUTH_PHASES = [
  "starting",
  "device_code",
  "browser",
  "code_input",
  "submitting",
  "succeeded",
  "failed",
  "cancelled",
] as const;
export type CliAuthFlowPhase = (typeof CLI_AUTH_PHASES)[number];

export const CLI_AUTH_ERROR_CODES = [
  "device_code_disabled",
  "expired",
  "invalid_code",
  "invalid_key",
  "timeout",
  "failed",
] as const;
export type CliAuthErrorCode = (typeof CLI_AUTH_ERROR_CODES)[number];

export const CLI_ACCOUNT_LIMITS = {
  id: 128,
  name: 80,
  dir: 4096,
  continuationKey: 4200,
  statusDetail: 500,
  provider: 64,
  perDevice: 128,
  weeklyWindows: 16,
  flowId: 128,
  url: 16_384,
  userCode: 256,
  submitValue: 16_384,
  error: 500,
  handoffContext: 24_000,
  apiKey: 4096,
  model: 200,
  keyHint: 8,
  shellImports: 64,
} as const;

/** The CLIs that can run on a custom endpoint and key instead of a sign-in. */
export const CLI_API_ENGINES = ["codex", "claude"] as const;

export function supportsCliApi(engine: CliAccountEngine): engine is (typeof CLI_API_ENGINES)[number] {
  return (CLI_API_ENGINES as readonly string[]).includes(engine);
}

export const CLI_ACCOUNT_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;

export function isCliAccountEngine(value: unknown): value is CliAccountEngine {
  return typeof value === "string" && (CLI_ACCOUNT_ENGINES as readonly string[]).includes(value);
}

export function isCliAccountId(value: unknown): value is string {
  return typeof value === "string" && CLI_ACCOUNT_ID_RE.test(value);
}

export function defaultCliAccountId(engine: CliAccountEngine): string {
  return `default:${engine}`;
}

export interface CliAccountWeeklyWindow {
  /** Optional sub-provider label (e.g. "Gemini", "Claude/GPT" for Antigravity). */
  provider?: string;
  /** 0..100 */
  usedPercent: number;
  /** Epoch ms when the weekly window resets. */
  resetsAt?: number;
  /** Epoch ms when this snapshot was sampled. */
  observedAt: number;
}

/** An API configuration as other devices see it. The key itself never leaves the computer that runs it. */
export interface CliAccountApi {
  baseUrl: string;
  /** The key's last characters, to tell two keys apart. */
  keyHint: string;
  model?: string;
}

/** Endpoint, key and model as typed. An omitted key keeps the saved one. */
export interface CliAccountApiInput {
  baseUrl: string;
  key?: string;
  model?: string;
}

/** Device-local AGY account-pool connection. The machine token never appears here. */
export interface CliAgyPool {
  gatewayUrl: string;
}

/** One-time connection code is accepted only on the device and is never saved. */
export interface CliAgyPoolInput {
  gatewayUrl: string;
  accessCode?: string;
  /** Import the existing `~/.config/agy-rotate-client` registration on this computer (read-only). */
  importLocal?: boolean;
}

/** Local `agy-rotate-client` installation detected on this computer. Never contains tokens. */
export interface CliAgyPoolLocalImport {
  available: boolean;
  gatewayUrl?: string;
  added?: boolean;
}

/** One shell alias or function that starts a CLI with its own endpoint and key. */
export interface CliShellImport {
  id: string;
  /** The name typed in the terminal. */
  name: string;
  engine: CliAccountEngine;
  baseUrl: string;
  keyHint: string;
  model?: string;
  /** Already saved with this endpoint and key. */
  added: boolean;
}

export interface CliAccountView {
  id: string;
  deviceId?: string;
  engine: CliAccountEngine;
  name: string;
  builtIn: boolean;
  isDefault: boolean;
  sharedHome: boolean;
  continuationKey: string;
  /** Compact display path (e.g. "~/.claude-work"); empty means managed auto directory. */
  dirLabel: string;
  status: CliAccountStatus;
  statusDetail?: string;
  weekly?: CliAccountWeeklyWindow[];
  /** Set when this account is an endpoint and key rather than a sign-in. */
  api?: CliAccountApi;
  /** An AGY account backed by a remote account pool. */
  agyPool?: CliAgyPool;
  /** Lead agents may pick this account for their workers. The default account is always available to them. */
  team?: boolean;
}

export interface CliAuthFlowView {
  flowId: string;
  deviceId?: string;
  accountId: string;
  engine: CliAccountEngine;
  method: CliAuthMethod;
  phase: CliAuthFlowPhase;
  url?: string;
  userCode?: string;
  error?: string;
  errorCode?: CliAuthErrorCode;
  expiresAt?: number;
  updatedAt: number;
}

export interface CliAccountUpsertInput {
  id?: string;
  engine: CliAccountEngine;
  name: string;
  sharedHome?: boolean;
  configDir?: string;
  mainDir?: string;
  api?: CliAccountApiInput;
  agyPool?: CliAgyPoolInput;
  team?: boolean;
}

export interface CliAuthStartInput {
  flowId: string;
  accountId: string;
  method: CliAuthMethod;
  claudeType?: "sub" | "console";
}

export interface CliAuthSubmitInput {
  flowId: string;
  value: string;
}

type Rec = Record<string, unknown>;
const COUNTER_MAX = Number.MAX_SAFE_INTEGER;
const isRec = (v: unknown): v is Rec => typeof v === "object" && v !== null && !Array.isArray(v);
const has = (o: Rec, k: string): boolean => Object.prototype.hasOwnProperty.call(o, k) && o[k] !== undefined;
const clean = <T extends Rec>(o: T): T => {
  const out: Rec = {};
  for (const [k, v] of Object.entries(o)) if (v !== undefined) out[k] = v;
  return out as T;
};
const str = (v: unknown, max: number, min = 0): string | null =>
  typeof v === "string" && v.length >= min && v.length <= max && !v.includes("\0") ? v : null;
const optStr = (o: Rec, k: string, max: number, min = 0): string | undefined | null =>
  !has(o, k) ? undefined : str(o[k], max, min);
const finite = (v: unknown, min: number, max: number): number | null =>
  typeof v === "number" && Number.isFinite(v) && v >= min && v <= max ? v : null;
const int = (v: unknown, min: number, max: number): number | null =>
  typeof v === "number" && Number.isInteger(v) && v >= min && v <= max ? v : null;
const optInt = (o: Rec, k: string, min: number, max: number): number | undefined | null =>
  !has(o, k) ? undefined : int(o[k], min, max);
const oneOf = <T extends string>(v: unknown, list: readonly T[]): T | null =>
  typeof v === "string" && (list as readonly string[]).includes(v) ? (v as T) : null;

// Matches CLI_MODEL_RE in shared/cli-agents.ts (kept local to avoid a circular runtime import).
const API_MODEL_RE = /^[A-Za-z0-9][A-Za-z0-9._:/\-[\]]{0,199}$/;
// Characters cmd.exe still interprets when a Windows .cmd shim receives an argument.
const CMD_META_RE = /[&|<>^%!"\r\n]/;

/** The base URL a CLI appends its own paths to, or null. Credentials, queries, fragments and cmd.exe metacharacters are refused. */
export function cliApiBaseUrl(value: unknown): string | null {
  const raw = str(value, CLI_ACCOUNT_LIMITS.url, 1)?.trim();
  if (!raw || /\s/.test(raw) || CMD_META_RE.test(raw)) return null;
  let url: URL;
  try { url = new URL(raw); } catch { return null; }
  if ((url.protocol !== "https:" && url.protocol !== "http:") || url.username || url.password || url.search || url.hash) return null;
  const href = url.href.replace(/\/+$/, "");
  if (CMD_META_RE.test(href)) return null;
  return href;
}

export function parseCliAccountApi(value: unknown): CliAccountApi | null {
  if (!isRec(value)) return null;
  const baseUrl = cliApiBaseUrl(value.baseUrl);
  const keyHint = str(value.keyHint, CLI_ACCOUNT_LIMITS.keyHint);
  const model = optStr(value, "model", CLI_ACCOUNT_LIMITS.model, 1);
  if (!baseUrl || keyHint === null || model === null) return null;
  if (model !== undefined && !API_MODEL_RE.test(model)) return null;
  return clean({ baseUrl, keyHint, model });
}

export function cliAgyPoolGatewayUrl(value: unknown): string | null {
  const raw = str(value, CLI_ACCOUNT_LIMITS.url, 1)?.trim();
  if (!raw || /\s/.test(raw) || CMD_META_RE.test(raw)) return null;
  let url: URL;
  try { url = new URL(raw); } catch { return null; }
  const loopback = ["localhost", "127.0.0.1", "::1"].includes(url.hostname.toLowerCase().replace(/^\[|\]$/g, ""));
  if ((url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) || url.username || url.password || url.search || url.hash) return null;
  return url.href.replace(/\/+$/, "");
}

export function parseCliAgyPool(value: unknown): CliAgyPool | null {
  if (!isRec(value)) return null;
  const gatewayUrl = cliAgyPoolGatewayUrl(value.gatewayUrl);
  return gatewayUrl ? { gatewayUrl } : null;
}

function parseCliAgyPoolInput(value: unknown): CliAgyPoolInput | null {
  if (!isRec(value)) return null;
  const gatewayUrl = cliAgyPoolGatewayUrl(value.gatewayUrl);
  const accessCode = optStr(value, "accessCode", CLI_ACCOUNT_LIMITS.apiKey, 1);
  if (!gatewayUrl || accessCode === null) return null;
  if (has(value, "importLocal") && typeof value.importLocal !== "boolean") return null;
  if (accessCode !== undefined && !/^[\x21-\x7e]+$/.test(accessCode.trim())) return null;
  return clean({
    gatewayUrl,
    accessCode: accessCode?.trim(),
    importLocal: value.importLocal === true ? true : undefined,
  });
}

export function parseCliAgyPoolLocalImport(value: unknown): CliAgyPoolLocalImport | null {
  if (!isRec(value) || typeof value.available !== "boolean") return null;
  if (!value.available) return { available: false };
  const gatewayUrl = cliAgyPoolGatewayUrl(value.gatewayUrl);
  if (!gatewayUrl) return null;
  if (has(value, "added") && typeof value.added !== "boolean") return null;
  return clean({
    available: true,
    gatewayUrl,
    added: typeof value.added === "boolean" ? value.added : undefined,
  });
}

function parseApiInput(value: unknown): CliAccountApiInput | null {
  if (!isRec(value)) return null;
  const baseUrl = cliApiBaseUrl(value.baseUrl);
  const key = optStr(value, "key", CLI_ACCOUNT_LIMITS.apiKey, 1);
  const model = optStr(value, "model", CLI_ACCOUNT_LIMITS.model);
  if (!baseUrl || key === null || model === null) return null;
  const trimmedKey = key?.trim();
  const trimmedModel = model?.trim();
  // Sent as an HTTP header, so nothing outside visible ASCII can be right.
  if (trimmedKey !== undefined && !/^[\x21-\x7e]+$/.test(trimmedKey)) return null;
  if (trimmedModel !== undefined && trimmedModel !== "" && !API_MODEL_RE.test(trimmedModel)) return null;
  return clean({ baseUrl, key: trimmedKey, model: trimmedModel });
}

export function parseCliShellImports(value: unknown): CliShellImport[] | null {
  if (!Array.isArray(value) || value.length > CLI_ACCOUNT_LIMITS.shellImports) return null;
  const out: CliShellImport[] = [];
  for (const entry of value) {
    const api = parseCliAccountApi(entry);
    if (!api || !isRec(entry)) return null;
    const id = str(entry.id, CLI_ACCOUNT_LIMITS.flowId, 1);
    const name = str(entry.name, CLI_ACCOUNT_LIMITS.name, 1);
    const engine = oneOf(entry.engine, CLI_API_ENGINES);
    if (!id || !name || !engine || typeof entry.added !== "boolean") return null;
    out.push({ id, name, engine, ...api, added: entry.added });
  }
  return out;
}

export function parseCliShellImportIds(value: unknown): string[] | null {
  if (!Array.isArray(value) || !value.length || value.length > CLI_ACCOUNT_LIMITS.shellImports) return null;
  const ids = value.map((id) => str(id, CLI_ACCOUNT_LIMITS.flowId, 1));
  return ids.every((id): id is string => id !== null) ? [...new Set(ids)] : null;
}

export function parseCliAccountWeeklyWindow(value: unknown): CliAccountWeeklyWindow | null {
  if (!isRec(value)) return null;
  const provider = optStr(value, "provider", CLI_ACCOUNT_LIMITS.provider, 1);
  if (provider === null) return null;
  const usedPercent = finite(value.usedPercent, 0, 100);
  const observedAt = int(value.observedAt, 0, COUNTER_MAX);
  const resetsAt = optInt(value, "resetsAt", 0, COUNTER_MAX);
  if (usedPercent === null || observedAt === null || resetsAt === null) return null;
  return clean({ provider, usedPercent, resetsAt, observedAt });
}

export function parseCliAccountView(value: unknown): CliAccountView | null {
  if (!isRec(value)) return null;
  if (!isCliAccountId(value.id)) return null;
  const engine = oneOf(value.engine, CLI_ACCOUNT_ENGINES);
  const name = str(value.name, CLI_ACCOUNT_LIMITS.name, 1);
  const continuationKey = str(value.continuationKey, CLI_ACCOUNT_LIMITS.continuationKey, 1);
  const dirLabel = str(value.dirLabel, CLI_ACCOUNT_LIMITS.dir);
  const status = oneOf(value.status, CLI_ACCOUNT_STATUSES);
  const statusDetail = optStr(value, "statusDetail", CLI_ACCOUNT_LIMITS.statusDetail);
  const deviceId = optStr(value, "deviceId", 128, 1);
  if (
    !engine ||
    !name ||
    !continuationKey ||
    dirLabel === null ||
    !status ||
    statusDetail === null ||
    deviceId === null ||
    typeof value.builtIn !== "boolean" ||
    typeof value.isDefault !== "boolean" ||
    typeof value.sharedHome !== "boolean"
  ) {
    return null;
  }
  let weekly: CliAccountWeeklyWindow[] | undefined;
  if (has(value, "weekly")) {
    if (!Array.isArray(value.weekly) || value.weekly.length > CLI_ACCOUNT_LIMITS.weeklyWindows) return null;
    weekly = [];
    for (const entry of value.weekly) {
      const parsed = parseCliAccountWeeklyWindow(entry);
      if (!parsed) return null;
      weekly.push(parsed);
    }
  }
  const api = has(value, "api") ? parseCliAccountApi(value.api) : undefined;
  const agyPool = has(value, "agyPool") ? parseCliAgyPool(value.agyPool) : undefined;
  if (api === null || agyPool === null || (api && agyPool) || (engine !== "agy" && agyPool) || (has(value, "team") && typeof value.team !== "boolean")) return null;
  return clean({
    id: value.id,
    deviceId,
    engine,
    name,
    builtIn: value.builtIn,
    isDefault: value.isDefault,
    sharedHome: value.sharedHome,
    continuationKey,
    dirLabel,
    status,
    statusDetail,
    weekly,
    api,
    agyPool,
    team: value.team === true ? true : undefined,
  });
}

export function parseCliAccountViews(value: unknown): CliAccountView[] | null {
  if (!Array.isArray(value) || value.length > CLI_ACCOUNT_LIMITS.perDevice) return null;
  const out: CliAccountView[] = [];
  for (const entry of value) {
    const parsed = parseCliAccountView(entry);
    if (!parsed) return null;
    out.push(parsed);
  }
  return out;
}

export function parseCliAuthFlowView(value: unknown): CliAuthFlowView | null {
  if (!isRec(value)) return null;
  const flowId = str(value.flowId, CLI_ACCOUNT_LIMITS.flowId, 1);
  const engine = oneOf(value.engine, CLI_ACCOUNT_ENGINES);
  const method = oneOf(value.method, CLI_AUTH_METHODS);
  const phase = oneOf(value.phase, CLI_AUTH_PHASES);
  const updatedAt = int(value.updatedAt, 0, COUNTER_MAX);
  const deviceId = optStr(value, "deviceId", 128, 1);
  const url = optStr(value, "url", CLI_ACCOUNT_LIMITS.url, 1);
  const userCode = optStr(value, "userCode", CLI_ACCOUNT_LIMITS.userCode, 1);
  const error = optStr(value, "error", CLI_ACCOUNT_LIMITS.error);
  const errorCode = has(value, "errorCode") ? oneOf(value.errorCode, CLI_AUTH_ERROR_CODES) : undefined;
  const expiresAt = optInt(value, "expiresAt", 0, COUNTER_MAX);
  if (
    !flowId ||
    !isCliAccountId(value.accountId) ||
    !engine ||
    !method ||
    !phase ||
    updatedAt === null ||
    deviceId === null ||
    url === null ||
    userCode === null ||
    error === null ||
    errorCode === null ||
    expiresAt === null
  ) {
    return null;
  }
  return clean({
    flowId,
    deviceId,
    accountId: value.accountId,
    engine,
    method,
    phase,
    url,
    userCode,
    error,
    errorCode,
    expiresAt,
    updatedAt,
  });
}

export function parseCliAccountUpsertInput(value: unknown): CliAccountUpsertInput | null {
  if (!isRec(value)) return null;
  const id = has(value, "id") ? (isCliAccountId(value.id) ? value.id : null) : undefined;
  const engine = oneOf(value.engine, CLI_ACCOUNT_ENGINES);
  const name = str(value.name, CLI_ACCOUNT_LIMITS.name, 1);
  const configDir = optStr(value, "configDir", CLI_ACCOUNT_LIMITS.dir);
  const mainDir = optStr(value, "mainDir", CLI_ACCOUNT_LIMITS.dir);
  if (id === null || !engine || !name || !name.trim() || configDir === null || mainDir === null) return null;
  if (has(value, "sharedHome") && typeof value.sharedHome !== "boolean") return null;
  if (has(value, "team") && typeof value.team !== "boolean") return null;
  const api = has(value, "api") ? parseApiInput(value.api) : undefined;
  const agyPool = has(value, "agyPool") ? parseCliAgyPoolInput(value.agyPool) : undefined;
  if (api === null || agyPool === null || (api && !supportsCliApi(engine)) || (api && agyPool) || (engine !== "agy" && agyPool)) return null;
  return clean({
    id,
    engine,
    name: name.trim(),
    sharedHome: value.sharedHome as boolean | undefined,
    configDir,
    mainDir,
    api,
    agyPool,
    team: value.team as boolean | undefined,
  });
}

export function parseCliAuthStartInput(value: unknown): CliAuthStartInput | null {
  if (!isRec(value)) return null;
  const flowId = str(value.flowId, CLI_ACCOUNT_LIMITS.flowId, 1);
  const method = oneOf(value.method, CLI_AUTH_METHODS);
  const claudeType = has(value, "claudeType") ? oneOf(value.claudeType, ["sub", "console"] as const) : undefined;
  if (!flowId || !isCliAccountId(value.accountId) || !method || claudeType === null) return null;
  return clean({ flowId, accountId: value.accountId, method, claudeType });
}

export function parseCliAuthSubmitInput(value: unknown): CliAuthSubmitInput | null {
  if (!isRec(value)) return null;
  const flowId = str(value.flowId, CLI_ACCOUNT_LIMITS.flowId, 1);
  const submitted = str(value.value, CLI_ACCOUNT_LIMITS.submitValue, 1);
  if (!flowId || !submitted || !submitted.trim()) return null;
  return { flowId, value: submitted.trim() };
}
