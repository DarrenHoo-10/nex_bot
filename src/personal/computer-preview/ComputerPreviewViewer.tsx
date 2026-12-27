import { useCallback, useEffect, useReducer, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  AppWindow,
  CircleCheck,
  CircleHelp,
  CircleStop,
  CircleX,
  EyeOff,
  Loader2,
  Lock,
  Monitor,
  MonitorOff,
  Square,
  SquareDashed,
  TriangleAlert,
  UserX,
  WifiOff,
  X,
} from "lucide-react";
import {
  PREVIEW_MAX_JPEG_BYTES,
  PREVIEW_POINTER_MARK_MS,
  type ComputerDevicePlatform,
  type ViewerEndReason,
  type ViewerFrame,
} from "../../../shared/computer-preview";
import { safeFetch, userErrorText } from "../../lib/http-errors";
import { api, getSessionAuthVersion, hasDesktopAuthAuthority, reportSuspectedAuthFailure, type State } from "../api";
import {
  CLOSE_TRY_AGAIN,
  CLOSE_UNAUTHORIZED,
  activePointerMark,
  createComputerPreviewState,
  isPreviewDelayed,
  isPreviewEnded,
  isPrivacyRedactedState,
  placeholderSpec,
  reduceComputerPreviewState,
  shouldDimPreviewFrame,
  statusPillSpec,
  windowSubtitle,
  type ComputerPreviewAction,
  type ComputerPreviewState,
  type ComputerPreviewStepStatus,
  type PlaceholderIconKind,
  type PointerMark,
} from "./state";
import { ComputerPreviewStream, type SessionCheckResult, type SocketLike } from "./stream";
import "./computer-preview.css";

export const STOP_REQUEST_TIMEOUT_MS = 10_000;
export const STOP_TRANSPORT_TIMEOUT_MS = 15_000;
export const STOP_CONFIRM_TIMEOUT_MS = 8_000;
export const RESYNC_BASE_COOLDOWN_MS = 2_000;
export const RESYNC_MAX_COOLDOWN_MS = 8_000;
export const AUTH_RETRY_MAX_SAME_VERSION = 2;
export const AUTH_RETRY_BASE_DELAY_MS = 1_500;
const SESSION_CHECK_TIMEOUT_MS = 5_000;
const TASK_STATUS_TIMEOUT_MS = 5_000;

interface InFlightStopEntry {
  id: number;
  promise: Promise<void>;
  expired: boolean;
}

let nextStopRequestId = 0;
const inFlightStopRequests = new Map<string, InFlightStopEntry>();

function isDocumentHidden(): boolean {
  return typeof document !== "undefined" && (document.hidden || document.visibilityState === "hidden");
}

function createTimeoutSignal(ms: number): AbortSignal | undefined {
  if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
    return AbortSignal.timeout(ms);
  }
  return undefined;
}

async function defaultCheckSession(): Promise<SessionCheckResult> {
  try {
    const res = await safeFetch("/api/state?view=summary", {
      method: "GET",
      signal: createTimeoutSignal(SESSION_CHECK_TIMEOUT_MS),
    });
    if (res.status === 401 || res.status === 403) return "unauthorized";
    if (res.ok) return "ok";
    return "error";
  } catch {
    return "error";
  }
}

async function defaultCheckTaskStatus(taskId: string, signal?: AbortSignal): Promise<string | undefined> {
  if (signal?.aborted) return undefined;
  const controller = new AbortController();
  const onAbort = () => controller.abort();
  signal?.addEventListener("abort", onAbort, { once: true });
  const timer = globalThis.setTimeout(() => controller.abort(), TASK_STATUS_TIMEOUT_MS);
  try {
    const res = await api<State>("state?view=summary", undefined, controller.signal);
    const task = res.tasks?.find((item) => String(item.id) === taskId);
    return task?.status !== undefined && task.status !== null ? String(task.status) : undefined;
  } catch {
    return undefined;
  } finally {
    globalThis.clearTimeout(timer);
    signal?.removeEventListener("abort", onAbort);
  }
}

function getOrStartStopRequest(
  taskId: string,
  onCancelTask?: (taskId: string) => Promise<unknown>,
  transportTimeoutMs = STOP_TRANSPORT_TIMEOUT_MS,
): InFlightStopEntry {
  const existing = inFlightStopRequests.get(taskId);
  if (existing && !existing.expired) return existing;
  const id = ++nextStopRequestId;
  // Independent transport deadline decoupled from viewer unmount so a permanently wedged
  // POST /api/cancel eventually releases the slot and lets the user issue a fresh retry.
  const controller = new AbortController();
  const entry: InFlightStopEntry = { id, promise: Promise.resolve(), expired: false };
  let settledSynchronously = false;
  entry.promise = new Promise<void>((resolve, reject) => {
    let done = false;
    const cleanup = () => {
      globalThis.clearTimeout(timer);
      if (inFlightStopRequests.get(taskId)?.id === id) {
        inFlightStopRequests.delete(taskId);
      }
    };
    const timer = globalThis.setTimeout(() => {
      if (done) return;
      done = true;
      entry.expired = true;
      cleanup();
      controller.abort();
      reject(new Error("停止请求超时，请重试"));
    }, Math.max(1, transportTimeoutMs));

    let raw: Promise<unknown>;
    try {
      raw = Promise.resolve(onCancelTask ? onCancelTask(taskId) : api("cancel", { taskId }, controller.signal));
    } catch (error) {
      done = true;
      settledSynchronously = true;
      cleanup();
      reject(error);
      return;
    }
    void raw.then(
      () => {
        if (done) return;
        done = true;
        cleanup();
        resolve();
      },
      (error: unknown) => {
        if (done) return;
        done = true;
        cleanup();
        reject(error);
      },
    );
  });
  // Guard against unhandled rejection if the viewer unmounts before the transport deadline fires.
  void entry.promise.catch(() => undefined);
  if (!settledSynchronously) {
    inFlightStopRequests.set(taskId, entry);
  }
  return entry;
}

function terminalEndReason(status: string | undefined): ViewerEndReason | undefined {
  switch (status) {
    case "succeeded":
      return "finished";
    case "failed":
      return "failed";
    case "cancelled":
      return "cancelled";
    default:
      return undefined;
  }
}

function StepIcon({ status, size }: { status: ComputerPreviewStepStatus; size: number }) {
  switch (status) {
    case "running":
      return (
        <span className="cpv-step-icon is-running" aria-hidden="true">
          <Loader2 size={size} className="cpv-spin" />
        </span>
      );
    case "done":
      return (
        <span className="cpv-step-icon is-done" aria-hidden="true">
          <CircleCheck size={size} strokeWidth={2.2} />
        </span>
      );
    case "failed":
      return (
        <span className="cpv-step-icon is-failed" aria-hidden="true">
          <CircleX size={size} strokeWidth={2.2} />
        </span>
      );
    case "unknown":
      return (
        <span className="cpv-step-icon is-unknown" aria-hidden="true">
          <CircleHelp size={size} strokeWidth={2.2} />
        </span>
      );
  }
}

function PlaceholderIcon({ kind, spinning }: { kind?: PlaceholderIconKind; spinning: boolean }) {
  if (spinning) {
    return (
      <span className="cpv-placeholder-icon is-spinner" aria-hidden="true">
        <Loader2 size={34} className="cpv-spin" />
      </span>
    );
  }
  const size = 34;
  const strokeWidth = 1.75;
  let glyph: ReactNode = null;
  switch (kind) {
    case "dashed":
      glyph = <SquareDashed size={size} strokeWidth={strokeWidth} />;
      break;
    case "lock":
      glyph = <Lock size={size} strokeWidth={strokeWidth} />;
      break;
    case "eye-off":
      glyph = <EyeOff size={size} strokeWidth={strokeWidth} />;
      break;
    case "window":
      glyph = <AppWindow size={size} strokeWidth={strokeWidth} />;
      break;
    case "monitor":
      glyph = <Monitor size={size} strokeWidth={strokeWidth} />;
      break;
    case "warning":
      glyph = <TriangleAlert size={size} strokeWidth={strokeWidth} />;
      break;
    case "monitor-off":
      glyph = <MonitorOff size={size} strokeWidth={strokeWidth} />;
      break;
    case "stop":
      glyph = <CircleStop size={size} strokeWidth={strokeWidth} />;
      break;
    case "wifi-off":
      glyph = <WifiOff size={size} strokeWidth={strokeWidth} />;
      break;
    case "user-x":
      glyph = <UserX size={size} strokeWidth={strokeWidth} />;
      break;
    case "help":
      glyph = <CircleHelp size={size} strokeWidth={strokeWidth} />;
      break;
    case "check":
      glyph = <CircleCheck size={size} strokeWidth={strokeWidth} />;
      break;
  }
  if (!glyph) return null;
  return (
    <span className="cpv-placeholder-icon" aria-hidden="true">
      {glyph}
    </span>
  );
}

export interface ComputerPreviewSurfaceProps {
  state: ComputerPreviewState;
  frameUrl?: string;
  frameWidth?: number;
  frameHeight?: number;
  delayed: boolean;
  pointerMark?: PointerMark;
  freezePointer?: boolean;
  privacyMask?: boolean;
  verifyingAuth?: boolean;
  authRetryExhausted?: boolean;
  stopError?: string;
  onFrameLoad?: () => void;
  onFrameError?: () => void;
  onReconnect?: () => void;
  onStop: () => void;
  onClose: () => void;
}

export function ComputerPreviewSurface({
  state,
  frameUrl,
  frameWidth,
  frameHeight,
  delayed,
  pointerMark,
  freezePointer = false,
  privacyMask = false,
  verifyingAuth = false,
  authRetryExhausted = false,
  stopError,
  onFrameLoad,
  onFrameError,
  onReconnect,
  onStop,
  onClose,
}: ComputerPreviewSurfaceProps) {
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const reconnectButtonRef = useRef<HTMLButtonElement>(null);
  const actionButtonRef = useRef<HTMLButtonElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    closeButtonRef.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (event.key === "Tab") {
        const focusables = [closeButtonRef.current, reconnectButtonRef.current, actionButtonRef.current].filter(
          (el): el is HTMLButtonElement => Boolean(el && !el.disabled),
        );
        if (focusables.length === 0) return;
        event.preventDefault();
        const index = focusables.indexOf(document.activeElement as HTMLButtonElement);
        const nextIndex =
          index === -1
            ? event.shiftKey
              ? focusables.length - 1
              : 0
            : (index + (event.shiftKey ? -1 : 1) + focusables.length) % focusables.length;
        focusables[nextIndex]?.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      previous?.focus();
    };
  }, []);

  const privacyState = isPrivacyRedactedState(state);
  const ended = isPreviewEnded(state);
  const authPending = Boolean(verifyingAuth && !ended);
  const redacted = privacyMask || privacyState || authPending;
  const hasImage = !redacted && Boolean(frameUrl);
  const dimFrame = hasImage && shouldDimPreviewFrame(state);
  const pill = authPending
    ? authRetryExhausted
      ? { spinning: false, dotColor: "#FBBF24", label: "连接受限" }
      : { spinning: true, label: "核实登录中" }
    : statusPillSpec(state, delayed);
  const placeholder = authPending
    ? authRetryExhausted
      ? { spinning: false, icon: "wifi-off" as const, title: "暂时无法恢复画面" }
      : { spinning: true, title: "正在核实登录状态…" }
    : placeholderSpec(state, hasImage);
  const subtitle = windowSubtitle(state);
  const displayDevice = state.deviceName?.trim() || "电脑";
  const latestStep = state.steps[0];
  const earlierSteps = state.steps.slice(1, 3);

  const safeW = frameWidth && frameWidth > 0 ? frameWidth : state.frameWidth && state.frameWidth > 0 ? state.frameWidth : 16;
  const safeH = frameHeight && frameHeight > 0 ? frameHeight : state.frameHeight && state.frameHeight > 0 ? state.frameHeight : 10;
  const aspectStyle: CSSProperties = {
    aspectRatio: `${safeW} / ${safeH}`,
    ["--cpv-ar" as string]: String(safeW / safeH),
  };

  const overlay = (
    <div className="cpv-overlay" role="dialog" aria-modal="true" aria-label="实时画面">
      <div className="cpv-grad-top" aria-hidden="true" />
      <div className="cpv-grad-bottom" aria-hidden="true" />

      <header className="cpv-topbar">
        <button
          ref={closeButtonRef}
          type="button"
          className="cpv-close-btn"
          aria-label="关闭"
          onClick={onClose}
        >
          <X size={14} strokeWidth={2.4} aria-hidden="true" />
        </button>

        <div className="cpv-heading">
          <span className="cpv-device-name">{displayDevice}</span>
          {subtitle ? <span className="cpv-window-subtitle">{subtitle}</span> : null}
        </div>

        <div className="cpv-drag-region" aria-hidden="true" />

        <div className="cpv-status-pill" role="status" aria-live="polite">
          {pill.spinning ? (
            <Loader2 size={12} className="cpv-spin" aria-hidden="true" />
          ) : (
            <span className="cpv-status-dot" style={{ backgroundColor: pill.dotColor }} aria-hidden="true" />
          )}
          <span>{pill.label}</span>
        </div>
      </header>

      <div className="cpv-stage">
        {hasImage && frameUrl ? (
          <div className="cpv-stage-fit">
            <div className="cpv-frame-box" style={aspectStyle}>
              <img
                className="cpv-frame-img"
                src={frameUrl}
                alt={`${displayDevice} 实时画面`}
                draggable={false}
                onLoad={onFrameLoad}
                onError={onFrameError}
              />
              {pointerMark && !dimFrame ? (
                <div
                  key={pointerMark.callId}
                  className={`cpv-pointer${freezePointer ? " is-frozen" : ""}`}
                  style={{ left: `${pointerMark.x * 100}%`, top: `${pointerMark.y * 100}%` }}
                  aria-hidden="true"
                >
                  <span className="cpv-pointer-ripple" />
                  <span className="cpv-pointer-dot" />
                </div>
              ) : null}
            </div>
          </div>
        ) : null}

        {redacted ? (
          <div className="cpv-dim-scrim is-opaque">
            {(privacyState || (!privacyMask && authPending)) && placeholder ? (
              <div className="cpv-placeholder">
                <PlaceholderIcon kind={placeholder.icon} spinning={placeholder.spinning} />
                <p className="cpv-placeholder-title">{placeholder.title}</p>
                {placeholder.detail ? <p className="cpv-placeholder-detail">{placeholder.detail}</p> : null}
                {authPending && !privacyMask && onReconnect ? (
                  <button
                    ref={reconnectButtonRef}
                    type="button"
                    className="cpv-reconnect-btn"
                    onClick={onReconnect}
                  >
                    重新连接
                  </button>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : dimFrame ? (
          <div className="cpv-dim-scrim">
            {placeholder ? (
              <div className="cpv-placeholder">
                <PlaceholderIcon kind={placeholder.icon} spinning={placeholder.spinning} />
                <p className="cpv-placeholder-title">{placeholder.title}</p>
              </div>
            ) : null}
          </div>
        ) : !hasImage && placeholder ? (
          <div className="cpv-placeholder-stage">
            <div className="cpv-placeholder">
              <PlaceholderIcon kind={placeholder.icon} spinning={placeholder.spinning} />
              <p className="cpv-placeholder-title">{placeholder.title}</p>
              {placeholder.detail ? <p className="cpv-placeholder-detail">{placeholder.detail}</p> : null}
            </div>
          </div>
        ) : null}
      </div>

      <footer className="cpv-bottombar">
        {state.steps.length > 0 || stopError ? (
          <div className="cpv-bottom-info">
            {state.steps.length > 0 ? (
              <div className="cpv-steps" aria-live="polite">
                {latestStep ? (
                  <div className="cpv-step-latest">
                    <StepIcon status={latestStep.status} size={14} />
                    <span className="cpv-step-latest-text">{latestStep.text}</span>
                  </div>
                ) : null}
                {earlierSteps.map((step) => (
                  <div className="cpv-step-earlier" key={step.callId}>
                    <StepIcon status={step.status} size={12} />
                    <span className="cpv-step-earlier-text">{step.text}</span>
                  </div>
                ))}
              </div>
            ) : null}
            {stopError ? (
              <p className="cpv-stop-error" role="alert">
                {stopError}
              </p>
            ) : null}
          </div>
        ) : null}

        <div className="cpv-action-col">
          {ended ? (
            <button
              ref={actionButtonRef}
              type="button"
              className="cpv-action-btn is-close"
              aria-label="关闭"
              onClick={onClose}
            >
              关闭
            </button>
          ) : (
            <button
              ref={actionButtonRef}
              type="button"
              className={`cpv-action-btn is-stop${state.isStopping ? " is-stopping" : ""}`}
              disabled={state.isStopping}
              aria-label={state.isStopping ? (state.stopAccepted ? "已请求停止" : "正在停止") : "停止"}
              onClick={onStop}
            >
              {state.isStopping ? (
                <>
                  <Loader2 size={16} className="cpv-spin" aria-hidden="true" />
                  <span>{state.stopAccepted ? "已请求停止…" : "正在停止…"}</span>
                </>
              ) : (
                <>
                  <Square size={12} fill="currentColor" strokeWidth={0} aria-hidden="true" />
                  <span>停止</span>
                </>
              )}
            </button>
          )}
        </div>
      </footer>
    </div>
  );

  return typeof document !== "undefined" ? createPortal(overlay, document.body) : null;
}

export interface ComputerPreviewViewerProps {
  taskId: string;
  deviceId?: string;
  deviceName?: string;
  devicePlatform?: ComputerDevicePlatform;
  onClose: () => void;
  onCancelTask?: (taskId: string) => Promise<unknown>;
  onCheckTaskStatus?: (taskId: string) => Promise<string | undefined>;
  onCheckSession?: () => Promise<SessionCheckResult>;
  stopRequestTimeoutMs?: number;
  stopConfirmTimeoutMs?: number;
  createSocket?: (url: string) => SocketLike;
}

export function ComputerPreviewViewer({
  taskId,
  deviceId,
  deviceName,
  devicePlatform,
  onClose,
  onCancelTask,
  onCheckTaskStatus,
  onCheckSession,
  stopRequestTimeoutMs,
  stopConfirmTimeoutMs,
  createSocket,
}: ComputerPreviewViewerProps) {
  const [isHidden, setIsHidden] = useState(() => isDocumentHidden());
  const [state, dispatch] = useReducer(
    reduceComputerPreviewState,
    { taskId, deviceId, deviceName, devicePlatform },
    (init) => createComputerPreviewState({ ...init, linkPhase: isDocumentHidden() ? "idle" : "connecting" }),
  );
  const [frameUrl, setFrameUrl] = useState<string | undefined>(undefined);
  const [delayed, setDelayed] = useState(false);
  const [verifyingAuth, setVerifyingAuth] = useState(false);
  const [authRetryExhausted, setAuthRetryExhausted] = useState(false);
  const [stopError, setStopError] = useState("");

  const stateRef = useRef<ComputerPreviewState>(state);
  const dispatchState = useCallback((action: ComputerPreviewAction) => {
    stateRef.current = reduceComputerPreviewState(stateRef.current, action);
    dispatch(action);
  }, []);

  // 仅保留最新帧的离线解码控制与 blob URL 生命周期管理
  const streamRef = useRef<ComputerPreviewStream | null>(null);
  const ownedBlobUrlsRef = useRef(new Set<string>());
  const staleBlobUrlsRef = useRef(new Set<string>());
  const displayedUrlRef = useRef<string | undefined>(undefined);
  const decodeEpochRef = useRef(0);
  const decodingRef = useRef<{ url: string; img: HTMLImageElement; epoch: number; deviceId?: string } | null>(null);
  const pendingFrameRef = useRef<{ frame: ViewerFrame; epoch: number; deviceId?: string } | null>(null);
  const disposedRef = useRef(false);
  const statusCheckAbortRef = useRef<AbortController | null>(null);
  const stopRequestTimerRef = useRef<number | undefined>(undefined);
  const stopConfirmTimerRef = useRef<number | undefined>(undefined);
  const stopAttemptRef = useRef(0);
  const activeStopRequestIdRef = useRef(0);
  const lastResyncAtRef = useRef<number | undefined>(undefined);
  const decodeFailureCountRef = useRef(0);
  const resyncPendingRef = useRef(false);
  const resyncTimerRef = useRef<number | undefined>(undefined);
  const notifiedExpiredRef = useRef(false);
  const awaitingAuthCheckRef = useRef(false);
  const authRetryTimerRef = useRef<number | undefined>(undefined);
  const authRetryDeferredWhileHiddenRef = useRef(false);
  const sameVersionAuthFailuresRef = useRef<{ key: string; count: number }>({ key: "", count: 0 });
  const startStreamRef = useRef<(() => void) | null>(null);

  const clearStopTimers = useCallback(() => {
    if (stopRequestTimerRef.current !== undefined) {
      window.clearTimeout(stopRequestTimerRef.current);
      stopRequestTimerRef.current = undefined;
    }
    if (stopConfirmTimerRef.current !== undefined) {
      window.clearTimeout(stopConfirmTimerRef.current);
      stopConfirmTimerRef.current = undefined;
    }
    if (statusCheckAbortRef.current) {
      statusCheckAbortRef.current.abort();
      statusCheckAbortRef.current = null;
    }
  }, []);

  const clearPendingResync = useCallback((resetBackoff: boolean) => {
    if (resyncTimerRef.current !== undefined) {
      window.clearTimeout(resyncTimerRef.current);
      resyncTimerRef.current = undefined;
    }
    resyncPendingRef.current = false;
    if (resetBackoff) {
      decodeFailureCountRef.current = 0;
    }
  }, []);

  const revokeUrl = useCallback((url: string) => {
    if (!ownedBlobUrlsRef.current.delete(url)) return;
    staleBlobUrlsRef.current.delete(url);
    URL.revokeObjectURL(url);
  }, []);

  const handleFrameLoad = useCallback(() => {
    const active = displayedUrlRef.current;
    for (const url of Array.from(staleBlobUrlsRef.current)) {
      if (url !== active) revokeUrl(url);
    }
  }, [revokeUrl]);

  const cancelInFlightDecode = useCallback(() => {
    decodeEpochRef.current += 1;
    pendingFrameRef.current = null;
    if (decodingRef.current) {
      const { img, url } = decodingRef.current;
      img.onload = null;
      img.onerror = null;
      decodingRef.current = null;
      revokeUrl(url);
    }
  }, [revokeUrl]);

  const clearDisplayedFrame = useCallback(() => {
    cancelInFlightDecode();
    displayedUrlRef.current = undefined;
    for (const url of Array.from(ownedBlobUrlsRef.current)) {
      URL.revokeObjectURL(url);
    }
    ownedBlobUrlsRef.current.clear();
    staleBlobUrlsRef.current.clear();
    setFrameUrl(undefined);
  }, [cancelInFlightDecode]);

  const handleDecodeFailure = useCallback(() => {
    if (disposedRef.current || stateRef.current.viewerStatus !== "live") return;
    clearDisplayedFrame();
    dispatchState({ type: "frame_cleared" });
    const now = Date.now();
    const cooldownMs = Math.min(
      RESYNC_MAX_COOLDOWN_MS,
      RESYNC_BASE_COOLDOWN_MS * 2 ** Math.max(0, Math.min(decodeFailureCountRef.current - 1, 2)),
    );
    const elapsed =
      lastResyncAtRef.current === undefined
        ? Number.POSITIVE_INFINITY
        : Math.max(0, now - lastResyncAtRef.current);
    if (elapsed >= cooldownMs) {
      clearPendingResync(false);
      if (streamRef.current?.requestResync()) {
        lastResyncAtRef.current = now;
        decodeFailureCountRef.current += 1;
      }
      return;
    }
    resyncPendingRef.current = true;
    if (resyncTimerRef.current === undefined) {
      const delayMs = Math.max(1, cooldownMs - elapsed);
      resyncTimerRef.current = window.setTimeout(() => {
        resyncTimerRef.current = undefined;
        if (
          disposedRef.current ||
          !resyncPendingRef.current ||
          !streamRef.current ||
          stateRef.current.viewerStatus !== "live"
        ) {
          resyncPendingRef.current = false;
          return;
        }
        resyncPendingRef.current = false;
        if (streamRef.current.requestResync()) {
          lastResyncAtRef.current = Date.now();
          decodeFailureCountRef.current += 1;
        }
      }, delayMs);
    }
  }, [clearDisplayedFrame, clearPendingResync, dispatchState]);

  const startDecode = useCallback(
    (frame: ViewerFrame, expectedDeviceId: string | undefined, epoch: number) => {
      if (disposedRef.current || decodeEpochRef.current !== epoch) return;
      if (frame.jpeg.byteLength === 0 || frame.jpeg.byteLength > PREVIEW_MAX_JPEG_BYTES) return;
      const bytes = new Uint8Array(frame.jpeg.byteLength);
      bytes.set(frame.jpeg);
      const blob = new Blob([bytes], { type: "image/jpeg" });
      const url = URL.createObjectURL(blob);
      ownedBlobUrlsRef.current.add(url);

      const img = new Image();
      decodingRef.current = { url, img, epoch, deviceId: expectedDeviceId };

      const finish = (ok: boolean) => {
        if (disposedRef.current || decodingRef.current?.url !== url || decodeEpochRef.current !== epoch) {
          revokeUrl(url);
          return;
        }
        decodingRef.current = null;
        const canDisplay =
          ok &&
          stateRef.current.viewerStatus === "live" &&
          stateRef.current.deviceId === expectedDeviceId;
        if (canDisplay) {
          clearPendingResync(true);
          const previous = displayedUrlRef.current;
          displayedUrlRef.current = url;
          if (previous && previous !== url) {
            staleBlobUrlsRef.current.add(previous);
          }
          setFrameUrl(url);
          dispatchState({
            type: "frame",
            frame,
            expectedDeviceId,
            checkDevice: true,
            now: Date.now(),
          });
          setDelayed(false);
        } else {
          revokeUrl(url);
          if (!ok && stateRef.current.viewerStatus === "live" && stateRef.current.deviceId === expectedDeviceId) {
            handleDecodeFailure();
          }
        }
        const next = pendingFrameRef.current;
        if (next) {
          pendingFrameRef.current = null;
          if (
            !disposedRef.current &&
            next.epoch === decodeEpochRef.current &&
            stateRef.current.viewerStatus === "live" &&
            stateRef.current.deviceId === next.deviceId
          ) {
            startDecode(next.frame, next.deviceId, next.epoch);
          }
        }
      };

      img.onload = () => finish(true);
      img.onerror = () => finish(false);
      img.src = url;
    },
    [clearPendingResync, dispatchState, handleDecodeFailure, revokeUrl],
  );

  const enqueueFrame = useCallback(
    (frame: ViewerFrame) => {
      if (disposedRef.current) return;
      if (stateRef.current.viewerStatus !== "live") return;
      if (frame.jpeg.byteLength === 0 || frame.jpeg.byteLength > PREVIEW_MAX_JPEG_BYTES) return;
      // 收到二进制帧即刷新活跃时间，避免解码耗时触发误报「画面延迟」
      dispatchState({ type: "activity", now: Date.now() });
      setDelayed(false);
      const expectedDeviceId = stateRef.current.deviceId;
      const epoch = decodeEpochRef.current;
      if (decodingRef.current) {
        // 解码进行中只保留最新一帧，直接丢弃中间帧
        pendingFrameRef.current = { frame, epoch, deviceId: expectedDeviceId };
        return;
      }
      startDecode(frame, expectedDeviceId, epoch);
    },
    [dispatchState, startDecode],
  );

  const cleanupResources = useCallback(() => {
    disposedRef.current = true;
    stopAttemptRef.current += 1;
    clearStopTimers();
    clearPendingResync(true);
    decodeEpochRef.current += 1;
    pendingFrameRef.current = null;
    if (decodingRef.current) {
      decodingRef.current.img.onload = null;
      decodingRef.current.img.onerror = null;
      decodingRef.current = null;
    }
    displayedUrlRef.current = undefined;
    for (const url of Array.from(ownedBlobUrlsRef.current)) {
      URL.revokeObjectURL(url);
    }
    ownedBlobUrlsRef.current.clear();
    staleBlobUrlsRef.current.clear();
  }, [clearPendingResync, clearStopTimers]);

  useEffect(() => {
    disposedRef.current = false;
    notifiedExpiredRef.current = false;
    awaitingAuthCheckRef.current = false;
    setVerifyingAuth(false);
    lastResyncAtRef.current = undefined;
    clearPendingResync(true);
    let unsubscribe: (() => void) | null = null;
    let delayTicker: number | undefined;

    const clearDelayTicker = () => {
      if (delayTicker !== undefined) {
        window.clearInterval(delayTicker);
        delayTicker = undefined;
      }
    };

    const clearAuthRetryTimer = () => {
      if (authRetryTimerRef.current !== undefined) {
        window.clearTimeout(authRetryTimerRef.current);
        authRetryTimerRef.current = undefined;
      }
      authRetryDeferredWhileHiddenRef.current = false;
    };

    const stopActiveStream = (markIdle: boolean) => {
      clearDelayTicker();
      clearPendingResync(true);
      if (unsubscribe) {
        unsubscribe();
        unsubscribe = null;
      }
      const active = streamRef.current;
      streamRef.current = null;
      if (active) {
        active.stop();
      }
      cancelInFlightDecode();
      if (markIdle && !isPreviewEnded(stateRef.current)) {
        dispatchState({ type: "link", phase: "idle", now: Date.now() });
        setDelayed(false);
      }
    };

    const versionKeyOf = (version: { loginGeneration: number; tokenVersion: number }) =>
      `${version.loginGeneration}:${version.tokenVersion}`;

    const enterDesktopAuthPending = (streamVersion: { loginGeneration: number; tokenVersion: number }, at: number) => {
      clearAuthRetryTimer();
      stopAttemptRef.current += 1;
      activeStopRequestIdRef.current = 0;
      clearStopTimers();
      clearPendingResync(true);
      stopActiveStream(false);
      clearDisplayedFrame();
      setStopError("");
      setDelayed(false);
      // Desktop client: immediately scrub frame & sensitive preview metadata AND clear stale stopping flags,
      // then wait for Daemon authority before ever marking ended/session_lost or showing "登录已失效".
      dispatchState({ type: "auth_pending", now: at });
      awaitingAuthCheckRef.current = true;
      setVerifyingAuth(true);
      const key = versionKeyOf(streamVersion);
      if (sameVersionAuthFailuresRef.current.key === key) {
        sameVersionAuthFailuresRef.current.count += 1;
      } else {
        sameVersionAuthFailuresRef.current = { key, count: 1 };
      }
      if (sameVersionAuthFailuresRef.current.count > AUTH_RETRY_MAX_SAME_VERSION) {
        setAuthRetryExhausted(true);
        return;
      }
      setAuthRetryExhausted(false);
      if (!notifiedExpiredRef.current) {
        notifiedExpiredRef.current = true;
        reportSuspectedAuthFailure(streamVersion, "nex-session-expired");
      }
    };

    const checkSession = onCheckSession ?? (!createSocket ? defaultCheckSession : undefined);

    const startActiveStream = () => {
      if (disposedRef.current || streamRef.current || isPreviewEnded(stateRef.current)) return;
      clearAuthRetryTimer();
      awaitingAuthCheckRef.current = false;
      setVerifyingAuth(false);
      setAuthRetryExhausted(false);
      const streamVersion = getSessionAuthVersion();
      const stream = new ComputerPreviewStream({
        taskId,
        createSocket,
        checkSession,
      });
      streamRef.current = stream;

      unsubscribe = stream.on((event) => {
        const at = Date.now();
        switch (event.type) {
          case "link":
            if (event.phase === "closed" && event.code === CLOSE_UNAUTHORIZED) {
              if (hasDesktopAuthAuthority()) {
                enterDesktopAuthPending(streamVersion, at);
                break;
              }
              stopAttemptRef.current += 1;
              activeStopRequestIdRef.current = 0;
              clearStopTimers();
              clearPendingResync(true);
              stopActiveStream(false);
              clearDisplayedFrame();
              setStopError("");
              setDelayed(false);
              dispatchState({ type: "link", phase: event.phase, code: event.code, now: at });
              if (!notifiedExpiredRef.current) {
                notifiedExpiredRef.current = true;
                reportSuspectedAuthFailure(streamVersion, "nex-session-expired");
              }
              break;
            }
            dispatchState({ type: "link", phase: event.phase, code: event.code, now: at });
            if (event.phase === "reconnecting" && event.code === CLOSE_TRY_AGAIN) {
              clearDisplayedFrame();
              setDelayed(false);
              break;
            }
            if (isPreviewEnded(stateRef.current)) {
              stopAttemptRef.current += 1;
              activeStopRequestIdRef.current = 0;
              clearStopTimers();
              clearPendingResync(true);
              clearDelayTicker();
              setStopError("");
              setDelayed(false);
              cancelInFlightDecode();
            }
            break;
          case "message": {
            const sessionLost =
              event.message.type === "state" &&
              event.message.status === "ended" &&
              event.message.reason === "session_lost";
            if (sessionLost && hasDesktopAuthAuthority()) {
              // Real Core sends `{ type: "state", status: "ended", reason: "session_lost" }` right before close(4401),
              // and stream.ts emits closed/1000 after ended: route this message into the exact same desktop pending-auth flow!
              enterDesktopAuthPending(streamVersion, at);
              break;
            }
            if (!sessionLost) {
              sameVersionAuthFailuresRef.current = { key: "", count: 0 };
              notifiedExpiredRef.current = false;
              setAuthRetryExhausted(false);
            }
            let clearsFrame = false;
            let cancelsDecode = false;
            if (event.message.type === "state") {
              const incomingDeviceId =
                event.message.deviceId && event.message.deviceId.length > 0
                  ? event.message.deviceId
                  : undefined;
              const deviceChanged = Boolean(
                incomingDeviceId && stateRef.current.deviceId && incomingDeviceId !== stateRef.current.deviceId,
              );
              const privacyPaused =
                event.message.status === "paused" &&
                (event.message.reason === "screen_locked" || event.message.reason === "permission");
              clearsFrame =
                deviceChanged ||
                event.message.status === "waiting" ||
                event.message.status === "unsupported" ||
                privacyPaused ||
                sessionLost;
              cancelsDecode =
                clearsFrame ||
                event.message.status === "paused" ||
                event.message.status === "ended";
            }
            dispatchState({ type: "message", message: event.message, now: at });
            if (clearsFrame) {
              clearDisplayedFrame();
            } else if (cancelsDecode) {
              cancelInFlightDecode();
            }
            if (isPreviewEnded(stateRef.current)) {
              stopAttemptRef.current += 1;
              activeStopRequestIdRef.current = 0;
              clearStopTimers();
              clearPendingResync(true);
              clearDelayTicker();
              setStopError("");
              setDelayed(false);
            } else if (event.message.type === "tick") {
              setDelayed(false);
            }
            break;
          }
          case "frame":
            sameVersionAuthFailuresRef.current = { key: "", count: 0 };
            notifiedExpiredRef.current = false;
            setAuthRetryExhausted(false);
            enqueueFrame(event.frame);
            break;
          case "frame_invalid":
            handleDecodeFailure();
            break;
        }
      });

      stream.start();

      delayTicker = window.setInterval(() => {
        setDelayed(isPreviewDelayed(stateRef.current, Date.now()));
      }, 1_000);
    };
    startStreamRef.current = startActiveStream;

    const hideViewer = () => {
      if (disposedRef.current) return;
      if (authRetryTimerRef.current !== undefined) {
        window.clearTimeout(authRetryTimerRef.current);
        authRetryTimerRef.current = undefined;
        authRetryDeferredWhileHiddenRef.current = true;
      }
      setIsHidden(true);
      clearDisplayedFrame();
      dispatchState({ type: "frame_cleared" });
      stopActiveStream(true);
    };

    const onVisibilityChange = () => {
      if (disposedRef.current) return;
      if (isDocumentHidden()) {
        hideViewer();
      } else {
        setIsHidden(false);
        if (!awaitingAuthCheckRef.current || authRetryDeferredWhileHiddenRef.current) {
          authRetryDeferredWhileHiddenRef.current = false;
          startActiveStream();
        }
      }
    };

    const onPageHide = () => {
      hideViewer();
    };

    const onSessionRotated = () => {
      if (disposedRef.current || !awaitingAuthCheckRef.current) return;
      const latestKey = versionKeyOf(getSessionAuthVersion());
      const failed = sameVersionAuthFailuresRef.current;
      // Truly newer session version/generation: recover immediately with zero artificial delay.
      if (!failed.key || latestKey !== failed.key) {
        clearAuthRetryTimer();
        sameVersionAuthFailuresRef.current = { key: "", count: 0 };
        notifiedExpiredRef.current = false;
        setAuthRetryExhausted(false);
        awaitingAuthCheckRef.current = false;
        setVerifyingAuth(false);
        if (!isDocumentHidden() && !isPreviewEnded(stateRef.current)) {
          startActiveStream();
        }
        return;
      }
      // Same-version `valid`: cap consecutive auto-retries and back off to avoid infinite check/reconnect loops.
      if (failed.count > AUTH_RETRY_MAX_SAME_VERSION) {
        clearAuthRetryTimer();
        setAuthRetryExhausted(true);
        return;
      }
      if (authRetryTimerRef.current !== undefined) return;
      const delayMs = AUTH_RETRY_BASE_DELAY_MS * (2 ** Math.max(0, failed.count - 1));
      authRetryTimerRef.current = window.setTimeout(() => {
        authRetryTimerRef.current = undefined;
        if (disposedRef.current || !awaitingAuthCheckRef.current || isPreviewEnded(stateRef.current)) return;
        if (isDocumentHidden()) {
          authRetryDeferredWhileHiddenRef.current = true;
          return;
        }
        notifiedExpiredRef.current = false;
        startActiveStream();
      }, delayMs);
    };

    const onSessionExpired = () => {
      if (disposedRef.current) return;
      clearAuthRetryTimer();
      sameVersionAuthFailuresRef.current = { key: "", count: 0 };
      awaitingAuthCheckRef.current = false;
      setVerifyingAuth(false);
      setAuthRetryExhausted(false);
      notifiedExpiredRef.current = true;
      stopAttemptRef.current += 1;
      activeStopRequestIdRef.current = 0;
      clearStopTimers();
      clearPendingResync(true);
      stopActiveStream(false);
      clearDisplayedFrame();
      setStopError("");
      setDelayed(false);
      dispatchState({ type: "link", phase: "closed", code: CLOSE_UNAUTHORIZED, now: Date.now() });
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }
    if (typeof window !== "undefined") {
      window.addEventListener("pagehide", onPageHide);
      window.addEventListener("nex-session-rotated", onSessionRotated);
      window.addEventListener("nex-session-expired", onSessionExpired);
    }
    if (isDocumentHidden()) {
      setIsHidden(true);
      clearDisplayedFrame();
      dispatchState({ type: "frame_cleared" });
      if (!isPreviewEnded(stateRef.current) && stateRef.current.linkPhase !== "idle") {
        dispatchState({ type: "link", phase: "idle", now: Date.now() });
      }
    } else {
      setIsHidden(false);
      startActiveStream();
    }

    return () => {
      clearAuthRetryTimer();
      startStreamRef.current = null;
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("pagehide", onPageHide);
        window.removeEventListener("nex-session-rotated", onSessionRotated);
        window.removeEventListener("nex-session-expired", onSessionExpired);
      }
      stopActiveStream(false);
      cleanupResources();
    };
  }, [
    taskId,
    createSocket,
    onCheckSession,
    enqueueFrame,
    handleDecodeFailure,
    cancelInFlightDecode,
    clearDisplayedFrame,
    clearPendingResync,
    clearStopTimers,
    cleanupResources,
    dispatchState,
  ]);

  // 点击标记按契约时长 PREVIEW_POINTER_MARK_MS 到期自动清除
  const pointerCallId = state.pointerMark?.callId;
  const pointerReceivedAt = state.pointerMark?.receivedAt;
  useEffect(() => {
    if (!pointerCallId || pointerReceivedAt === undefined) return;
    const remaining = Math.max(0, PREVIEW_POINTER_MARK_MS - (Date.now() - pointerReceivedAt));
    const timer = window.setTimeout(() => {
      dispatchState({ type: "clear_pointer_mark", callId: pointerCallId });
    }, remaining);
    return () => window.clearTimeout(timer);
  }, [dispatchState, pointerCallId, pointerReceivedAt]);

  useEffect(() => {
    setDelayed(isPreviewDelayed(state, Date.now()));
  }, [state]);

  const handleClose = useCallback(() => {
    streamRef.current?.stop();
    cleanupResources();
    onClose();
  }, [cleanupResources, onClose]);

  const handleReconnect = useCallback(() => {
    if (disposedRef.current || isPreviewEnded(stateRef.current)) return;
    if (authRetryTimerRef.current !== undefined) {
      window.clearTimeout(authRetryTimerRef.current);
      authRetryTimerRef.current = undefined;
    }
    authRetryDeferredWhileHiddenRef.current = false;
    sameVersionAuthFailuresRef.current = { key: "", count: 0 };
    awaitingAuthCheckRef.current = false;
    notifiedExpiredRef.current = false;
    setVerifyingAuth(false);
    setAuthRetryExhausted(false);
    if (!isDocumentHidden()) {
      startStreamRef.current?.();
    }
  }, []);

  const reconcileTerminalTask = useCallback(
    async (attempt: number): Promise<boolean> => {
      if (!onCheckTaskStatus && onCancelTask) return false;
      statusCheckAbortRef.current?.abort();
      const controller = new AbortController();
      statusCheckAbortRef.current = controller;
      let status: string | undefined;
      try {
        status = onCheckTaskStatus
          ? await onCheckTaskStatus(taskId)
          : await defaultCheckTaskStatus(taskId, controller.signal);
      } catch {
        return controller.signal.aborted;
      } finally {
        if (statusCheckAbortRef.current === controller) {
          statusCheckAbortRef.current = null;
        }
      }
      if (
        controller.signal.aborted ||
        disposedRef.current ||
        stopAttemptRef.current !== attempt ||
        stateRef.current.viewerStatus === "ended"
      ) {
        return true;
      }
      const reason = terminalEndReason(status);
      if (!reason) return false;
      dispatchState({
        type: "message",
        message: { type: "state", taskId, status: "ended", reason },
        now: Date.now(),
      });
      clearPendingResync(true);
      cancelInFlightDecode();
      setStopError("");
      setDelayed(false);
      streamRef.current?.stop();
      stopAttemptRef.current += 1;
      clearStopTimers();
      return true;
    },
    [cancelInFlightDecode, clearPendingResync, clearStopTimers, dispatchState, onCancelTask, onCheckTaskStatus, taskId],
  );

  const handleStop = useCallback(() => {
    if (disposedRef.current || stateRef.current.viewerStatus === "ended" || stateRef.current.isStopping) return;
    const attempt = ++stopAttemptRef.current;
    clearStopTimers();
    setStopError("");
    dispatchState({ type: "stopping", stopping: true, accepted: false });

    let requestTimedOut = false;
    let settled = false;

    const isAttemptStale = (targetAttempt: number) =>
      disposedRef.current || stopAttemptRef.current !== targetAttempt || stateRef.current.viewerStatus === "ended";

    const clearRequestTimer = () => {
      if (stopRequestTimerRef.current !== undefined) {
        window.clearTimeout(stopRequestTimerRef.current);
        stopRequestTimerRef.current = undefined;
      }
    };

    const startConfirmTimer = (confirmAttempt: number) => {
      const confirmTimeout = stopConfirmTimeoutMs ?? STOP_CONFIRM_TIMEOUT_MS;
      stopConfirmTimerRef.current = window.setTimeout(() => {
        stopConfirmTimerRef.current = undefined;
        if (isAttemptStale(confirmAttempt)) return;
        void reconcileTerminalTask(confirmAttempt).then((ended) => {
          if (ended || isAttemptStale(confirmAttempt)) return;
          dispatchState({ type: "stopping", stopping: false, accepted: false });
          setStopError("已发送停止请求，设备尚未确认停止，可重试。");
        });
      }, confirmTimeout);
    };

    const failStop = async (error: unknown, timedOut: boolean) => {
      if (isAttemptStale(attempt)) return;
      if (timedOut) {
        const ended = await reconcileTerminalTask(attempt);
        if (ended || isAttemptStale(attempt)) return;
      }
      dispatchState({ type: "stopping", stopping: false, accepted: false });
      setStopError(timedOut ? "停止请求超时，请重试" : userErrorText(error, "停止失败，请重试"));
    };

    const requestTimeout = stopRequestTimeoutMs ?? STOP_REQUEST_TIMEOUT_MS;
    stopRequestTimerRef.current = window.setTimeout(() => {
      stopRequestTimerRef.current = undefined;
      if (settled || isAttemptStale(attempt)) return;
      requestTimedOut = true;
      void failStop(undefined, true);
    }, requestTimeout);

    // 使用独立于视图卸载的传输期限 AbortController；同 taskId 在有效期内复用，到期后清理允许全新重试
    const entry = getOrStartStopRequest(taskId, onCancelTask);
    const requestId = entry.id;
    activeStopRequestIdRef.current = requestId;
    void entry.promise.then(
      () => {
        if (settled || entry.expired || isAttemptStale(attempt) || activeStopRequestIdRef.current !== requestId) return;
        settled = true;
        const confirmAttempt = requestTimedOut ? ++stopAttemptRef.current : attempt;
        if (requestTimedOut) {
          clearStopTimers();
          setStopError("");
        } else {
          clearRequestTimer();
        }
        dispatchState({ type: "stopping", stopping: true, accepted: true });
        startConfirmTimer(confirmAttempt);
      },
      (error: unknown) => {
        if (settled || requestTimedOut || isAttemptStale(attempt) || activeStopRequestIdRef.current !== requestId) return;
        settled = true;
        clearRequestTimer();
        void failStop(error, entry.expired);
      },
    );
  }, [
    clearStopTimers,
    dispatchState,
    onCancelTask,
    reconcileTerminalTask,
    stopConfirmTimeoutMs,
    stopRequestTimeoutMs,
    taskId,
  ]);

  const visiblePointer = activePointerMark(state, Date.now());

  return (
    <ComputerPreviewSurface
      state={state}
      frameUrl={frameUrl}
      delayed={delayed}
      pointerMark={visiblePointer}
      privacyMask={isHidden}
      verifyingAuth={verifyingAuth}
      authRetryExhausted={authRetryExhausted}
      stopError={stopError}
      onFrameLoad={handleFrameLoad}
      onFrameError={handleDecodeFailure}
      onReconnect={handleReconnect}
      onStop={handleStop}
      onClose={handleClose}
    />
  );
}
