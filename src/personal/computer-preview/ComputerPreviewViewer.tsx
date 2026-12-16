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
import { PREVIEW_POINTER_MARK_MS, type ViewerFrame } from "../../../shared/computer-preview";
import { api } from "../api";
import {
  activePointerMark,
  createComputerPreviewState,
  isPreviewDelayed,
  isPreviewEnded,
  placeholderSpec,
  reduceComputerPreviewState,
  shouldDimPreviewFrame,
  statusPillSpec,
  windowSubtitle,
  type ComputerPreviewState,
  type ComputerPreviewStepStatus,
  type PlaceholderIconKind,
  type PointerMark,
} from "./state";
import { ComputerPreviewStream, type SocketLike } from "./stream";
import "./computer-preview.css";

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
  stopError?: string;
  onFrameLoad?: () => void;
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
  stopError,
  onFrameLoad,
  onStop,
  onClose,
}: ComputerPreviewSurfaceProps) {
  const closeButtonRef = useRef<HTMLButtonElement>(null);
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
        const focusables = [closeButtonRef.current, actionButtonRef.current].filter(
          (el): el is HTMLButtonElement => Boolean(el && !el.disabled),
        );
        if (focusables.length === 0) return;
        event.preventDefault();
        const index = focusables.indexOf(document.activeElement as HTMLButtonElement);
        const next = focusables[(index + (event.shiftKey ? -1 : 1) + focusables.length) % focusables.length];
        next?.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      previous?.focus();
    };
  }, []);

  const hasImage = Boolean(frameUrl);
  const ended = isPreviewEnded(state);
  const dimFrame = hasImage && shouldDimPreviewFrame(state);
  const pill = statusPillSpec(state, delayed);
  const placeholder = placeholderSpec(state, hasImage);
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

        {dimFrame ? (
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
              aria-label={state.isStopping ? "正在停止" : "停止"}
              onClick={onStop}
            >
              {state.isStopping ? (
                <>
                  <Loader2 size={16} className="cpv-spin" aria-hidden="true" />
                  <span>正在停止…</span>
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
  onClose: () => void;
  onCancelTask?: (taskId: string) => Promise<unknown>;
  createSocket?: (url: string) => SocketLike;
}

export function ComputerPreviewViewer({
  taskId,
  deviceId,
  deviceName,
  onClose,
  onCancelTask,
  createSocket,
}: ComputerPreviewViewerProps) {
  const [state, dispatch] = useReducer(
    reduceComputerPreviewState,
    { taskId, deviceId, deviceName },
    (init) => createComputerPreviewState(init),
  );
  const [frameUrl, setFrameUrl] = useState<string | undefined>(undefined);
  const [delayed, setDelayed] = useState(false);
  const [stopError, setStopError] = useState("");

  const stateRef = useRef(state);
  stateRef.current = state;

  // 仅保留最新帧的离线解码控制与 blob URL 生命周期管理
  const ownedBlobUrlsRef = useRef(new Set<string>());
  const staleBlobUrlsRef = useRef(new Set<string>());
  const displayedUrlRef = useRef<string | undefined>(undefined);
  const decodingRef = useRef<{ url: string; img: HTMLImageElement } | null>(null);
  const pendingFrameRef = useRef<ViewerFrame | null>(null);
  const disposedRef = useRef(false);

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

  const startDecode = useCallback(
    (frame: ViewerFrame) => {
      if (disposedRef.current) return;
      const bytes = new Uint8Array(frame.jpeg.byteLength);
      bytes.set(frame.jpeg);
      const blob = new Blob([bytes], { type: "image/jpeg" });
      const url = URL.createObjectURL(blob);
      ownedBlobUrlsRef.current.add(url);

      const img = new Image();
      decodingRef.current = { url, img };

      const finish = (ok: boolean) => {
        if (disposedRef.current || decodingRef.current?.url !== url) {
          revokeUrl(url);
          return;
        }
        decodingRef.current = null;
        if (ok) {
          const previous = displayedUrlRef.current;
          displayedUrlRef.current = url;
          if (previous && previous !== url) {
            staleBlobUrlsRef.current.add(previous);
          }
          setFrameUrl(url);
          dispatch({ type: "frame", frame, now: Date.now() });
          setDelayed(false);
        } else {
          revokeUrl(url);
        }
        const next = pendingFrameRef.current;
        if (next) {
          pendingFrameRef.current = null;
          startDecode(next);
        }
      };

      img.onload = () => finish(true);
      img.onerror = () => finish(false);
      img.src = url;
    },
    [revokeUrl],
  );

  const enqueueFrame = useCallback(
    (frame: ViewerFrame) => {
      if (disposedRef.current) return;
      // 收到二进制帧即刷新活跃时间，避免解码耗时触发误报「画面延迟」
      dispatch({ type: "activity", now: Date.now() });
      setDelayed(false);
      if (decodingRef.current) {
        // 解码进行中只保留最新一帧，直接丢弃中间帧
        pendingFrameRef.current = frame;
        return;
      }
      startDecode(frame);
    },
    [startDecode],
  );

  const cleanupResources = useCallback(() => {
    disposedRef.current = true;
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
  }, []);

  const streamRef = useRef<ComputerPreviewStream | null>(null);

  useEffect(() => {
    disposedRef.current = false;
    const stream = new ComputerPreviewStream({
      taskId,
      createSocket,
    });
    streamRef.current = stream;

    const unsubscribe = stream.on((event) => {
      const at = Date.now();
      switch (event.type) {
        case "link":
          dispatch({ type: "link", phase: event.phase, code: event.code, now: at });
          break;
        case "message":
          dispatch({ type: "message", message: event.message, now: at });
          if (event.message.type === "tick") {
            setDelayed(false);
          }
          break;
        case "frame":
          enqueueFrame(event.frame);
          break;
      }
    });

    stream.start();

    const delayTicker = window.setInterval(() => {
      setDelayed(isPreviewDelayed(stateRef.current, Date.now()));
    }, 1_000);

    return () => {
      window.clearInterval(delayTicker);
      unsubscribe();
      stream.stop();
      streamRef.current = null;
      cleanupResources();
    };
  }, [taskId, createSocket, enqueueFrame, cleanupResources]);

  // 点击标记按契约时长 PREVIEW_POINTER_MARK_MS 到期自动清除
  const pointerCallId = state.pointerMark?.callId;
  const pointerReceivedAt = state.pointerMark?.receivedAt;
  useEffect(() => {
    if (!pointerCallId || pointerReceivedAt === undefined) return;
    const remaining = Math.max(0, PREVIEW_POINTER_MARK_MS - (Date.now() - pointerReceivedAt));
    const timer = window.setTimeout(() => {
      dispatch({ type: "clear_pointer_mark", callId: pointerCallId });
    }, remaining);
    return () => window.clearTimeout(timer);
  }, [pointerCallId, pointerReceivedAt]);

  useEffect(() => {
    setDelayed(isPreviewDelayed(state, Date.now()));
  }, [state]);

  const handleClose = useCallback(() => {
    streamRef.current?.stop();
    cleanupResources();
    onClose();
  }, [cleanupResources, onClose]);

  const handleStop = useCallback(() => {
    if (stateRef.current.viewerStatus === "ended" || stateRef.current.isStopping) return;
    setStopError("");
    dispatch({ type: "stopping", stopping: true });
    const cancel = onCancelTask ?? ((id: string) => api("cancel", { taskId: id }));
    void cancel(taskId).catch((error: unknown) => {
      if (disposedRef.current || stateRef.current.viewerStatus === "ended") return;
      dispatch({ type: "stopping", stopping: false });
      const message = error instanceof Error && error.message.trim() ? error.message : "停止失败，请重试";
      setStopError(message);
    });
  }, [onCancelTask, taskId]);

  const visiblePointer = activePointerMark(state, Date.now());

  return (
    <ComputerPreviewSurface
      state={state}
      frameUrl={frameUrl}
      delayed={delayed}
      pointerMark={visiblePointer}
      stopError={stopError}
      onFrameLoad={handleFrameLoad}
      onStop={handleStop}
      onClose={handleClose}
    />
  );
}
