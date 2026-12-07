import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type RefObject } from "react";
import { createPortal } from "react-dom";
import { ArrowUp, Check, Mic, X } from "lucide-react";
import { DICTATION_MAX_MS } from "../../../shared/dictation";
import { DictationRecording } from "./recording";
import { DictationAudioCache } from "./audio-context";
import "./dictation.css";

interface Props {
  field: RefObject<HTMLTextAreaElement | null>;
  change(value: string): void;
  error(message: string): void;
  disabled?: boolean;
  activeChange?(active: boolean): void;
  send?(): void;
  canSend?: boolean;
}

type Input = number | "keyboard" | "accessible";
type Phase = "idle" | "connecting" | "recording" | "finishing";
type Mode = "hold" | "handsfree" | "keyboard" | "accessible";

interface Session {
  recording: DictationRecording;
  input: Input;
  mode: Mode;
  editor: HTMLTextAreaElement;
  host: HTMLElement | null;
  original: string;
  selectionStart: number;
  selectionEnd: number;
  startedAt: number;
  startX: number;
  startY: number;
  released: boolean;
  sendAfter: boolean;
  final?: string;
}

const WAVE_BARS = 24;
const restingLevels = Array.from({ length: WAVE_BARS }, () => 0);
const barEnvelope = Array.from({ length: WAVE_BARS }, (_, i) => 0.45 + 0.55 * Math.sin((i / (WAVE_BARS - 1)) * Math.PI));
const cancelDistance = 64;
const tapDurationMs = 260;
const tapMovePx = 14;
const maxSeconds = Math.floor(DICTATION_MAX_MS / 1000);
const warnSeconds = maxSeconds - 20;

function formatElapsed(seconds: number) {
  const m = Math.floor(seconds / 60);
  const s = seconds % 60;
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

export function DictationButton({ field, change, error, disabled, activeChange, send, canSend = true }: Props) {
  const hold = useRef<Session | null>(null);
  const previewRef = useRef<HTMLDivElement>(null);
  const flashTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const pendingSend = useRef<{ editor: HTMLTextAreaElement; expected: string } | null>(null);
  const [audioCache] = useState(() => new DictationAudioCache());
  const [phase, setPhase] = useState<Phase>("idle");
  const [mode, setMode] = useState<Mode>("hold");
  const [cancelling, setCancelling] = useState(false);
  const [cancelProgress, setCancelProgress] = useState(0);
  const [levels, setLevels] = useState(restingLevels);
  const [preview, setPreview] = useState("");
  const [elapsed, setElapsed] = useState(0);
  const [host, setHost] = useState<HTMLElement | null>(null);
  const [sendTick, setSendTick] = useState(0);
  const callbacks = useRef({ change, error, activeChange, send });
  useLayoutEffect(() => { callbacks.current = { change, error, activeChange, send }; });

  function clear() {
    hold.current = null;
    setPhase("idle");
    setCancelling(false);
    setCancelProgress(0);
    setPreview("");
    setElapsed(0);
    setHost(null);
    callbacks.current.activeChange?.(false);
  }

  function cancel() {
    if (!hold.current) return;
    pendingSend.current = null;
    hold.current.recording.cancel();
    clear();
  }

  function flashHost(target: HTMLElement | null) {
    if (!target) return;
    clearTimeout(flashTimer.current);
    target.dataset.dictationFlash = "1";
    flashTimer.current = setTimeout(() => {
      delete target.dataset.dictationFlash;
      flashTimer.current = undefined;
    }, 850);
  }

  function complete(session: Session, text: string, sendAfter: boolean) {
    clear();
    const { editor } = session;
    if (!text.trim() || field.current !== editor) return;
    const value = editor.value;
    const unchanged = value === session.original;
    const start = unchanged ? session.selectionStart : editor.selectionStart;
    const end = unchanged ? session.selectionEnd : editor.selectionEnd;
    const next = value.slice(0, start) + text + value.slice(end);
    callbacks.current.change(next);
    if (sendAfter && next.trim()) {
      pendingSend.current = { editor, expected: next };
      setSendTick(tick => tick + 1);
      return;
    }
    flashHost(session.host);
    requestAnimationFrame(() => {
      if (field.current === editor && editor.value === next && !hold.current) {
        editor.focus();
        editor.setSelectionRange(start + text.length, start + text.length);
      }
    });
  }

  function release(discard: boolean, sendAfter = false) {
    const session = hold.current;
    if (!session || session.released) return;
    if (discard) { cancel(); return; }
    session.released = true;
    session.sendAfter = sendAfter;
    setCancelling(false);
    setCancelProgress(0);
    setPhase("finishing");
    if (session.final !== undefined) complete(session, session.final, sendAfter);
    else session.recording.stop();
  }

  // Trigger direct send strictly after React commits updated draft and dictating=false.
  useEffect(() => {
    const pending = pendingSend.current;
    if (!pending) return;
    pendingSend.current = null;
    if (hold.current || field.current !== pending.editor || pending.editor.value !== pending.expected) return;
    if (callbacks.current.send) callbacks.current.send();
    else pending.editor.form?.requestSubmit();
  }, [sendTick, field]);

  // Keep host composer's data-dictating state synchronized without leaving stale attributes.
  useLayoutEffect(() => {
    if (!host) return;
    if (phase === "idle") {
      delete host.dataset.dictating;
      return;
    }
    host.dataset.dictating = cancelling ? "cancelling" : phase === "finishing" ? "finishing" : "recording";
    return () => { delete host.dataset.dictating; };
  }, [host, phase, cancelling]);

  // Elapsed recording clock while listening.
  useEffect(() => {
    if (phase !== "connecting" && phase !== "recording") return;
    const timer = setInterval(() => setElapsed(sec => sec + 1), 1000);
    return () => clearInterval(timer);
  }, [phase]);

  // Keep live streaming transcript scrolled to the newest words.
  useEffect(() => {
    const box = previewRef.current;
    if (box) box.scrollTop = box.scrollHeight;
  }, [preview]);

  // Global lifecycle, Escape cancel, and window pointer tracking (so morphing never drops drag).
  useLayoutEffect(() => {
    const leave = () => { cancel(); audioCache.clear(); };
    const hidden = () => { if (document.hidden) leave(); };
    const escape = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && hold.current) {
        event.preventDefault();
        event.stopPropagation();
        cancel();
      }
    };
    const onKeyUp = (event: globalThis.KeyboardEvent) => {
      if ((event.key === " " || event.key === "Enter") && hold.current?.input === "keyboard" && !hold.current.released) {
        event.preventDefault();
        release(false, false);
      }
    };
    const onPointerMove = (event: globalThis.PointerEvent) => {
      const session = hold.current;
      if (!session || typeof session.input !== "number" || session.input !== event.pointerId || session.mode !== "hold" || session.released) return;
      const dy = session.startY - event.clientY;
      setCancelProgress(Math.max(0, Math.min(1, dy / cancelDistance)));
      setCancelling(dy >= cancelDistance);
    };
    const onPointerUp = (event: globalThis.PointerEvent) => {
      const session = hold.current;
      if (!session || typeof session.input !== "number" || session.input !== event.pointerId || session.mode !== "hold" || session.released) return;
      const dy = session.startY - event.clientY;
      if (dy >= cancelDistance) { cancel(); return; }
      const heldMs = performance.now() - session.startedAt;
      const moved = Math.hypot(event.clientX - session.startX, event.clientY - session.startY);
      if (heldMs < tapDurationMs && moved < tapMovePx) {
        session.mode = "handsfree";
        setMode("handsfree");
        setCancelling(false);
        setCancelProgress(0);
        return;
      }
      release(false, false);
    };
    const onPointerCancel = (event: globalThis.PointerEvent) => {
      const session = hold.current;
      if (!session || typeof session.input !== "number" || session.input !== event.pointerId || session.mode !== "hold" || session.released) return;
      cancel();
    };

    window.addEventListener("blur", leave);
    window.addEventListener("pagehide", leave);
    window.addEventListener("keydown", escape, true);
    window.addEventListener("keyup", onKeyUp, true);
    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", onPointerCancel);
    document.addEventListener("visibilitychange", hidden);
    return () => {
      window.removeEventListener("blur", leave);
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("keydown", escape, true);
      window.removeEventListener("keyup", onKeyUp, true);
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", onPointerCancel);
      document.removeEventListener("visibilitychange", hidden);
      clearTimeout(flashTimer.current);
      pendingSend.current = null;
      if (hold.current) {
        if (hold.current.host) delete hold.current.host.dataset.dictating;
        hold.current.recording.cancel();
        hold.current = null;
        callbacks.current.activeChange?.(false);
      }
      audioCache.clear();
    };
  }, [audioCache]);

  useLayoutEffect(() => { if (disabled) cancel(); }, [disabled]);

  function begin(input: Input, startX = 0, startY = 0) {
    const editor = field.current;
    if (disabled || hold.current || !editor) return;
    const composerHost = editor.closest<HTMLElement>("form, .group-compose");
    const initialMode: Mode = typeof input === "number" ? "hold" : input;
    const recording = new DictationRecording({
      ready: () => {
        if (hold.current?.recording === recording && !hold.current.released) {
          setPhase(current => (current === "connecting" ? "recording" : current));
        }
      },
      preview: text => {
        if (hold.current?.recording === recording && !hold.current.released) {
          setPhase(current => (current === "connecting" ? "recording" : current));
          setPreview(text);
        }
      },
      level: value => {
        if (hold.current?.recording === recording && !hold.current.released) {
          setLevels(history => [...history.slice(1), value]);
        }
      },
      done: (text, problem) => {
        const session = hold.current;
        if (session?.recording !== recording) return;
        if (problem) { clear(); callbacks.current.error(problem); return; }
        if (session.released) complete(session, text, session.sendAfter);
        else {
          session.final = text;
          if (text.trim()) setPreview(text);
        }
      },
    }, audioCache);
    hold.current = {
      recording, input, mode: initialMode, editor, host: composerHost,
      original: editor.value, selectionStart: editor.selectionStart, selectionEnd: editor.selectionEnd,
      startedAt: performance.now(), startX, startY, released: false, sendAfter: false,
    };
    setHost(composerHost);
    setLevels(restingLevels);
    setPreview("");
    setElapsed(0);
    setCancelling(false);
    setCancelProgress(0);
    setMode(initialMode);
    setPhase("connecting");
    callbacks.current.activeChange?.(true);
    void recording.start();
  }

  function pointerDown(event: PointerEvent<HTMLButtonElement>) {
    if (!event.isPrimary || event.button !== 0 || disabled || hold.current) return;
    event.preventDefault();
    begin(event.pointerId, event.clientX, event.clientY);
  }

  function key(event: KeyboardEvent<HTMLButtonElement>, down: boolean) {
    if (event.key !== " " && event.key !== "Enter") return;
    event.preventDefault();
    if (down && !event.repeat) begin("keyboard");
    if (!down && hold.current?.input === "keyboard") release(false, false);
  }

  const active = phase !== "idle";
  const finishing = phase === "finishing";
  const session = hold.current;
  const nearLimit = !finishing && elapsed >= warnSeconds;
  const remainSec = Math.max(0, maxSeconds - elapsed);
  const directSendSupported = canSend && Boolean(send || session?.editor.form);
  const statusLabel = cancelling
    ? "松开取消"
    : finishing
      ? "整理定稿中"
      : phase === "connecting"
        ? "连接中…"
        : "聆听中";
  const hint = cancelling
    ? "放手丢弃本次录音"
    : finishing
      ? "正在完成识别"
      : mode === "hold"
        ? "松开填入，上滑取消"
        : mode === "keyboard"
          ? "松开填入，Esc 取消"
          : "Esc 取消";

  const beforeCaret = session ? session.original.slice(0, session.selectionStart) : "";
  const afterCaret = session ? session.original.slice(session.selectionEnd) : "";

  const inlineSurface = active ? <>
    {mode === "hold" && !finishing && cancelProgress > 0.12 && (
      <div className="dictation-drag-pill" data-cancelling={cancelling || undefined} aria-hidden="true">
        <X size={13}/>
        <span>{cancelling ? "松开取消" : "上滑取消"}</span>
      </div>
    )}
    <div className="dictation-inline" role="region" aria-label="语音听写" data-phase={phase} data-cancelling={cancelling || undefined}>
      <div className="dictation-inline-head">
        <span className="dictation-status" role="status">
          <i className="dictation-dot" aria-hidden="true"/>
          <span className="dictation-status-text">{statusLabel}</span>
          <span className={`dictation-timer${nearLimit ? " is-limit" : ""}`}>
            {nearLimit ? `剩余 ${remainSec}s` : formatElapsed(elapsed)}
          </span>
        </span>
        <span className="dictation-hint">{hint}</span>
      </div>

      <div ref={previewRef} className="dictation-transcript">
        {preview ? <>
          {beforeCaret && <span className="dictation-existing">{beforeCaret}</span>}
          <span className="dictation-live">{preview}</span>
          {!finishing && <span className="dictation-caret" aria-hidden="true"/>}
          {afterCaret && <span className="dictation-existing">{afterCaret}</span>}
        </> : <>
          {beforeCaret && <span className="dictation-existing">{beforeCaret}</span>}
          <span className="dictation-placeholder">{phase === "connecting" ? "正在连接语音服务…" : "请开始说话…"}</span>
          {!finishing && <span className="dictation-caret" aria-hidden="true"/>}
          {afterCaret && <span className="dictation-existing">{afterCaret}</span>}
        </>}
      </div>

      <div className="dictation-inline-bar">
        <button type="button" className="dictation-btn-cancel" aria-label="取消听写" title="取消 (Esc)" onClick={cancel}>
          <X size={16} aria-hidden="true"/>
        </button>

        <div className="dictation-wave-track" aria-hidden="true">
          <div className="dictation-wave" data-connecting={phase === "connecting" || undefined}>
            {levels.map((level, i) => (
              <i key={i} style={{ height: `${Math.round(4 + 24 * level * barEnvelope[i])}px` }}/>
            ))}
          </div>
          {finishing && (
            <div className="dictation-shimmer">
              <span>正在整理定稿…</span>
            </div>
          )}
        </div>

        <button type="button" className="dictation-btn-draft" aria-label="填入草稿" title="完成并填入草稿" disabled={finishing} onClick={() => release(false, false)}>
          <Check size={14} aria-hidden="true"/>
          <span>填入</span>
        </button>

        {directSendSupported && (
          <button type="button" className="dictation-btn-send" aria-label="直接发送" title="完成并直接发送" disabled={finishing} onClick={() => release(false, true)}>
            <ArrowUp size={17} aria-hidden="true"/>
          </button>
        )}
      </div>
    </div>
  </> : null;

  return <span className="dictation-control">
    <button
      type="button"
      className="dictation-key"
      aria-label={finishing ? "等待识别结果" : active ? "结束听写" : "语音输入"}
      title="点击免手扶听写，或按住说话"
      aria-pressed={active && !finishing}
      aria-busy={finishing}
      disabled={disabled || finishing}
      onPointerDown={pointerDown}
      onContextMenu={event => event.preventDefault()}
      onKeyDown={event => key(event, true)}
      onKeyUp={event => key(event, false)}
      onClick={event => {
        if (event.detail !== 0) return;
        if (hold.current?.input === "accessible") release(false, false);
        else begin("accessible");
      }}
    >
      <Mic size={17} aria-hidden="true"/>
    </button>
    {inlineSurface && (host ? createPortal(inlineSurface, host) : inlineSurface)}
  </span>;
}
