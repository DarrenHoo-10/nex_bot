import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { PREVIEW_JPEG_QUALITY, PREVIEW_MAX_DIMENSION } from "../../shared/computer-preview.ts";
import { secretRefsIn } from "../../shared/secrets.ts";
import { NexComputerDriver } from "./computer-native.ts";
import { WindowsComputerPreviewDriver } from "./computer-windows-preview.ts";
import { sameProcessStart } from "./cli-agents-node/liveness.ts";
import { phoneReads } from "./phone.ts";
// Both NexComputer and cua-driver use the same operation and permission boundary.
export const computerReads = [
    "tools",
    "check_permissions",
    "list_apps",
    "list_windows",
    "get_window_state",
    "get_desktop_state",
    "get_screen_size",
    "get_cursor_position",
    "zoom",
    "verify_state",
    "clipboard_read",
];
export const computerWrites = [
    "launch_app",
    "bring_to_front",
    "set_window_frame",
    "click",
    "double_click",
    "right_click",
    "move_cursor",
    "type_text",
    "set_value",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
    "invoke_menu",
    "clipboard_write",
    "run_steps",
];
export const computerOperations = [...computerReads, ...computerWrites];
export function isDeviceRead(action, args) {
    return ["device.info", "device.list", "device.read"].includes(action)
        || (action === "device.phone" && phoneReads.includes(String(args.operation)))
        || (action === "device.computer" && computerReads.includes(String(args.operation)));
}
const RUN_STEPS_ALLOWED_TOOLS = new Set([
    "click",
    "double_click",
    "right_click",
    "set_value",
    "type_text",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
    "move_cursor",
]);
const FORBIDDEN_KEYS = ["session", "session_id", "socket", "url", "profile", "screenshot_out_file"];
const RUN_STEPS_OUTER_TARGET_KEYS = [
    "pid",
    "window_id",
    "target",
    "element_token",
    "delivery_mode",
    "scope",
    "screenshot_id",
];
const RUN_STEPS_OUTER_TARGET_KEY_SET = new Set(RUN_STEPS_OUTER_TARGET_KEYS);
const RUN_STEPS_CHECK_OUTER_TARGET_KEYS = [
    "pid",
    "window_id",
    "target",
    "element_token",
];
const RUN_STEPS_CHECK_OUTER_TARGET_KEY_SET = new Set(RUN_STEPS_CHECK_OUTER_TARGET_KEYS);
const OBSERVATION_TTL_MS = 120_000;
const MAX_TRACKED_SNAPSHOTS = 64;
const MAX_TRACKED_WINDOW_META = 256;
const WINDOW_ONLY_OPERATIONS = new Set([
    "get_window_state",
    "verify_state",
    "zoom",
    "bring_to_front",
    "set_window_frame",
    "invoke_menu",
    "set_value",
    "double_click",
    "right_click",
]);
const DUAL_SCOPE_WRITES = new Set([
    "click",
    "type_text",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
    "move_cursor",
]);
const NO_TARGET_READS = new Set([
    "tools",
    "check_permissions",
    "list_apps",
    "list_windows",
    "get_desktop_state",
    "get_screen_size",
    "get_cursor_position",
    "clipboard_read",
]);
export function nativeSdkLibraryName(platform = process.platform) {
    if (platform === "win32")
        return "cua_driver_sdk.dll";
    if (platform === "darwin")
        return "libcua_driver_sdk.dylib";
    if (platform === "linux")
        return "libcua_driver_sdk.so";
    return undefined;
}
function isPlainObject(value) {
    return !!value && typeof value === "object" && !Array.isArray(value);
}
function positiveInt(value) {
    return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : undefined;
}
function readOptionalPositiveInt(obj, key) {
    if (!obj || !(key in obj) || obj[key] === undefined)
        return undefined;
    const parsed = positiveInt(obj[key]);
    if (parsed === undefined)
        throw new Error(`无效的 ${key}：须为正整数`);
    return parsed;
}
function valuesEqual(a, b) {
    if (Object.is(a, b))
        return true;
    if (Array.isArray(a) && Array.isArray(b)) {
        return a.length === b.length && a.every((item, index) => valuesEqual(item, b[index]));
    }
    if (isPlainObject(a) && isPlainObject(b)) {
        const keysA = Object.keys(a).filter((key) => a[key] !== undefined);
        const keysB = Object.keys(b).filter((key) => b[key] !== undefined);
        if (keysA.length !== keysB.length)
            return false;
        return keysA.every((key) => key in b && valuesEqual(a[key], b[key]));
    }
    return false;
}
function checkForbiddenDeep(value) {
    if (Array.isArray(value)) {
        for (const item of value)
            checkForbiddenDeep(item);
    }
    else if (isPlainObject(value)) {
        checkForbiddenKeys(value);
    }
}
function extractWindowTargetIds(params) {
    if (params.target !== undefined && !isPlainObject(params.target)) {
        throw new Error("目标格式无效，target 必须是对象");
    }
    const targetObj = isPlainObject(params.target) ? params.target : undefined;
    const targetKind = typeof targetObj?.kind === "string" ? targetObj.kind : undefined;
    const targetPid = readOptionalPositiveInt(targetObj, "pid");
    const topPid = readOptionalPositiveInt(params, "pid");
    if (targetPid !== undefined && topPid !== undefined && targetPid !== topPid) {
        throw new Error("目标冲突：target.pid 与顶层 pid 不一致");
    }
    const targetWindowId = readOptionalPositiveInt(targetObj, "window_id");
    const topWindowId = readOptionalPositiveInt(params, "window_id");
    if (targetWindowId !== undefined && topWindowId !== undefined && targetWindowId !== topWindowId) {
        throw new Error("目标冲突：target.window_id 与顶层 window_id 不一致");
    }
    return {
        targetObj,
        targetKind,
        pid: targetPid ?? topPid,
        windowId: targetWindowId ?? topWindowId,
    };
}
function checkForbiddenKeys(obj) {
    if (FORBIDDEN_KEYS.some((key) => key in obj)) {
        throw new Error("不允许指定外部 computer use 会话、连接或文件输出");
    }
}
function structuredErrorCode(structured) {
    if (!isPlainObject(structured))
        return undefined;
    return nonEmptyString(structured.error_code) ?? nonEmptyString(structured.code);
}
function hasBackgroundUnavailable(result, structured) {
    if (!result.isError && !(isPlainObject(structured) && structured.ok === false))
        return false;
    if (result.errorCode !== undefined)
        return result.errorCode === "background_unavailable";
    return structuredErrorCode(structured) === "background_unavailable";
}
function nonNegativeInt(value) {
    return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;
}
function isRunStepsFailure(provider, result, structured) {
    if (result.isError)
        return true;
    if (provider === "cua" && isPlainObject(structured)) {
        if (structured.ok === false)
            return true;
        if (structured.failed_step !== undefined && structured.failed_step !== null)
            return true;
        if (Array.isArray(structured.steps) && structured.steps.some((row) => isPlainObject(row) && (row.ok === false || (typeof row.code === "string" && row.code.length > 0)))) {
            return true;
        }
    }
    return false;
}
function resolveRunStepsBackgroundUnavailableWindowKey(provider, result, structured, runStepsInfo) {
    if (!isRunStepsFailure(provider, result, structured) || !isPlainObject(structured))
        return undefined;
    const isCua = provider === "cua";
    if (!isCua && !hasBackgroundUnavailable(result, structured))
        return undefined;
    const failedAt = isCua ? nonNegativeInt(structured.failed_step) : nonNegativeInt(structured.failed_at);
    if (failedAt === undefined || failedAt >= runStepsInfo.stepTargets.length)
        return undefined;
    const failedTarget = runStepsInfo.stepTargets[failedAt];
    if (!failedTarget || failedTarget.kind !== "window" || !failedTarget.windowKey)
        return undefined;
    if (!Array.isArray(structured.steps))
        return undefined;
    // Earlier reported steps must be ok: true so inconsistent arrays never elevate foreground rights.
    for (const row of structured.steps) {
        if (isPlainObject(row) && typeof row.index === "number" && row.index < failedAt && row.ok !== true) {
            return undefined;
        }
    }
    const failedRow = structured.steps.find((row) => isPlainObject(row) && row.index === failedAt);
    if (!failedRow || failedRow.ok !== false)
        return undefined;
    const rowCode = isCua ? nonEmptyString(failedRow.code) : nonEmptyString(failedRow.error_code);
    if (rowCode !== "background_unavailable")
        return undefined;
    const expectedTool = runStepsInfo.normalizedSteps[failedAt]?.tool;
    if (typeof expectedTool !== "string" || failedRow.tool !== expectedTool)
        return undefined;
    return failedTarget.windowKey;
}
function hasNonEmptyScreenshot(result) {
    return Array.isArray(result.images) && result.images.some((image) => typeof image?.dataBase64 === "string" && image.dataBase64.trim().length > 0);
}
function hasObservationContent(result, structured) {
    return extractSnapshotId(structured) !== undefined || hasNonEmptyScreenshot(result);
}
function normalizeRunStepsObservation(provider, result, structured, runStepsInfo) {
    if (isRunStepsFailure(provider, result, structured))
        return undefined;
    if (!runStepsInfo.hasObserve || !isPlainObject(structured) || structured.observation_error !== undefined) {
        return undefined;
    }
    if (provider === "cua") {
        // Locked CUA 0.68.0 batch_tools.rs returns `{ ok, steps, observation: { ok, state: { pid, window_id, ... } } }`.
        if (structured.ok !== undefined && structured.ok !== true)
            return undefined;
        if (Array.isArray(structured.steps)) {
            if (structured.steps.length !== runStepsInfo.normalizedSteps.length)
                return undefined;
            for (let i = 0; i < runStepsInfo.normalizedSteps.length; i++) {
                const row = structured.steps[i];
                if (!isPlainObject(row) || row.ok !== true)
                    return undefined;
                if (row.index !== undefined && row.index !== i)
                    return undefined;
                const expectedTool = runStepsInfo.normalizedSteps[i]?.tool;
                if (typeof expectedTool === "string" && row.tool !== expectedTool)
                    return undefined;
            }
        }
        const observation = structured.observation;
        if (!isPlainObject(observation) || observation.ok !== true)
            return undefined;
        const state = observation.state;
        if (!isPlainObject(state))
            return undefined;
        if (state.isError === true || state.error != null || state.error_code != null || state.code != null)
            return undefined;
        const pid = positiveInt(state.pid);
        const windowId = positiveInt(state.window_id);
        if (!pid || !windowId)
            return undefined;
        const key = `${pid}:${windowId}`;
        if (!runStepsInfo.allowedObservedWindowKeys.has(key))
            return undefined;
        if (runStepsInfo.observeTarget && runStepsInfo.observeTarget.windowKey !== key)
            return undefined;
        const snapshotId = nonEmptyString(state.snapshot_id);
        if (!snapshotId && !hasNonEmptyScreenshot(result))
            return undefined;
        return { pid, windowId, snapshotId, meta: extractWindowMeta(state) };
    }
    // Native (NexComputer): flat `observation` paired with explicit `observed: { pid, window_id }`.
    if (structured.failed_at !== undefined && structured.failed_at !== null)
        return undefined;
    if (!isPlainObject(structured.observed) || !hasObservationContent(result, structured))
        return undefined;
    const pid = positiveInt(structured.observed.pid);
    const windowId = positiveInt(structured.observed.window_id);
    if (!pid || !windowId)
        return undefined;
    const key = `${pid}:${windowId}`;
    if (!runStepsInfo.allowedObservedWindowKeys.has(key))
        return undefined;
    const obs = isPlainObject(structured.observation) ? structured.observation : structured;
    return {
        pid,
        windowId,
        snapshotId: extractSnapshotId(structured),
        screenshotId: extractScreenshotId(obs),
        meta: extractWindowMeta(obs),
    };
}
const TARGET_REVOKING_ERROR_CODES = new Set([
    "self_target",
    "window_not_found",
    "window_id_not_found",
    "window_gone",
    "window_owner_pid_mismatch",
    "pid_not_running",
    "permission_denied",
    "user_aborted",
]);
// CUA 0.68.0 `wait_for` and `expect` share `Check::parse` (`batch_tools/locate.rs`).
const CUA_CHECK_KEYS = new Set([
    "role",
    "name",
    "text",
    "gone",
    "value",
    "value_contains",
    "enabled",
    "selected",
    "timeout_ms",
    "pid",
    "window_id",
    "target",
]);
const CUA_MAX_EXPECT_CHECKS = 4;
const CUA_MAX_CHECK_TIMEOUT_MS = 10_000;
function extractWindowFrameSize(structured) {
    if (!isPlainObject(structured))
        return undefined;
    const candidates = [structured.frame, structured.bounds, structured.window_frame];
    for (const cand of candidates) {
        if (!isPlainObject(cand))
            continue;
        const width = cand.width;
        const height = cand.height;
        if (typeof width === "number" && Number.isFinite(width) && width > 0 && typeof height === "number" && Number.isFinite(height) && height > 0) {
            return { width, height };
        }
    }
    if (isPlainObject(structured.observation)) {
        const nested = extractWindowFrameSize(structured.observation);
        if (nested)
            return nested;
        if (isPlainObject(structured.observation.state)) {
            return extractWindowFrameSize(structured.observation.state);
        }
    }
    return undefined;
}
function encodeCuaCheckStep(step, fallbackTarget) {
    const key = "wait_for" in step ? "wait_for" : "expect" in step ? "expect" : undefined;
    if (!key)
        throw new Error("run_steps 检查步骤格式无效");
    if (step.element_token !== undefined && step.element_token !== null) {
        throw new Error(`CUA run_steps 的 ${key} 不支持 element_token，请改用 role/name/text 条件`);
    }
    const rawBody = step[key];
    const isArray = key === "expect" && Array.isArray(rawBody);
    const rawPreds = isArray ? rawBody : [rawBody];
    if (key === "expect" && rawPreds.length > CUA_MAX_EXPECT_CHECKS) {
        throw new Error(`CUA run_steps 的 expect 最多支持 ${CUA_MAX_EXPECT_CHECKS} 个检查条件`);
    }
    const boundPreds = rawPreds.map((rawPred) => {
        if (!isPlainObject(rawPred))
            throw new Error(`run_steps 的 ${key} 条件必须是对象`);
        if (rawPred.app !== undefined || rawPred.window !== undefined || rawPred.scope !== undefined) {
            throw new Error(`CUA run_steps 的 ${key} 条件不支持 app/window/scope，请使用 pid 和 window_id`);
        }
        for (const field of Object.keys(rawPred)) {
            if (rawPred[field] === undefined)
                continue;
            if (!CUA_CHECK_KEYS.has(field)) {
                throw new Error(`CUA run_steps 的 ${key} 条件不支持字段 ${field}`);
            }
        }
        for (const strKey of ["role", "name", "text", "value", "value_contains"]) {
            if (rawPred[strKey] !== undefined && (typeof rawPred[strKey] !== "string" || rawPred[strKey].trim().length === 0)) {
                throw new Error(`CUA run_steps 的 ${key} 条件字段 ${strKey} 须为非空字符串`);
            }
        }
        for (const boolKey of ["gone", "enabled", "selected"]) {
            if (rawPred[boolKey] !== undefined && typeof rawPred[boolKey] !== "boolean") {
                throw new Error(`CUA run_steps 的 ${key} 条件字段 ${boolKey} 须为布尔值`);
            }
        }
        if (rawPred.timeout_ms !== undefined) {
            if (typeof rawPred.timeout_ms !== "number" ||
                !Number.isSafeInteger(rawPred.timeout_ms) ||
                rawPred.timeout_ms < 0 ||
                rawPred.timeout_ms > CUA_MAX_CHECK_TIMEOUT_MS) {
                throw new Error(`CUA run_steps 的 ${key} 条件 timeout_ms 须为 0 到 ${CUA_MAX_CHECK_TIMEOUT_MS} 的整数`);
            }
        }
        const hasRole = rawPred.role !== undefined;
        const hasName = rawPred.name !== undefined;
        const hasText = rawPred.text !== undefined;
        if (!hasRole && !hasName && !hasText) {
            throw new Error(`CUA run_steps 的 ${key} 条件必须至少提供 role、name 或 text 选择器`);
        }
        const hasAttrCheck = rawPred.value !== undefined ||
            rawPred.value_contains !== undefined ||
            rawPred.enabled !== undefined ||
            rawPred.selected !== undefined;
        if (rawPred.gone === true && hasAttrCheck) {
            throw new Error(`CUA run_steps 的 ${key} 条件不能将 gone: true 与 value/value_contains/enabled/selected 同时使用`);
        }
        if (hasAttrCheck && !hasRole && !hasName) {
            throw new Error(`CUA run_steps 的 ${key} 条件使用 value/value_contains/enabled/selected 时必须提供 role 或 name`);
        }
        const predIds = extractWindowTargetIds(rawPred);
        if (predIds.targetObj && predIds.targetKind !== "window") {
            throw new Error(`CUA run_steps 的 ${key} 条件仅支持窗口目标`);
        }
        if ((predIds.pid !== undefined) !== (predIds.windowId !== undefined)) {
            throw new Error(`CUA run_steps 的 ${key} 条件目标不完整，须同时提供 pid 和 window_id`);
        }
        const pid = predIds.pid ?? fallbackTarget.pid;
        const windowId = predIds.windowId ?? fallbackTarget.windowId;
        if (predIds.pid !== undefined && predIds.pid !== fallbackTarget.pid) {
            throw new Error("目标冲突：检查条件中的 pid 与步骤目标不一致");
        }
        if (predIds.windowId !== undefined && predIds.windowId !== fallbackTarget.windowId) {
            throw new Error("目标冲突：检查条件中的 window_id 与步骤目标不一致");
        }
        const next = {};
        for (const [field, value] of Object.entries(rawPred)) {
            if (field === "target" || value === undefined)
                continue;
            next[field] = value;
        }
        next.pid = pid;
        next.window_id = windowId;
        return next;
    });
    // CUA 0.68.0 parse_step treats outer pid/window_id/target as a tool name; emit ONLY `{ wait_for }` / `{ expect }`.
    return { [key]: isArray ? boundPreds : boundPreds[0] };
}
function extractScreenshotId(structured) {
    if (!isPlainObject(structured))
        return undefined;
    const direct = nonEmptyString(structured.screenshot_id);
    if (direct)
        return direct;
    if (isPlainObject(structured.screenshot)) {
        const nested = nonEmptyString(structured.screenshot.screenshot_id);
        if (nested)
            return nested;
    }
    if (isPlainObject(structured.observation)) {
        return extractScreenshotId(structured.observation);
    }
    return undefined;
}
function clampWindowObserveArgs(params) {
    const hasQuery = typeof params.query === "string" && params.query.trim().length > 0;
    const maxElementsCap = hasQuery ? 2000 : 500;
    const defaultElements = hasQuery ? 500 : 250;
    const rawDim = params.max_image_dimension ?? params.max_dimension;
    const maxDim = rawDim === undefined || Number(rawDim) <= 0 ? 1280 : Math.min(Number(rawDim), 1920);
    return {
        ...params,
        max_elements: Math.min(Math.max(1, Number(params.max_elements) || defaultElements), maxElementsCap),
        max_depth: Math.min(Math.max(1, Number(params.max_depth) || 16), 25),
        max_dimension: maxDim,
        max_image_dimension: maxDim,
    };
}
function extractSnapshotId(structured) {
    if (!isPlainObject(structured))
        return undefined;
    const direct = nonEmptyString(structured.snapshot_id);
    if (direct)
        return direct;
    if (isPlainObject(structured.observation)) {
        return nonEmptyString(structured.observation.snapshot_id);
    }
    return undefined;
}
function nonEmptyString(value) {
    return typeof value === "string" && value.trim().length > 0 ? value : undefined;
}
function extractWindowMeta(obj) {
    if (!isPlainObject(obj))
        return {};
    const app = nonEmptyString(obj.app_name) ?? nonEmptyString(obj.app) ?? nonEmptyString(obj.owner_name);
    const title = nonEmptyString(obj.window_title) ?? nonEmptyString(obj.title);
    return { ...(app ? { app } : {}), ...(title ? { title } : {}) };
}
const KNOWN_PROTECTED_BUNDLE_IDS = new Set([
    "cn.nexorai.nexbot.mac",
    "cn.nexorai.nexbot",
    "com.nexbot.client",
    "com.openmausbot.app",
]);
function normalizeExePath(value) {
    const trimmed = value.trim();
    const normalized = trimmed.replace(/\\/g, "/").replace(/\/+$/, "");
    return process.platform === "win32" || process.platform === "darwin" ? normalized.toLowerCase() : normalized;
}
function isStaticProtectedBundleId(bundleId) {
    if (!bundleId)
        return false;
    const lowered = bundleId.trim().toLowerCase();
    if (!lowered)
        return false;
    if (KNOWN_PROTECTED_BUNDLE_IDS.has(lowered))
        return true;
    if (lowered.startsWith("cn.nexorai.nexbot.") || lowered.startsWith("com.nexbot.client."))
        return true;
    const envBundle = process.env.CUA_DRIVER_HOST_BUNDLE_ID?.trim().toLowerCase();
    return Boolean(envBundle && lowered === envBundle);
}
function isStaticProtectedExecutable(executablePath) {
    if (!executablePath)
        return false;
    const normalized = normalizeExePath(executablePath);
    if (!normalized)
        return false;
    if (normalized.includes("/nexbot.app/") || normalized.endsWith("/nexbot.app") || normalized === "nexbot.app")
        return true;
    if (/(?:^|\/)(?:nexbot(?:\s+client)?(?:\.exe)?|openmausbot(?:\.exe)?|nexbot-win-helper\.exe|nexbot-mac-helper)$/.test(normalized)) {
        return true;
    }
    return false;
}
function isProtectedAppName(name) {
    if (!name)
        return false;
    const lowered = name.trim().toLowerCase().replace(/\.(app|exe)$/i, "");
    return lowered === "nexbot" || lowered === "nexbot client" || lowered === "openmausbot" || lowered === "nexbot-win-helper" || lowered === "nexbot-mac-helper";
}
function isProtectedLaunchUrl(raw) {
    const trimmed = raw.trim();
    if (!trimmed)
        return false;
    try {
        const url = new URL(trimmed);
        const scheme = url.protocol.toLowerCase();
        if (scheme === "nexbot:" || scheme === "openmausbot:")
            return true;
        if (scheme === "file:" && isStaticProtectedExecutable(decodeURIComponent(url.pathname)))
            return true;
    }
    catch {
        if (isStaticProtectedExecutable(trimmed))
            return true;
    }
    return false;
}
function hasDesktopScopeInObject(obj, depth = 0) {
    if (depth > 6)
        return false;
    if (obj.scope === "desktop")
        return true;
    const target = isPlainObject(obj.target) ? obj.target : undefined;
    if (typeof target?.kind === "string" && target.kind === "desktop")
        return true;
    for (const val of Object.values(obj)) {
        if (isPlainObject(val) && hasDesktopScopeInObject(val, depth + 1))
            return true;
    }
    return false;
}
function checkForbiddenKeysDeep(obj, depth = 0) {
    if (depth > 6)
        return;
    checkForbiddenKeys(obj);
    for (const val of Object.values(obj)) {
        if (isPlainObject(val))
            checkForbiddenKeysDeep(val, depth + 1);
    }
}
function extractWindowInspection(obj) {
    const pid = positiveInt(obj.pid);
    const windowId = positiveInt(obj.window_id) ?? positiveInt(obj.windowId);
    const bundleId = typeof obj.bundle_id === "string" ? obj.bundle_id : typeof obj.bundleId === "string" ? obj.bundleId : undefined;
    const executablePath = typeof obj.executable_path === "string"
        ? obj.executable_path
        : typeof obj.executablePath === "string"
            ? obj.executablePath
            : typeof obj.process_path === "string"
                ? obj.process_path
                : undefined;
    const processCreateTime = typeof obj.process_create_time === "string"
        ? obj.process_create_time
        : typeof obj.processCreateTime === "string"
            ? obj.processCreateTime
            : undefined;
    return {
        ...(pid ? { pid } : {}),
        ...(windowId ? { windowId } : {}),
        ...(bundleId ? { bundleId } : {}),
        ...(executablePath ? { executablePath } : {}),
        ...(processCreateTime ? { processCreateTime } : {}),
    };
}
export class ComputerExecutor {
    activeProvider;
    activeDriver;
    pendingDriver;
    closingDrivers = new Set();
    loading;
    closed = false;
    observed = new Map();
    listedWindows = new Map();
    snapshots = new Map();
    windowMeta = new Map();
    windowIdentities = new Map();
    windowFrameSizes = new Map();
    windowScreenshots = new Map();
    zoomScreenshots = new Map();
    foregroundAllowed = new Map();
    desktopObservedAt = 0;
    desktopEpoch = 0;
    lockState;
    protectedIdentities;
    currentPreviewTarget;
    currentPreviewGeneration = 0;
    windowsPreview;
    windowsPreviewProbing;
    /** Fired when `supportsPreview()` changes (e.g. Windows probe or macOS `ping`/downgrade). */
    onCapabilityChange;
    /** Fired whenever `previewTarget` switches or is cleared. */
    onPreviewTargetChange;
    resources;
    platform;
    options;
    // Explicit fields: the forked worker runs under --experimental-strip-types,
    // which rejects TypeScript parameter properties.
    constructor(options = {}) {
        this.options = options;
        this.platform = options.platform ?? process.platform;
        const root = options.executorRoot ?? path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
        this.resources = path.join(root, "computer-runtime");
        this.lockState = options.initialLockState ?? "unlocked";
        this.protectedIdentities = [...(options.protectedIdentities ?? [])];
    }
    cuaLibrary() {
        const lib = nativeSdkLibraryName(this.platform);
        if (lib && ["sdk.mjs", `native/${lib}`, "native/cua_driver_node_runtime.node"].every((file) => existsSync(path.join(this.resources, file))))
            return lib;
    }
    select() {
        const forced = process.env.NEXBOT_COMPUTER_PROVIDER;
        if (this.platform === "darwin" && forced !== "cua") {
            const binary = path.resolve(this.resources, "..", "computer-native", "nex-computer");
            if (existsSync(binary))
                return { provider: "nex-computer:embedded", binary };
            // Standalone daemon auto-selection is disabled by default because pure Node.js cannot verify
            // LOCAL_PEERPID on Unix domain sockets; require explicit opt-in via NEX_COMPUTER_APP or
            // NEXBOT_ALLOW_STANDALONE_COMPUTER=1.
            const explicitApp = process.env.NEX_COMPUTER_APP?.trim() || undefined;
            const allowStandalone = Boolean(explicitApp) || process.env.NEXBOT_ALLOW_STANDALONE_COMPUTER === "1";
            if (allowStandalone) {
                const home = this.options.home ?? os.homedir();
                const socketPath = path.join(home, "Library/Caches/nex-computer/nex-computer.sock");
                const appPath = [
                    explicitApp,
                    path.join(home, "Applications/NexComputer.app"),
                    path.join(this.options.applications ?? "/Applications", "NexComputer.app"),
                ].find((app) => app && existsSync(app));
                if (appPath || existsSync(socketPath))
                    return { provider: "nex-computer:standalone", socketPath, appPath };
            }
            if (forced === "native")
                return { provider: "none" };
        }
        const lib = this.cuaLibrary();
        return lib ? { provider: "cua", lib } : { provider: "none" };
    }
    get provider() {
        return this.activeProvider ?? this.select().provider;
    }
    /** Replaces the locally registered protected NexBot process/window identities. */
    setProtectedIdentities(identities) {
        this.protectedIdentities = [...identities];
    }
    /** Adds one protected local NexBot process/window identity (e.g. a newly opened window or helper). */
    registerProtectedIdentity(identity) {
        this.protectedIdentities.push(identity);
    }
    /** Current monotonic desktop state generation (incremented on lock, unlock, helper disconnect, or session switch). */
    getDesktopEpoch() {
        return this.desktopEpoch;
    }
    /** Current known desktop lock state. */
    getLockState() {
        return this.lockState;
    }
    /** Increments `desktopEpoch` and clears all cached observations, window lists, snapshots and foreground grants. */
    invalidateDesktopState(_reason) {
        this.desktopEpoch += 1;
        this.observed.clear();
        this.listedWindows.clear();
        this.snapshots.clear();
        this.windowIdentities.clear();
        this.windowScreenshots.clear();
        this.zoomScreenshots.clear();
        this.foregroundAllowed.clear();
        this.desktopObservedAt = 0;
        this.clearPreviewTarget();
        return this.desktopEpoch;
    }
    /** Updates desktop lock state and invalidates all caches on transition (and on locked/unknown updates). */
    setLockState(next, reason) {
        const changed = next !== this.lockState;
        this.lockState = next;
        if (changed || next === "locked" || next === "unknown") {
            this.invalidateDesktopState(reason ?? `lock:${next}`);
        }
    }
    /** Called when the OS lock/power helper disconnects: marks lock state unknown and invalidates caches. */
    notifyHelperDisconnected() {
        this.setLockState("unknown", "helper_disconnected");
    }
    /** Called when the desktop user session switches (fast user switching / RDP disconnect): invalidates caches. */
    notifySessionSwitched() {
        this.setLockState("unknown", "session_switched");
    }
    screenLockedResult() {
        return {
            text: "当前屏幕已锁定，无法执行界面操作。请改用终端命令（device.exec）或 CLI Agent 继续任务。",
            structured: { screen_locked: true },
            images: [],
            isError: true,
            errorCode: "screen_locked",
        };
    }
    available() {
        return this.select().provider !== "none";
    }
    windowsPreviewBinaryPath() {
        return this.options.windowsPreviewBinary
            ?? path.resolve(this.resources, "..", "computer-native", "nex-computer-preview.exe");
    }
    /**
     * True when a preview-capable binary/driver is present on disk (before `ping` capability confirmation).
     * Use `supportsPreview()` to check whether the active driver has actually confirmed `frame/capture`.
     */
    hasPreviewCandidate() {
        if (this.closed || !this.available())
            return false;
        if (this.platform === "win32")
            return existsSync(this.windowsPreviewBinaryPath());
        const provider = this.provider;
        return provider === "nex-computer:embedded" || provider === "nex-computer:standalone";
    }
    /** True only after `ping` has confirmed `frame/capture` on the active driver / Windows WGC helper. */
    supportsPreview() {
        if (this.closed)
            return false;
        if (this.platform === "win32") {
            return this.available() && this.windowsPreview?.supportsPreview === true;
        }
        return this.activeDriver?.supportsPreview === true;
    }
    async probePreview() {
        if (this.closed || !this.available())
            return false;
        if (this.platform !== "win32") {
            if (this.activeDriver)
                return this.supportsPreview();
            const target = this.select();
            if (target.provider === "nex-computer:embedded" ||
                (target.provider === "nex-computer:standalone" && existsSync(target.socketPath))) {
                await this.load().catch(() => undefined);
            }
            return this.supportsPreview();
        }
        if (this.windowsPreviewProbing)
            return this.windowsPreviewProbing;
        const binary = this.windowsPreviewBinaryPath();
        if (!existsSync(binary))
            return false;
        if (!this.windowsPreview) {
            const factory = this.options.createWindowsPreview
                ?? ((bin, opts) => new WindowsComputerPreviewDriver({ binary: bin }, opts));
            this.windowsPreview = factory(binary, {
                ...(this.options.windowsPreviewExpectedSha256 !== undefined
                    ? { expectedSha256: this.options.windowsPreviewExpectedSha256 }
                    : {}),
                onCapabilityChange: (supported) => this.onCapabilityChange?.(supported),
            });
        }
        const driver = this.windowsPreview;
        this.windowsPreviewProbing = driver.probe().finally(() => {
            this.windowsPreviewProbing = undefined;
        });
        return this.windowsPreviewProbing;
    }
    /** True when live preview runs in the separate Windows WGC helper process (whose identity bindings live in-process). */
    get usesWindowsPreviewHelper() {
        return this.platform === "win32";
    }
    /** Releases any held WGC capture session in the Windows preview helper (no-op on other platforms). */
    async releasePreviewSession() {
        return (await this.windowsPreview?.release()) ?? { released: false, invalidated: false };
    }
    get previewTarget() {
        return this.currentPreviewTarget;
    }
    get previewGeneration() {
        return this.currentPreviewGeneration;
    }
    clearPreviewTarget() {
        const prev = this.currentPreviewTarget;
        if (!prev)
            return;
        this.currentPreviewTarget = undefined;
        this.currentPreviewGeneration += 1;
        this.onPreviewTargetChange?.(undefined, this.currentPreviewGeneration, prev);
    }
    revokePreviewTargetFor(targets, callId) {
        const current = this.currentPreviewTarget;
        if (!current)
            return;
        if (callId && current.callId === callId) {
            this.clearPreviewTarget();
            return;
        }
        for (const target of targets) {
            if (target.kind === "desktop" && "desktop" in current) {
                this.clearPreviewTarget();
                return;
            }
            if (target.kind === "window" &&
                !("desktop" in current) &&
                target.pid !== undefined &&
                target.windowId !== undefined &&
                current.pid === target.pid &&
                current.windowId === target.windowId) {
                this.clearPreviewTarget();
                return;
            }
        }
    }
    async capturePreviewFrame(previousHash, signal, expected) {
        const target = this.currentPreviewTarget;
        const generation = this.currentPreviewGeneration;
        if (!target) {
            throw Object.assign(new Error("No preview window target"), { code: "no_window" });
        }
        if ("desktop" in target) {
            throw Object.assign(new Error("Preview target is desktop scope"), { code: "desktop_scope" });
        }
        if (expected &&
            (expected.generation !== generation || expected.pid !== target.pid || expected.windowId !== target.windowId)) {
            throw Object.assign(new Error("Preview target changed"), { code: "target_changed" });
        }
        if (this.platform === "win32") {
            const helper = this.windowsPreview;
            if (!helper || !helper.supportsPreview) {
                throw Object.assign(new Error("Windows preview helper is unavailable"), { code: "unsupported" });
            }
            return helper.captureFrame({
                pid: target.pid,
                windowId: target.windowId,
                maxDimension: PREVIEW_MAX_DIMENSION,
                quality: PREVIEW_JPEG_QUALITY,
                generation,
                ...(previousHash ? { previousHash } : {}),
                ...(signal ? { signal } : {}),
            });
        }
        const driver = await this.load();
        if (!driver.captureFrame || driver.supportsPreview === false) {
            throw Object.assign(new Error("Computer driver does not support preview frame capture"), { code: "unsupported" });
        }
        return driver.captureFrame({
            pid: target.pid,
            windowId: target.windowId,
            maxDimension: PREVIEW_MAX_DIMENSION,
            quality: PREVIEW_JPEG_QUALITY,
            ...(previousHash ? { previousHash } : {}),
            ...(signal ? { signal } : {}),
        });
    }
    async load() {
        if (this.closed)
            throw new Error("ComputerExecutor 已关闭");
        return this.loading ??= this.loadDriver().catch((error) => {
            this.loading = undefined;
            throw error;
        });
    }
    async loadDriver() {
        if (this.closed)
            throw new Error("ComputerExecutor 已关闭");
        const target = this.select();
        if (target.provider === "none")
            throw new Error("本机未安装支持的 computer use 运行时");
        if (target.provider === "cua")
            return this.loadCua(target.lib);
        const allowFallback = process.env.NEXBOT_COMPUTER_PROVIDER !== "native";
        const driver = new NexComputerDriver(target, {
            onCapabilityChange: () => {
                if (this.activeDriver === driver)
                    this.onCapabilityChange?.();
            },
        });
        this.pendingDriver = driver;
        try {
            await driver.connect();
            if (this.closed) {
                await driver.shutdown();
                throw new Error("ComputerExecutor 已关闭");
            }
            this.activeProvider = target.provider;
            this.activeDriver = driver;
            if (driver.supportsPreview)
                this.onCapabilityChange?.();
            return driver;
        }
        catch (error) {
            if (this.pendingDriver === driver)
                this.pendingDriver = undefined;
            await driver.shutdown();
            if (this.closed)
                throw error;
            const lib = allowFallback && this.cuaLibrary();
            if (!lib)
                throw error;
            console.warn(`${error instanceof Error ? error.message : "NexComputer connection failed"}, falling back to cua`);
            return this.loadCua(lib);
        }
        finally {
            if (this.pendingDriver === driver)
                this.pendingDriver = undefined;
        }
    }
    async loadCua(lib) {
        if (this.closed)
            throw new Error("ComputerExecutor 已关闭");
        process.env.OPENMAUSBOT_CUA_SDK_LIBRARY = path.join(this.resources, "native", lib);
        process.env.CUA_DRIVER_RS_TELEMETRY_ENABLED = "0";
        if (this.platform === "darwin") {
            // Stay inside NexBot.app's process responsibility chain so macOS TCC grants inherit cleanly.
            process.env.CUA_DRIVER_EMBEDDED = "1";
            if (!process.env.CUA_DRIVER_HOST_BUNDLE_ID)
                process.env.CUA_DRIVER_HOST_BUNDLE_ID = "cn.nexorai.nexbot.mac";
        }
        const sdk = await import(pathToFileURL(path.join(this.resources, "sdk.mjs")).href);
        if (this.closed)
            throw new Error("ComputerExecutor 已关闭");
        const driver = sdk.CuaDriver.create({ embedded: true });
        if (this.closed) {
            await driver.shutdown();
            driver.uniffiDestroy?.();
            throw new Error("ComputerExecutor 已关闭");
        }
        this.activeProvider = "cua";
        this.activeDriver = driver;
        return driver;
    }
    isNativeProvider() {
        return this.activeProvider === "nex-computer:embedded" || this.activeProvider === "nex-computer:standalone";
    }
    rememberSnapshot(snapshotId, pid, windowId, processCreateTime) {
        const normalizedId = snapshotId.trim().toLowerCase();
        if (!normalizedId)
            return;
        const windowKey = `${pid}:${windowId}`;
        this.snapshots.delete(normalizedId);
        this.snapshots.set(normalizedId, { pid, windowId, windowKey, ...(processCreateTime ? { processCreateTime } : {}) });
        if (this.snapshots.size > MAX_TRACKED_SNAPSHOTS) {
            const oldest = this.snapshots.keys().next().value;
            if (oldest)
                this.snapshots.delete(oldest);
        }
    }
    rememberScreenshot(store, windowKey, screenshotId) {
        const normalizedId = screenshotId.trim();
        if (!normalizedId)
            return;
        store.delete(windowKey);
        store.set(windowKey, normalizedId);
        if (store.size > MAX_TRACKED_WINDOW_META) {
            const oldest = store.keys().next().value;
            if (oldest)
                store.delete(oldest);
        }
    }
    updateWindowFrameSizeAndClearOnResize(windowKey, structured) {
        const nextSize = extractWindowFrameSize(structured);
        if (!nextSize)
            return false;
        const prev = this.windowFrameSizes.get(windowKey);
        this.windowFrameSizes.delete(windowKey);
        this.windowFrameSizes.set(windowKey, nextSize);
        if (this.windowFrameSizes.size > MAX_TRACKED_WINDOW_META) {
            const oldest = this.windowFrameSizes.keys().next().value;
            if (oldest)
                this.windowFrameSizes.delete(oldest);
        }
        if (prev && (Math.abs(prev.width - nextSize.width) > 2 || Math.abs(prev.height - nextSize.height) > 2)) {
            this.windowScreenshots.delete(windowKey);
            this.zoomScreenshots.delete(windowKey);
            return true;
        }
        return false;
    }
    clearWindowScreenshots(windowKey, includeZoom = true) {
        this.windowScreenshots.delete(windowKey);
        if (includeZoom)
            this.zoomScreenshots.delete(windowKey);
    }
    attachDefaultScreenshotId(_tool, args, _target) {
        // Let native NexComputer's SnapshotStore resolve its bounded, TTL-checked, failure/resize-invalidated
        // default geometry when callers omit screenshot_id, instead of re-injecting a cached TS ID.
        return args;
    }
    rememberWindowMeta(pid, windowId, meta) {
        if (!meta.app && !meta.title)
            return;
        const key = `${pid}:${windowId}`;
        const prev = this.windowMeta.get(key);
        const app = meta.app ?? prev?.app;
        const title = meta.title ?? prev?.title;
        const merged = {
            ...(app ? { app } : {}),
            ...(title ? { title } : {}),
        };
        this.windowMeta.delete(key);
        this.windowMeta.set(key, merged);
        if (this.windowMeta.size > MAX_TRACKED_WINDOW_META) {
            const oldest = this.windowMeta.keys().next().value;
            if (oldest)
                this.windowMeta.delete(oldest);
        }
        if (this.currentPreviewTarget &&
            !("desktop" in this.currentPreviewTarget) &&
            this.currentPreviewTarget.pid === pid &&
            this.currentPreviewTarget.windowId === windowId) {
            this.currentPreviewTarget = {
                callId: this.currentPreviewTarget.callId,
                pid,
                windowId,
                ...(app ? { app } : {}),
                ...(title ? { title } : {}),
            };
        }
    }
    rememberListedWindowsMeta(windows) {
        if (!Array.isArray(windows))
            return;
        for (const win of windows) {
            if (!isPlainObject(win))
                continue;
            const pid = positiveInt(win.pid);
            const windowId = positiveInt(win.window_id);
            if (pid && windowId) {
                this.rememberWindowMeta(pid, windowId, extractWindowMeta(win));
            }
        }
    }
    setPreviewWindow(callId, pid, windowId, parameters) {
        if (this.isProtectedTarget(pid, this.windowIdentities.get(`${pid}:${windowId}`)))
            return;
        const paramMeta = parameters
            ? {
                ...extractWindowMeta(parameters),
                ...extractWindowMeta(parameters.target),
            }
            : {};
        const cached = this.windowMeta.get(`${pid}:${windowId}`);
        const app = cached?.app ?? paramMeta.app;
        const title = cached?.title ?? paramMeta.title;
        const prev = this.currentPreviewTarget;
        const changed = !prev || "desktop" in prev || prev.callId !== callId || prev.pid !== pid || prev.windowId !== windowId;
        this.currentPreviewTarget = {
            callId,
            pid,
            windowId,
            ...(app ? { app } : {}),
            ...(title ? { title } : {}),
        };
        if (changed) {
            this.currentPreviewGeneration += 1;
            this.onPreviewTargetChange?.(this.currentPreviewTarget, this.currentPreviewGeneration, prev);
        }
    }
    setPreviewDesktop(callId) {
        const prev = this.currentPreviewTarget;
        const changed = !prev || !("desktop" in prev) || prev.callId !== callId;
        this.currentPreviewTarget = { callId, desktop: true };
        if (changed) {
            this.currentPreviewGeneration += 1;
            this.onPreviewTargetChange?.(this.currentPreviewTarget, this.currentPreviewGeneration, prev);
        }
    }
    invalidateWindowAuthorizations(windowKey) {
        this.observed.delete(windowKey);
        this.foregroundAllowed.delete(windowKey);
        this.clearWindowScreenshots(windowKey, true);
        for (const [snapId, snap] of Array.from(this.snapshots.entries())) {
            if (snap.windowKey === windowKey)
                this.snapshots.delete(snapId);
        }
    }
    resolveTargetFromToken(token) {
        if (typeof token !== "string")
            return undefined;
        const match = /^(s[0-9a-f]{8}):[0-9]+$/i.exec(token.trim());
        if (!match)
            return undefined;
        const snapId = match[1].toLowerCase();
        const entry = this.snapshots.get(snapId);
        return entry ? { snapshotId: snapId, ...entry } : undefined;
    }
    resolveWindowById(windowId) {
        const suffix = `:${windowId}`;
        let best;
        for (const [key, entry] of this.observed) {
            if (!key.endsWith(suffix))
                continue;
            const pid = Number(key.slice(0, -suffix.length));
            if (Number.isSafeInteger(pid) && pid > 0 && (!best || entry.at > best.at))
                best = { pid, windowId, windowKey: key, at: entry.at };
        }
        if (best)
            return best;
        for (const [key, entry] of this.listedWindows) {
            if (!key.endsWith(suffix))
                continue;
            const pid = Number(key.slice(0, -suffix.length));
            if (Number.isSafeInteger(pid) && pid > 0 && (!best || entry.at > best.at))
                best = { pid, windowId, windowKey: key, at: entry.at };
        }
        return best;
    }
    resolveTarget(operation, params, fallback) {
        if (params.scope !== undefined && params.scope !== "window" && params.scope !== "desktop") {
            throw new Error("目标格式无效，scope 须为 window 或 desktop");
        }
        const { targetObj, targetKind, pid: explicitPid, windowId: explicitWindowId } = extractWindowTargetIds(params);
        if (params.scope === "window" && targetKind === "desktop") {
            throw new Error("目标冲突：scope 为 window 但 target.kind 为 desktop");
        }
        const isDesktop = params.scope === "desktop" || targetKind === "desktop";
        const hasElementToken = params.element_token !== undefined && params.element_token !== null;
        if (WINDOW_ONLY_OPERATIONS.has(operation)) {
            if (isDesktop || (targetObj && targetKind !== "window")) {
                throw new Error("请选定一个窗口，不能使用全局桌面输入");
            }
        }
        else if (isDesktop) {
            if (targetObj && targetKind !== "desktop") {
                throw new Error("桌面目标格式无效，target.kind 须为 desktop");
            }
            if (explicitPid !== undefined || explicitWindowId !== undefined) {
                throw new Error("目标冲突：桌面目标不能同时指定窗口 pid 或 window_id");
            }
            if (hasElementToken) {
                throw new Error("目标冲突：桌面目标不能同时指定 element_token");
            }
            return { kind: "desktop" };
        }
        else if (targetObj && targetKind !== "window") {
            throw new Error("目标格式无效，target.kind 须为 window 或 desktop");
        }
        let fromToken;
        if (hasElementToken) {
            fromToken = this.resolveTargetFromToken(params.element_token);
            if (!fromToken) {
                throw new Error("element_token 对应的快照未知或已过期，请重新观察该窗口后获取新的 element_token");
            }
            if (explicitPid !== undefined && explicitPid !== fromToken.pid) {
                throw new Error("目标冲突：element_token 与 pid 不一致");
            }
            if (explicitWindowId !== undefined && explicitWindowId !== fromToken.windowId) {
                throw new Error("目标冲突：element_token 与 window_id 不一致");
            }
        }
        let pid = explicitPid ?? fromToken?.pid ?? (hasElementToken ? undefined : fallback?.pid);
        const windowId = explicitWindowId ?? fromToken?.windowId ?? (hasElementToken ? undefined : fallback?.windowId);
        if (!pid && windowId && operation === "zoom") {
            pid = this.resolveWindowById(windowId)?.pid;
        }
        if (!pid || !windowId) {
            throw new Error("必须传入观察到的 pid 和 window_id（或先调用 get_desktop_state 后使用桌面坐标）");
        }
        return { kind: "window", pid, windowId, windowKey: `${pid}:${windowId}`, ...(fromToken ? { snapshotId: fromToken.snapshotId } : {}) };
    }
    allProtectedIdentities() {
        const live = this.options.getProtectedIdentities?.() ?? [];
        const base = [{ pid: process.pid }];
        if (process.ppid > 1)
            base.push({ pid: process.ppid });
        return [...base, ...this.protectedIdentities, ...live];
    }
    isProtectedTarget(pid, info) {
        if (isStaticProtectedBundleId(info?.bundleId) || isStaticProtectedExecutable(info?.executablePath)) {
            return true;
        }
        const targetExe = info?.executablePath ? normalizeExePath(info.executablePath) : undefined;
        const targetBundle = info?.bundleId?.trim().toLowerCase();
        for (const entry of this.allProtectedIdentities()) {
            if (entry.bundleId && targetBundle && entry.bundleId.trim().toLowerCase() === targetBundle) {
                return true;
            }
            if (entry.executablePath && targetExe && normalizeExePath(entry.executablePath) === targetExe) {
                return true;
            }
            if (entry.pid !== undefined && pid !== undefined && entry.pid === pid) {
                if (entry.processCreateTime && info?.processCreateTime) {
                    if (sameProcessStart(entry.processCreateTime, info.processCreateTime) === "mismatch") {
                        continue;
                    }
                }
                return true;
            }
        }
        return false;
    }
    assertNotSelfProcess(pid, info) {
        if (this.isProtectedTarget(pid, info)) {
            throw new Error("不能操作 NexBot 自己的窗口来修改权限或批准操作");
        }
    }
    assertLaunchSpecNotProtected(parameters) {
        const dynamic = this.allProtectedIdentities();
        const checkBundle = (val) => {
            if (typeof val !== "string" || !val.trim())
                return;
            if (isStaticProtectedBundleId(val) || this.isProtectedTarget(undefined, { bundleId: val })) {
                throw new Error("不能操作 NexBot 自己的窗口来修改权限或批准操作");
            }
        };
        const checkExe = (val) => {
            if (typeof val !== "string" || !val.trim())
                return;
            if (isStaticProtectedExecutable(val) || this.isProtectedTarget(undefined, { executablePath: val })) {
                throw new Error("不能操作 NexBot 自己的窗口来修改权限或批准操作");
            }
        };
        checkBundle(parameters.bundle_id);
        checkBundle(parameters.aumid);
        checkExe(parameters.path);
        checkExe(parameters.launch_path);
        if (typeof parameters.name === "string" && parameters.name.trim()) {
            const lowered = parameters.name.trim().toLowerCase();
            if (isProtectedAppName(lowered) ||
                dynamic.some((entry) => {
                    if (!entry.executablePath)
                        return false;
                    const base = path.basename(normalizeExePath(entry.executablePath)).replace(/\.exe$/i, "");
                    return base === lowered || base === lowered.replace(/\.(app|exe)$/i, "");
                })) {
                throw new Error("不能操作 NexBot 自己的窗口来修改权限或批准操作");
            }
        }
        if (Array.isArray(parameters.urls)) {
            for (const rawUrl of parameters.urls) {
                if (typeof rawUrl !== "string")
                    continue;
                if (isProtectedLaunchUrl(rawUrl)) {
                    throw new Error("不能操作 NexBot 自己的窗口来修改权限或批准操作");
                }
                // Parse URL strictly inside try/catch, then run protection check OUTSIDE so protection errors are never swallowed (P1.09).
                let filePathToCheck = null;
                let parsedAsUrl = false;
                try {
                    const parsed = new URL(rawUrl.trim());
                    parsedAsUrl = true;
                    if (parsed.protocol.toLowerCase() === "file:") {
                        try {
                            filePathToCheck = fileURLToPath(parsed);
                        }
                        catch {
                            filePathToCheck = decodeURIComponent(parsed.pathname);
                        }
                    }
                }
                catch {
                    parsedAsUrl = false;
                }
                if (filePathToCheck) {
                    checkExe(filePathToCheck);
                }
                else if (!parsedAsUrl) {
                    checkExe(rawUrl);
                }
            }
        }
    }
    withBudget(work, deadlineAt, signal) {
        if (signal?.aborted)
            return Promise.reject(new Error("用户已停止电脑操作，未启动输入"));
        const remaining = deadlineAt - Date.now();
        if (remaining <= 0)
            return Promise.reject(new Error("电脑操作预算已耗尽，未启动输入"));
        return new Promise((resolve, reject) => {
            let settled = false;
            const done = (fn) => {
                if (settled)
                    return;
                settled = true;
                clearTimeout(timer);
                signal?.removeEventListener("abort", onAbort);
                fn();
            };
            const onAbort = () => done(() => reject(new Error("用户已停止电脑操作，未启动输入")));
            const timer = setTimeout(() => done(() => reject(new Error("电脑操作预算已耗尽，未启动输入"))), remaining);
            timer.unref?.();
            signal?.addEventListener("abort", onAbort, { once: true });
            work.then((value) => done(() => resolve(value)), (err) => done(() => reject(err)));
        });
    }
    async verifyWindowTargetBeforeDispatch(operation, target, deadlineAt, signal, deliveryMode) {
        if (target.kind !== "window" || !target.pid || !target.windowId || !target.windowKey)
            return;
        const cached = this.windowIdentities.get(target.windowKey);
        this.assertNotSelfProcess(target.pid, cached);
        let winOwner = null;
        if (this.options.inspectWindowOwner) {
            winOwner = await this.withBudget(Promise.resolve(this.options.inspectWindowOwner(target.windowId)).catch(() => null), deadlineAt, signal);
            if (!winOwner || winOwner.pid !== target.pid) {
                throw new Error("无法实时核实目标窗口当前所属进程（窗口已关闭或归属已变更），请重新观察后再操作");
            }
            this.assertNotSelfProcess(winOwner.pid, winOwner);
        }
        if (!this.options.inspectProcess)
            return;
        const live = await this.withBudget(Promise.resolve(this.options.inspectProcess(target.pid)).catch(() => null), deadlineAt, signal);
        if (live)
            this.assertNotSelfProcess(target.pid, live);
        if (!live || !live.processCreateTime) {
            throw new Error("无法实时核实目标窗口进程身份与创建时间，已拒绝界面写入");
        }
        if (winOwner?.processCreateTime && sameProcessStart(winOwner.processCreateTime, live.processCreateTime) !== "match") {
            throw new Error("目标窗口归属与进程创建身份不一致，请重新观察后再操作");
        }
        // Bind verification directly to the authoritative observation/listing/snapshot/foreground grant's own createTime (P0.02),
        // so a subsequent list_windows can NEVER transfer A's stale screenshot or foreground grant to PID-reused B.
        const isWindowFrameOp = operation === "bring_to_front" || operation === "set_window_frame";
        const obsEntry = this.observed.get(target.windowKey);
        const listEntry = this.listedWindows.get(target.windowKey);
        const authEntry = isWindowFrameOp
            ? (obsEntry && (!listEntry || obsEntry.at >= listEntry.at) ? obsEntry : listEntry)
            : obsEntry;
        const expectedCreateTime = authEntry?.processCreateTime;
        if (!expectedCreateTime) {
            throw new Error("缺少窗口观察时的进程创建身份，请重新观察后再操作");
        }
        if (sameProcessStart(expectedCreateTime, live.processCreateTime) !== "match") {
            throw new Error("目标窗口进程已变更（PID 已复用或身份不可核验），请重新观察后再操作");
        }
        if (target.snapshotId) {
            const snap = this.snapshots.get(target.snapshotId);
            if (!snap?.processCreateTime || sameProcessStart(snap.processCreateTime, live.processCreateTime) !== "match") {
                throw new Error("element_token 对应窗口进程已变更，请重新观察后再操作");
            }
        }
        if (deliveryMode === "foreground") {
            const fgCreateTime = this.foregroundAllowed.get(target.windowKey);
            if (!fgCreateTime || sameProcessStart(fgCreateTime, live.processCreateTime) !== "match") {
                throw new Error("前台输入许可对应的进程身份已变更，请重新观察并申请前台输入");
            }
        }
    }
    async verifyDesktopTargetBeforeDispatch(operation, params, deadlineAt, signal) {
        if (!this.options.inspectDesktopTarget) {
            throw new Error("无法实时核验桌面命中窗口与键盘焦点，已拒绝全局桌面写入，请改用指定窗口操作");
        }
        const isKeyboardOnly = operation === "type_text" || operation === "press_key" || operation === "hotkey";
        const isDrag = operation === "drag";
        const snap = await this.withBudget(Promise.resolve(this.options.inspectDesktopTarget(params, operation)).catch(() => null), deadlineAt, signal);
        const focused = snap?.focusedWindow;
        const focusPid = positiveInt(focused?.pid);
        const focusWinId = positiveInt(focused?.windowId);
        if (!focusPid || !focusWinId) {
            throw new Error("当前桌面键盘焦点归属不明（缺少 PID 或窗口号），已拒绝全局桌面写入");
        }
        let focusInfo = { ...focused, pid: focusPid, windowId: focusWinId };
        const inspectAndCrossCheck = async (win, pid, winId) => {
            if (!this.options.inspectProcess)
                return win;
            const live = await this.withBudget(Promise.resolve(this.options.inspectProcess(pid)).catch(() => null), deadlineAt, signal);
            if (live)
                this.assertNotSelfProcess(pid, live);
            if (!live || !live.processCreateTime) {
                throw new Error("无法实时核实桌面命中或焦点窗口进程身份，已拒绝全局桌面写入");
            }
            if (win.processCreateTime && sameProcessStart(win.processCreateTime, live.processCreateTime) !== "match") {
                throw new Error("桌面目标窗口进程创建身份已变更，已拒绝全局桌面写入");
            }
            return { ...win, ...live, pid, windowId: winId };
        };
        focusInfo = await inspectAndCrossCheck(focusInfo, focusPid, focusWinId);
        this.assertNotSelfProcess(focusPid, focusInfo);
        if (isKeyboardOnly)
            return;
        const hit = snap?.hitWindow;
        const hitPid = positiveInt(hit?.pid);
        const hitWinId = positiveInt(hit?.windowId);
        if (!hitPid || !hitWinId) {
            throw new Error("当前桌面命中窗口归属不明（缺少 PID 或窗口号），已拒绝全局桌面写入");
        }
        let hitInfo = { ...hit, pid: hitPid, windowId: hitWinId };
        hitInfo = await inspectAndCrossCheck(hitInfo, hitPid, hitWinId);
        this.assertNotSelfProcess(hitPid, hitInfo);
        if (hitPid !== focusPid || hitWinId !== focusWinId) {
            throw new Error("当前桌面命中窗口与键盘焦点不一致，已拒绝全局桌面写入");
        }
        if (isDrag) {
            const endHit = snap?.secondaryHitWindow;
            const endPid = positiveInt(endHit?.pid);
            const endWinId = positiveInt(endHit?.windowId);
            if (!endPid || !endWinId) {
                throw new Error("拖拽终点命中窗口归属不明（缺少 PID 或窗口号），已拒绝全局桌面写入");
            }
            let endInfo = { ...endHit, pid: endPid, windowId: endWinId };
            endInfo = await inspectAndCrossCheck(endInfo, endPid, endWinId);
            this.assertNotSelfProcess(endPid, endInfo);
            // Enforce the signed-off hit/focus agreement on drag destinations as well (P1.08).
            if (endPid !== focusPid || endWinId !== focusWinId) {
                throw new Error("拖拽终点命中窗口与当前键盘焦点不一致，已拒绝全局桌面写入");
            }
        }
    }
    assertWritePreconditions(operation, target, deliveryMode) {
        const now = Date.now();
        if (target.kind === "desktop") {
            if (now - this.desktopObservedAt > OBSERVATION_TTL_MS) {
                throw new Error("桌面观察已过期，请先调用 get_desktop_state 观察当前桌面后再操作");
            }
            return;
        }
        const windowKey = target.windowKey;
        this.assertNotSelfProcess(target.pid, this.windowIdentities.get(windowKey));
        const seenAt = operation === "bring_to_front" || operation === "set_window_frame"
            ? Math.max(this.observed.get(windowKey)?.at ?? 0, this.listedWindows.get(windowKey)?.at ?? 0)
            : this.observed.get(windowKey)?.at ?? 0;
        if (now - seenAt > OBSERVATION_TTL_MS) {
            throw new Error(operation === "bring_to_front" || operation === "set_window_frame"
                ? "请先重新观察 list_windows，使用其中真实的 pid 和 window_id 恢复或调整窗口"
                : "窗口观察已过期，请重新观察 get_window_state 后操作；list_windows 不能替代截图观察");
        }
        if (deliveryMode === "foreground" && !this.foregroundAllowed.has(windowKey)) {
            throw new Error("请先尝试后台输入，执行器明确拒绝后再重新观察并申请前台输入");
        }
    }
    normalizeRunStep(rawStep) {
        const shortcutKeys = Object.keys(rawStep).filter((key) => RUN_STEPS_ALLOWED_TOOLS.has(key) || key === "wait_for" || key === "expect");
        if ("tool" in rawStep && rawStep.tool !== undefined) {
            if (typeof rawStep.tool !== "string" || !RUN_STEPS_ALLOWED_TOOLS.has(rawStep.tool)) {
                throw new Error(`run_steps 不支持子操作：${String(rawStep.tool)}`);
            }
            if (shortcutKeys.length > 0) {
                throw new Error("run_steps 步骤不能同时指定 tool 与其他操作字段");
            }
            if (!isPlainObject(rawStep.args)) {
                throw new Error("run_steps 的 tool 步骤必须提供对象类型的 args");
            }
            for (const outerKey of Object.keys(rawStep)) {
                if (rawStep[outerKey] === undefined)
                    continue;
                if (outerKey !== "tool" && outerKey !== "args" && !RUN_STEPS_OUTER_TARGET_KEY_SET.has(outerKey)) {
                    throw new Error(`run_steps 步骤不支持外层动作参数 ${outerKey}，请将其放入 args`);
                }
            }
            const stepArgs = { ...rawStep.args };
            checkForbiddenKeysDeep(stepArgs);
            for (const key of RUN_STEPS_OUTER_TARGET_KEYS) {
                const outerVal = rawStep[key];
                if (outerVal === undefined)
                    continue;
                if (stepArgs[key] !== undefined && !valuesEqual(outerVal, stepArgs[key])) {
                    throw new Error(`run_steps 步骤参数冲突：外层 ${key} 与 args.${key} 不一致`);
                }
                stepArgs[key] = outerVal;
            }
            return {
                toolName: rawStep.tool,
                stepArgs,
                normalized: { tool: rawStep.tool, args: stepArgs },
            };
        }
        if (shortcutKeys.length === 0) {
            throw new Error("run_steps 步骤必须指定 tool、wait_for 或 expect");
        }
        if (shortcutKeys.length > 1) {
            throw new Error("run_steps 步骤不能同时包含多个子操作键、wait_for 或 expect");
        }
        const key = shortcutKeys[0];
        if (key === "wait_for" || key === "expect") {
            if (key === "wait_for") {
                if (!isPlainObject(rawStep.wait_for)) {
                    throw new Error("run_steps 的 wait_for 必须是对象");
                }
            }
            else {
                const validExpect = isPlainObject(rawStep.expect) ||
                    (Array.isArray(rawStep.expect) && rawStep.expect.length > 0 && rawStep.expect.every((item) => isPlainObject(item)));
                if (!validExpect) {
                    throw new Error("run_steps 的 expect 必须是对象或非空对象数组");
                }
            }
            checkForbiddenDeep(rawStep[key]);
            for (const outerKey of Object.keys(rawStep)) {
                if (rawStep[outerKey] === undefined)
                    continue;
                if (outerKey !== key && !RUN_STEPS_CHECK_OUTER_TARGET_KEY_SET.has(outerKey)) {
                    throw new Error(`run_steps 的 ${key} 步骤不支持外层字段 ${outerKey}`);
                }
            }
            const { targetObj, targetKind, pid: explicitPid, windowId: explicitWindowId } = extractWindowTargetIds(rawStep);
            if (targetObj)
                checkForbiddenDeep(targetObj);
            if (targetObj && targetKind !== "window") {
                throw new Error("请选定一个窗口，不能使用全局桌面检查");
            }
            if (explicitPid !== undefined) {
                const wKey = explicitWindowId ? `${explicitPid}:${explicitWindowId}` : undefined;
                this.assertNotSelfProcess(explicitPid, wKey ? this.windowIdentities.get(wKey) : undefined);
            }
            let checkTokenTarget;
            if (rawStep.element_token !== undefined && rawStep.element_token !== null) {
                if (key === "wait_for" &&
                    isPlainObject(rawStep.wait_for) &&
                    rawStep.wait_for.element_token !== undefined &&
                    rawStep.wait_for.element_token !== null &&
                    !valuesEqual(rawStep.element_token, rawStep.wait_for.element_token)) {
                    throw new Error("run_steps 步骤参数冲突：外层 element_token 与 wait_for.element_token 不一致");
                }
                checkTokenTarget = this.resolveTargetFromToken(rawStep.element_token);
                if (!checkTokenTarget) {
                    throw new Error("element_token 对应的快照未知或已过期，请重新观察该窗口后获取新的 element_token");
                }
                if (explicitPid !== undefined && explicitPid !== checkTokenTarget.pid) {
                    throw new Error("目标冲突：element_token 与 pid 不一致");
                }
                if (explicitWindowId !== undefined && explicitWindowId !== checkTokenTarget.windowId) {
                    throw new Error("目标冲突：element_token 与 window_id 不一致");
                }
                this.assertNotSelfProcess(checkTokenTarget.pid, this.windowIdentities.get(checkTokenTarget.windowKey));
            }
            const predicates = key === "wait_for"
                ? [rawStep.wait_for]
                : Array.isArray(rawStep.expect)
                    ? rawStep.expect
                    : [rawStep.expect];
            let resolvedCheckPid = explicitPid ?? checkTokenTarget?.pid;
            let resolvedCheckWid = explicitWindowId ?? checkTokenTarget?.windowId;
            for (const pred of predicates) {
                const predIds = extractWindowTargetIds(pred);
                if (predIds.targetObj)
                    checkForbiddenDeep(predIds.targetObj);
                if (predIds.targetObj && predIds.targetKind !== "window") {
                    throw new Error("请选定一个窗口，不能使用全局桌面检查");
                }
                if ((predIds.pid !== undefined) !== (predIds.windowId !== undefined)) {
                    throw new Error("run_steps 的检查条件目标不完整，须同时提供 pid 和 window_id");
                }
                if (predIds.pid !== undefined && predIds.windowId !== undefined) {
                    this.assertNotSelfProcess(predIds.pid, this.windowIdentities.get(`${predIds.pid}:${predIds.windowId}`));
                    if (resolvedCheckPid !== undefined && predIds.pid !== resolvedCheckPid) {
                        throw new Error("目标冲突：检查条件中的 pid 与步骤目标不一致");
                    }
                    if (resolvedCheckWid !== undefined && predIds.windowId !== resolvedCheckWid) {
                        throw new Error("目标冲突：检查条件中的 window_id 与步骤目标不一致");
                    }
                    resolvedCheckPid = predIds.pid;
                    resolvedCheckWid = predIds.windowId;
                }
                if (pred.element_token === undefined || pred.element_token === null)
                    continue;
                const predTarget = this.resolveTargetFromToken(pred.element_token);
                if (predTarget) {
                    if (resolvedCheckPid !== undefined && predTarget.pid !== resolvedCheckPid) {
                        throw new Error("目标冲突：检查条件中的 element_token 与外层 pid 不一致");
                    }
                    if (resolvedCheckWid !== undefined && predTarget.windowId !== resolvedCheckWid) {
                        throw new Error("目标冲突：检查条件中的 element_token 与外层 window_id 不一致");
                    }
                    resolvedCheckPid = resolvedCheckPid ?? predTarget.pid;
                    resolvedCheckWid = resolvedCheckWid ?? predTarget.windowId;
                    checkTokenTarget = checkTokenTarget ?? predTarget;
                }
            }
            if (resolvedCheckPid !== undefined) {
                const wKey = resolvedCheckWid ? `${resolvedCheckPid}:${resolvedCheckWid}` : undefined;
                this.assertNotSelfProcess(resolvedCheckPid, wKey ? this.windowIdentities.get(wKey) : undefined);
            }
            if (resolvedCheckPid !== undefined && resolvedCheckWid !== undefined && !checkTokenTarget) {
                checkTokenTarget = { pid: resolvedCheckPid, windowId: resolvedCheckWid, windowKey: `${resolvedCheckPid}:${resolvedCheckWid}` };
            }
            if ((resolvedCheckPid !== undefined) !== (resolvedCheckWid !== undefined)) {
                throw new Error("run_steps 的检查步骤目标不完整，须同时提供 pid 和 window_id");
            }
            const normalized = { [key]: rawStep[key] };
            for (const targetKey of RUN_STEPS_CHECK_OUTER_TARGET_KEYS) {
                if (rawStep[targetKey] !== undefined)
                    normalized[targetKey] = rawStep[targetKey];
            }
            return { normalized, checkTokenTarget };
        }
        const nested = rawStep[key];
        if (!isPlainObject(nested)) {
            throw new Error(`run_steps 步骤 ${key} 参数必须是对象`);
        }
        for (const outerKey of Object.keys(rawStep)) {
            if (rawStep[outerKey] === undefined)
                continue;
            if (outerKey !== key && !RUN_STEPS_OUTER_TARGET_KEY_SET.has(outerKey)) {
                throw new Error(`run_steps 步骤不支持外层动作参数 ${outerKey}，请将其放入 ${key}`);
            }
        }
        checkForbiddenKeysDeep(nested);
        const stepArgs = { ...nested };
        for (const outerKey of RUN_STEPS_OUTER_TARGET_KEYS) {
            const outerVal = rawStep[outerKey];
            if (outerVal === undefined)
                continue;
            if (stepArgs[outerKey] !== undefined && !valuesEqual(outerVal, stepArgs[outerKey])) {
                throw new Error(`run_steps 步骤参数冲突：外层 ${outerKey} 与 ${key}.${outerKey} 不一致`);
            }
            stepArgs[outerKey] = outerVal;
        }
        return {
            toolName: key,
            stepArgs,
            normalized: { tool: key, args: stepArgs },
        };
    }
    validateRunSteps(parameters) {
        const steps = parameters.steps;
        if (!Array.isArray(steps) || steps.length < 1 || steps.length > 64) {
            throw new Error("run_steps 的 steps 必须包含 1 到 64 个步骤");
        }
        if (hasDesktopScopeInObject(parameters)) {
            throw new Error("批量操作 run_steps 不支持全局桌面写入，请改用单步调用或指定非受保护窗口目标");
        }
        const batchTop = extractWindowTargetIds(parameters);
        if (batchTop.targetObj && batchTop.targetKind !== "window") {
            if (batchTop.targetKind === "desktop") {
                throw new Error("批量操作 run_steps 不支持全局桌面写入，请改用单步调用或指定非受保护窗口目标");
            }
            throw new Error("目标格式无效，target.kind 须为 window 或 desktop");
        }
        const batchFallback = {
            pid: batchTop.pid,
            windowId: batchTop.windowId,
        };
        if (batchFallback.pid) {
            const key = batchFallback.windowId ? `${batchFallback.pid}:${batchFallback.windowId}` : undefined;
            this.assertNotSelfProcess(batchFallback.pid, key ? this.windowIdentities.get(key) : undefined);
        }
        const batchWindow = batchFallback.pid && batchFallback.windowId
            ? {
                kind: "window",
                pid: batchFallback.pid,
                windowId: batchFallback.windowId,
                windowKey: `${batchFallback.pid}:${batchFallback.windowId}`,
            }
            : undefined;
        const batchDelivery = parameters.delivery_mode;
        const targets = [];
        const stepTargets = [];
        const rawCheckTargets = [];
        const isCheckStep = [];
        const normalizedSteps = [];
        const stepWindowKeys = new Set();
        let uniqueActionWindow;
        for (const rawStep of steps) {
            if (!isPlainObject(rawStep))
                throw new Error("run_steps 中的每个步骤必须是对象");
            checkForbiddenKeysDeep(rawStep);
            if (hasDesktopScopeInObject(rawStep)) {
                throw new Error("批量操作 run_steps 不支持全局桌面写入，请改用单步调用或指定非受保护窗口目标");
            }
            const { toolName, stepArgs, checkTokenTarget, normalized } = this.normalizeRunStep(rawStep);
            if (toolName && stepArgs) {
                const target = this.resolveTarget(toolName, stepArgs, batchFallback);
                if (target.kind === "desktop" || !target.pid || !target.windowId) {
                    throw new Error("批量操作 run_steps 不支持全局桌面写入，请改用单步调用或指定非受保护窗口目标");
                }
                const effectiveDelivery = stepArgs.delivery_mode ?? batchDelivery;
                this.assertWritePreconditions(toolName, target, effectiveDelivery);
                // Bind the verified target and delivery_mode directly onto the dispatched args so nothing is lost or shifted (P2.01).
                stepArgs.pid = target.pid;
                stepArgs.window_id = target.windowId;
                if (effectiveDelivery !== undefined)
                    stepArgs.delivery_mode = effectiveDelivery;
                if (stepArgs.foreground_fallback === true) {
                    const stepFallbackAllowed = target.kind === "window" && !!target.windowKey && this.foregroundAllowed.has(target.windowKey);
                    if (!stepFallbackAllowed)
                        stepArgs.foreground_fallback = false;
                }
                targets.push(target);
                stepTargets.push(target);
                rawCheckTargets.push(undefined);
                isCheckStep.push(false);
                if (target.kind === "window" && target.windowKey && target.pid !== undefined && target.windowId !== undefined) {
                    stepWindowKeys.add(target.windowKey);
                    uniqueActionWindow = { pid: target.pid, windowId: target.windowId, windowKey: target.windowKey };
                }
            }
            else {
                stepTargets.push(undefined);
                rawCheckTargets.push(checkTokenTarget);
                isCheckStep.push(true);
            }
            normalizedSteps.push(normalized);
        }
        // Batch primary window rule shared with Swift: explicit top-level pid/window_id wins,
        // otherwise fall back to the last write step's window.
        const primaryWindow = batchWindow ?? [...targets].reverse().find((t) => t.kind === "window");
        const defaultCheckWindow = batchWindow?.pid && batchWindow.windowId && batchWindow.windowKey
            ? { pid: batchWindow.pid, windowId: batchWindow.windowId, windowKey: batchWindow.windowKey }
            : stepWindowKeys.size === 1
                ? uniqueActionWindow
                : undefined;
        const checkStepTargets = [];
        for (let i = 0; i < normalizedSteps.length; i++) {
            if (!isCheckStep[i]) {
                checkStepTargets.push(undefined);
                continue;
            }
            const explicit = rawCheckTargets[i];
            const resolved = explicit ?? defaultCheckWindow;
            if (!resolved) {
                throw new Error("run_steps 的检查步骤缺少唯一窗口目标，请显式传入 pid 和 window_id");
            }
            this.assertNotSelfProcess(resolved.pid, this.windowIdentities.get(resolved.windowKey));
            checkStepTargets.push(resolved);
        }
        let hasObserve = false;
        let observeTarget;
        if (parameters.observe !== undefined && parameters.observe !== null) {
            if (!isPlainObject(parameters.observe))
                throw new Error("run_steps 的 observe 必须是对象");
            checkForbiddenKeysDeep(parameters.observe);
            if (hasDesktopScopeInObject(parameters.observe)) {
                throw new Error("批量操作 run_steps 不支持全局桌面写入，请改用单步调用或指定非受保护窗口目标");
            }
            const obsTop = extractWindowTargetIds(parameters.observe);
            if (obsTop.targetObj)
                checkForbiddenDeep(obsTop.targetObj);
            hasObserve = true;
            if (parameters.observe.scope !== undefined && parameters.observe.scope !== "window") {
                throw new Error("run_steps 的 observe 仅支持唯一窗口目标");
            }
            if (obsTop.targetObj !== undefined && obsTop.targetKind !== "window") {
                throw new Error("run_steps 的 observe 仅支持唯一窗口目标");
            }
            const observeHasTarget = obsTop.targetObj !== undefined ||
                obsTop.pid !== undefined ||
                obsTop.windowId !== undefined ||
                parameters.observe.scope !== undefined ||
                parameters.observe.element_token !== undefined;
            if (!observeHasTarget) {
                const lastTarget = targets.at(-1);
                if (lastTarget?.kind === "desktop" && !batchWindow) {
                    throw new Error("run_steps 的 observe 缺少唯一窗口目标，请显式传入 pid 和 window_id");
                }
                if (primaryWindow?.kind === "window" && primaryWindow.pid && primaryWindow.windowId && primaryWindow.windowKey) {
                    observeTarget = { pid: primaryWindow.pid, windowId: primaryWindow.windowId, windowKey: primaryWindow.windowKey };
                }
                else {
                    const checkKeys = new Set(checkStepTargets.filter((t) => !!t).map((t) => t.windowKey));
                    if (checkKeys.size === 1) {
                        observeTarget = checkStepTargets.find((t) => !!t);
                    }
                    else {
                        throw new Error("run_steps 的 observe 缺少唯一窗口目标，请显式传入 pid 和 window_id");
                    }
                }
            }
            else {
                let obsPid = obsTop.pid;
                let obsWid = obsTop.windowId;
                if (parameters.observe.element_token !== undefined && parameters.observe.element_token !== null) {
                    const fromToken = this.resolveTargetFromToken(parameters.observe.element_token);
                    if (!fromToken) {
                        throw new Error("observe.element_token 对应的快照未知或已过期，请重新观察该窗口");
                    }
                    if (obsPid !== undefined && obsPid !== fromToken.pid) {
                        throw new Error("目标冲突：observe.element_token 与 pid 不一致");
                    }
                    if (obsWid !== undefined && obsWid !== fromToken.windowId) {
                        throw new Error("目标冲突：observe.element_token 与 window_id 不一致");
                    }
                    obsPid = obsPid ?? fromToken.pid;
                    obsWid = obsWid ?? fromToken.windowId;
                }
                if (obsPid === undefined || obsWid === undefined) {
                    if (parameters.observe.scope === "window" && obsPid === undefined && obsWid === undefined && obsTop.targetObj === undefined) {
                        if (primaryWindow?.kind === "window" && primaryWindow.pid && primaryWindow.windowId && primaryWindow.windowKey) {
                            obsPid = primaryWindow.pid;
                            obsWid = primaryWindow.windowId;
                        }
                    }
                }
                if (obsPid === undefined || obsWid === undefined) {
                    throw new Error("run_steps 的 observe 目标不完整，须同时提供 pid 和 window_id");
                }
                this.assertNotSelfProcess(obsPid);
                observeTarget = { pid: obsPid, windowId: obsWid, windowKey: `${obsPid}:${obsWid}` };
            }
            if (observeTarget)
                this.assertNotSelfProcess(observeTarget.pid);
        }
        const allowedObservedWindowKeys = new Set(stepWindowKeys);
        if (batchWindow?.windowKey)
            allowedObservedWindowKeys.add(batchWindow.windowKey);
        const allowForegroundFallback = parameters.foreground_fallback === true &&
            stepWindowKeys.size > 0 &&
            Array.from(stepWindowKeys).every((key) => this.foregroundAllowed.has(key));
        return {
            targets,
            stepTargets,
            checkStepTargets,
            normalizedSteps,
            batchWindow,
            primaryWindow,
            allowedObservedWindowKeys,
            hasObserve,
            observeTarget,
            allowForegroundFallback,
        };
    }
    consumeTargets(targets) {
        for (const target of targets) {
            if (target.kind === "desktop") {
                this.desktopObservedAt = 0;
            }
            else if (target.windowKey) {
                this.observed.delete(target.windowKey);
                this.listedWindows.delete(target.windowKey);
            }
        }
    }
    async execute(operation, parameters, timeout, signal, callId) {
        if (!computerOperations.includes(operation))
            throw new Error("不支持的 computer use 操作");
        checkForbiddenKeys(parameters);
        if (secretRefsIn(parameters).length > 0) {
            throw new Error(operation === "type_text" || operation === "set_value" ? "密钥引用未解析，无法执行输入" : "该电脑操作不支持密钥引用");
        }
        // Track one absolute deadline across load, pre-dispatch probes, and native dispatch (R3.02).
        const deadlineAt = Date.now() + Math.max(1, timeout);
        const startEpoch = this.desktopEpoch;
        const isWrite = !computerReads.includes(operation);
        const requiresDesktopAccess = operation !== "tools" && operation !== "check_permissions";
        if (requiresDesktopAccess && this.lockState === "locked") {
            return this.screenLockedResult();
        }
        if (isWrite && this.lockState === "unknown") {
            throw new Error("当前无法确认屏幕锁态，已拒绝界面写入操作");
        }
        let resolvedTarget;
        let runStepsInfo;
        if (operation === "run_steps") {
            runStepsInfo = this.validateRunSteps(parameters);
        }
        else if (operation === "launch_app") {
            const hasLaunchSpec = ["name", "bundle_id", "aumid", "path", "launch_path"].some((key) => typeof parameters[key] === "string" && parameters[key].trim().length > 0) || (Array.isArray(parameters.urls) && parameters.urls.length > 0);
            if (!hasLaunchSpec)
                throw new Error("launch_app 需要指定 name、bundle_id、aumid、path、launch_path 或 urls");
            this.assertLaunchSpecNotProtected(parameters);
        }
        else if (operation === "clipboard_write") {
            const hasClip = ["text", "image_path", "file_path"].some((key) => typeof parameters[key] === "string" && parameters[key].length > 0);
            if (!hasClip)
                throw new Error("clipboard_write 需要指定 text、image_path 或 file_path");
        }
        else if (!NO_TARGET_READS.has(operation)) {
            resolvedTarget = this.resolveTarget(operation, parameters);
            if (resolvedTarget.kind === "window") {
                this.assertNotSelfProcess(resolvedTarget.pid);
            }
            if (!computerReads.includes(operation)) {
                this.assertWritePreconditions(operation, resolvedTarget, parameters.delivery_mode);
            }
        }
        const driver = await this.withBudget(this.load(), deadlineAt, signal);
        if (signal?.aborted)
            throw new Error("用户已停止电脑操作，未启动输入");
        if (operation === "tools") {
            const listed = JSON.parse(await this.withBudget(driver.listToolsJson(), deadlineAt, signal));
            const tools = Array.isArray(listed) ? listed : listed.tools;
            if (!Array.isArray(tools))
                throw new Error("computer use 工具目录格式错误");
            return {
                provider: this.provider,
                tools: tools
                    .filter((tool) => computerOperations.includes(tool.name))
                    .map((tool) => ({
                    name: tool.name,
                    ...(tool.description ? { description: tool.description } : {}),
                    inputSchema: tool.inputSchema,
                })),
                restrictions: "Prefer window scope + background delivery. Start with list_apps/list_windows/launch_app, then targeted get_window_state(pid, window_id, query?) and act via element_token (<snapshot_id>:N) or window-scoped run_steps(steps, observe:{}). Use since:'latest' on re-reads and verify_state at checkpoints. Desktop scope (scope:'desktop' / target:{kind:'desktop',display_id:'primary'}) is allowed only for single-step calls after a fresh get_desktop_state with verified non-protected hit/focus window; desktop-scope run_steps, self-window (NexBot) input, external sessions, screenshot_out_file, browser profile attachment, and run_script are disallowed.",
            };
        }
        const native = this.isNativeProvider();
        let bounded = parameters;
        if (operation === "get_window_state") {
            bounded = clampWindowObserveArgs(parameters);
            if (native && resolvedTarget?.kind === "window" && resolvedTarget.pid !== undefined && resolvedTarget.windowId !== undefined) {
                bounded = { ...bounded, pid: resolvedTarget.pid, window_id: resolvedTarget.windowId };
            }
        }
        else if (operation === "get_desktop_state") {
            const rawDim = parameters.max_image_dimension;
            const maxDim = rawDim === undefined || Number(rawDim) <= 0 ? 1280 : Math.min(Number(rawDim), 1920);
            bounded = { ...parameters, max_image_dimension: maxDim };
        }
        else if (operation === "run_steps" && runStepsInfo) {
            // Inject explicit pid/window_id on EVERY step (action, check, and observe) for BOTH native and CUA,
            // because CUA 0.68.0 updates its running window context from an earlier step's explicit target.
            const dispatchSteps = runStepsInfo.normalizedSteps.map((step, index) => {
                const target = runStepsInfo.stepTargets[index];
                if (typeof step.tool === "string" && isPlainObject(step.args)) {
                    let nextArgs = { ...step.args };
                    if (target?.kind === "window" && target.pid !== undefined && target.windowId !== undefined) {
                        nextArgs.pid = target.pid;
                        nextArgs.window_id = target.windowId;
                    }
                    nextArgs = this.attachDefaultScreenshotId(step.tool, nextArgs, target);
                    return { tool: step.tool, args: nextArgs };
                }
                const checkTarget = runStepsInfo.checkStepTargets[index];
                if (checkTarget) {
                    if (this.activeProvider === "cua") {
                        return encodeCuaCheckStep(step, checkTarget);
                    }
                    return { ...step, pid: checkTarget.pid, window_id: checkTarget.windowId };
                }
                return step;
            });
            const dispatchObserve = runStepsInfo.hasObserve && isPlainObject(parameters.observe)
                ? {
                    ...clampWindowObserveArgs(parameters.observe),
                    ...(runStepsInfo.observeTarget
                        ? { pid: runStepsInfo.observeTarget.pid, window_id: runStepsInfo.observeTarget.windowId }
                        : {}),
                }
                : undefined;
            bounded = {
                ...parameters,
                steps: dispatchSteps,
                ...(runStepsInfo.batchWindow && parameters.pid === undefined ? { pid: runStepsInfo.batchWindow.pid } : {}),
                ...(runStepsInfo.batchWindow && parameters.window_id === undefined ? { window_id: runStepsInfo.batchWindow.windowId } : {}),
                ...(parameters.foreground_fallback === true && !runStepsInfo.allowForegroundFallback
                    ? { foreground_fallback: false }
                    : {}),
                ...(dispatchObserve ? { observe: dispatchObserve } : {}),
            };
        }
        else {
            let next = parameters;
            if ((native || operation === "set_window_frame" || operation === "bring_to_front") &&
                resolvedTarget?.kind === "window" &&
                resolvedTarget.pid !== undefined &&
                resolvedTarget.windowId !== undefined &&
                (parameters.pid === undefined || parameters.window_id === undefined)) {
                next = { ...next, pid: resolvedTarget.pid, window_id: resolvedTarget.windowId };
            }
            next = this.attachDefaultScreenshotId(operation, next, resolvedTarget);
            if (parameters.foreground_fallback === true) {
                const singleFallbackAllowed = resolvedTarget?.kind === "window" &&
                    !!resolvedTarget.windowKey &&
                    this.foregroundAllowed.has(resolvedTarget.windowKey);
                if (!singleFallbackAllowed) {
                    next = { ...next, foreground_fallback: false };
                }
            }
            bounded = next;
        }
        const activeTargets = runStepsInfo ? runStepsInfo.targets : resolvedTarget ? [resolvedTarget] : [];
        const previewCallId = callId ?? "";
        const dispatchedPreviewGen = this.currentPreviewGeneration;
        const revokeRunStepsPreviewIfUnchanged = () => {
            if (this.currentPreviewGeneration === dispatchedPreviewGen) {
                this.clearPreviewTarget();
            }
        };
        // Pre-dispatch target verification: deduplicate identical targets in batches and bound concurrency & budget (R3.02).
        if (isWrite) {
            const uniqueTargets = [];
            const seenKeys = new Set();
            for (const target of activeTargets) {
                const dedupeKey = target.kind === "desktop" ? "desktop" : `${target.windowKey ?? ""}:${target.snapshotId ?? ""}`;
                if (seenKeys.has(dedupeKey))
                    continue;
                seenKeys.add(dedupeKey);
                uniqueTargets.push(target);
            }
            const deliveryByWindowKey = new Map();
            if (operation === "run_steps" && runStepsInfo) {
                for (const step of runStepsInfo.normalizedSteps) {
                    const stepArgs = isPlainObject(step.args) ? step.args : (Object.values(step).find(isPlainObject) ?? {});
                    const pid = positiveInt(stepArgs.pid);
                    const winId = positiveInt(stepArgs.window_id);
                    if (pid && winId && stepArgs.delivery_mode === "foreground") {
                        deliveryByWindowKey.set(`${pid}:${winId}`, "foreground");
                    }
                }
            }
            else if (resolvedTarget?.windowKey && parameters.delivery_mode === "foreground") {
                deliveryByWindowKey.set(resolvedTarget.windowKey, "foreground");
            }
            const CONCURRENCY = 4;
            for (let i = 0; i < uniqueTargets.length; i += CONCURRENCY) {
                const slice = uniqueTargets.slice(i, i + CONCURRENCY);
                await Promise.all(slice.map((target) => target.kind === "desktop"
                    ? this.verifyDesktopTargetBeforeDispatch(operation, bounded, deadlineAt, signal)
                    : this.verifyWindowTargetBeforeDispatch(operation, target, deadlineAt, signal, target.windowKey ? deliveryByWindowKey.get(target.windowKey) : undefined)));
            }
        }
        // Re-check abort, remaining budget, lock state, and desktopEpoch immediately before native dispatch (P1.10 / R3.02).
        if (signal?.aborted)
            throw new Error("用户已停止电脑操作，未启动输入");
        const remainingForDispatch = deadlineAt - Date.now();
        if (remainingForDispatch <= 0) {
            throw new Error("电脑操作预算已耗尽，未启动输入");
        }
        if (requiresDesktopAccess && this.lockState === "locked") {
            return this.screenLockedResult();
        }
        if (isWrite && this.lockState === "unknown") {
            throw new Error("当前无法确认屏幕锁态，已拒绝界面写入操作");
        }
        if (requiresDesktopAccess && this.desktopEpoch !== startEpoch) {
            throw new Error("桌面状态已变化，未启动操作，请重新观察后再试");
        }
        // Never expose an unconfirmed target to preview capture before the driver validates it.
        let result;
        try {
            const callSignal = signal
                ? AbortSignal.any([signal, AbortSignal.timeout(Math.max(1, remainingForDispatch))])
                : AbortSignal.timeout(Math.max(1, remainingForDispatch));
            result = await driver.callTool(operation, JSON.stringify(bounded), { signal: callSignal });
        }
        catch (error) {
            if (operation === "run_steps") {
                revokeRunStepsPreviewIfUnchanged();
            }
            else if (signal?.aborted || activeTargets.length > 0) {
                this.revokePreviewTargetFor(activeTargets, previewCallId);
            }
            if (!isWrite)
                throw error;
            if (this.desktopEpoch === startEpoch) {
                this.consumeTargets(activeTargets);
                for (const t of activeTargets)
                    if (t.windowKey)
                        this.foregroundAllowed.delete(t.windowKey);
            }
            return { unknown: true, error: "电脑输入中断，结果未知；请在目标设备核实，不会自动重放", images: [] };
        }
        if (isWrite && result.action?.completion === 2) {
            if (operation === "run_steps") {
                revokeRunStepsPreviewIfUnchanged();
            }
            else {
                this.revokePreviewTargetFor(activeTargets, previewCallId);
            }
            if (this.desktopEpoch === startEpoch) {
                this.consumeTargets(activeTargets);
                for (const t of activeTargets)
                    if (t.windowKey)
                        this.foregroundAllowed.delete(t.windowKey);
            }
            return { unknown: true, error: "电脑输入结果未知；请核实，不会自动重放", images: [] };
        }
        const structured = result.structuredJson ? JSON.parse(result.structuredJson) : undefined;
        let normalizedRunStepsObs;
        // Cross-epoch late responses settle the original call only and NEVER repopulate caches (R01).
        if (this.desktopEpoch === startEpoch) {
            const enrichListedWindows = async (windows) => {
                const valid = [];
                for (const win of windows) {
                    if (isPlainObject(win) && Number.isSafeInteger(win.pid) && Number.isSafeInteger(win.window_id) && win.pid > 0 && win.window_id > 0) {
                        const pid = win.pid;
                        const windowId = win.window_id;
                        valid.push({ pid, windowId, key: `${pid}:${windowId}`, meta: extractWindowInspection(win) });
                    }
                }
                const byPid = new Map();
                if (this.options.inspectProcess) {
                    const uniquePids = [...new Set(valid.map((v) => v.pid))];
                    // Bound concurrency and respect remaining execution budget when inspecting enumerated PIDs (R3.02).
                    const CONCURRENCY = 4;
                    for (let i = 0; i < uniquePids.length && Date.now() < deadlineAt; i += CONCURRENCY) {
                        const batch = uniquePids.slice(i, i + CONCURRENCY);
                        await Promise.all(batch.map(async (pid) => {
                            const inspected = await this.withBudget(Promise.resolve(this.options.inspectProcess(pid)).catch(() => null), deadlineAt, signal).catch(() => null);
                            byPid.set(pid, inspected);
                        }));
                    }
                }
                if (this.desktopEpoch !== startEpoch)
                    return;
                const ts = Date.now();
                for (const item of valid) {
                    const live = byPid.get(item.pid) ?? null;
                    const resolvedCreateTime = live?.processCreateTime ?? item.meta.processCreateTime ?? undefined;
                    // If an existing observation/snapshot/foreground grant had a different processCreateTime (or cannot be verified),
                    // invalidate it immediately so list_windows NEVER transfers A's screenshot authorization to PID-reused B (P0.02)!
                    const prevObs = this.observed.get(item.key);
                    if (prevObs && (!resolvedCreateTime || !prevObs.processCreateTime || sameProcessStart(prevObs.processCreateTime, resolvedCreateTime) !== "match")) {
                        this.invalidateWindowAuthorizations(item.key);
                    }
                    this.listedWindows.set(item.key, { at: ts, ...(resolvedCreateTime ? { processCreateTime: resolvedCreateTime } : {}) });
                    this.windowIdentities.set(item.key, {
                        ...item.meta,
                        ...live,
                        pid: item.pid,
                        windowId: item.windowId,
                    });
                }
                this.rememberListedWindowsMeta(windows);
            };
            if (operation === "list_windows") {
                this.listedWindows.clear();
                if (!result.isError && Array.isArray(structured?.windows)) {
                    await enrichListedWindows(structured.windows);
                }
            }
            else if (operation === "launch_app" && !result.isError && Array.isArray(structured?.windows)) {
                await enrichListedWindows(structured.windows);
            }
            else if (operation === "get_window_state" && resolvedTarget?.windowKey) {
                if (!result.isError) {
                    this.updateWindowFrameSizeAndClearOnResize(resolvedTarget.windowKey, structured);
                    if (hasObservationContent(result, structured)) {
                        const metaFromStructured = isPlainObject(structured) ? extractWindowInspection(structured) : {};
                        const inspected = resolvedTarget.pid && this.options.inspectProcess
                            ? await this.withBudget(Promise.resolve(this.options.inspectProcess(resolvedTarget.pid)).catch(() => null), deadlineAt, signal).catch(() => null)
                            : null;
                        if (this.desktopEpoch === startEpoch) {
                            const resolvedCreateTime = inspected?.processCreateTime ?? metaFromStructured.processCreateTime ?? undefined;
                            const prevObs = this.observed.get(resolvedTarget.windowKey);
                            if (prevObs && prevObs.processCreateTime && resolvedCreateTime && sameProcessStart(prevObs.processCreateTime, resolvedCreateTime) !== "match") {
                                this.invalidateWindowAuthorizations(resolvedTarget.windowKey);
                            }
                            this.observed.set(resolvedTarget.windowKey, { at: Date.now(), ...(resolvedCreateTime ? { processCreateTime: resolvedCreateTime } : {}) });
                            const snapshotId = extractSnapshotId(structured);
                            if (snapshotId && resolvedTarget.pid && resolvedTarget.windowId) {
                                this.rememberSnapshot(snapshotId, resolvedTarget.pid, resolvedTarget.windowId, resolvedCreateTime);
                            }
                            const screenshotId = extractScreenshotId(structured);
                            if (screenshotId) {
                                this.rememberScreenshot(this.windowScreenshots, resolvedTarget.windowKey, screenshotId);
                            }
                            else {
                                // Degraded / tree-only observation without a new screenshot: clear stale cached TS screenshot IDs.
                                this.clearWindowScreenshots(resolvedTarget.windowKey, true);
                            }
                            const existing = this.windowIdentities.get(resolvedTarget.windowKey);
                            this.windowIdentities.set(resolvedTarget.windowKey, {
                                ...existing,
                                ...metaFromStructured,
                                ...inspected,
                                pid: resolvedTarget.pid,
                                windowId: resolvedTarget.windowId,
                            });
                        }
                    }
                    else {
                        this.observed.delete(resolvedTarget.windowKey);
                        this.clearWindowScreenshots(resolvedTarget.windowKey, true);
                    }
                    if (this.desktopEpoch === startEpoch && resolvedTarget.pid && resolvedTarget.windowId) {
                        this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
                    }
                }
                else {
                    this.observed.delete(resolvedTarget.windowKey);
                    this.clearWindowScreenshots(resolvedTarget.windowKey, true);
                }
            }
            else if (operation === "zoom" && resolvedTarget?.windowKey) {
                if (!result.isError) {
                    const screenshotId = extractScreenshotId(structured);
                    if (screenshotId) {
                        this.rememberScreenshot(this.zoomScreenshots, resolvedTarget.windowKey, screenshotId);
                    }
                    else {
                        this.zoomScreenshots.delete(resolvedTarget.windowKey);
                    }
                    if (resolvedTarget.pid && resolvedTarget.windowId) {
                        this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
                    }
                }
                else {
                    this.zoomScreenshots.delete(resolvedTarget.windowKey);
                }
            }
            else if (operation === "get_desktop_state") {
                this.desktopObservedAt = result.isError ? 0 : Date.now();
                if (!result.isError)
                    this.rememberListedWindowsMeta(structured?.windows);
            }
            else if (operation === "run_steps" && runStepsInfo) {
                this.consumeTargets(runStepsInfo.targets);
                normalizedRunStepsObs = normalizeRunStepsObservation(this.activeProvider, result, structured, runStepsInfo);
                if (normalizedRunStepsObs && !this.isProtectedTarget(normalizedRunStepsObs.pid, this.windowIdentities.get(`${normalizedRunStepsObs.pid}:${normalizedRunStepsObs.windowId}`))) {
                    const obsKey = `${normalizedRunStepsObs.pid}:${normalizedRunStepsObs.windowId}`;
                    const obsCreateTime = this.windowIdentities.get(obsKey)?.processCreateTime ?? undefined;
                    this.updateWindowFrameSizeAndClearOnResize(obsKey, structured);
                    this.observed.set(obsKey, { at: Date.now(), ...(obsCreateTime ? { processCreateTime: obsCreateTime } : {}) });
                    if (normalizedRunStepsObs.snapshotId) {
                        this.rememberSnapshot(normalizedRunStepsObs.snapshotId, normalizedRunStepsObs.pid, normalizedRunStepsObs.windowId, obsCreateTime);
                    }
                    if (normalizedRunStepsObs.screenshotId && this.isNativeProvider()) {
                        this.rememberScreenshot(this.windowScreenshots, obsKey, normalizedRunStepsObs.screenshotId);
                    }
                    else {
                        this.clearWindowScreenshots(obsKey, true);
                    }
                    this.rememberWindowMeta(normalizedRunStepsObs.pid, normalizedRunStepsObs.windowId, normalizedRunStepsObs.meta);
                }
                else if (runStepsInfo.hasObserve && runStepsInfo.observeTarget) {
                    this.clearWindowScreenshots(runStepsInfo.observeTarget.windowKey, true);
                }
                const touchedWindowKeys = new Set();
                for (const target of runStepsInfo.targets) {
                    if (target.kind === "window" && target.windowKey)
                        touchedWindowKeys.add(target.windowKey);
                }
                if (runStepsInfo.primaryWindow?.windowKey)
                    touchedWindowKeys.add(runStepsInfo.primaryWindow.windowKey);
                for (const key of touchedWindowKeys)
                    this.foregroundAllowed.delete(key);
                const fgKey = resolveRunStepsBackgroundUnavailableWindowKey(this.activeProvider, result, structured, runStepsInfo);
                if (fgKey) {
                    const fgCreateTime = this.windowIdentities.get(fgKey)?.processCreateTime ?? undefined;
                    this.foregroundAllowed.set(fgKey, fgCreateTime);
                }
            }
            else if (isWrite && (DUAL_SCOPE_WRITES.has(operation) || WINDOW_ONLY_OPERATIONS.has(operation)) && resolvedTarget) {
                this.consumeTargets([resolvedTarget]);
                if (resolvedTarget.windowKey) {
                    const targetCreateTime = this.windowIdentities.get(resolvedTarget.windowKey)?.processCreateTime ?? undefined;
                    if (hasBackgroundUnavailable(result, structured))
                        this.foregroundAllowed.set(resolvedTarget.windowKey, targetCreateTime);
                    else
                        this.foregroundAllowed.delete(resolvedTarget.windowKey);
                }
            }
            else if (!result.isError && resolvedTarget?.pid && resolvedTarget.windowId) {
                this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
            }
        }
        const effectiveError = result.isError || (operation === "run_steps" && isRunStepsFailure(this.activeProvider, result, structured));
        const resultErrorCode = result.errorCode ?? structuredErrorCode(structured);
        if (effectiveError || signal?.aborted) {
            if (operation === "run_steps") {
                // Any failed/aborted dispatched run_steps revokes the prior preview target unless a newer call
                // already advanced previewGeneration concurrently.
                revokeRunStepsPreviewIfUnchanged();
            }
            else if (signal?.aborted ||
                operation === "get_window_state" ||
                operation === "get_desktop_state" ||
                (resultErrorCode !== undefined && TARGET_REVOKING_ERROR_CODES.has(resultErrorCode))) {
                const toRevoke = operation === "get_desktop_state" ? [{ kind: "desktop" }] : activeTargets;
                this.revokePreviewTargetFor(toRevoke, previewCallId);
            }
        }
        else if (operation === "get_desktop_state") {
            this.setPreviewDesktop(previewCallId);
        }
        else if (operation === "run_steps" && runStepsInfo) {
            // Never promote batch default `pid`/`window_id` to preview without an actual verified observation
            // or a confirmed action targeting that window. If trailing `observe` failed or only checks ran, revoke.
            if (runStepsInfo.hasObserve) {
                if (normalizedRunStepsObs && ![process.pid, process.ppid].includes(normalizedRunStepsObs.pid)) {
                    const matchesBatch = runStepsInfo.batchWindow?.pid === normalizedRunStepsObs.pid &&
                        runStepsInfo.batchWindow?.windowId === normalizedRunStepsObs.windowId;
                    this.setPreviewWindow(previewCallId, normalizedRunStepsObs.pid, normalizedRunStepsObs.windowId, matchesBatch ? parameters : undefined);
                }
                else {
                    revokeRunStepsPreviewIfUnchanged();
                }
            }
            else {
                const lastTarget = runStepsInfo.targets.at(-1);
                if (lastTarget?.kind === "desktop") {
                    this.setPreviewDesktop(previewCallId);
                }
                else if (lastTarget?.kind === "window" && lastTarget.pid && lastTarget.windowId) {
                    const matchesBatch = runStepsInfo.batchWindow?.pid === lastTarget.pid &&
                        runStepsInfo.batchWindow?.windowId === lastTarget.windowId;
                    this.setPreviewWindow(previewCallId, lastTarget.pid, lastTarget.windowId, matchesBatch ? parameters : undefined);
                }
                else {
                    revokeRunStepsPreviewIfUnchanged();
                }
            }
        }
        else if (resolvedTarget) {
            if (resolvedTarget.kind === "desktop") {
                this.setPreviewDesktop(previewCallId);
            }
            else if (resolvedTarget.pid && resolvedTarget.windowId) {
                const hasReportedPid = isPlainObject(structured) && structured.pid != null;
                const hasReportedWid = isPlainObject(structured) && structured.window_id != null;
                const pidMatches = !hasReportedPid || positiveInt(structured.pid) === resolvedTarget.pid;
                const widMatches = !hasReportedWid || positiveInt(structured.window_id) === resolvedTarget.windowId;
                if (pidMatches && widMatches) {
                    this.setPreviewWindow(previewCallId, resolvedTarget.pid, resolvedTarget.windowId, parameters);
                }
                else {
                    this.revokePreviewTargetFor([resolvedTarget], previewCallId);
                }
            }
        }
        // Preserve native screenshot IDs/coordinates and image bytes. Never paste
        // base64 into model text. Bound the DCP response before journalling it.
        const images = (result.images ?? []).slice(0, 2).map((image) => ({
            type: "image",
            data: image.dataBase64,
            mimeType: image.mimeType,
        }));
        const payload = { text: result.text, structured, images, isError: effectiveError, errorCode: result.errorCode };
        if (JSON.stringify(payload).length > 7_000_000)
            throw new Error("屏幕结果过大，请选定一个窗口或调小分辨率后重新观察");
        return payload;
    }
    /** Synchronously marks closed and aborts any pending driver connection so shutdown never falls back to cua. */
    beginClose() {
        this.closed = true;
        this.clearPreviewTarget();
        const pending = this.pendingDriver;
        this.pendingDriver = undefined;
        if (pending) {
            this.closingDrivers.add(pending);
            pending.beginShutdown();
        }
        this.windowsPreview?.beginShutdown();
    }
    async close() {
        this.beginClose();
        const active = this.activeDriver;
        this.activeDriver = undefined;
        const loading = this.loading;
        this.loading = undefined;
        const winPreview = this.windowsPreview;
        this.windowsPreview = undefined;
        const loaded = loading ? await loading.catch(() => undefined) : undefined;
        const toClose = new Set(this.closingDrivers);
        this.closingDrivers.clear();
        if (active)
            toClose.add(active);
        if (loaded)
            toClose.add(loaded);
        for (const driver of toClose) {
            await driver.shutdown().catch(() => { });
            driver.uniffiDestroy?.();
        }
        await winPreview?.shutdown().catch(() => { });
    }
}
