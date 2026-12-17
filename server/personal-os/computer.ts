import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { PREVIEW_JPEG_QUALITY, PREVIEW_MAX_DIMENSION } from "../../shared/computer-preview.ts";
import { secretRefsIn } from "../../shared/secrets.ts";
import { NexComputerDriver, type NexComputerTarget } from "./computer-native.ts";
import { WindowsComputerPreviewDriver, type WindowsComputerPreviewOptions } from "./computer-windows-preview.ts";
import { phoneReads } from "./phone.ts";

// Both NexComputer and cua-driver use the same operation and permission boundary.
export const computerReads: readonly string[] = [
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

export const computerWrites: readonly string[] = [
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

export const computerOperations: readonly string[] = [...computerReads, ...computerWrites];

export function isDeviceRead(action: string, args: Record<string, unknown>) {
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

const FORBIDDEN_KEYS = ["session", "session_id", "socket", "url", "profile", "screenshot_out_file"] as const;
const RUN_STEPS_OUTER_TARGET_KEYS = [
  "pid",
  "window_id",
  "target",
  "element_token",
  "delivery_mode",
  "scope",
  "screenshot_id",
] as const;
const RUN_STEPS_OUTER_TARGET_KEY_SET = new Set<string>(RUN_STEPS_OUTER_TARGET_KEYS);
const RUN_STEPS_CHECK_OUTER_TARGET_KEYS = [
  "pid",
  "window_id",
  "target",
  "element_token",
] as const;
const RUN_STEPS_CHECK_OUTER_TARGET_KEY_SET = new Set<string>(RUN_STEPS_CHECK_OUTER_TARGET_KEYS);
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

export function nativeSdkLibraryName(platform: NodeJS.Platform = process.platform): string | undefined {
  if (platform === "win32") return "cua_driver_sdk.dll";
  if (platform === "darwin") return "libcua_driver_sdk.dylib";
  if (platform === "linux") return "libcua_driver_sdk.so";
  return undefined;
}

export interface NativeResult {
  text: string;
  images: { mimeType: string; dataBase64: string }[];
  structuredJson?: string;
  isError: boolean;
  errorCode?: string;
  rawJson: string;
  action?: { completion: number };
}

export interface FrameCaptureParams {
  pid: number;
  windowId: number;
  maxDimension?: number;
  quality?: number;
  previousHash?: string;
  generation?: number;
  signal?: AbortSignal;
}

export interface CapturedFrame {
  hash: string;
  unchanged: boolean;
  width: number;
  height: number;
  frame: { x: number; y: number; width: number; height: number };
  capturedAt: number;
  mimeType?: string;
  jpeg?: string;
}

export type PreviewWindowTarget = {
  callId: string;
  pid: number;
  windowId: number;
  app?: string;
  title?: string;
};

export type PreviewDesktopTarget = {
  callId: string;
  desktop: true;
};

export type PreviewTarget = PreviewWindowTarget | PreviewDesktopTarget;

export interface Driver {
  readonly supportsPreview?: boolean;
  callTool(name: string, args: string, options: { signal: AbortSignal }): Promise<NativeResult>;
  captureFrame?(params: FrameCaptureParams): Promise<CapturedFrame>;
  listToolsJson(): Promise<string>;
  shutdown(): Promise<void>;
  uniffiDestroy?(): void;
}

type ComputerTarget = NexComputerTarget | { provider: "cua"; lib: string } | { provider: "none" };
export interface ComputerOptions {
  platform?: NodeJS.Platform;
  executorRoot?: string;
  home?: string;
  applications?: string;
  /** Test seam for creating the Windows WGC preview helper client. */
  createWindowsPreview?: (binary: string, options: WindowsComputerPreviewOptions) => WindowsComputerPreviewDriver;
  /** Optional explicit Windows preview helper path override (defaults to `../computer-native/nex-computer-preview.exe`). */
  windowsPreviewBinary?: string;
  /** Optional expected 64-hex SHA-256 of the Windows preview helper (overrides bundled digest/manifest). */
  windowsPreviewExpectedSha256?: string;
}

interface ResolvedTarget {
  kind: "window" | "desktop";
  pid?: number;
  windowId?: number;
  windowKey?: string;
}

interface RunStepsValidation {
  targets: ResolvedTarget[];
  stepTargets: Array<ResolvedTarget | undefined>;
  checkStepTargets: Array<{ pid: number; windowId: number; windowKey: string } | undefined>;
  normalizedSteps: Array<Record<string, unknown>>;
  batchWindow?: ResolvedTarget;
  primaryWindow?: ResolvedTarget;
  allowedObservedWindowKeys: Set<string>;
  hasObserve: boolean;
  observeTarget?: { pid: number; windowId: number; windowKey: string };
  allowForegroundFallback: boolean;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

function positiveInt(value: unknown): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : undefined;
}

function readOptionalPositiveInt(obj: Record<string, unknown> | undefined, key: string): number | undefined {
  if (!obj || !(key in obj) || obj[key] === undefined) return undefined;
  const parsed = positiveInt(obj[key]);
  if (parsed === undefined) throw new Error(`无效的 ${key}：须为正整数`);
  return parsed;
}

function valuesEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (Array.isArray(a) && Array.isArray(b)) {
    return a.length === b.length && a.every((item, index) => valuesEqual(item, b[index]));
  }
  if (isPlainObject(a) && isPlainObject(b)) {
    const keysA = Object.keys(a).filter((key) => a[key] !== undefined);
    const keysB = Object.keys(b).filter((key) => b[key] !== undefined);
    if (keysA.length !== keysB.length) return false;
    return keysA.every((key) => key in b && valuesEqual(a[key], b[key]));
  }
  return false;
}

function checkForbiddenDeep(value: unknown) {
  if (Array.isArray(value)) {
    for (const item of value) checkForbiddenDeep(item);
  } else if (isPlainObject(value)) {
    checkForbiddenKeys(value);
  }
}

function extractWindowTargetIds(params: Record<string, unknown>): {
  targetObj?: Record<string, unknown>;
  targetKind?: string;
  pid?: number;
  windowId?: number;
} {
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

function checkForbiddenKeys(obj: Record<string, unknown>) {
  if (FORBIDDEN_KEYS.some((key) => key in obj)) {
    throw new Error("不允许指定外部 computer use 会话、连接或文件输出");
  }
}

function structuredErrorCode(structured: unknown): string | undefined {
  if (!isPlainObject(structured)) return undefined;
  return nonEmptyString(structured.error_code) ?? nonEmptyString(structured.code);
}

function hasBackgroundUnavailable(result: NativeResult, structured?: unknown): boolean {
  if (!result.isError && !(isPlainObject(structured) && structured.ok === false)) return false;
  if (result.errorCode !== undefined) return result.errorCode === "background_unavailable";
  return structuredErrorCode(structured) === "background_unavailable";
}

function nonNegativeInt(value: unknown): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;
}

function isRunStepsFailure(provider: ComputerTarget["provider"] | undefined, result: NativeResult, structured: unknown): boolean {
  if (result.isError) return true;
  if (provider === "cua" && isPlainObject(structured)) {
    if (structured.ok === false) return true;
    if (structured.failed_step !== undefined && structured.failed_step !== null) return true;
    if (Array.isArray(structured.steps) && structured.steps.some((row) => isPlainObject(row) && (row.ok === false || (typeof row.code === "string" && row.code.length > 0)))) {
      return true;
    }
  }
  return false;
}

function resolveRunStepsBackgroundUnavailableWindowKey(
  provider: ComputerTarget["provider"] | undefined,
  result: NativeResult,
  structured: unknown,
  runStepsInfo: RunStepsValidation,
): string | undefined {
  if (!isRunStepsFailure(provider, result, structured) || !isPlainObject(structured)) return undefined;
  const isCua = provider === "cua";
  if (!isCua && !hasBackgroundUnavailable(result, structured)) return undefined;
  const failedAt = isCua ? nonNegativeInt(structured.failed_step) : nonNegativeInt(structured.failed_at);
  if (failedAt === undefined || failedAt >= runStepsInfo.stepTargets.length) return undefined;
  const failedTarget = runStepsInfo.stepTargets[failedAt];
  if (!failedTarget || failedTarget.kind !== "window" || !failedTarget.windowKey) return undefined;
  if (!Array.isArray(structured.steps)) return undefined;
  // Earlier reported steps must be ok: true so inconsistent arrays never elevate foreground rights.
  for (const row of structured.steps) {
    if (isPlainObject(row) && typeof row.index === "number" && row.index < failedAt && row.ok !== true) {
      return undefined;
    }
  }
  const failedRow = structured.steps.find(
    (row): row is Record<string, unknown> => isPlainObject(row) && row.index === failedAt,
  );
  if (!failedRow || failedRow.ok !== false) return undefined;
  const rowCode = isCua ? nonEmptyString(failedRow.code) : nonEmptyString(failedRow.error_code);
  if (rowCode !== "background_unavailable") return undefined;
  const expectedTool = runStepsInfo.normalizedSteps[failedAt]?.tool;
  if (typeof expectedTool !== "string" || failedRow.tool !== expectedTool) return undefined;
  return failedTarget.windowKey;
}

function hasNonEmptyScreenshot(result: NativeResult): boolean {
  return Array.isArray(result.images) && result.images.some(
    (image) => typeof image?.dataBase64 === "string" && image.dataBase64.trim().length > 0,
  );
}

function hasObservationContent(result: NativeResult, structured: unknown): boolean {
  return extractSnapshotId(structured) !== undefined || hasNonEmptyScreenshot(result);
}

interface NormalizedRunStepsObservation {
  pid: number;
  windowId: number;
  snapshotId?: string;
  screenshotId?: string;
  meta: { app?: string; title?: string };
}

function normalizeRunStepsObservation(
  provider: ComputerTarget["provider"] | undefined,
  result: NativeResult,
  structured: unknown,
  runStepsInfo: RunStepsValidation,
): NormalizedRunStepsObservation | undefined {
  if (isRunStepsFailure(provider, result, structured)) return undefined;
  if (!runStepsInfo.hasObserve || !isPlainObject(structured) || structured.observation_error !== undefined) {
    return undefined;
  }
  if (provider === "cua") {
    // Locked CUA 0.68.0 batch_tools.rs returns `{ ok, steps, observation: { ok, state: { pid, window_id, ... } } }`.
    if (structured.ok !== undefined && structured.ok !== true) return undefined;
    if (Array.isArray(structured.steps)) {
      if (structured.steps.length !== runStepsInfo.normalizedSteps.length) return undefined;
      for (let i = 0; i < runStepsInfo.normalizedSteps.length; i++) {
        const row = structured.steps[i];
        if (!isPlainObject(row) || row.ok !== true) return undefined;
        if (row.index !== undefined && row.index !== i) return undefined;
        const expectedTool = runStepsInfo.normalizedSteps[i]?.tool;
        if (typeof expectedTool === "string" && row.tool !== expectedTool) return undefined;
      }
    }
    const observation = structured.observation;
    if (!isPlainObject(observation) || observation.ok !== true) return undefined;
    const state = observation.state;
    if (!isPlainObject(state)) return undefined;
    if (state.isError === true || state.error != null || state.error_code != null || state.code != null) return undefined;
    const pid = positiveInt(state.pid);
    const windowId = positiveInt(state.window_id);
    if (!pid || !windowId) return undefined;
    const key = `${pid}:${windowId}`;
    if (!runStepsInfo.allowedObservedWindowKeys.has(key)) return undefined;
    if (runStepsInfo.observeTarget && runStepsInfo.observeTarget.windowKey !== key) return undefined;
    const snapshotId = nonEmptyString(state.snapshot_id);
    if (!snapshotId && !hasNonEmptyScreenshot(result)) return undefined;
    return { pid, windowId, snapshotId, meta: extractWindowMeta(state) };
  }

  // Native (NexComputer): flat `observation` paired with explicit `observed: { pid, window_id }`.
  if (structured.failed_at !== undefined && structured.failed_at !== null) return undefined;
  if (!isPlainObject(structured.observed) || !hasObservationContent(result, structured)) return undefined;
  const pid = positiveInt(structured.observed.pid);
  const windowId = positiveInt(structured.observed.window_id);
  if (!pid || !windowId) return undefined;
  const key = `${pid}:${windowId}`;
  if (!runStepsInfo.allowedObservedWindowKeys.has(key)) return undefined;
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

function extractWindowFrameSize(structured: unknown): { width: number; height: number } | undefined {
  if (!isPlainObject(structured)) return undefined;
  const candidates = [structured.frame, structured.bounds, structured.window_frame];
  for (const cand of candidates) {
    if (!isPlainObject(cand)) continue;
    const width = cand.width;
    const height = cand.height;
    if (typeof width === "number" && Number.isFinite(width) && width > 0 && typeof height === "number" && Number.isFinite(height) && height > 0) {
      return { width, height };
    }
  }
  if (isPlainObject(structured.observation)) {
    const nested = extractWindowFrameSize(structured.observation);
    if (nested) return nested;
    if (isPlainObject(structured.observation.state)) {
      return extractWindowFrameSize(structured.observation.state);
    }
  }
  return undefined;
}

function encodeCuaCheckStep(
  step: Record<string, unknown>,
  fallbackTarget: { pid: number; windowId: number },
): Record<string, unknown> {
  const key = "wait_for" in step ? "wait_for" : "expect" in step ? "expect" : undefined;
  if (!key) throw new Error("run_steps 检查步骤格式无效");
  if (step.element_token !== undefined && step.element_token !== null) {
    throw new Error(`CUA run_steps 的 ${key} 不支持 element_token，请改用 role/name/text 条件`);
  }
  const rawBody = step[key];
  const isArray = key === "expect" && Array.isArray(rawBody);
  const rawPreds = isArray ? (rawBody as unknown[]) : [rawBody];
  if (key === "expect" && rawPreds.length > CUA_MAX_EXPECT_CHECKS) {
    throw new Error(`CUA run_steps 的 expect 最多支持 ${CUA_MAX_EXPECT_CHECKS} 个检查条件`);
  }
  const boundPreds = rawPreds.map((rawPred) => {
    if (!isPlainObject(rawPred)) throw new Error(`run_steps 的 ${key} 条件必须是对象`);
    if (rawPred.app !== undefined || rawPred.window !== undefined || rawPred.scope !== undefined) {
      throw new Error(`CUA run_steps 的 ${key} 条件不支持 app/window/scope，请使用 pid 和 window_id`);
    }
    for (const field of Object.keys(rawPred)) {
      if (rawPred[field] === undefined) continue;
      if (!CUA_CHECK_KEYS.has(field)) {
        throw new Error(`CUA run_steps 的 ${key} 条件不支持字段 ${field}`);
      }
    }
    for (const strKey of ["role", "name", "text", "value", "value_contains"] as const) {
      if (rawPred[strKey] !== undefined && (typeof rawPred[strKey] !== "string" || rawPred[strKey].trim().length === 0)) {
        throw new Error(`CUA run_steps 的 ${key} 条件字段 ${strKey} 须为非空字符串`);
      }
    }
    for (const boolKey of ["gone", "enabled", "selected"] as const) {
      if (rawPred[boolKey] !== undefined && typeof rawPred[boolKey] !== "boolean") {
        throw new Error(`CUA run_steps 的 ${key} 条件字段 ${boolKey} 须为布尔值`);
      }
    }
    if (rawPred.timeout_ms !== undefined) {
      if (
        typeof rawPred.timeout_ms !== "number" ||
        !Number.isSafeInteger(rawPred.timeout_ms) ||
        rawPred.timeout_ms < 0 ||
        rawPred.timeout_ms > CUA_MAX_CHECK_TIMEOUT_MS
      ) {
        throw new Error(`CUA run_steps 的 ${key} 条件 timeout_ms 须为 0 到 ${CUA_MAX_CHECK_TIMEOUT_MS} 的整数`);
      }
    }
    const hasRole = rawPred.role !== undefined;
    const hasName = rawPred.name !== undefined;
    const hasText = rawPred.text !== undefined;
    if (!hasRole && !hasName && !hasText) {
      throw new Error(`CUA run_steps 的 ${key} 条件必须至少提供 role、name 或 text 选择器`);
    }
    const hasAttrCheck =
      rawPred.value !== undefined ||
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
    const next: Record<string, unknown> = {};
    for (const [field, value] of Object.entries(rawPred)) {
      if (field === "target" || value === undefined) continue;
      next[field] = value;
    }
    next.pid = pid;
    next.window_id = windowId;
    return next;
  });
  // CUA 0.68.0 parse_step treats outer pid/window_id/target as a tool name; emit ONLY `{ wait_for }` / `{ expect }`.
  return { [key]: isArray ? boundPreds : boundPreds[0] };
}

function extractScreenshotId(structured: unknown): string | undefined {
  if (!isPlainObject(structured)) return undefined;
  const direct = nonEmptyString(structured.screenshot_id);
  if (direct) return direct;
  if (isPlainObject(structured.screenshot)) {
    const nested = nonEmptyString(structured.screenshot.screenshot_id);
    if (nested) return nested;
  }
  if (isPlainObject(structured.observation)) {
    return extractScreenshotId(structured.observation);
  }
  return undefined;
}

function clampWindowObserveArgs(params: Record<string, unknown>): Record<string, unknown> {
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

function extractSnapshotId(structured: unknown): string | undefined {
  if (!isPlainObject(structured)) return undefined;
  const direct = nonEmptyString(structured.snapshot_id);
  if (direct) return direct;
  if (isPlainObject(structured.observation)) {
    return nonEmptyString(structured.observation.snapshot_id);
  }
  return undefined;
}

function nonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim().length > 0 ? value : undefined;
}

function extractWindowMeta(obj: unknown): { app?: string; title?: string } {
  if (!isPlainObject(obj)) return {};
  const app = nonEmptyString(obj.app_name) ?? nonEmptyString(obj.app) ?? nonEmptyString(obj.owner_name);
  const title = nonEmptyString(obj.window_title) ?? nonEmptyString(obj.title);
  return { ...(app ? { app } : {}), ...(title ? { title } : {}) };
}

export class ComputerExecutor {
  private activeProvider?: ComputerTarget["provider"];
  private activeDriver?: Driver;
  private pendingDriver?: NexComputerDriver;
  private readonly closingDrivers = new Set<Driver>();
  private loading?: Promise<Driver>;
  private closed = false;
  private readonly observed = new Map<string, number>();
  private readonly listedWindows = new Map<string, number>();
  private readonly snapshots = new Map<string, { pid: number; windowId: number; windowKey: string }>();
  private readonly windowMeta = new Map<string, { app?: string; title?: string }>();
  private readonly windowFrameSizes = new Map<string, { width: number; height: number }>();
  private readonly windowScreenshots = new Map<string, string>();
  private readonly zoomScreenshots = new Map<string, string>();
  private readonly foregroundAllowed = new Set<string>();
  private desktopObservedAt = 0;
  private currentPreviewTarget?: PreviewTarget;
  private currentPreviewGeneration = 0;
  private windowsPreview?: WindowsComputerPreviewDriver;
  private windowsPreviewProbing?: Promise<boolean>;

  /** Fired when `supportsPreview()` changes (e.g. Windows probe or macOS `ping`/downgrade). */
  onCapabilityChange?: (supported?: boolean) => void;
  /** Fired whenever `previewTarget` switches or is cleared. */
  onPreviewTargetChange?: (
    target: PreviewTarget | undefined,
    generation: number,
    previous?: PreviewTarget,
  ) => void;

  readonly resources: string;
  private readonly platform: NodeJS.Platform;
  private readonly options: ComputerOptions;

  // Explicit fields: the forked worker runs under --experimental-strip-types,
  // which rejects TypeScript parameter properties.
  constructor(options: ComputerOptions = {}) {
    this.options = options;
    this.platform = options.platform ?? process.platform;
    const root = options.executorRoot ?? path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
    this.resources = path.join(root, "computer-runtime");
  }

  private cuaLibrary() {
    const lib = nativeSdkLibraryName(this.platform);
    if (lib && ["sdk.mjs", `native/${lib}`, "native/cua_driver_node_runtime.node"].every((file) =>
      existsSync(path.join(this.resources, file)),
    )) return lib;
  }

  private select(): ComputerTarget {
    const forced = process.env.NEXBOT_COMPUTER_PROVIDER;
    if (this.platform === "darwin" && forced !== "cua") {
      const binary = path.resolve(this.resources, "..", "computer-native", "nex-computer");
      if (existsSync(binary)) return { provider: "nex-computer:embedded", binary };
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
        if (appPath || existsSync(socketPath)) return { provider: "nex-computer:standalone", socketPath, appPath };
      }
      if (forced === "native") return { provider: "none" };
    }
    const lib = this.cuaLibrary();
    return lib ? { provider: "cua", lib } : { provider: "none" };
  }

  get provider(): ComputerTarget["provider"] {
    return this.activeProvider ?? this.select().provider;
  }

  available() {
    return this.select().provider !== "none";
  }

  private windowsPreviewBinaryPath(): string {
    return this.options.windowsPreviewBinary
      ?? path.resolve(this.resources, "..", "computer-native", "nex-computer-preview.exe");
  }

  /**
   * True when a preview-capable binary/driver is present on disk (before `ping` capability confirmation).
   * Use `supportsPreview()` to check whether the active driver has actually confirmed `frame/capture`.
   */
  hasPreviewCandidate(): boolean {
    if (this.closed || !this.available()) return false;
    if (this.platform === "win32") return existsSync(this.windowsPreviewBinaryPath());
    const provider = this.provider;
    return provider === "nex-computer:embedded" || provider === "nex-computer:standalone";
  }

  /** True only after `ping` has confirmed `frame/capture` on the active driver / Windows WGC helper. */
  supportsPreview(): boolean {
    if (this.closed) return false;
    if (this.platform === "win32") {
      return this.available() && this.windowsPreview?.supportsPreview === true;
    }
    return this.activeDriver?.supportsPreview === true;
  }

  async probePreview(): Promise<boolean> {
    if (this.closed || !this.available()) return false;
    if (this.platform !== "win32") {
      if (this.activeDriver) return this.supportsPreview();
      const target = this.select();
      if (
        target.provider === "nex-computer:embedded" ||
        (target.provider === "nex-computer:standalone" && existsSync(target.socketPath))
      ) {
        await this.load().catch(() => undefined);
      }
      return this.supportsPreview();
    }
    if (this.windowsPreviewProbing) return this.windowsPreviewProbing;
    const binary = this.windowsPreviewBinaryPath();
    if (!existsSync(binary)) return false;
    if (!this.windowsPreview) {
      const factory = this.options.createWindowsPreview
        ?? ((bin: string, opts: WindowsComputerPreviewOptions) => new WindowsComputerPreviewDriver({ binary: bin }, opts));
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
  get usesWindowsPreviewHelper(): boolean {
    return this.platform === "win32";
  }

  /** Releases any held WGC capture session in the Windows preview helper (no-op on other platforms). */
  async releasePreviewSession(): Promise<{ released: boolean; invalidated: boolean }> {
    return (await this.windowsPreview?.release()) ?? { released: false, invalidated: false };
  }

  get previewTarget(): PreviewTarget | undefined {
    return this.currentPreviewTarget;
  }

  get previewGeneration(): number {
    return this.currentPreviewGeneration;
  }

  clearPreviewTarget() {
    const prev = this.currentPreviewTarget;
    if (!prev) return;
    this.currentPreviewTarget = undefined;
    this.currentPreviewGeneration += 1;
    this.onPreviewTargetChange?.(undefined, this.currentPreviewGeneration, prev);
  }

  private revokePreviewTargetFor(targets: readonly ResolvedTarget[], callId: string) {
    const current = this.currentPreviewTarget;
    if (!current) return;
    if (callId && current.callId === callId) {
      this.clearPreviewTarget();
      return;
    }
    for (const target of targets) {
      if (target.kind === "desktop" && "desktop" in current) {
        this.clearPreviewTarget();
        return;
      }
      if (
        target.kind === "window" &&
        !("desktop" in current) &&
        target.pid !== undefined &&
        target.windowId !== undefined &&
        current.pid === target.pid &&
        current.windowId === target.windowId
      ) {
        this.clearPreviewTarget();
        return;
      }
    }
  }

  async capturePreviewFrame(
    previousHash?: string,
    signal?: AbortSignal,
    expected?: { pid: number; windowId: number; generation: number },
  ): Promise<CapturedFrame> {
    const target = this.currentPreviewTarget;
    const generation = this.currentPreviewGeneration;
    if (!target) {
      throw Object.assign(new Error("No preview window target"), { code: "no_window" });
    }
    if ("desktop" in target) {
      throw Object.assign(new Error("Preview target is desktop scope"), { code: "desktop_scope" });
    }
    if (
      expected &&
      (expected.generation !== generation || expected.pid !== target.pid || expected.windowId !== target.windowId)
    ) {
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
    if (this.closed) throw new Error("ComputerExecutor 已关闭");
    return this.loading ??= this.loadDriver().catch((error) => {
      this.loading = undefined;
      throw error;
    });
  }

  private async loadDriver(): Promise<Driver> {
    if (this.closed) throw new Error("ComputerExecutor 已关闭");
    const target = this.select();
    if (target.provider === "none") throw new Error("本机未安装支持的 computer use 运行时");
    if (target.provider === "cua") return this.loadCua(target.lib);
    const allowFallback = process.env.NEXBOT_COMPUTER_PROVIDER !== "native";
    const driver = new NexComputerDriver(target, {
      onCapabilityChange: () => {
        if (this.activeDriver === driver) this.onCapabilityChange?.();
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
      if (driver.supportsPreview) this.onCapabilityChange?.();
      return driver;
    } catch (error) {
      if (this.pendingDriver === driver) this.pendingDriver = undefined;
      await driver.shutdown();
      if (this.closed) throw error;
      const lib = allowFallback && this.cuaLibrary();
      if (!lib) throw error;
      console.warn(`${error instanceof Error ? error.message : "NexComputer connection failed"}, falling back to cua`);
      return this.loadCua(lib);
    } finally {
      if (this.pendingDriver === driver) this.pendingDriver = undefined;
    }
  }

  private async loadCua(lib: string): Promise<Driver> {
    if (this.closed) throw new Error("ComputerExecutor 已关闭");
    process.env.OPENMAUSBOT_CUA_SDK_LIBRARY = path.join(this.resources, "native", lib);
    process.env.CUA_DRIVER_RS_TELEMETRY_ENABLED = "0";
    if (this.platform === "darwin") {
      // Stay inside NexBot.app's process responsibility chain so macOS TCC grants inherit cleanly.
      process.env.CUA_DRIVER_EMBEDDED = "1";
      if (!process.env.CUA_DRIVER_HOST_BUNDLE_ID) process.env.CUA_DRIVER_HOST_BUNDLE_ID = "cn.nexorai.nexbot.mac";
    }
    const sdk = await import(pathToFileURL(path.join(this.resources, "sdk.mjs")).href);
    if (this.closed) throw new Error("ComputerExecutor 已关闭");
    const driver = sdk.CuaDriver.create({ embedded: true }) as Driver;
    if (this.closed) {
      await driver.shutdown();
      driver.uniffiDestroy?.();
      throw new Error("ComputerExecutor 已关闭");
    }
    this.activeProvider = "cua";
    this.activeDriver = driver;
    return driver;
  }

  private isNativeProvider(): boolean {
    return this.activeProvider === "nex-computer:embedded" || this.activeProvider === "nex-computer:standalone";
  }

  private rememberSnapshot(snapshotId: string, pid: number, windowId: number) {
    const normalizedId = snapshotId.trim().toLowerCase();
    if (!normalizedId) return;
    const windowKey = `${pid}:${windowId}`;
    this.snapshots.delete(normalizedId);
    this.snapshots.set(normalizedId, { pid, windowId, windowKey });
    if (this.snapshots.size > MAX_TRACKED_SNAPSHOTS) {
      const oldest = this.snapshots.keys().next().value;
      if (oldest) this.snapshots.delete(oldest);
    }
  }

  private rememberScreenshot(store: Map<string, string>, windowKey: string, screenshotId: string) {
    const normalizedId = screenshotId.trim();
    if (!normalizedId) return;
    store.delete(windowKey);
    store.set(windowKey, normalizedId);
    if (store.size > MAX_TRACKED_WINDOW_META) {
      const oldest = store.keys().next().value;
      if (oldest) store.delete(oldest);
    }
  }

  private updateWindowFrameSizeAndClearOnResize(windowKey: string, structured: unknown): boolean {
    const nextSize = extractWindowFrameSize(structured);
    if (!nextSize) return false;
    const prev = this.windowFrameSizes.get(windowKey);
    this.windowFrameSizes.delete(windowKey);
    this.windowFrameSizes.set(windowKey, nextSize);
    if (this.windowFrameSizes.size > MAX_TRACKED_WINDOW_META) {
      const oldest = this.windowFrameSizes.keys().next().value;
      if (oldest) this.windowFrameSizes.delete(oldest);
    }
    if (prev && (Math.abs(prev.width - nextSize.width) > 2 || Math.abs(prev.height - nextSize.height) > 2)) {
      this.windowScreenshots.delete(windowKey);
      this.zoomScreenshots.delete(windowKey);
      return true;
    }
    return false;
  }

  private clearWindowScreenshots(windowKey: string, includeZoom = true) {
    this.windowScreenshots.delete(windowKey);
    if (includeZoom) this.zoomScreenshots.delete(windowKey);
  }

  private attachDefaultScreenshotId(
    _tool: string,
    args: Record<string, unknown>,
    _target: ResolvedTarget | undefined,
  ): Record<string, unknown> {
    // Let native NexComputer's SnapshotStore resolve its bounded, TTL-checked, failure/resize-invalidated
    // default geometry when callers omit screenshot_id, instead of re-injecting a cached TS ID.
    return args;
  }

  private rememberWindowMeta(pid: number, windowId: number, meta: { app?: string; title?: string }) {
    if (!meta.app && !meta.title) return;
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
      if (oldest) this.windowMeta.delete(oldest);
    }
    if (
      this.currentPreviewTarget &&
      !("desktop" in this.currentPreviewTarget) &&
      this.currentPreviewTarget.pid === pid &&
      this.currentPreviewTarget.windowId === windowId
    ) {
      this.currentPreviewTarget = {
        callId: this.currentPreviewTarget.callId,
        pid,
        windowId,
        ...(app ? { app } : {}),
        ...(title ? { title } : {}),
      };
    }
  }

  private rememberListedWindowsMeta(windows: unknown) {
    if (!Array.isArray(windows)) return;
    for (const win of windows) {
      if (!isPlainObject(win)) continue;
      const pid = positiveInt(win.pid);
      const windowId = positiveInt(win.window_id);
      if (pid && windowId) {
        this.rememberWindowMeta(pid, windowId, extractWindowMeta(win));
      }
    }
  }

  private setPreviewWindow(callId: string, pid: number, windowId: number, parameters?: Record<string, unknown>) {
    if ([process.pid, process.ppid].includes(pid)) return;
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

  private setPreviewDesktop(callId: string) {
    const prev = this.currentPreviewTarget;
    const changed = !prev || !("desktop" in prev) || prev.callId !== callId;
    this.currentPreviewTarget = { callId, desktop: true };
    if (changed) {
      this.currentPreviewGeneration += 1;
      this.onPreviewTargetChange?.(this.currentPreviewTarget, this.currentPreviewGeneration, prev);
    }
  }

  private resolveTargetFromToken(token: unknown): { pid: number; windowId: number; windowKey: string } | undefined {
    if (typeof token !== "string") return undefined;
    const match = /^(s[0-9a-f]{8}):[0-9]+$/i.exec(token.trim());
    if (!match) return undefined;
    return this.snapshots.get(match[1].toLowerCase());
  }

  private resolveWindowById(windowId: number): { pid: number; windowId: number; windowKey: string } | undefined {
    const suffix = `:${windowId}`;
    let best: { pid: number; windowId: number; windowKey: string; at: number } | undefined;
    for (const [key, at] of this.observed) {
      if (!key.endsWith(suffix)) continue;
      const pid = Number(key.slice(0, -suffix.length));
      if (Number.isSafeInteger(pid) && pid > 0 && (!best || at > best.at)) best = { pid, windowId, windowKey: key, at };
    }
    if (best) return best;
    for (const [key, at] of this.listedWindows) {
      if (!key.endsWith(suffix)) continue;
      const pid = Number(key.slice(0, -suffix.length));
      if (Number.isSafeInteger(pid) && pid > 0 && (!best || at > best.at)) best = { pid, windowId, windowKey: key, at };
    }
    return best;
  }

  private resolveTarget(
    operation: string,
    params: Record<string, unknown>,
    fallback?: { pid?: number; windowId?: number },
  ): ResolvedTarget {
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
    } else if (isDesktop) {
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
    } else if (targetObj && targetKind !== "window") {
      throw new Error("目标格式无效，target.kind 须为 window 或 desktop");
    }

    let fromToken: { pid: number; windowId: number; windowKey: string } | undefined;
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
    return { kind: "window", pid, windowId, windowKey: `${pid}:${windowId}` };
  }

  private assertNotSelfProcess(pid: number | undefined) {
    if (pid !== undefined && [process.pid, process.ppid].includes(pid)) {
      throw new Error("不能操作 NexBot 自己的窗口来修改权限或批准操作");
    }
  }

  private assertWritePreconditions(operation: string, target: ResolvedTarget, deliveryMode: unknown) {
    const now = Date.now();
    if (target.kind === "desktop") {
      if (now - this.desktopObservedAt > OBSERVATION_TTL_MS) {
        throw new Error("桌面观察已过期，请先调用 get_desktop_state 观察当前桌面后再操作");
      }
      return;
    }
    this.assertNotSelfProcess(target.pid);
    const windowKey = target.windowKey!;
    const seenAt = operation === "bring_to_front" || operation === "set_window_frame"
      ? Math.max(this.observed.get(windowKey) ?? 0, this.listedWindows.get(windowKey) ?? 0)
      : this.observed.get(windowKey) ?? 0;
    if (now - seenAt > OBSERVATION_TTL_MS) {
      throw new Error(
        operation === "bring_to_front" || operation === "set_window_frame"
          ? "请先重新观察 list_windows，使用其中真实的 pid 和 window_id 恢复或调整窗口"
          : "窗口观察已过期，请重新观察 get_window_state 后操作；list_windows 不能替代截图观察",
      );
    }
    if (deliveryMode === "foreground" && !this.foregroundAllowed.has(windowKey)) {
      throw new Error("请先尝试后台输入，执行器明确拒绝后再重新观察并申请前台输入");
    }
  }

  private normalizeRunStep(rawStep: Record<string, unknown>): {
    toolName?: string;
    stepArgs?: Record<string, unknown>;
    checkTokenTarget?: { pid: number; windowId: number; windowKey: string };
    normalized: Record<string, unknown>;
  } {
    const shortcutKeys = Object.keys(rawStep).filter(
      (key) => RUN_STEPS_ALLOWED_TOOLS.has(key) || key === "wait_for" || key === "expect",
    );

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
        if (rawStep[outerKey] === undefined) continue;
        if (outerKey !== "tool" && outerKey !== "args" && !RUN_STEPS_OUTER_TARGET_KEY_SET.has(outerKey)) {
          throw new Error(`run_steps 步骤不支持外层动作参数 ${outerKey}，请将其放入 args`);
        }
      }
      const stepArgs: Record<string, unknown> = { ...rawStep.args };
      checkForbiddenKeys(stepArgs);
      for (const key of RUN_STEPS_OUTER_TARGET_KEYS) {
        const outerVal = rawStep[key];
        if (outerVal === undefined) continue;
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
      throw new Error("run_steps 每个步骤只能指定一个操作、wait_for 或 expect");
    }

    const key = shortcutKeys[0];
    if (key === "wait_for" || key === "expect") {
      if (key === "wait_for") {
        if (!isPlainObject(rawStep.wait_for)) {
          throw new Error("run_steps 的 wait_for 必须是对象");
        }
      } else {
        const validExpect =
          isPlainObject(rawStep.expect) ||
          (Array.isArray(rawStep.expect) && rawStep.expect.length > 0 && rawStep.expect.every((item) => isPlainObject(item)));
        if (!validExpect) {
          throw new Error("run_steps 的 expect 必须是对象或非空对象数组");
        }
      }
      checkForbiddenDeep(rawStep[key]);
      for (const outerKey of Object.keys(rawStep)) {
        if (rawStep[outerKey] === undefined) continue;
        if (outerKey !== key && !RUN_STEPS_CHECK_OUTER_TARGET_KEY_SET.has(outerKey)) {
          throw new Error(`run_steps 的 ${key} 步骤不支持外层字段 ${outerKey}`);
        }
      }
      const { targetObj, targetKind, pid: explicitPid, windowId: explicitWindowId } = extractWindowTargetIds(rawStep);
      if (targetObj) checkForbiddenDeep(targetObj);
      if (targetObj && targetKind !== "window") {
        throw new Error("请选定一个窗口，不能使用全局桌面检查");
      }
      if (explicitPid !== undefined) this.assertNotSelfProcess(explicitPid);

      let checkTokenTarget: { pid: number; windowId: number; windowKey: string } | undefined;
      if (rawStep.element_token !== undefined && rawStep.element_token !== null) {
        if (
          key === "wait_for" &&
          isPlainObject(rawStep.wait_for) &&
          rawStep.wait_for.element_token !== undefined &&
          rawStep.wait_for.element_token !== null &&
          !valuesEqual(rawStep.element_token, rawStep.wait_for.element_token)
        ) {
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
        this.assertNotSelfProcess(checkTokenTarget.pid);
      }

      const predicates = key === "wait_for"
        ? [rawStep.wait_for as Record<string, unknown>]
        : Array.isArray(rawStep.expect)
          ? (rawStep.expect as Array<Record<string, unknown>>)
          : [rawStep.expect as Record<string, unknown>];
      let resolvedCheckPid = explicitPid ?? checkTokenTarget?.pid;
      let resolvedCheckWid = explicitWindowId ?? checkTokenTarget?.windowId;
      for (const pred of predicates) {
        const predIds = extractWindowTargetIds(pred);
        if (predIds.targetObj) checkForbiddenDeep(predIds.targetObj);
        if (predIds.targetObj && predIds.targetKind !== "window") {
          throw new Error("请选定一个窗口，不能使用全局桌面检查");
        }
        if ((predIds.pid !== undefined) !== (predIds.windowId !== undefined)) {
          throw new Error("run_steps 的检查条件目标不完整，须同时提供 pid 和 window_id");
        }
        if (predIds.pid !== undefined && predIds.windowId !== undefined) {
          this.assertNotSelfProcess(predIds.pid);
          if (resolvedCheckPid !== undefined && predIds.pid !== resolvedCheckPid) {
            throw new Error("目标冲突：检查条件中的 pid 与步骤目标不一致");
          }
          if (resolvedCheckWid !== undefined && predIds.windowId !== resolvedCheckWid) {
            throw new Error("目标冲突：检查条件中的 window_id 与步骤目标不一致");
          }
          resolvedCheckPid = predIds.pid;
          resolvedCheckWid = predIds.windowId;
        }
        if (pred.element_token === undefined || pred.element_token === null) continue;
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
      if (resolvedCheckPid !== undefined) this.assertNotSelfProcess(resolvedCheckPid);
      if (resolvedCheckPid !== undefined && resolvedCheckWid !== undefined && !checkTokenTarget) {
        checkTokenTarget = { pid: resolvedCheckPid, windowId: resolvedCheckWid, windowKey: `${resolvedCheckPid}:${resolvedCheckWid}` };
      }
      if ((resolvedCheckPid !== undefined) !== (resolvedCheckWid !== undefined)) {
        throw new Error("run_steps 的检查步骤目标不完整，须同时提供 pid 和 window_id");
      }

      const normalized: Record<string, unknown> = { [key]: rawStep[key] };
      for (const targetKey of RUN_STEPS_CHECK_OUTER_TARGET_KEYS) {
        if (rawStep[targetKey] !== undefined) normalized[targetKey] = rawStep[targetKey];
      }
      return { normalized, checkTokenTarget };
    }

    const nested = rawStep[key];
    if (!isPlainObject(nested)) {
      throw new Error(`run_steps 步骤 ${key} 参数必须是对象`);
    }
    for (const outerKey of Object.keys(rawStep)) {
      if (rawStep[outerKey] === undefined) continue;
      if (outerKey !== key && !RUN_STEPS_OUTER_TARGET_KEY_SET.has(outerKey)) {
        throw new Error(`run_steps 步骤不支持外层动作参数 ${outerKey}，请将其放入 ${key}`);
      }
    }
    checkForbiddenKeys(nested);
    const stepArgs: Record<string, unknown> = { ...nested };
    for (const outerKey of RUN_STEPS_OUTER_TARGET_KEYS) {
      const outerVal = rawStep[outerKey];
      if (outerVal === undefined) continue;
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

  private validateRunSteps(parameters: Record<string, unknown>): RunStepsValidation {
    const steps = parameters.steps;
    if (!Array.isArray(steps) || steps.length < 1 || steps.length > 64) {
      throw new Error("run_steps 的 steps 必须包含 1 到 64 个步骤");
    }
    const batchTop = extractWindowTargetIds(parameters);
    if (batchTop.targetObj && batchTop.targetKind !== "window") {
      if (batchTop.targetKind === "desktop" && (batchTop.pid !== undefined || batchTop.windowId !== undefined)) {
        throw new Error("目标冲突：桌面目标不能同时指定窗口 pid 或 window_id");
      }
      if (batchTop.targetKind !== "desktop") {
        throw new Error("目标格式无效，target.kind 须为 window 或 desktop");
      }
    }
    const batchFallback = {
      pid: batchTop.pid,
      windowId: batchTop.windowId,
    };
    if (batchFallback.pid) this.assertNotSelfProcess(batchFallback.pid);
    const batchWindow: ResolvedTarget | undefined =
      batchFallback.pid && batchFallback.windowId
        ? {
            kind: "window",
            pid: batchFallback.pid,
            windowId: batchFallback.windowId,
            windowKey: `${batchFallback.pid}:${batchFallback.windowId}`,
          }
        : undefined;
    const batchDelivery = parameters.delivery_mode;

    const targets: ResolvedTarget[] = [];
    const stepTargets: Array<ResolvedTarget | undefined> = [];
    const rawCheckTargets: Array<{ pid: number; windowId: number; windowKey: string } | undefined> = [];
    const isCheckStep: boolean[] = [];
    const normalizedSteps: Array<Record<string, unknown>> = [];
    const stepWindowKeys = new Set<string>();
    let uniqueActionWindow: { pid: number; windowId: number; windowKey: string } | undefined;

    for (const rawStep of steps) {
      if (!isPlainObject(rawStep)) throw new Error("run_steps 中的每个步骤必须是对象");
      checkForbiddenKeys(rawStep);
      const { toolName, stepArgs, checkTokenTarget, normalized } = this.normalizeRunStep(rawStep);
      if (toolName && stepArgs) {
        const target = this.resolveTarget(toolName, stepArgs, batchFallback);
        this.assertWritePreconditions(toolName, target, stepArgs.delivery_mode ?? batchDelivery);
        if (stepArgs.foreground_fallback === true) {
          const stepFallbackAllowed =
            target.kind === "window" && !!target.windowKey && this.foregroundAllowed.has(target.windowKey);
          if (!stepFallbackAllowed) stepArgs.foreground_fallback = false;
        }
        targets.push(target);
        stepTargets.push(target);
        rawCheckTargets.push(undefined);
        isCheckStep.push(false);
        if (target.kind === "window" && target.windowKey && target.pid !== undefined && target.windowId !== undefined) {
          stepWindowKeys.add(target.windowKey);
          uniqueActionWindow = { pid: target.pid, windowId: target.windowId, windowKey: target.windowKey };
        }
      } else {
        stepTargets.push(undefined);
        rawCheckTargets.push(checkTokenTarget);
        isCheckStep.push(true);
      }
      normalizedSteps.push(normalized);
    }

    // Batch primary window rule shared with Swift: explicit top-level pid/window_id wins,
    // otherwise fall back to the last write step's window.
    const primaryWindow = batchWindow ?? [...targets].reverse().find((t) => t.kind === "window");
    const defaultCheckWindow: { pid: number; windowId: number; windowKey: string } | undefined =
      batchWindow?.pid && batchWindow.windowId && batchWindow.windowKey
        ? { pid: batchWindow.pid, windowId: batchWindow.windowId, windowKey: batchWindow.windowKey }
        : stepWindowKeys.size === 1
          ? uniqueActionWindow
          : undefined;
    const checkStepTargets: Array<{ pid: number; windowId: number; windowKey: string } | undefined> = [];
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
      this.assertNotSelfProcess(resolved.pid);
      checkStepTargets.push(resolved);
    }

    let hasObserve = false;
    let observeTarget: { pid: number; windowId: number; windowKey: string } | undefined;
    if (parameters.observe !== undefined && parameters.observe !== null) {
      if (!isPlainObject(parameters.observe)) throw new Error("run_steps 的 observe 必须是对象");
      checkForbiddenKeys(parameters.observe);
      const obsTop = extractWindowTargetIds(parameters.observe);
      if (obsTop.targetObj) checkForbiddenDeep(obsTop.targetObj);
      hasObserve = true;

      if (parameters.observe.scope !== undefined && parameters.observe.scope !== "window") {
        throw new Error("run_steps 的 observe 仅支持唯一窗口目标");
      }
      if (obsTop.targetObj !== undefined && obsTop.targetKind !== "window") {
        throw new Error("run_steps 的 observe 仅支持唯一窗口目标");
      }

      const observeHasTarget =
        obsTop.targetObj !== undefined ||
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
        } else {
          const checkKeys = new Set(checkStepTargets.filter((t): t is NonNullable<typeof t> => !!t).map((t) => t.windowKey));
          if (checkKeys.size === 1) {
            observeTarget = checkStepTargets.find((t): t is NonNullable<typeof t> => !!t);
          } else {
            throw new Error("run_steps 的 observe 缺少唯一窗口目标，请显式传入 pid 和 window_id");
          }
        }
      } else {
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
      if (observeTarget) this.assertNotSelfProcess(observeTarget.pid);
    }

    const allowedObservedWindowKeys = new Set<string>(stepWindowKeys);
    if (batchWindow?.windowKey) allowedObservedWindowKeys.add(batchWindow.windowKey);

    const allowForegroundFallback =
      parameters.foreground_fallback === true &&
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

  private consumeTargets(targets: ResolvedTarget[]) {
    for (const target of targets) {
      if (target.kind === "desktop") {
        this.desktopObservedAt = 0;
      } else if (target.windowKey) {
        this.observed.delete(target.windowKey);
        this.listedWindows.delete(target.windowKey);
      }
    }
  }

  async execute(
    operation: string,
    parameters: Record<string, unknown>,
    timeout: number,
    signal?: AbortSignal,
    callId?: string,
  ) {
    if (!computerOperations.includes(operation)) throw new Error("不支持的 computer use 操作");
    checkForbiddenKeys(parameters);
    if (secretRefsIn(parameters).length > 0) {
      throw new Error(operation === "type_text" || operation === "set_value" ? "密钥引用未解析，无法执行输入" : "该电脑操作不支持密钥引用");
    }

    let resolvedTarget: ResolvedTarget | undefined;
    let runStepsInfo: RunStepsValidation | undefined;

    if (operation === "run_steps") {
      runStepsInfo = this.validateRunSteps(parameters);
    } else if (operation === "launch_app") {
      const hasLaunchSpec = ["name", "bundle_id", "aumid", "path", "launch_path"].some(
        (key) => typeof parameters[key] === "string" && (parameters[key] as string).trim().length > 0,
      ) || (Array.isArray(parameters.urls) && parameters.urls.length > 0);
      if (!hasLaunchSpec) throw new Error("launch_app 需要指定 name、bundle_id、aumid、path、launch_path 或 urls");
    } else if (operation === "clipboard_write") {
      const hasClip = ["text", "image_path", "file_path"].some(
        (key) => typeof parameters[key] === "string" && (parameters[key] as string).length > 0,
      );
      if (!hasClip) throw new Error("clipboard_write 需要指定 text、image_path 或 file_path");
    } else if (!NO_TARGET_READS.has(operation)) {
      resolvedTarget = this.resolveTarget(operation, parameters);
      if (resolvedTarget.kind === "window") {
        this.assertNotSelfProcess(resolvedTarget.pid);
      }
      if (!computerReads.includes(operation)) {
        this.assertWritePreconditions(operation, resolvedTarget, parameters.delivery_mode);
      }
    }

    const driver = await this.load();
    if (signal?.aborted) throw new Error("用户已停止电脑操作，未启动输入");

    if (operation === "tools") {
      const listed = JSON.parse(await driver.listToolsJson());
      const tools = Array.isArray(listed) ? listed : listed.tools;
      if (!Array.isArray(tools)) throw new Error("computer use 工具目录格式错误");
      return {
        provider: this.provider,
        tools: tools
          .filter((tool: { name: string }) => computerOperations.includes(tool.name))
          .map((tool: { name: string; description?: string; inputSchema: unknown }) => ({
            name: tool.name,
            ...(tool.description ? { description: tool.description } : {}),
            inputSchema: tool.inputSchema,
          })),
        restrictions:
          "Prefer window scope + background delivery. Start with list_apps/list_windows/launch_app, then targeted get_window_state(pid, window_id, query?) and act via element_token (<snapshot_id>:N) or run_steps(steps, observe:{}). Use since:'latest' on re-reads and verify_state at checkpoints. Desktop scope (scope:'desktop' / target:{kind:'desktop',display_id:'primary'}) requires a fresh get_desktop_state first. Self-window (NexBot) input, external sessions, screenshot_out_file, browser profile attachment, and run_script are disallowed.",
      };
    }

    const native = this.isNativeProvider();
    let bounded: Record<string, unknown> = parameters;
    if (operation === "get_window_state") {
      bounded = clampWindowObserveArgs(parameters);
      if (native && resolvedTarget?.kind === "window" && resolvedTarget.pid !== undefined && resolvedTarget.windowId !== undefined) {
        bounded = { ...bounded, pid: resolvedTarget.pid, window_id: resolvedTarget.windowId };
      }
    } else if (operation === "get_desktop_state") {
      const rawDim = parameters.max_image_dimension;
      const maxDim = rawDim === undefined || Number(rawDim) <= 0 ? 1280 : Math.min(Number(rawDim), 1920);
      bounded = { ...parameters, max_image_dimension: maxDim };
    } else if (operation === "run_steps" && runStepsInfo) {
      // Inject explicit pid/window_id on EVERY step (action, check, and observe) for BOTH native and CUA,
      // because CUA 0.68.0 updates its running window context from an earlier step's explicit target.
      const dispatchSteps = runStepsInfo.normalizedSteps.map((step, index) => {
        const target = runStepsInfo.stepTargets[index];
        if (typeof step.tool === "string" && isPlainObject(step.args)) {
          let nextArgs: Record<string, unknown> = { ...step.args };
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
    } else {
      let next: Record<string, unknown> = parameters;
      if (
        (native || operation === "set_window_frame" || operation === "bring_to_front") &&
        resolvedTarget?.kind === "window" &&
        resolvedTarget.pid !== undefined &&
        resolvedTarget.windowId !== undefined &&
        (parameters.pid === undefined || parameters.window_id === undefined)
      ) {
        next = { ...next, pid: resolvedTarget.pid, window_id: resolvedTarget.windowId };
      }
      next = this.attachDefaultScreenshotId(operation, next, resolvedTarget);
      if (parameters.foreground_fallback === true) {
        const singleFallbackAllowed =
          resolvedTarget?.kind === "window" &&
          !!resolvedTarget.windowKey &&
          this.foregroundAllowed.has(resolvedTarget.windowKey);
        if (!singleFallbackAllowed) {
          next = { ...next, foreground_fallback: false };
        }
      }
      bounded = next;
    }

    const activeTargets = runStepsInfo ? runStepsInfo.targets : resolvedTarget ? [resolvedTarget] : [];
    const isWrite = !computerReads.includes(operation);
    const previewCallId = callId ?? "";
    const dispatchedPreviewGen = this.currentPreviewGeneration;
    const revokeRunStepsPreviewIfUnchanged = () => {
      if (this.currentPreviewGeneration === dispatchedPreviewGen) {
        this.clearPreviewTarget();
      }
    };

    // Never expose an unconfirmed target to preview capture before the driver validates it.
    let result: NativeResult;
    try {
      const callSignal = signal
        ? AbortSignal.any([signal, AbortSignal.timeout(Math.max(1, timeout))])
        : AbortSignal.timeout(Math.max(1, timeout));
      result = await driver.callTool(operation, JSON.stringify(bounded), { signal: callSignal });
    } catch (error) {
      if (operation === "run_steps") {
        revokeRunStepsPreviewIfUnchanged();
      } else if (signal?.aborted || activeTargets.length > 0) {
        this.revokePreviewTargetFor(activeTargets, previewCallId);
      }
      if (!isWrite) throw error;
      this.consumeTargets(activeTargets);
      for (const t of activeTargets) if (t.windowKey) this.foregroundAllowed.delete(t.windowKey);
      return { unknown: true, error: "电脑输入中断，结果未知；请在目标设备核实，不会自动重放", images: [] };
    }

    if (isWrite && result.action?.completion === 2) {
      if (operation === "run_steps") {
        revokeRunStepsPreviewIfUnchanged();
      } else {
        this.revokePreviewTargetFor(activeTargets, previewCallId);
      }
      this.consumeTargets(activeTargets);
      for (const t of activeTargets) if (t.windowKey) this.foregroundAllowed.delete(t.windowKey);
      return { unknown: true, error: "电脑输入结果未知；请核实，不会自动重放", images: [] };
    }

    const structured = result.structuredJson ? JSON.parse(result.structuredJson) : undefined;
    let normalizedRunStepsObs: NormalizedRunStepsObservation | undefined;

    if (operation === "list_windows") {
      this.listedWindows.clear();
      if (!result.isError && Array.isArray(structured?.windows)) {
        for (const win of structured.windows) {
          if (Number.isSafeInteger(win.pid) && Number.isSafeInteger(win.window_id) && win.pid > 0 && win.window_id > 0) {
            this.listedWindows.set(`${win.pid}:${win.window_id}`, Date.now());
          }
        }
        this.rememberListedWindowsMeta(structured.windows);
      }
    } else if (operation === "launch_app" && !result.isError && Array.isArray(structured?.windows)) {
      for (const win of structured.windows) {
        if (Number.isSafeInteger(win.pid) && Number.isSafeInteger(win.window_id) && win.pid > 0 && win.window_id > 0) {
          this.listedWindows.set(`${win.pid}:${win.window_id}`, Date.now());
        }
      }
      this.rememberListedWindowsMeta(structured.windows);
    } else if (operation === "get_window_state" && resolvedTarget?.windowKey) {
      if (!result.isError) {
        this.updateWindowFrameSizeAndClearOnResize(resolvedTarget.windowKey, structured);
        if (hasObservationContent(result, structured)) {
          this.observed.set(resolvedTarget.windowKey, Date.now());
          const snapshotId = extractSnapshotId(structured);
          if (snapshotId && resolvedTarget.pid && resolvedTarget.windowId) {
            this.rememberSnapshot(snapshotId, resolvedTarget.pid, resolvedTarget.windowId);
          }
          const screenshotId = extractScreenshotId(structured);
          if (screenshotId) {
            this.rememberScreenshot(this.windowScreenshots, resolvedTarget.windowKey, screenshotId);
          } else {
            // Degraded / tree-only observation without a new screenshot: clear stale cached TS screenshot IDs.
            this.clearWindowScreenshots(resolvedTarget.windowKey, true);
          }
        } else {
          this.observed.delete(resolvedTarget.windowKey);
          this.clearWindowScreenshots(resolvedTarget.windowKey, true);
        }
        if (resolvedTarget.pid && resolvedTarget.windowId) {
          this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
        }
      } else {
        this.observed.delete(resolvedTarget.windowKey);
        this.clearWindowScreenshots(resolvedTarget.windowKey, true);
      }
    } else if (operation === "zoom" && resolvedTarget?.windowKey) {
      if (!result.isError) {
        const screenshotId = extractScreenshotId(structured);
        if (screenshotId) {
          this.rememberScreenshot(this.zoomScreenshots, resolvedTarget.windowKey, screenshotId);
        } else {
          this.zoomScreenshots.delete(resolvedTarget.windowKey);
        }
        if (resolvedTarget.pid && resolvedTarget.windowId) {
          this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
        }
      } else {
        this.zoomScreenshots.delete(resolvedTarget.windowKey);
      }
    } else if (operation === "get_desktop_state") {
      this.desktopObservedAt = result.isError ? 0 : Date.now();
      if (!result.isError) this.rememberListedWindowsMeta(structured?.windows);
    } else if (operation === "run_steps" && runStepsInfo) {
      this.consumeTargets(runStepsInfo.targets);
      normalizedRunStepsObs = normalizeRunStepsObservation(this.activeProvider, result, structured, runStepsInfo);
      if (normalizedRunStepsObs && ![process.pid, process.ppid].includes(normalizedRunStepsObs.pid)) {
        const obsKey = `${normalizedRunStepsObs.pid}:${normalizedRunStepsObs.windowId}`;
        this.updateWindowFrameSizeAndClearOnResize(obsKey, structured);
        this.observed.set(obsKey, Date.now());
        if (normalizedRunStepsObs.snapshotId) {
          this.rememberSnapshot(normalizedRunStepsObs.snapshotId, normalizedRunStepsObs.pid, normalizedRunStepsObs.windowId);
        }
        if (normalizedRunStepsObs.screenshotId && this.isNativeProvider()) {
          this.rememberScreenshot(this.windowScreenshots, obsKey, normalizedRunStepsObs.screenshotId);
        } else {
          this.clearWindowScreenshots(obsKey, true);
        }
        this.rememberWindowMeta(normalizedRunStepsObs.pid, normalizedRunStepsObs.windowId, normalizedRunStepsObs.meta);
      } else if (runStepsInfo.hasObserve && runStepsInfo.observeTarget) {
        this.clearWindowScreenshots(runStepsInfo.observeTarget.windowKey, true);
      }
      const touchedWindowKeys = new Set<string>();
      for (const target of runStepsInfo.targets) {
        if (target.kind === "window" && target.windowKey) touchedWindowKeys.add(target.windowKey);
      }
      if (runStepsInfo.primaryWindow?.windowKey) touchedWindowKeys.add(runStepsInfo.primaryWindow.windowKey);
      for (const key of touchedWindowKeys) this.foregroundAllowed.delete(key);
      const fgKey = resolveRunStepsBackgroundUnavailableWindowKey(this.activeProvider, result, structured, runStepsInfo);
      if (fgKey) this.foregroundAllowed.add(fgKey);
    } else if (isWrite && (DUAL_SCOPE_WRITES.has(operation) || WINDOW_ONLY_OPERATIONS.has(operation)) && resolvedTarget) {
      this.consumeTargets([resolvedTarget]);
      if (resolvedTarget.windowKey) {
        if (hasBackgroundUnavailable(result, structured)) this.foregroundAllowed.add(resolvedTarget.windowKey);
        else this.foregroundAllowed.delete(resolvedTarget.windowKey);
      }
    } else if (!result.isError && resolvedTarget?.pid && resolvedTarget.windowId) {
      this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
    }

    const effectiveError = result.isError || (operation === "run_steps" && isRunStepsFailure(this.activeProvider, result, structured));
    const resultErrorCode = result.errorCode ?? structuredErrorCode(structured);
    if (effectiveError || signal?.aborted) {
      if (operation === "run_steps") {
        // Any failed/aborted dispatched run_steps revokes the prior preview target unless a newer call
        // already advanced previewGeneration concurrently.
        revokeRunStepsPreviewIfUnchanged();
      } else if (
        signal?.aborted ||
        operation === "get_window_state" ||
        operation === "get_desktop_state" ||
        (resultErrorCode !== undefined && TARGET_REVOKING_ERROR_CODES.has(resultErrorCode))
      ) {
        const toRevoke: ResolvedTarget[] = operation === "get_desktop_state" ? [{ kind: "desktop" }] : activeTargets;
        this.revokePreviewTargetFor(toRevoke, previewCallId);
      }
    } else if (operation === "get_desktop_state") {
      this.setPreviewDesktop(previewCallId);
    } else if (operation === "run_steps" && runStepsInfo) {
      // Never promote batch default `pid`/`window_id` to preview without an actual verified observation
      // or a confirmed action targeting that window. If trailing `observe` failed or only checks ran, revoke.
      if (runStepsInfo.hasObserve) {
        if (normalizedRunStepsObs && ![process.pid, process.ppid].includes(normalizedRunStepsObs.pid)) {
          const matchesBatch =
            runStepsInfo.batchWindow?.pid === normalizedRunStepsObs.pid &&
            runStepsInfo.batchWindow?.windowId === normalizedRunStepsObs.windowId;
          this.setPreviewWindow(
            previewCallId,
            normalizedRunStepsObs.pid,
            normalizedRunStepsObs.windowId,
            matchesBatch ? parameters : undefined,
          );
        } else {
          revokeRunStepsPreviewIfUnchanged();
        }
      } else {
        const lastTarget = runStepsInfo.targets.at(-1);
        if (lastTarget?.kind === "desktop") {
          this.setPreviewDesktop(previewCallId);
        } else if (lastTarget?.kind === "window" && lastTarget.pid && lastTarget.windowId) {
          const matchesBatch =
            runStepsInfo.batchWindow?.pid === lastTarget.pid &&
            runStepsInfo.batchWindow?.windowId === lastTarget.windowId;
          this.setPreviewWindow(previewCallId, lastTarget.pid, lastTarget.windowId, matchesBatch ? parameters : undefined);
        } else {
          revokeRunStepsPreviewIfUnchanged();
        }
      }
    } else if (resolvedTarget) {
      if (resolvedTarget.kind === "desktop") {
        this.setPreviewDesktop(previewCallId);
      } else if (resolvedTarget.pid && resolvedTarget.windowId) {
        const hasReportedPid = isPlainObject(structured) && structured.pid != null;
        const hasReportedWid = isPlainObject(structured) && structured.window_id != null;
        const pidMatches = !hasReportedPid || positiveInt(structured.pid) === resolvedTarget.pid;
        const widMatches = !hasReportedWid || positiveInt(structured.window_id) === resolvedTarget.windowId;
        if (pidMatches && widMatches) {
          this.setPreviewWindow(previewCallId, resolvedTarget.pid, resolvedTarget.windowId, parameters);
        } else {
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
    if (JSON.stringify(payload).length > 7_000_000) throw new Error("屏幕结果过大，请选定一个窗口或调小分辨率后重新观察");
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
    const toClose = new Set<Driver>(this.closingDrivers);
    this.closingDrivers.clear();
    if (active) toClose.add(active);
    if (loaded) toClose.add(loaded);
    for (const driver of toClose) {
      await driver.shutdown().catch(() => {});
      driver.uniffiDestroy?.();
    }
    await winPreview?.shutdown().catch(() => {});
  }
}
