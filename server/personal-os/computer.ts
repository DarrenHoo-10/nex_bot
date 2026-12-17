import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { PREVIEW_JPEG_QUALITY, PREVIEW_MAX_DIMENSION } from "../../shared/computer-preview.ts";
import { secretRefsIn } from "../../shared/secrets.ts";
import { NexComputerDriver, type NexComputerTarget } from "./computer-native.ts";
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
const XY_PIXEL_TOOLS = new Set([
  "click",
  "double_click",
  "right_click",
  "move_cursor",
  "scroll",
]);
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
interface ComputerOptions {
  platform?: NodeJS.Platform;
  executorRoot?: string;
  home?: string;
  applications?: string;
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
  checkStepTokenTargets: Array<{ pid: number; windowId: number; windowKey: string } | undefined>;
  normalizedSteps: Array<Record<string, unknown>>;
  batchWindow?: ResolvedTarget;
  primaryWindow?: ResolvedTarget;
  allowedObservedWindowKeys: Set<string>;
  hasObserve: boolean;
  observeAllowsSingleWindowFallback: boolean;
  observeResolvedKey?: string;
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
  return nonEmptyString(structured.error_code);
}

function hasBackgroundUnavailable(result: NativeResult, structured?: unknown): boolean {
  if (!result.isError) return false;
  if (result.errorCode !== undefined) return result.errorCode === "background_unavailable";
  return structuredErrorCode(structured) === "background_unavailable";
}

function resolveRunStepsBackgroundUnavailableWindowKey(
  result: NativeResult,
  structured: unknown,
  runStepsInfo: RunStepsValidation,
): string | undefined {
  if (!hasBackgroundUnavailable(result, structured) || !isPlainObject(structured)) return undefined;
  const failedAt =
    typeof structured.failed_at === "number" && Number.isSafeInteger(structured.failed_at)
      ? structured.failed_at
      : undefined;
  if (failedAt === undefined || failedAt < 0 || failedAt >= runStepsInfo.stepTargets.length) return undefined;
  const failedTarget = runStepsInfo.stepTargets[failedAt];
  if (!failedTarget || failedTarget.kind !== "window" || !failedTarget.windowKey) return undefined;
  if (!Array.isArray(structured.steps)) return undefined;
  const failedRow = structured.steps.find(
    (row): row is Record<string, unknown> => isPlainObject(row) && row.index === failedAt,
  );
  if (!failedRow || failedRow.ok !== false || failedRow.error_code !== "background_unavailable") return undefined;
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

function observationMatchesWindow(obs: Record<string, unknown>, expectedPid: number, expectedWindowId: number): boolean {
  if (
    obs.isError === true ||
    (obs.error !== undefined && obs.error !== null) ||
    (obs.error_code !== undefined && obs.error_code !== null)
  ) {
    return false;
  }
  if (obs.pid !== undefined && obs.pid !== null && positiveInt(obs.pid) !== expectedPid) {
    return false;
  }
  if (obs.window_id !== undefined && obs.window_id !== null && positiveInt(obs.window_id) !== expectedWindowId) {
    return false;
  }
  return true;
}

function usesPixelCoordinates(tool: string, args: Record<string, unknown>): boolean {
  if (tool === "drag") {
    return args.from_x !== undefined || args.from_y !== undefined || args.to_x !== undefined || args.to_y !== undefined;
  }
  if (XY_PIXEL_TOOLS.has(tool)) {
    if (tool !== "scroll" && args.element_token !== undefined && args.element_token !== null) return false;
    return args.x !== undefined || args.y !== undefined;
  }
  if (tool === "zoom") {
    return (
      args.x1 !== undefined || args.y1 !== undefined || args.x2 !== undefined || args.y2 !== undefined ||
      args.x !== undefined || args.y !== undefined || args.width !== undefined || args.height !== undefined
    );
  }
  return false;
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
  private readonly windowScreenshots = new Map<string, string>();
  private readonly zoomScreenshots = new Map<string, string>();
  private readonly foregroundAllowed = new Set<string>();
  private desktopObservedAt = 0;
  private currentPreviewTarget?: PreviewTarget;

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
      const home = this.options.home ?? os.homedir();
      const socketPath = path.join(home, "Library/Caches/nex-computer/nex-computer.sock");
      const appPath = [
        process.env.NEX_COMPUTER_APP,
        path.join(home, "Applications/NexComputer.app"),
        path.join(this.options.applications ?? "/Applications", "NexComputer.app"),
      ].find((app) => app && existsSync(app));
      if (appPath || existsSync(socketPath)) return { provider: "nex-computer:standalone", socketPath, appPath };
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

  supportsPreview(): boolean {
    if (this.activeDriver) {
      return this.activeDriver.supportsPreview ?? typeof this.activeDriver.captureFrame === "function";
    }
    const provider = this.provider;
    return provider === "nex-computer:embedded" || provider === "nex-computer:standalone";
  }

  get previewTarget(): PreviewTarget | undefined {
    return this.currentPreviewTarget;
  }

  async capturePreviewFrame(previousHash?: string, signal?: AbortSignal): Promise<CapturedFrame> {
    const target = this.currentPreviewTarget;
    if (!target) {
      throw Object.assign(new Error("No preview window target"), { code: "no_window" });
    }
    if ("desktop" in target) {
      throw Object.assign(new Error("Preview target is desktop scope"), { code: "desktop_scope" });
    }
    const driver = await this.load();
    if (!driver.captureFrame) {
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
    const driver = new NexComputerDriver(target);
    this.pendingDriver = driver;
    try {
      await driver.connect();
      if (this.closed) {
        await driver.shutdown();
        throw new Error("ComputerExecutor 已关闭");
      }
      this.activeProvider = target.provider;
      this.activeDriver = driver;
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

  private attachDefaultScreenshotId(
    tool: string,
    args: Record<string, unknown>,
    target: ResolvedTarget | undefined,
  ): Record<string, unknown> {
    if (!this.isNativeProvider()) return args;
    if (!target || target.kind !== "window" || !target.windowKey) return args;
    if (args.screenshot_id !== undefined) return args;
    if (!usesPixelCoordinates(tool, args)) return args;
    const useZoom = tool !== "zoom" && args.from_zoom === true;
    const remembered = useZoom
      ? this.zoomScreenshots.get(target.windowKey)
      : this.windowScreenshots.get(target.windowKey);
    if (!remembered) return args;
    return { ...args, screenshot_id: remembered };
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
    const paramMeta = parameters
      ? {
          ...extractWindowMeta(parameters),
          ...extractWindowMeta(parameters.target),
        }
      : {};
    const cached = this.windowMeta.get(`${pid}:${windowId}`);
    const app = cached?.app ?? paramMeta.app;
    const title = cached?.title ?? paramMeta.title;
    this.currentPreviewTarget = {
      callId,
      pid,
      windowId,
      ...(app ? { app } : {}),
      ...(title ? { title } : {}),
    };
  }

  private setPreviewDesktop(callId: string) {
    this.currentPreviewTarget = { callId, desktop: true };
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
      const resolvedCheckPid = explicitPid ?? checkTokenTarget?.pid;
      const resolvedCheckWid = explicitWindowId ?? checkTokenTarget?.windowId;
      for (const pred of predicates) {
        if (pred.element_token === undefined || pred.element_token === null) continue;
        const predTarget = this.resolveTargetFromToken(pred.element_token);
        if (predTarget) {
          if (resolvedCheckPid !== undefined && predTarget.pid !== resolvedCheckPid) {
            throw new Error("目标冲突：检查条件中的 element_token 与外层 pid 不一致");
          }
          if (resolvedCheckWid !== undefined && predTarget.windowId !== resolvedCheckWid) {
            throw new Error("目标冲突：检查条件中的 element_token 与外层 window_id 不一致");
          }
        }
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
    const checkStepTokenTargets: Array<{ pid: number; windowId: number; windowKey: string } | undefined> = [];
    const normalizedSteps: Array<Record<string, unknown>> = [];
    const stepWindowKeys = new Set<string>();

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
        checkStepTokenTargets.push(undefined);
        if (target.kind === "window" && target.windowKey) stepWindowKeys.add(target.windowKey);
      } else {
        stepTargets.push(undefined);
        checkStepTokenTargets.push(checkTokenTarget);
      }
      normalizedSteps.push(normalized);
    }

    let hasObserve = false;
    let observeAllowsSingleWindowFallback = false;
    let observeResolvedKey: string | undefined;
    if (parameters.observe !== undefined && parameters.observe !== null) {
      if (!isPlainObject(parameters.observe)) throw new Error("run_steps 的 observe 必须是对象");
      checkForbiddenKeys(parameters.observe);
      const obsTop = extractWindowTargetIds(parameters.observe);
      if (obsTop.targetObj) checkForbiddenDeep(obsTop.targetObj);
      hasObserve = true;

      const observeHasTarget =
        obsTop.targetObj !== undefined ||
        obsTop.pid !== undefined ||
        obsTop.windowId !== undefined ||
        parameters.observe.scope !== undefined ||
        parameters.observe.element_token !== undefined;
      if (!observeHasTarget) {
        observeAllowsSingleWindowFallback = true;
      } else {
        const scopeOk = parameters.observe.scope === undefined || parameters.observe.scope === "window";
        const kindOk = obsTop.targetObj === undefined || obsTop.targetKind === "window";
        if (scopeOk && kindOk) {
          let obsPid = obsTop.pid;
          let obsWid = obsTop.windowId;
          let tokenOk = true;
          if (parameters.observe.element_token !== undefined && parameters.observe.element_token !== null) {
            const fromToken = this.resolveTargetFromToken(parameters.observe.element_token);
            if (
              !fromToken ||
              (obsPid !== undefined && obsPid !== fromToken.pid) ||
              (obsWid !== undefined && obsWid !== fromToken.windowId)
            ) {
              tokenOk = false;
            } else {
              obsPid = obsPid ?? fromToken.pid;
              obsWid = obsWid ?? fromToken.windowId;
            }
          }
          if (tokenOk && obsPid !== undefined && obsWid !== undefined) {
            observeResolvedKey = `${obsPid}:${obsWid}`;
          }
        }
      }
    }

    // Batch primary window rule shared with Swift: explicit top-level pid/window_id wins,
    // otherwise fall back to the last write step's window.
    const primaryWindow = batchWindow ?? [...targets].reverse().find((t) => t.kind === "window");
    const allowedObservedWindowKeys = new Set<string>(stepWindowKeys);
    if (batchWindow?.windowKey) allowedObservedWindowKeys.add(batchWindow.windowKey);

    const allowForegroundFallback =
      parameters.foreground_fallback === true &&
      stepWindowKeys.size > 0 &&
      Array.from(stepWindowKeys).every((key) => this.foregroundAllowed.has(key));

    return {
      targets,
      stepTargets,
      checkStepTokenTargets,
      normalizedSteps,
      batchWindow,
      primaryWindow,
      allowedObservedWindowKeys,
      hasObserve,
      observeAllowsSingleWindowFallback,
      observeResolvedKey,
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
      const dispatchSteps = native
        ? runStepsInfo.normalizedSteps.map((step, index) => {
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
            const checkTokenTarget = runStepsInfo.checkStepTokenTargets[index];
            if (checkTokenTarget) {
              return { ...step, pid: checkTokenTarget.pid, window_id: checkTokenTarget.windowId };
            }
            return step;
          })
        : runStepsInfo.normalizedSteps;
      bounded = {
        ...parameters,
        steps: dispatchSteps,
        ...(runStepsInfo.batchWindow && parameters.pid === undefined ? { pid: runStepsInfo.batchWindow.pid } : {}),
        ...(runStepsInfo.batchWindow && parameters.window_id === undefined ? { window_id: runStepsInfo.batchWindow.windowId } : {}),
        ...(parameters.foreground_fallback === true && !runStepsInfo.allowForegroundFallback
          ? { foreground_fallback: false }
          : {}),
        ...(runStepsInfo.hasObserve && isPlainObject(parameters.observe)
          ? { observe: clampWindowObserveArgs(parameters.observe) }
          : {}),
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
    if (operation === "get_desktop_state") {
      this.setPreviewDesktop(previewCallId);
    } else if (operation === "run_steps" && runStepsInfo) {
      const lastTarget = runStepsInfo.targets.at(-1);
      if (lastTarget?.kind === "desktop") {
        this.setPreviewDesktop(previewCallId);
      } else if (runStepsInfo.primaryWindow?.pid && runStepsInfo.primaryWindow.windowId) {
        this.setPreviewWindow(previewCallId, runStepsInfo.primaryWindow.pid, runStepsInfo.primaryWindow.windowId, parameters);
      }
    } else if (resolvedTarget) {
      if (resolvedTarget.kind === "desktop") {
        this.setPreviewDesktop(previewCallId);
      } else if (resolvedTarget.pid && resolvedTarget.windowId) {
        this.setPreviewWindow(previewCallId, resolvedTarget.pid, resolvedTarget.windowId, parameters);
      }
    }

    let result: NativeResult;
    try {
      const callSignal = signal
        ? AbortSignal.any([signal, AbortSignal.timeout(Math.max(1, timeout))])
        : AbortSignal.timeout(Math.max(1, timeout));
      result = await driver.callTool(operation, JSON.stringify(bounded), { signal: callSignal });
    } catch (error) {
      if (!isWrite) throw error;
      this.consumeTargets(activeTargets);
      for (const t of activeTargets) if (t.windowKey) this.foregroundAllowed.delete(t.windowKey);
      return { unknown: true, error: "电脑输入中断，结果未知；请在目标设备核实，不会自动重放", images: [] };
    }

    if (isWrite && result.action?.completion === 2) {
      this.consumeTargets(activeTargets);
      for (const t of activeTargets) if (t.windowKey) this.foregroundAllowed.delete(t.windowKey);
      return { unknown: true, error: "电脑输入结果未知；请核实，不会自动重放", images: [] };
    }

    const structured = result.structuredJson ? JSON.parse(result.structuredJson) : undefined;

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
        if (hasObservationContent(result, structured)) {
          this.observed.set(resolvedTarget.windowKey, Date.now());
          const snapshotId = extractSnapshotId(structured);
          if (snapshotId && resolvedTarget.pid && resolvedTarget.windowId) {
            this.rememberSnapshot(snapshotId, resolvedTarget.pid, resolvedTarget.windowId);
          }
          const screenshotId = extractScreenshotId(structured);
          if (screenshotId) {
            this.rememberScreenshot(this.windowScreenshots, resolvedTarget.windowKey, screenshotId);
          }
        } else {
          this.observed.delete(resolvedTarget.windowKey);
        }
        if (resolvedTarget.pid && resolvedTarget.windowId) {
          this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
        }
      } else {
        this.observed.delete(resolvedTarget.windowKey);
        this.windowScreenshots.delete(resolvedTarget.windowKey);
        this.zoomScreenshots.delete(resolvedTarget.windowKey);
      }
    } else if (operation === "zoom" && resolvedTarget?.windowKey) {
      if (!result.isError) {
        const screenshotId = extractScreenshotId(structured);
        if (screenshotId) {
          this.rememberScreenshot(this.zoomScreenshots, resolvedTarget.windowKey, screenshotId);
        }
        if (resolvedTarget.pid && resolvedTarget.windowId) {
          this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
        }
      }
    } else if (operation === "get_desktop_state") {
      this.desktopObservedAt = result.isError ? 0 : Date.now();
      if (!result.isError) this.rememberListedWindowsMeta(structured?.windows);
    } else if (operation === "run_steps" && runStepsInfo) {
      this.consumeTargets(runStepsInfo.targets);
      // NexComputer reports the window it actually observed. cua-driver does not, so only an unambiguous
      // single-window batch with a matching, non-empty observation may refresh there.
      let observedWindow: Record<string, unknown> | undefined;
      if (
        !result.isError &&
        runStepsInfo.hasObserve &&
        isPlainObject(structured) &&
        structured.observation_error === undefined &&
        hasObservationContent(result, structured)
      ) {
        if (isPlainObject(structured.observed)) {
          observedWindow = structured.observed;
        } else {
          const primary = runStepsInfo.primaryWindow;
          const observeTargetMatchesPrimary =
            runStepsInfo.observeAllowsSingleWindowFallback ||
            (runStepsInfo.observeResolvedKey !== undefined && runStepsInfo.observeResolvedKey === primary?.windowKey);
          if (
            this.activeProvider === "cua" &&
            isPlainObject(structured.observation) &&
            runStepsInfo.allowedObservedWindowKeys.size === 1 &&
            primary?.kind === "window" &&
            primary.pid !== undefined &&
            primary.windowId !== undefined &&
            observeTargetMatchesPrimary &&
            observationMatchesWindow(structured.observation, primary.pid, primary.windowId)
          ) {
            observedWindow = { pid: primary.pid, window_id: primary.windowId };
          }
        }
      }
      if (isPlainObject(structured) && observedWindow) {
        const obsPid = positiveInt(observedWindow.pid);
        const obsWindowId = positiveInt(observedWindow.window_id);
        const obsKey = obsPid && obsWindowId ? `${obsPid}:${obsWindowId}` : undefined;
        if (
          obsPid &&
          obsWindowId &&
          obsKey &&
          ![process.pid, process.ppid].includes(obsPid) &&
          runStepsInfo.allowedObservedWindowKeys.has(obsKey)
        ) {
          this.observed.set(obsKey, Date.now());
          const snapshotId = extractSnapshotId(structured);
          if (snapshotId) this.rememberSnapshot(snapshotId, obsPid, obsWindowId);
          const obs = isPlainObject(structured.observation) ? structured.observation : structured;
          const screenshotId = extractScreenshotId(obs);
          if (screenshotId) this.rememberScreenshot(this.windowScreenshots, obsKey, screenshotId);
          this.rememberWindowMeta(obsPid, obsWindowId, extractWindowMeta(obs));
        }
      }
      const touchedWindowKeys = new Set<string>();
      for (const target of runStepsInfo.targets) {
        if (target.kind === "window" && target.windowKey) touchedWindowKeys.add(target.windowKey);
      }
      if (runStepsInfo.primaryWindow?.windowKey) touchedWindowKeys.add(runStepsInfo.primaryWindow.windowKey);
      for (const key of touchedWindowKeys) this.foregroundAllowed.delete(key);
      const fgKey = resolveRunStepsBackgroundUnavailableWindowKey(result, structured, runStepsInfo);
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

    // Preserve native screenshot IDs/coordinates and image bytes. Never paste
    // base64 into model text. Bound the DCP response before journalling it.
    const images = (result.images ?? []).slice(0, 2).map((image) => ({
      type: "image",
      data: image.dataBase64,
      mimeType: image.mimeType,
    }));
    const payload = { text: result.text, structured, images, isError: result.isError, errorCode: result.errorCode };
    if (JSON.stringify(payload).length > 7_000_000) throw new Error("屏幕结果过大，请选定一个窗口或调小分辨率后重新观察");
    return payload;
  }

  /** Synchronously marks closed and aborts any pending driver connection so shutdown never falls back to cua. */
  beginClose() {
    this.closed = true;
    const pending = this.pendingDriver;
    this.pendingDriver = undefined;
    if (pending) {
      this.closingDrivers.add(pending);
      pending.beginShutdown();
    }
  }

  async close() {
    this.beginClose();
    const active = this.activeDriver;
    this.activeDriver = undefined;
    const loading = this.loading;
    this.loading = undefined;
    const loaded = loading ? await loading.catch(() => undefined) : undefined;
    const toClose = new Set<Driver>(this.closingDrivers);
    this.closingDrivers.clear();
    if (active) toClose.add(active);
    if (loaded) toClose.add(loaded);
    for (const driver of toClose) {
      await driver.shutdown().catch(() => {});
      driver.uniffiDestroy?.();
    }
  }
}
