import { CLI_LIMITS, isCliEffort, isCliEngine, isCliModel } from "./cli-agents.ts";
// Shared by the broker validator, the device protocol and the task board.
export const DISPATCH_DONE_WHEN_MAX = 6;
export const DISPATCH_DONE_WHEN_ITEM_MAX = 200;
export function isDispatchCheckItem(item) {
    if (item === "git:clean" || item === "git:pushed")
        return true;
    if (!item.startsWith("file:") || item.length > 2 * DISPATCH_DONE_WHEN_ITEM_MAX || Array.from(item).length > DISPATCH_DONE_WHEN_ITEM_MAX)
        return false;
    const name = item.slice(5);
    return Boolean(name.trim()) && name !== "~" && !/^(?:[\\/]|[A-Za-z]:|~[\\/])|[\p{Cc}\p{Zl}\p{Zp}]/u.test(name)
        && !name.split(/[\\/]/).includes("..");
}
export function parseDispatchChecks(value) {
    if (!Array.isArray(value))
        return [];
    return value.slice(0, DISPATCH_DONE_WHEN_MAX).flatMap((row) => {
        if (!row || typeof row.item !== "string" || !isDispatchCheckItem(row.item)
            || (row.ok !== null && typeof row.ok !== "boolean") || typeof row.detail !== "string")
            return [];
        return [{ item: row.item, ok: row.ok, detail: row.detail }];
    });
}
export function dispatchCheckLine(check) {
    if (check.ok)
        return `✓ ${check.item}`;
    return `${check.ok === false ? "✗ " : ""}${check.item} · ${check.detail}`;
}
export const EMPTY_DISPATCH_TARGET = { deviceId: null, engine: null, model: "", effort: "" };
export function emptyDispatchTarget() {
    return { ...EMPTY_DISPATCH_TARGET };
}
export function emptyDispatchConfig() {
    return { primary: emptyDispatchTarget(), fallback: null };
}
export function emptyDispatchDefaults() {
    return { global: emptyDispatchConfig(), bots: {} };
}
export function isDispatchTargetEmpty(target) {
    if (!target)
        return true;
    return !target.deviceId && !target.engine && !target.model && !target.effort;
}
export function isDispatchConfigEmpty(config) {
    if (!config)
        return true;
    return isDispatchTargetEmpty(config.primary) && isDispatchTargetEmpty(config.fallback);
}
export function parseDispatchTarget(value) {
    if (!value || typeof value !== "object")
        return emptyDispatchTarget();
    const raw = value;
    const deviceRaw = typeof raw.deviceId === "string" ? raw.deviceId.trim() : "";
    const deviceId = deviceRaw && deviceRaw.length <= CLI_LIMITS.deviceId ? deviceRaw : null;
    if (!isCliEngine(raw.engine))
        return { deviceId, engine: null, model: "", effort: "" };
    const engine = raw.engine;
    const model = typeof raw.model === "string" && isCliModel(raw.model.trim()) ? raw.model.trim() : "";
    const effort = typeof raw.effort === "string" && isCliEffort(engine, raw.effort.trim()) ? raw.effort.trim() : "";
    return { deviceId, engine, model, effort };
}
export function parseDispatchConfig(value) {
    if (!value || typeof value !== "object")
        return emptyDispatchConfig();
    const raw = value;
    // Tolerate legacy flat `{ engine, model, effort }` objects.
    if (!("primary" in raw) && !("fallback" in raw)) {
        return { primary: parseDispatchTarget(raw), fallback: null };
    }
    const primary = parseDispatchTarget(raw.primary);
    const parsedFallback = raw.fallback ? parseDispatchTarget(raw.fallback) : null;
    const fallback = parsedFallback && parsedFallback.engine ? parsedFallback : null;
    return { primary, fallback };
}
export function parseDispatchDefaults(value) {
    if (!value || typeof value !== "object")
        return emptyDispatchDefaults();
    const raw = value;
    const global = parseDispatchConfig(raw.global);
    const bots = {};
    if (raw.bots && typeof raw.bots === "object" && !Array.isArray(raw.bots)) {
        for (const [botId, entry] of Object.entries(raw.bots)) {
            if (!botId || botId.length > 128)
                continue;
            const parsed = parseDispatchConfig(entry);
            if (!isDispatchConfigEmpty(parsed))
                bots[botId] = parsed;
        }
    }
    return { global, bots };
}
/** Returns ordered `cli.start` candidates: `[primary]` or `[primary, fallback]`.
 * Precedence: explicit > Bot override > global fallback.
 * Never carries `model` or `effort` across a different `engine`, and skips
 * `fallback` when the caller explicitly requested a specific `engine`. */
export function resolveDispatchCandidates(defaults, botId, explicit) {
    const override = defaults.bots[botId];
    const winner = override && !isDispatchConfigEmpty(override) ? override : defaults.global;
    const primaryDevice = explicit?.deviceId ?? winner.primary.deviceId;
    const primaryEngine = explicit?.engine ?? winner.primary.engine;
    const sameEngine = primaryEngine !== null && winner.primary.engine === primaryEngine;
    const primary = {
        deviceId: primaryDevice,
        engine: primaryEngine,
        model: explicit?.model !== undefined ? explicit.model : (sameEngine ? winner.primary.model : ""),
        effort: explicit?.effort !== undefined ? explicit.effort : (sameEngine ? winner.primary.effort : ""),
        isFallback: false,
    };
    const out = [primary];
    if (!explicit?.engine && winner.fallback?.engine) {
        out.push({
            deviceId: explicit?.deviceId ?? winner.fallback.deviceId ?? winner.primary.deviceId,
            engine: winner.fallback.engine,
            model: winner.fallback.model,
            effort: winner.fallback.effort,
            isFallback: true,
        });
    }
    return out;
}
