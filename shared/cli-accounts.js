// Shared contract for NexAgent per-device multi-account management,
// remote sign-in flows, and compact weekly quota snapshots.
// Pure TypeScript with no Node-only APIs.
export const CLI_ACCOUNT_ENGINES = ["codex", "claude", "agy"];
export const CLI_ACCOUNT_STATUSES = ["ok", "unauth", "missing", "conflict", "unknown"];
export const CLI_AUTH_METHODS = ["device", "browser", "oauth", "apikey"];
export const CLI_AUTH_PHASES = [
    "starting",
    "device_code",
    "browser",
    "code_input",
    "submitting",
    "succeeded",
    "failed",
    "cancelled",
];
export const CLI_AUTH_ERROR_CODES = [
    "device_code_disabled",
    "expired",
    "invalid_code",
    "invalid_key",
    "timeout",
    "failed",
];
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
};
export const CLI_ACCOUNT_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
export function isCliAccountEngine(value) {
    return typeof value === "string" && CLI_ACCOUNT_ENGINES.includes(value);
}
export function isCliAccountId(value) {
    return typeof value === "string" && CLI_ACCOUNT_ID_RE.test(value);
}
export function defaultCliAccountId(engine) {
    return `default:${engine}`;
}
const COUNTER_MAX = Number.MAX_SAFE_INTEGER;
const isRec = (v) => typeof v === "object" && v !== null && !Array.isArray(v);
const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k) && o[k] !== undefined;
const clean = (o) => {
    const out = {};
    for (const [k, v] of Object.entries(o))
        if (v !== undefined)
            out[k] = v;
    return out;
};
const str = (v, max, min = 0) => typeof v === "string" && v.length >= min && v.length <= max && !v.includes("\0") ? v : null;
const optStr = (o, k, max, min = 0) => !has(o, k) ? undefined : str(o[k], max, min);
const finite = (v, min, max) => typeof v === "number" && Number.isFinite(v) && v >= min && v <= max ? v : null;
const int = (v, min, max) => typeof v === "number" && Number.isInteger(v) && v >= min && v <= max ? v : null;
const optInt = (o, k, min, max) => !has(o, k) ? undefined : int(o[k], min, max);
const oneOf = (v, list) => typeof v === "string" && list.includes(v) ? v : null;
export function parseCliAccountWeeklyWindow(value) {
    if (!isRec(value))
        return null;
    const provider = optStr(value, "provider", CLI_ACCOUNT_LIMITS.provider, 1);
    if (provider === null)
        return null;
    const usedPercent = finite(value.usedPercent, 0, 100);
    const observedAt = int(value.observedAt, 0, COUNTER_MAX);
    const resetsAt = optInt(value, "resetsAt", 0, COUNTER_MAX);
    if (usedPercent === null || observedAt === null || resetsAt === null)
        return null;
    return clean({ provider, usedPercent, resetsAt, observedAt });
}
export function parseCliAccountView(value) {
    if (!isRec(value))
        return null;
    if (!isCliAccountId(value.id))
        return null;
    const engine = oneOf(value.engine, CLI_ACCOUNT_ENGINES);
    const name = str(value.name, CLI_ACCOUNT_LIMITS.name, 1);
    const continuationKey = str(value.continuationKey, CLI_ACCOUNT_LIMITS.continuationKey, 1);
    const dirLabel = str(value.dirLabel, CLI_ACCOUNT_LIMITS.dir);
    const status = oneOf(value.status, CLI_ACCOUNT_STATUSES);
    const statusDetail = optStr(value, "statusDetail", CLI_ACCOUNT_LIMITS.statusDetail);
    const deviceId = optStr(value, "deviceId", 128, 1);
    if (!engine ||
        !name ||
        !continuationKey ||
        dirLabel === null ||
        !status ||
        statusDetail === null ||
        deviceId === null ||
        typeof value.builtIn !== "boolean" ||
        typeof value.isDefault !== "boolean" ||
        typeof value.sharedHome !== "boolean") {
        return null;
    }
    let weekly;
    if (has(value, "weekly")) {
        if (!Array.isArray(value.weekly) || value.weekly.length > CLI_ACCOUNT_LIMITS.weeklyWindows)
            return null;
        weekly = [];
        for (const entry of value.weekly) {
            const parsed = parseCliAccountWeeklyWindow(entry);
            if (!parsed)
                return null;
            weekly.push(parsed);
        }
    }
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
    });
}
export function parseCliAccountViews(value) {
    if (!Array.isArray(value) || value.length > CLI_ACCOUNT_LIMITS.perDevice)
        return null;
    const out = [];
    for (const entry of value) {
        const parsed = parseCliAccountView(entry);
        if (!parsed)
            return null;
        out.push(parsed);
    }
    return out;
}
export function parseCliAuthFlowView(value) {
    if (!isRec(value))
        return null;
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
    if (!flowId ||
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
        expiresAt === null) {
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
export function parseCliAccountUpsertInput(value) {
    if (!isRec(value))
        return null;
    const id = has(value, "id") ? (isCliAccountId(value.id) ? value.id : null) : undefined;
    const engine = oneOf(value.engine, CLI_ACCOUNT_ENGINES);
    const name = str(value.name, CLI_ACCOUNT_LIMITS.name, 1);
    const configDir = optStr(value, "configDir", CLI_ACCOUNT_LIMITS.dir);
    const mainDir = optStr(value, "mainDir", CLI_ACCOUNT_LIMITS.dir);
    if (id === null || !engine || !name || !name.trim() || configDir === null || mainDir === null)
        return null;
    if (has(value, "sharedHome") && typeof value.sharedHome !== "boolean")
        return null;
    return clean({
        id,
        engine,
        name: name.trim(),
        sharedHome: value.sharedHome,
        configDir,
        mainDir,
    });
}
export function parseCliAuthStartInput(value) {
    if (!isRec(value))
        return null;
    const flowId = str(value.flowId, CLI_ACCOUNT_LIMITS.flowId, 1);
    const method = oneOf(value.method, CLI_AUTH_METHODS);
    const claudeType = has(value, "claudeType") ? oneOf(value.claudeType, ["sub", "console"]) : undefined;
    if (!flowId || !isCliAccountId(value.accountId) || !method || claudeType === null)
        return null;
    return clean({ flowId, accountId: value.accountId, method, claudeType });
}
export function parseCliAuthSubmitInput(value) {
    if (!isRec(value))
        return null;
    const flowId = str(value.flowId, CLI_ACCOUNT_LIMITS.flowId, 1);
    const submitted = str(value.value, CLI_ACCOUNT_LIMITS.submitValue, 1);
    if (!flowId || !submitted || !submitted.trim())
        return null;
    return { flowId, value: submitted.trim() };
}
