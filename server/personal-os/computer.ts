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

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

function positiveInt(value: unknown): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : undefined;
}

function checkForbiddenKeys(obj: Record<string, unknown>) {
  if (FORBIDDEN_KEYS.some((key) => key in obj)) {
    throw new Error("不允许指定外部 computer use 会话、连接或文件输出");
  }
}

function hasBackgroundUnavailable(result: NativeResult): boolean {
  return result.isError && (
    result.errorCode === "background_unavailable" ||
    result.text.includes("background_unavailable") ||
    result.rawJson.includes("background_unavailable")
  );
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
  if (typeof structured.snapshot_id === "string" && structured.snapshot_id) return structured.snapshot_id;
  if (isPlainObject(structured.observation) && typeof structured.observation.snapshot_id === "string" && structured.observation.snapshot_id) {
    return structured.observation.snapshot_id;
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
  private loading?: Promise<Driver>;
  private readonly observed = new Map<string, number>();
  private readonly listedWindows = new Map<string, number>();
  private readonly snapshots = new Map<string, { pid: number; windowId: number; windowKey: string }>();
  private readonly windowMeta = new Map<string, { app?: string; title?: string }>();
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
    return this.loading ??= this.loadDriver().catch((error) => {
      this.loading = undefined;
      throw error;
    });
  }

  private async loadDriver(): Promise<Driver> {
    const target = this.select();
    if (target.provider === "none") throw new Error("本机未安装支持的 computer use 运行时");
    if (target.provider === "cua") return this.loadCua(target.lib);
    const allowFallback = process.env.NEXBOT_COMPUTER_PROVIDER !== "native";
    const driver = new NexComputerDriver(target);
    try {
      await driver.connect();
      this.activeProvider = target.provider;
      this.activeDriver = driver;
      return driver;
    } catch (error) {
      await driver.shutdown();
      const lib = allowFallback && this.cuaLibrary();
      if (!lib) throw error;
      console.warn(`${error instanceof Error ? error.message : "NexComputer connection failed"}, falling back to cua`);
      return this.loadCua(lib);
    }
  }

  private async loadCua(lib: string): Promise<Driver> {
    process.env.OPENMAUSBOT_CUA_SDK_LIBRARY = path.join(this.resources, "native", lib);
    process.env.CUA_DRIVER_RS_TELEMETRY_ENABLED = "0";
    if (this.platform === "darwin") {
      // Stay inside NexBot.app's process responsibility chain so macOS TCC grants inherit cleanly.
      process.env.CUA_DRIVER_EMBEDDED = "1";
      if (!process.env.CUA_DRIVER_HOST_BUNDLE_ID) process.env.CUA_DRIVER_HOST_BUNDLE_ID = "cn.nexorai.nexbot.mac";
    }
    const sdk = await import(pathToFileURL(path.join(this.resources, "sdk.mjs")).href);
    const driver = sdk.CuaDriver.create({ embedded: true }) as Driver;
    this.activeProvider = "cua";
    this.activeDriver = driver;
    return driver;
  }

  private rememberSnapshot(snapshotId: string, pid: number, windowId: number) {
    const windowKey = `${pid}:${windowId}`;
    this.snapshots.delete(snapshotId);
    this.snapshots.set(snapshotId, { pid, windowId, windowKey });
    if (this.snapshots.size > MAX_TRACKED_SNAPSHOTS) {
      const oldest = this.snapshots.keys().next().value;
      if (oldest) this.snapshots.delete(oldest);
    }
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
    return this.snapshots.get(match[1]);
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
    const targetObj = isPlainObject(params.target) ? params.target : undefined;
    const targetKind = typeof targetObj?.kind === "string" ? targetObj.kind : undefined;
    const isDesktop = params.scope === "desktop" || targetKind === "desktop";

    if (WINDOW_ONLY_OPERATIONS.has(operation)) {
      if (isDesktop || (targetObj && targetKind !== "window")) {
        throw new Error("请选定一个窗口，不能使用全局桌面输入");
      }
    } else if (isDesktop) {
      if (targetObj && targetKind !== "desktop") {
        throw new Error("桌面目标格式无效，target.kind 须为 desktop");
      }
      return { kind: "desktop" };
    } else if (targetObj && targetKind !== "window") {
      throw new Error("目标格式无效，target.kind 须为 window 或 desktop");
    }

    const fromToken = this.resolveTargetFromToken(params.element_token);
    let pid = positiveInt(targetObj?.pid) ?? positiveInt(params.pid) ?? fromToken?.pid ?? fallback?.pid;
    const windowId = positiveInt(targetObj?.window_id) ?? positiveInt(params.window_id) ?? fromToken?.windowId ?? fallback?.windowId;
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

  private validateRunSteps(parameters: Record<string, unknown>): { targets: ResolvedTarget[]; primaryWindow?: ResolvedTarget; hasObserve: boolean } {
    const steps = parameters.steps;
    if (!Array.isArray(steps) || steps.length < 1 || steps.length > 64) {
      throw new Error("run_steps 的 steps 必须包含 1 到 64 个步骤");
    }
    const batchFallback = {
      pid: positiveInt(parameters.pid),
      windowId: positiveInt(parameters.window_id),
    };
    if (batchFallback.pid) this.assertNotSelfProcess(batchFallback.pid);
    const batchDelivery = parameters.delivery_mode;

    const targets: ResolvedTarget[] = [];
    for (const rawStep of steps) {
      if (!isPlainObject(rawStep)) throw new Error("run_steps 中的每个步骤必须是对象");
      checkForbiddenKeys(rawStep);
      const stepArgs = isPlainObject(rawStep.args) ? rawStep.args : undefined;
      if (stepArgs) checkForbiddenKeys(stepArgs);

      let toolName = typeof rawStep.tool === "string" ? rawStep.tool : undefined;
      let merged: Record<string, unknown> = stepArgs ? { ...rawStep, ...stepArgs } : rawStep;
      if (!toolName) {
        const matched = Object.keys(rawStep).find((k) => RUN_STEPS_ALLOWED_TOOLS.has(k));
        if (matched) {
          toolName = matched;
          const nested = rawStep[matched];
          if (isPlainObject(nested)) {
            checkForbiddenKeys(nested);
            merged = { ...rawStep, ...nested };
          }
        }
      }
      if (toolName) {
        if (!RUN_STEPS_ALLOWED_TOOLS.has(toolName)) {
          throw new Error(`run_steps 不支持子操作：${toolName}`);
        }
        const target = this.resolveTarget(toolName, merged, batchFallback);
        this.assertWritePreconditions(toolName, target, merged.delivery_mode ?? batchDelivery);
        targets.push(target);
      } else if (!rawStep.wait_for && !rawStep.expect) {
        throw new Error("run_steps 步骤必须指定 tool、wait_for 或 expect");
      }
    }

    let hasObserve = false;
    if (parameters.observe !== undefined && parameters.observe !== null) {
      if (!isPlainObject(parameters.observe)) throw new Error("run_steps 的 observe 必须是对象");
      checkForbiddenKeys(parameters.observe);
      hasObserve = true;
    }
    const primaryWindow = [...targets].reverse().find((t) => t.kind === "window") ??
      (batchFallback.pid && batchFallback.windowId
        ? { kind: "window" as const, pid: batchFallback.pid, windowId: batchFallback.windowId, windowKey: `${batchFallback.pid}:${batchFallback.windowId}` }
        : undefined);
    return { targets, primaryWindow, hasObserve };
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
    let runStepsInfo: { targets: ResolvedTarget[]; primaryWindow?: ResolvedTarget; hasObserve: boolean } | undefined;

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

    let bounded: Record<string, unknown> = parameters;
    if (operation === "get_window_state") {
      bounded = clampWindowObserveArgs(parameters);
    } else if (operation === "get_desktop_state") {
      const rawDim = parameters.max_image_dimension;
      const maxDim = rawDim === undefined || Number(rawDim) <= 0 ? 1280 : Math.min(Number(rawDim), 1920);
      bounded = { ...parameters, max_image_dimension: maxDim };
    } else if (operation === "run_steps" && runStepsInfo?.hasObserve && isPlainObject(parameters.observe)) {
      bounded = { ...parameters, observe: clampWindowObserveArgs(parameters.observe) };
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
        this.observed.set(resolvedTarget.windowKey, Date.now());
        const snapshotId = extractSnapshotId(structured);
        if (snapshotId && resolvedTarget.pid && resolvedTarget.windowId) {
          this.rememberSnapshot(snapshotId, resolvedTarget.pid, resolvedTarget.windowId);
        }
        if (resolvedTarget.pid && resolvedTarget.windowId) {
          this.rememberWindowMeta(resolvedTarget.pid, resolvedTarget.windowId, extractWindowMeta(structured));
        }
      } else {
        this.observed.delete(resolvedTarget.windowKey);
      }
    } else if (operation === "get_desktop_state") {
      this.desktopObservedAt = result.isError ? 0 : Date.now();
      if (!result.isError) this.rememberListedWindowsMeta(structured?.windows);
    } else if (operation === "run_steps" && runStepsInfo) {
      this.consumeTargets(runStepsInfo.targets);
      const primary = runStepsInfo.primaryWindow;
      if (!result.isError && runStepsInfo.hasObserve && primary?.windowKey && primary.pid && primary.windowId) {
        this.observed.set(primary.windowKey, Date.now());
        const snapshotId = extractSnapshotId(structured);
        if (snapshotId) this.rememberSnapshot(snapshotId, primary.pid, primary.windowId);
        const obs = isPlainObject(structured?.observation) ? structured.observation : structured;
        this.rememberWindowMeta(primary.pid, primary.windowId, extractWindowMeta(obs));
      }
      if (primary?.windowKey) {
        if (hasBackgroundUnavailable(result)) this.foregroundAllowed.add(primary.windowKey);
        else this.foregroundAllowed.delete(primary.windowKey);
      }
    } else if (isWrite && (DUAL_SCOPE_WRITES.has(operation) || WINDOW_ONLY_OPERATIONS.has(operation)) && resolvedTarget) {
      this.consumeTargets([resolvedTarget]);
      if (resolvedTarget.windowKey) {
        if (hasBackgroundUnavailable(result)) this.foregroundAllowed.add(resolvedTarget.windowKey);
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

  async close() {
    this.activeDriver = undefined;
    if (this.loading) {
      const driver = await this.loading.catch(() => undefined);
      if (driver) {
        await driver.shutdown();
        driver.uniffiDestroy?.();
      }
    }
  }
}
