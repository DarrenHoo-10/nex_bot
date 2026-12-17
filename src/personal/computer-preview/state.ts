import {
  PREVIEW_POINTER_MARK_MS,
  parseComputerPointer,
  type ComputerPointer,
  type ComputerPreviewPauseReason,
  type ViewerEndReason,
  type ViewerFrame,
  type ViewerMessage,
  type ViewerStatus,
} from "../../../shared/computer-preview";

export const MAX_VISIBLE_STEPS = 3;
export const STALL_THRESHOLD_MS = 6_000;
export const CLOSE_UNAUTHORIZED = 4401;

export type ComputerPreviewLinkPhase = "idle" | "connecting" | "open" | "reconnecting" | "closed";
export type ComputerPreviewStepStatus = "running" | "done" | "failed" | "unknown";

export interface ComputerPreviewStep {
  callId: string;
  text: string;
  status: ComputerPreviewStepStatus;
  at: number;
  pointer?: ComputerPointer;
}

export interface PointerMark {
  x: number;
  y: number;
  callId: string;
  receivedAt: number;
}

export interface ComputerPreviewState {
  taskId: string;
  deviceId?: string;
  deviceName?: string;
  app?: string;
  title?: string;
  linkPhase: ComputerPreviewLinkPhase;
  closeCode?: number;
  viewerStatus?: ViewerStatus;
  reason?: ComputerPreviewPauseReason | ViewerEndReason | string;
  steps: ComputerPreviewStep[];
  lastFrameSeq?: number;
  frameWidth?: number;
  frameHeight?: number;
  hasFrame: boolean;
  lastActivityAt?: number;
  lastCapturedAt?: number;
  isStopping: boolean;
  pointerMark?: PointerMark;
  awaitingResync?: boolean;
}

export type ComputerPreviewAction =
  | { type: "link"; phase: ComputerPreviewLinkPhase; code?: number; now: number }
  | { type: "message"; message: ViewerMessage; now: number }
  | {
      type: "frame";
      frame: Pick<ViewerFrame, "seq" | "width" | "height" | "capturedAt">;
      expectedDeviceId?: string;
      checkDevice?: boolean;
      now: number;
    }
  | { type: "activity"; now: number }
  | { type: "stopping"; stopping: boolean }
  | { type: "clear_pointer_mark"; callId?: string };

export function createComputerPreviewState(
  init: Partial<ComputerPreviewState> & { taskId: string },
): ComputerPreviewState {
  return {
    taskId: init.taskId,
    deviceId: init.deviceId,
    deviceName: init.deviceName,
    app: init.app,
    title: init.title,
    linkPhase: init.linkPhase ?? "connecting",
    closeCode: init.closeCode,
    viewerStatus: init.viewerStatus,
    reason: init.reason,
    steps: init.steps ? init.steps.slice(0, MAX_VISIBLE_STEPS) : [],
    lastFrameSeq: init.lastFrameSeq,
    frameWidth: init.frameWidth,
    frameHeight: init.frameHeight,
    hasFrame: init.hasFrame ?? false,
    lastActivityAt: init.lastActivityAt,
    lastCapturedAt: init.lastCapturedAt,
    isStopping: init.isStopping ?? false,
    pointerMark: init.pointerMark,
    awaitingResync: init.awaitingResync ?? false,
  };
}

function upsertStep(steps: readonly ComputerPreviewStep[], next: ComputerPreviewStep): ComputerPreviewStep[] {
  const copy = steps.slice();
  const existing = copy.findIndex((item) => item.callId === next.callId);
  if (existing >= 0) {
    copy[existing] = next;
  } else {
    // 相同时间戳时新到达的步骤排在前面，配合稳定排序保持最新在前
    copy.unshift(next);
  }
  copy.sort((a, b) => b.at - a.at);
  return copy.length > MAX_VISIBLE_STEPS ? copy.slice(0, MAX_VISIBLE_STEPS) : copy;
}

export function reduceComputerPreviewState(
  state: ComputerPreviewState,
  action: ComputerPreviewAction,
): ComputerPreviewState {
  switch (action.type) {
    case "link": {
      if (state.viewerStatus === "ended" && action.phase === "reconnecting") {
        return state;
      }
      const closeCode = action.phase === "closed" ? action.code : undefined;
      if (action.phase === "closed" && action.code === CLOSE_UNAUTHORIZED && state.viewerStatus !== "ended") {
        return {
          ...state,
          linkPhase: "closed",
          closeCode,
          viewerStatus: "ended",
          reason: "session_lost",
          isStopping: false,
          pointerMark: undefined,
          awaitingResync: false,
        };
      }
      const awaitingResync =
        state.viewerStatus !== "ended" &&
        state.viewerStatus !== undefined &&
        (action.phase === "idle" || action.phase === "reconnecting")
          ? true
          : Boolean(state.awaitingResync);
      const nextActivity =
        action.phase === "open" && state.viewerStatus === "live"
          ? action.now
          : state.lastActivityAt;
      return {
        ...state,
        linkPhase: action.phase,
        closeCode,
        lastActivityAt: nextActivity,
        awaitingResync,
      };
    }

    case "message": {
      const msg = action.message;
      switch (msg.type) {
        case "state": {
          const previousStatus = state.viewerStatus;
          const wasAwaitingResync = Boolean(state.awaitingResync);
          const incomingDeviceId = msg.deviceId && msg.deviceId.length > 0 ? msg.deviceId : undefined;
          const incomingDeviceName = msg.deviceName && msg.deviceName.length > 0 ? msg.deviceName : undefined;
          const deviceChanged = Boolean(incomingDeviceId && state.deviceId && incomingDeviceId !== state.deviceId);
          const shouldResetMedia = deviceChanged || msg.status === "waiting" || msg.status === "unsupported";

          const deviceId = incomingDeviceId ?? state.deviceId;
          const deviceName = deviceChanged ? incomingDeviceName : (incomingDeviceName ?? state.deviceName);
          const app =
            msg.status === "live"
              ? msg.app
              : shouldResetMedia
                ? undefined
                : msg.app !== undefined
                  ? msg.app
                  : state.app;
          const title =
            msg.status === "live"
              ? msg.title
              : shouldResetMedia
                ? undefined
                : msg.title !== undefined
                  ? msg.title
                  : state.title;
          const lastActivityAt =
            msg.status === "live"
              ? previousStatus !== "live" || deviceChanged || wasAwaitingResync || state.lastActivityAt === undefined
                ? action.now
                : state.lastActivityAt
              : shouldResetMedia
                ? undefined
                : state.lastActivityAt;
          const isStopping = msg.status === "ended" ? false : state.isStopping;
          const pointerMark = deviceChanged || msg.status !== "live" ? undefined : state.pointerMark;
          return {
            ...state,
            viewerStatus: msg.status,
            reason: msg.reason,
            deviceId,
            deviceName,
            app,
            title,
            hasFrame: shouldResetMedia ? false : state.hasFrame,
            lastFrameSeq: shouldResetMedia ? undefined : state.lastFrameSeq,
            frameWidth: shouldResetMedia ? undefined : state.frameWidth,
            frameHeight: shouldResetMedia ? undefined : state.frameHeight,
            lastActivityAt,
            isStopping,
            pointerMark,
            awaitingResync: false,
          };
        }

        case "step": {
          const pointer = parseComputerPointer(msg.pointer);
          const step: ComputerPreviewStep = {
            callId: msg.callId,
            text: msg.text,
            status: msg.status,
            at: msg.at,
            ...(pointer ? { pointer } : {}),
          };
          const steps = upsertStep(state.steps, step);
          let pointerMark = state.pointerMark;
          if (state.viewerStatus === "live" && msg.status === "done" && pointer) {
            pointerMark = {
              x: pointer.x,
              y: pointer.y,
              callId: msg.callId,
              receivedAt: action.now,
            };
          }
          return {
            ...state,
            steps,
            pointerMark,
          };
        }

        case "tick": {
          return {
            ...state,
            lastActivityAt: action.now,
            lastCapturedAt: msg.capturedAt,
            awaitingResync: false,
          };
        }

        case "pong": {
          return state;
        }
      }
    }

    case "frame": {
      if (state.viewerStatus !== "live") return state;
      if ((action.checkDevice || action.expectedDeviceId !== undefined) && state.deviceId !== action.expectedDeviceId) {
        return state;
      }
      return {
        ...state,
        hasFrame: true,
        lastFrameSeq: action.frame.seq,
        frameWidth: action.frame.width,
        frameHeight: action.frame.height,
        lastActivityAt: action.now,
        lastCapturedAt: action.frame.capturedAt,
        awaitingResync: false,
      };
    }

    case "activity": {
      if (state.viewerStatus !== "live") return state;
      return {
        ...state,
        lastActivityAt: action.now,
      };
    }

    case "stopping": {
      if (state.viewerStatus === "ended" && action.stopping) return state;
      if (state.isStopping === action.stopping) return state;
      return { ...state, isStopping: action.stopping };
    }

    case "clear_pointer_mark": {
      if (!state.pointerMark) return state;
      if (action.callId !== undefined && state.pointerMark.callId !== action.callId) return state;
      return { ...state, pointerMark: undefined };
    }
  }
}

export function isPreviewEnded(state: Pick<ComputerPreviewState, "viewerStatus">): boolean {
  return state.viewerStatus === "ended";
}

export function shouldReconnectPreview(
  state: Pick<ComputerPreviewState, "viewerStatus" | "linkPhase" | "closeCode">,
): boolean {
  if (state.viewerStatus === "ended") return false;
  if (state.linkPhase === "closed" && state.closeCode === CLOSE_UNAUTHORIZED) return false;
  return true;
}

export function shouldDimPreviewFrame(state: Pick<ComputerPreviewState, "viewerStatus">): boolean {
  return (
    state.viewerStatus === "paused" ||
    state.viewerStatus === "ended" ||
    state.viewerStatus === "unsupported"
  );
}

/** app 与 title 相同只显示一个，否则 `app · title`；均为空返回 undefined。 */
export function windowSubtitle(state: Pick<ComputerPreviewState, "app" | "title">): string | undefined {
  const app = state.app?.trim() ?? "";
  const title = state.title?.trim() ?? "";
  if (app && title) return app === title ? app : `${app} · ${title}`;
  if (app) return app;
  if (title) return title;
  return undefined;
}

/** live 且已连接，但 6 秒内既没有新帧也没有 tick 时判定为画面延迟。 */
export function isPreviewDelayed(
  state: Pick<ComputerPreviewState, "linkPhase" | "viewerStatus" | "lastActivityAt">,
  now: number,
): boolean {
  if (state.linkPhase !== "open" || state.viewerStatus !== "live" || state.lastActivityAt === undefined) {
    return false;
  }
  return now - state.lastActivityAt >= STALL_THRESHOLD_MS;
}

/** 返回仍在有效显示期（PREVIEW_POINTER_MARK_MS）内的点击标记，否则返回 undefined。 */
export function activePointerMark(
  state: Pick<ComputerPreviewState, "pointerMark" | "viewerStatus">,
  now: number,
): PointerMark | undefined {
  const mark = state.pointerMark;
  if (!mark || state.viewerStatus !== "live") return undefined;
  const elapsed = now - mark.receivedAt;
  if (elapsed < 0 || elapsed >= PREVIEW_POINTER_MARK_MS) return undefined;
  return mark;
}

export interface StatusPillSpec {
  spinning: boolean;
  dotColor?: string;
  label: string;
}

export function statusPillSpec(
  state: Pick<ComputerPreviewState, "linkPhase" | "viewerStatus"> & { awaitingResync?: boolean },
  delayed: boolean,
): StatusPillSpec {
  if (
    state.viewerStatus !== "ended" &&
    (state.linkPhase === "reconnecting" ||
      (state.viewerStatus !== undefined &&
        (state.linkPhase === "idle" || state.linkPhase === "connecting" || Boolean(state.awaitingResync))))
  ) {
    return { spinning: true, label: "重连中" };
  }
  switch (state.viewerStatus) {
    case "live":
      if (delayed) return { spinning: false, dotColor: "#FBBF24", label: "画面延迟" };
      return { spinning: false, dotColor: "#4ADE80", label: "实时" };
    case "paused":
      return { spinning: false, dotColor: "#FBBF24", label: "已暂停" };
    case "unsupported":
      return { spinning: false, dotColor: "rgba(255, 255, 255, 0.6)", label: "不支持" };
    case "ended":
      return { spinning: false, dotColor: "rgba(255, 255, 255, 0.5)", label: "已结束" };
    case "waiting":
    case undefined:
      return { spinning: false, dotColor: "rgba(255, 255, 255, 0.6)", label: "等待画面" };
  }
}

export type PlaceholderIconKind =
  | "dashed"
  | "lock"
  | "eye-off"
  | "window"
  | "monitor"
  | "warning"
  | "monitor-off"
  | "stop"
  | "wifi-off"
  | "user-x"
  | "help"
  | "check";

export interface PlaceholderSpec {
  spinning: boolean;
  icon?: PlaceholderIconKind;
  title: string;
  detail?: string;
}

export function placeholderSpec(
  state: Pick<ComputerPreviewState, "linkPhase" | "viewerStatus" | "reason">,
  hasFrameImage: boolean,
): PlaceholderSpec | null {
  if (
    state.viewerStatus === undefined &&
    (state.linkPhase === "connecting" || state.linkPhase === "reconnecting")
  ) {
    return { spinning: true, title: "正在连接画面…" };
  }
  switch (state.viewerStatus) {
    case "live":
      if (!hasFrameImage) {
        return {
          spinning: false,
          icon: "dashed",
          title: "等待 bot 选中窗口",
          detail: "bot 开始操作某个窗口后，这里会显示它的实时画面。",
        };
      }
      return null;
    case "waiting":
    case undefined:
      return {
        spinning: false,
        icon: "dashed",
        title: "等待 bot 选中窗口",
        detail: "bot 开始操作某个窗口后，这里会显示它的实时画面。",
      };
    case "paused":
      switch (state.reason) {
        case "screen_locked":
          return { spinning: false, icon: "lock", title: "Mac 已锁屏", detail: "解锁后画面会自动恢复。" };
        case "window_hidden":
          return { spinning: false, icon: "eye-off", title: "窗口不可见", detail: "窗口被最小化或在其他桌面。" };
        case "window_gone":
          return { spinning: false, icon: "window", title: "窗口已关闭", detail: "等待 bot 打开或选中下一个窗口。" };
        case "desktop_scope":
          return {
            spinning: false,
            icon: "monitor",
            title: "桌面级操作不显示画面",
            detail: "为保护隐私，只显示 bot 正在操作的那个窗口。",
          };
        case "permission":
          return {
            spinning: false,
            icon: "warning",
            title: "Mac 未开启录屏权限",
            detail: "在 Mac 的系统设置中给 NexBot 开启「录屏与系统录音」。",
          };
        case "capture_failed":
          return { spinning: false, icon: "warning", title: "暂时无法获取画面", detail: "稍后会自动重试。" };
        case "no_window":
        default:
          return {
            spinning: false,
            icon: "dashed",
            title: "等待 bot 选中窗口",
            detail: "bot 开始操作某个窗口后，这里会显示它的实时画面。",
          };
      }
    case "unsupported":
      return {
        spinning: false,
        icon: "monitor-off",
        title: "这台设备暂不支持实时画面",
        detail: "请把 Mac 上的 NexBot 更新到最新版本。",
      };
    case "ended":
      switch (state.reason) {
        case "cancelled":
          return { spinning: false, icon: "stop", title: "已停止" };
        case "failed":
          return { spinning: false, icon: "warning", title: "任务出错已结束" };
        case "device_offline":
          return { spinning: false, icon: "wifi-off", title: "设备已离线" };
        case "session_lost":
          return { spinning: false, icon: "user-x", title: "登录已失效" };
        case "not_found":
          return { spinning: false, icon: "help", title: "找不到这个任务" };
        case "finished":
        default:
          return { spinning: false, icon: "check", title: "操作已结束" };
      }
  }
}

export const ACTIVE_COMPUTER_TASK_STATUSES = new Set(["queued", "running", "awaiting_approval"]);

export interface ActiveComputerTaskTarget {
  taskId: string;
  deviceId: string;
  deviceName: string;
}

function parseTaskCreatedAt(value: string | number | null | undefined): number | undefined {
  if (typeof value === "number") return Number.isFinite(value) ? value : undefined;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return undefined;
    const parsed = Number(trimmed);
    return Number.isFinite(parsed) ? parsed : undefined;
  }
  return undefined;
}

export function findActiveComputerTask(
  tasks: ReadonlyArray<Record<string, string | number | null | undefined>>,
  devices?: ReadonlyArray<Record<string, string | number | null | undefined>>,
  botId?: string,
): ActiveComputerTaskTarget | undefined {
  let best:
    | {
        task: Record<string, string | number | null | undefined>;
        deviceId: string;
        createdAt: number | undefined;
      }
    | undefined;
  for (const task of tasks) {
    if (botId !== undefined && String(task.bot_id ?? "") !== botId) continue;
    const status = String(task.status ?? "");
    if (!ACTIVE_COMPUTER_TASK_STATUSES.has(status)) continue;
    if (task.ended_at !== undefined && task.ended_at !== null && task.ended_at !== "") continue;
    const deviceId = typeof task.computer_device_id === "string" ? task.computer_device_id.trim() : "";
    if (!deviceId) continue;
    const createdAt = parseTaskCreatedAt(task.created_at);
    if (!best) {
      best = { task, deviceId, createdAt };
    } else if (createdAt !== undefined) {
      if (best.createdAt === undefined || createdAt > best.createdAt) {
        best = { task, deviceId, createdAt };
      }
    }
  }
  if (!best) return undefined;
  const fromTask = typeof best.task.computer_device_name === "string" ? best.task.computer_device_name.trim() : "";
  const matchedDevice =
    !fromTask && devices
      ? devices.find((device) => String(device.id ?? "") === best.deviceId)
      : undefined;
  const fromDevice = matchedDevice && typeof matchedDevice.name === "string" ? matchedDevice.name.trim() : "";
  return {
    taskId: String(best.task.id ?? ""),
    deviceId: best.deviceId,
    deviceName: fromTask || fromDevice || "电脑",
  };
}
