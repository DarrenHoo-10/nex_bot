import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type PointerEvent, type RefObject } from "react";
import { createPortal } from "react-dom";
import { ArrowUp, AudioLines, Mic, X } from "lucide-react";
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
  /** Enable press-to-talk on the empty unfocused textarea on touch devices. */
  holdField?: boolean;
  /** Windows popup uses tap-to-dictate and hold-to-insert, with explicit send. */
  floating?: boolean;
}

type Input = number | "keyboard" | "accessible";
type Phase = "idle" | "recording" | "finishing" | "editing";
type Zone = "edit" | "cancel" | "send";
type ReleaseAction = "edit" | "send" | "draft";

interface Session {
  recording: DictationRecording;
  input: Input;
  editor: HTMLTextAreaElement;
  host: HTMLElement | null;
  captureEl: HTMLElement | null;
  fromField: boolean;
  handsFree: boolean;
  overlay: boolean;
  allowTapUpgrade: boolean;
  holdTimer?: ReturnType<typeof setTimeout>;
  original: string;
  selectionStart: number;
  selectionEnd: number;
  lastAppliedDraft?: string;
  draftDiverged: boolean;
  startedAt: number;
  startX: number;
  startY: number;
  maxMove: number;
  zone: Zone;
  releaseAction?: ReleaseAction;
  editTouched: boolean;
  preview: string;
  final?: string;
}

interface PendingFieldHold {
  pointerId: number;
  startX: number;
  startY: number;
  lastX: number;
  lastY: number;
  timer: ReturnType<typeof setTimeout>;
}

const interruptedMessage = "录音已中断，请重新按住说话";
const tapInterruptedMessage = "听写已中断，请重试";
const noSpeechMessage = "未识别到语音，请重试";
const shortTapMs = 180;
const holdPromoteMs = 260;
const shortTapMovePx = 14;
const fieldHoldDelayMs = 180;
const pillHitPadPx = 18;
const waitingMicMs = 600;
const slowConnectMs = 1800;
const speechLevelThreshold = 0.12;
const waveWeights = [0.46, 0.82, 1, 0.76, 0.5];
const maxSeconds = Math.floor(DICTATION_MAX_MS / 1000);
const warnSeconds = maxSeconds - 20;

function isTouchPrimary() {
  if (typeof window === "undefined") return false;
  const bridge = (window as unknown as { nex?: { platform?: string } }).nex;
  return bridge?.platform === "android" || Boolean(window.matchMedia?.("(pointer: coarse)")?.matches);
}

function haptic(ms = 12) {
  try { navigator.vibrate?.(ms); } catch { /* Optional tactile cue. */ }
}

export function DictationButton({ field, change, error, disabled, activeChange, send, canSend = true, holdField = true, floating = false }: Props) {
  const hold = useRef<Session | null>(null);
  const fieldHold = useRef<PendingFieldHold | null>(null);
  const suppressFieldClick = useRef(false);
  const previewRef = useRef<HTMLDivElement>(null);
  const editInputRef = useRef<HTMLTextAreaElement>(null);
  const cancelPillRef = useRef<HTMLDivElement>(null);
  const sendPillRef = useRef<HTMLDivElement>(null);
  const flashTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const pendingSend = useRef<{ editor: HTMLTextAreaElement; expected: string } | null>(null);
  const [audioCache] = useState(() => new DictationAudioCache());
  const [phase, setPhase] = useState<Phase>("idle");
  const [handsFree, setHandsFree] = useState(false);
  const [overlayOpen, setOverlayOpen] = useState(false);
  const [dragZone, setZone] = useState<Zone>("edit");
  const [editError, setEditError] = useState("");
  const [micReady, setMicReady] = useState(false);
  const [serviceReady, setServiceReady] = useState(false);
  const [heardSpeech, setHeardSpeech] = useState(false);
  const [waitingMic, setWaitingMic] = useState(false);
  const [slowConnect, setSlowConnect] = useState(false);
  const [level, setLevel] = useState(0);
  const [preview, setPreview] = useState("");
  const [editText, setEditText] = useState("");
  const [elapsed, setElapsed] = useState(0);
  const [sendTick, setSendTick] = useState(0);
  const [touchPrimary] = useState(isTouchPrimary);
  const [fieldIdle, setFieldIdle] = useState(false);
  const [composerHost, setComposerHost] = useState<HTMLElement | null>(null);
  const [fieldBox, setFieldBox] = useState<{ top: number; left: number; width: number; height: number } | null>(null);
  const callbacks = useRef({ change, error, activeChange, send, canSend });
  useLayoutEffect(() => { callbacks.current = { change, error, activeChange, send, canSend }; });

  function clearHoldTimer(session: Session | null) {
    if (!session?.holdTimer) return;
    clearTimeout(session.holdTimer);
    session.holdTimer = undefined;
  }

  function clearFieldHold() {
    if (!fieldHold.current) return;
    clearTimeout(fieldHold.current.timer);
    fieldHold.current = null;
  }

  function releasePointer(session: Session | null) {
    if (!session || typeof session.input !== "number" || !session.captureEl) return;
    try {
      if (session.captureEl.hasPointerCapture?.(session.input)) {
        session.captureEl.releasePointerCapture(session.input);
      }
    } catch { /* Pointer already released. */ }
    session.captureEl = null;
  }

  function clear() {
    clearHoldTimer(hold.current);
    clearFieldHold();
    releasePointer(hold.current);
    hold.current = null;
    setPhase("idle");
    setHandsFree(false);
    setOverlayOpen(false);
    setZone("edit");
    setEditError("");
    setMicReady(false);
    setServiceReady(false);
    setHeardSpeech(false);
    setWaitingMic(false);
    setSlowConnect(false);
    setLevel(0);
    setPreview("");
    setEditText("");
    setElapsed(0);
    callbacks.current.activeChange?.(false);
  }

  function syncLiveDraft(session: Session, text: string) {
    if (!session.handsFree || session.draftDiverged || field.current !== session.editor) return;
    const expected = session.lastAppliedDraft ?? session.original;
    if (session.editor.value !== expected) {
      session.draftDiverged = true;
      return;
    }
    const next = session.original.slice(0, session.selectionStart) + text + session.original.slice(session.selectionEnd);
    session.lastAppliedDraft = next;
    callbacks.current.change(next);
  }

  function rollbackLiveDraft(session: Session | null) {
    if (!session || !session.handsFree || session.draftDiverged || session.lastAppliedDraft === undefined) return;
    if (field.current === session.editor && session.editor.value === session.lastAppliedDraft) {
      callbacks.current.change(session.original);
    }
    session.lastAppliedDraft = undefined;
  }

  function promoteToOverlay(session: Session) {
    if (hold.current !== session || session.releaseAction || session.handsFree || session.overlay) return;
    clearHoldTimer(session);
    session.overlay = true;
    setOverlayOpen(true);
  }

  function completeHandsFree(session: Session, text: string) {
    const resolved = text.trim() ? text : session.preview;
    const { editor, original, selectionStart, selectionEnd, lastAppliedDraft, draftDiverged, host } = session;
    if (!resolved.trim()) {
      rollbackLiveDraft(session);
      clear();
      callbacks.current.error(noSpeechMessage);
      return;
    }
    clear();
    if (field.current !== editor) return;
    const expected = lastAppliedDraft ?? original;
    if (!draftDiverged && editor.value === expected) {
      const next = original.slice(0, selectionStart) + resolved + original.slice(selectionEnd);
      callbacks.current.change(next);
      flashHost(host);
      requestAnimationFrame(() => {
        if (field.current === editor && editor.value === next && !hold.current) {
          editor.focus();
          editor.setSelectionRange(selectionStart + resolved.length, selectionStart + resolved.length);
        }
      });
    } else {
      flashHost(host);
    }
  }

  function enterHandsFree(session: Session) {
    clearHoldTimer(session);
    releasePointer(session);
    session.handsFree = true;
    session.allowTapUpgrade = false;
    session.input = "accessible";
    session.zone = "edit";
    setZone("edit");
    setHandsFree(true);
    haptic(10);
    if (session.final !== undefined) {
      completeHandsFree(session, session.final);
      return;
    }
    if (session.preview.trim()) {
      syncLiveDraft(session, session.preview);
    }
  }

  function cancelSession(rollback: boolean) {
    clearFieldHold();
    if (!hold.current) return;
    pendingSend.current = null;
    if (rollback) rollbackLiveDraft(hold.current);
    hold.current.recording.cancel();
    clear();
  }

  function cancel() {
    cancelSession(true);
  }

  function interrupt() {
    const session = hold.current;
    if (!session) {
      clearFieldHold();
      return;
    }
    if (session.handsFree) {
      const keepLive = Boolean(session.lastAppliedDraft !== undefined && session.preview.trim());
      cancelSession(!keepLive);
      if (!keepLive) callbacks.current.error(tapInterruptedMessage);
      return;
    }
    cancelSession(false);
    if (session.zone !== "cancel") callbacks.current.error(interruptedMessage);
  }

  function markEdited() {
    const session = hold.current;
    if (session?.releaseAction !== "edit") return;
    session.editTouched = true;
    setEditError("");
  }

  function commitEdit(send: boolean) {
    const session = hold.current;
    if (session?.releaseAction !== "edit" || !editText.trim() || (send && !canDirectSend(session))) return;
    complete(session, editText, send);
    if (session.final === undefined) session.recording.cancel();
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
    if (field.current !== editor) return;
    if (!text.trim()) {
      callbacks.current.error(session.releaseAction === "draft" && !floating ? interruptedMessage : noSpeechMessage);
      return;
    }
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

  function canDirectSend(session: Session | null) {
    return callbacks.current.canSend && Boolean(callbacks.current.send || session?.editor.form);
  }

  function release(action: ReleaseAction = "edit") {
    const session = hold.current;
    if (!session || session.releaseAction) return;
    clearHoldTimer(session);
    releasePointer(session);
    if (session.handsFree) {
      session.releaseAction = "draft";
      if (session.final !== undefined) {
        completeHandsFree(session, session.final);
        return;
      }
      setPhase("finishing");
      session.recording.stop();
      return;
    }
    session.releaseAction = action === "send" && !canDirectSend(session) ? (floating ? "draft" : "edit") : action;
    setZone(session.releaseAction === "send" ? "send" : "edit");
    if (session.releaseAction === "edit") {
      setEditText(session.final?.trim() ? session.final : session.preview);
      if (session.final !== undefined && !session.preview.trim()) setEditError(noSpeechMessage);
      setPhase("editing");
    } else if (session.final !== undefined) {
      complete(session, session.final, session.releaseAction === "send");
      return;
    } else {
      setPhase("finishing");
    }
    if (session.final === undefined) session.recording.stop();
  }

  function resolveZone(session: Session, clientX: number, clientY: number): Zone {
    const dy = session.startY - clientY;
    const dx = clientX - session.startX;
    // With the keyboard up, a pill can appear under the finger that started the hold.
    if (Math.hypot(dx, dy) < shortTapMovePx) return "edit";
    const hits = (pill: HTMLElement | null) => {
      const rect = pill?.getBoundingClientRect();
      return rect && rect.width > 0 && rect.height > 0
        && clientX >= rect.left - pillHitPadPx && clientX <= rect.right + pillHitPadPx
        && clientY >= rect.top - pillHitPadPx && clientY <= rect.bottom + pillHitPadPx;
    };
    if (hits(cancelPillRef.current)) return "cancel";
    return hits(sendPillRef.current) && canDirectSend(session) ? "send" : "edit";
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

  // Keep touch-only idle field press-to-talk synced with the textarea's focus and empty state.
  useEffect(() => {
    if (!touchPrimary || !holdField) {
      setFieldIdle(false);
      setComposerHost(null);
      return;
    }
    const editor = field.current;
    if (!editor) {
      setFieldIdle(false);
      setComposerHost(null);
      return;
    }
    const host = editor.closest<HTMLElement>("form, .group-compose");
    setComposerHost(host);
    const sync = () => {
      const empty = !editor.value.length;
      const focused = document.activeElement === editor;
      setFieldIdle(!disabled && !editor.disabled && !editor.readOnly && empty && !focused);
    };
    const preventConsumedTap = (event: MouseEvent) => {
      if (suppressFieldClick.current && event.detail !== 0) event.preventDefault();
    };
    sync();
    editor.addEventListener("focus", sync);
    editor.addEventListener("blur", sync);
    editor.addEventListener("input", sync);
    editor.addEventListener("pointerdown", fieldPointerDown);
    editor.addEventListener("mousedown", preventConsumedTap);
    editor.addEventListener("click", preventConsumedTap);
    const frame = requestAnimationFrame(sync);
    return () => {
      cancelAnimationFrame(frame);
      editor.removeEventListener("focus", sync);
      editor.removeEventListener("blur", sync);
      editor.removeEventListener("input", sync);
      editor.removeEventListener("pointerdown", fieldPointerDown);
      editor.removeEventListener("mousedown", preventConsumedTap);
      editor.removeEventListener("click", preventConsumedTap);
    };
  }, [touchPrimary, holdField, disabled, field, phase]);

  // Also refresh idle state whenever React updates the controlled textarea value.
  useEffect(() => {
    if (!touchPrimary || !holdField) return;
    const editor = field.current;
    if (!editor) return;
    const empty = !editor.value.length;
    const focused = document.activeElement === editor;
    setFieldIdle(!disabled && !editor.disabled && !editor.readOnly && empty && !focused);
  });

  // Mark composer host when idle press-to-talk bar is active and mirror the textarea bounds.
  useLayoutEffect(() => {
    if (!composerHost) { setFieldBox(null); return; }
    const editor = field.current;
    const showFieldBar = touchPrimary && holdField && fieldIdle && phase === "idle" && !disabled && Boolean(editor);
    if (!showFieldBar || !editor) {
      delete composerHost.dataset.dictationFieldBar;
      setFieldBox(null);
      return;
    }
    composerHost.dataset.dictationFieldBar = "1";
    const measure = () => {
      const hostRect = composerHost.getBoundingClientRect();
      const editorRect = editor.getBoundingClientRect();
      if (editorRect.width > 0 && editorRect.height > 0) {
        setFieldBox({
          top: editorRect.top - hostRect.top,
          left: editorRect.left - hostRect.left,
          width: editorRect.width,
          height: editorRect.height,
        });
      }
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(editor);
    observer?.observe(composerHost);
    window.addEventListener("resize", measure);
    return () => {
      delete composerHost.dataset.dictationFieldBar;
      observer?.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [composerHost, touchPrimary, holdField, fieldIdle, phase, disabled, field]);

  // Elapsed recording clock while listening.
  useEffect(() => {
    if (phase !== "recording") return;
    const timer = setInterval(() => setElapsed(sec => sec + 1), 1000);
    return () => clearInterval(timer);
  }, [phase]);

  // Only surface a weak status cue if mic startup or upstream handshake takes noticeably long.
  useEffect(() => {
    if (phase !== "recording") {
      setWaitingMic(false);
      setSlowConnect(false);
      return;
    }
    if (!micReady) {
      setSlowConnect(false);
      const timer = setTimeout(() => setWaitingMic(true), waitingMicMs);
      return () => clearTimeout(timer);
    }
    setWaitingMic(false);
    if (serviceReady) {
      setSlowConnect(false);
      return;
    }
    const timer = setTimeout(() => setSlowConnect(true), slowConnectMs);
    return () => clearTimeout(timer);
  }, [phase, micReady, serviceReady]);

  // Keep live streaming transcript scrolled to the newest words.
  useEffect(() => {
    const box = previewRef.current;
    if (box) box.scrollTop = box.scrollHeight;
  }, [preview]);

  useLayoutEffect(() => {
    const box = editInputRef.current;
    if (phase !== "editing" || !box) return;
    box.focus();
    box.setSelectionRange(box.value.length, box.value.length);
  }, [phase]);

  // Global lifecycle, Escape cancel, and window pointer tracking for the full-screen overlay.
  useLayoutEffect(() => {
    const leave = () => { cancel(); audioCache.clear(); };
    const hidden = () => {
      if (!document.hidden) return;
      if (hold.current?.releaseAction !== "edit") interrupt();
      audioCache.clear();
    };
    const onBlur = () => {
      if (document.hidden) { hidden(); return; }
      clearFieldHold();
      // If a system permission prompt steals focus while holding, release the dark backdrop
      // so the permission dialog stays unobstructed; Android still completes the grant.
      if (hold.current?.recording.awaitingPermission && !hold.current.releaseAction) interrupt();
    };
    const onContextMenu = (event: Event) => {
      if ((hold.current && hold.current.releaseAction !== "edit") || fieldHold.current) event.preventDefault();
    };
    const escape = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && hold.current) {
        event.preventDefault();
        event.stopPropagation();
        cancel();
      }
    };
    const onKeyUp = (event: globalThis.KeyboardEvent) => {
      if ((event.key === " " || event.key === "Enter") && hold.current?.input === "keyboard" && !hold.current.releaseAction) {
        event.preventDefault();
        release();
      }
    };
    const onPointerMove = (event: globalThis.PointerEvent) => {
      const pendingField = fieldHold.current;
      if (pendingField && pendingField.pointerId === event.pointerId) {
        pendingField.lastX = event.clientX;
        pendingField.lastY = event.clientY;
        if (Math.hypot(event.clientX - pendingField.startX, event.clientY - pendingField.startY) >= shortTapMovePx) {
          clearFieldHold();
        }
      }
      const session = hold.current;
      if (!session || typeof session.input !== "number" || session.input !== event.pointerId || session.releaseAction) return;
      const moved = Math.hypot(event.clientX - session.startX, event.clientY - session.startY);
      session.maxMove = Math.max(session.maxMove, moved);
      if (!floating && !session.handsFree && !session.overlay) {
        if (moved < shortTapMovePx) return;
        promoteToOverlay(session);
      }
      const nextZone = resolveZone(session, event.clientX, event.clientY);
      if (nextZone !== session.zone) {
        session.zone = nextZone;
        setZone(nextZone);
        haptic(12);
      }
    };
    const onPointerUp = (event: globalThis.PointerEvent) => {
      const pendingField = fieldHold.current;
      if (pendingField && pendingField.pointerId === event.pointerId) {
        clearFieldHold();
        return;
      }
      const session = hold.current;
      if (!session || typeof session.input !== "number" || session.input !== event.pointerId || session.releaseAction) return;
      if (floating) {
        if (performance.now() - session.startedAt < 300) {
          releasePointer(session);
          session.input = "accessible";
        } else release("draft");
        return;
      }
      if (session.allowTapUpgrade && !session.overlay && !session.handsFree) {
        const heldMs = performance.now() - session.startedAt;
        const moved = Math.max(session.maxMove, Math.hypot(event.clientX - session.startX, event.clientY - session.startY));
        if (heldMs < holdPromoteMs && moved < shortTapMovePx) {
          enterHandsFree(session);
          return;
        }
        promoteToOverlay(session);
      }
      if (session.fromField) event.preventDefault();
      const finalZone = resolveZone(session, event.clientX, event.clientY);
      session.zone = finalZone;
      if (finalZone === "cancel") { cancel(); return; }
      const heldMs = performance.now() - session.startedAt;
      const moved = Math.max(session.maxMove, Math.hypot(event.clientX - session.startX, event.clientY - session.startY));
      if (finalZone === "edit" && heldMs < shortTapMs && moved < shortTapMovePx && !session.final?.trim() && !session.preview.trim()) {
        cancel();
        if (session.fromField && field.current === session.editor && !session.editor.readOnly && !session.editor.disabled) {
          session.editor.focus({ preventScroll: true });
        }
        return;
      }
      release(finalZone);
    };
    const onPointerCancel = (event: globalThis.PointerEvent) => {
      const pendingField = fieldHold.current;
      if (pendingField && pendingField.pointerId === event.pointerId) {
        clearFieldHold();
      }
      const session = hold.current;
      if (!session || typeof session.input !== "number" || session.input !== event.pointerId || session.releaseAction) return;
      if (floating || session.zone === "cancel" || document.hidden || session.recording.awaitingPermission) {
        interrupt();
        return;
      }
      if (session.allowTapUpgrade && !session.overlay && !session.handsFree) {
        const heldMs = performance.now() - session.startedAt;
        const moved = Math.max(session.maxMove, Math.hypot(event.clientX - session.startX, event.clientY - session.startY));
        if (heldMs < holdPromoteMs && moved < shortTapMovePx) {
          enterHandsFree(session);
          return;
        }
        promoteToOverlay(session);
      }
      // A system interruption is not an explicit release on Send.
      release("draft");
    };

    window.addEventListener("blur", onBlur);
    window.addEventListener("pagehide", leave);
    window.addEventListener("contextmenu", onContextMenu, true);
    window.addEventListener("keydown", escape, true);
    window.addEventListener("keyup", onKeyUp, true);
    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", onPointerCancel);
    document.addEventListener("visibilitychange", hidden);
    return () => {
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("contextmenu", onContextMenu, true);
      window.removeEventListener("keydown", escape, true);
      window.removeEventListener("keyup", onKeyUp, true);
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", onPointerCancel);
      document.removeEventListener("visibilitychange", hidden);
      clearTimeout(flashTimer.current);
      clearFieldHold();
      pendingSend.current = null;
      if (hold.current) {
        clearHoldTimer(hold.current);
        releasePointer(hold.current);
        hold.current.recording.cancel();
        hold.current = null;
        callbacks.current.activeChange?.(false);
      }
      audioCache.clear();
    };
  }, [audioCache, field, floating]);

  useLayoutEffect(() => { if (disabled) interrupt(); }, [disabled]);

  function begin(input: Input, startX = 0, startY = 0, captureEl: HTMLElement | null = null, fromField = false) {
    const editor = field.current;
    if (hold.current) return;
    if (disabled || !editor || editor.disabled || editor.readOnly) {
      callbacks.current.error("当前无法听写，请稍后重试");
      return;
    }
    const host = editor.closest<HTMLElement>("form, .group-compose");
    const recording = new DictationRecording({
      listening: () => {
        if (hold.current?.recording === recording && !hold.current.releaseAction) {
          setMicReady(true);
        }
      },
      ready: () => {
        if (hold.current?.recording === recording && !hold.current.releaseAction) {
          setMicReady(true);
          setServiceReady(true);
        }
      },
      preview: text => {
        const session = hold.current;
        if (session?.recording !== recording || session.releaseAction === "edit" || session.final !== undefined) return;
        setMicReady(true);
        setServiceReady(true);
        if (text.trim() || !session.preview.trim()) {
          session.preview = text;
          setPreview(text);
          if (session.handsFree && !session.releaseAction) {
            syncLiveDraft(session, text);
          }
        }
      },
      level: value => {
        if (hold.current?.recording === recording && !hold.current.releaseAction) {
          setMicReady(true);
          if (value >= speechLevelThreshold) setHeardSpeech(true);
          setLevel(current => current * 0.35 + value * 0.65);
        }
      },
      done: (text, problem) => {
        const session = hold.current;
        if (session?.recording !== recording || session.final !== undefined) return;
        session.final = text;
        if (session.handsFree) {
          if (problem) {
            const keepLive = Boolean(session.lastAppliedDraft !== undefined && session.preview.trim());
            if (!keepLive) rollbackLiveDraft(session);
            clear();
            callbacks.current.error(problem);
            return;
          }
          completeHandsFree(session, text);
          return;
        }
        if (session.releaseAction === "edit") {
          if (session.editTouched) return;
          if (problem) setEditError(problem);
          else if (text.trim()) setEditText(text);
          else if (!session.preview.trim()) setEditError(noSpeechMessage);
          return;
        }
        if (problem) { clear(); callbacks.current.error(problem); return; }
        if (session.releaseAction) {
          complete(session, text, session.releaseAction === "send" && canDirectSend(session));
        } else if (text.trim()) {
          session.preview = text;
          setPreview(text);
        }
      },
    }, audioCache);
    const initialHandsFree = !floating && input === "accessible";
    const allowTapUpgrade = !floating && !fromField && typeof input === "number";
    const initialOverlay = !floating && !initialHandsFree && !allowTapUpgrade;
    const session: Session = {
      recording, input, editor, host, captureEl, fromField,
      handsFree: initialHandsFree, overlay: initialOverlay, allowTapUpgrade,
      original: editor.value, selectionStart: editor.selectionStart, selectionEnd: editor.selectionEnd,
      draftDiverged: false,
      startedAt: performance.now(), startX, startY, maxMove: 0, zone: "edit", editTouched: false, preview: "",
    };
    if (allowTapUpgrade) {
      session.holdTimer = setTimeout(() => promoteToOverlay(session), holdPromoteMs);
    }
    hold.current = session;
    setHandsFree(initialHandsFree);
    setOverlayOpen(initialOverlay);
    setZone("edit");
    setLevel(0);
    setPreview("");
    setEditText("");
    setElapsed(0);
    setMicReady(false);
    setServiceReady(false);
    setHeardSpeech(false);
    setWaitingMic(false);
    setSlowConnect(false);
    setPhase("recording");
    callbacks.current.activeChange?.(true);
    haptic(14);
    void recording.start();
  }

  function pointerDown(event: PointerEvent<HTMLButtonElement>) {
    if (!event.isPrimary || event.button !== 0 || hold.current) return;
    event.preventDefault();
    try { event.currentTarget.setPointerCapture?.(event.pointerId); } catch { /* Synthetic events have no active pointer. */ }
    begin(event.pointerId, event.clientX, event.clientY, event.currentTarget);
  }

  function fieldPointerDown(event: globalThis.PointerEvent) {
    if (!event.isPrimary || event.button !== 0) return;
    clearFieldHold();
    suppressFieldClick.current = false;
    const editor = field.current;
    if (!editor || disabled || editor.disabled || editor.readOnly || editor.value || document.activeElement === editor || hold.current) return;
    if (event.pointerType !== "touch" && event.pointerType !== "pen") return;
    const pointerId = event.pointerId;
    const startX = event.clientX;
    const startY = event.clientY;
    // Leave native text focus untouched until the finger has actually held the field.
    const timer = setTimeout(() => {
      const pending = fieldHold.current;
      if (!pending || pending.pointerId !== pointerId) return;
      fieldHold.current = null;
      if (field.current !== editor || !editor.isConnected || editor.disabled || editor.readOnly || editor.value || hold.current) return;
      suppressFieldClick.current = true;
      editor.blur();
      begin(pointerId, pending.lastX, pending.lastY, null, true);
    }, fieldHoldDelayMs);
    fieldHold.current = { pointerId, startX, startY, lastX: startX, lastY: startY, timer };
  }

  function key(event: KeyboardEvent<HTMLButtonElement>, down: boolean) {
    if (event.key !== " " && event.key !== "Enter") return;
    event.preventDefault();
    if (down && !event.repeat) begin("keyboard");
    if (!down && hold.current?.input === "keyboard") release();
  }

  const active = phase !== "idle";
  const finishing = phase === "finishing";
  const editing = phase === "editing";
  const session = hold.current;
  const directSendSupported = canSend && Boolean(send || session?.editor.form);
  const zone = dragZone === "send" && !directSendSupported ? "edit" : dragZone;
  const nearLimit = phase === "recording" && elapsed >= warnSeconds;
  const remainSec = Math.max(0, maxSeconds - elapsed);
  const hasPreview = Boolean(preview.trim());
  const canCommitEdit = Boolean(editText.trim());

  const bubbleStatus = finishing
    ? "正在识别…"
    : waitingMic
      ? "正在启动麦克风…"
      : slowConnect
        ? "连接中…"
        : heardSpeech
          ? "正在识别…"
          : "请开始说话…";

  const cue = finishing
    ? zone === "send" ? "识别后发送" : "识别后填入"
    : zone === "cancel" ? "松手 取消" : zone === "send" ? "松手 发送" : "松手 编辑";

  const cueWithLimit = nearLimit && zone === "edit" ? `${cue} · 剩余 ${remainSec}s` : cue;

  const waveBars = (
    <span
      className="dictation-wave"
      data-connecting={!micReady || finishing || undefined}
      aria-hidden="true"
    >
      {waveWeights.map((weight, index) => {
        const scale = micReady && !finishing
          ? 0.28 + Math.min(1, level * 1.15) * weight * 0.72
          : 0.42;
        return (
          <span
            key={index}
            className="dictation-wave-bar"
            style={{ "--dic-bar": scale.toFixed(3), "--dic-delay": `${index * 90}ms` } as CSSProperties}
          />
        );
      })}
    </span>
  );

  if (floating) return <span className="dictation-control" data-listening={active || undefined}>
    <button type="button" className="dictation-key" aria-label={active ? "结束听写" : "语音输入"}
      aria-pressed={active} title="点击听写，或按住说话后松开填入" disabled={disabled || finishing}
      onPointerDown={pointerDown} onContextMenu={event => event.preventDefault()}
      onClick={event => {
        if (event.detail !== 0) return;
        if (hold.current) release("draft");
        else begin("accessible");
      }}><Mic size={17} aria-hidden="true"/></button>
    {active && <span className="float-recording" role="group" aria-label="语音输入">
      <span className="float-voice-status"><Mic size={15}/>{finishing ? "识别中…" : "听写中"}
        <time>{String(Math.floor(elapsed / 60)).padStart(2, "0")}:{String(elapsed % 60).padStart(2, "0")}</time>{waveBars}</span>
      <span className="float-voice-text" ref={previewRef} role="status">{preview || bubbleStatus}</span>
      <span className="float-voice-actions">
        <button type="button" onClick={cancel} aria-label="取消听写" title="取消听写"><X size={16}/></button>
        <button type="button" disabled={finishing} onClick={() => release("draft")}>填入草稿</button>
        <button type="button" className="primary" aria-label="发送听写" disabled={finishing || !directSendSupported} onClick={() => release("send")}><ArrowUp size={18}/></button>
      </span>
    </span>}
  </span>;

  const overlay = active && overlayOpen ? (
    <div
      className="dictation-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={editing ? "编辑语音文字" : "语音输入"}
      data-phase={phase}
      data-zone={zone}
      onContextMenu={event => { if (!editing) event.preventDefault(); }}
    >
      <div className="dictation-stage">
        {editing ? (
          <>
            <div className="dictation-bubble is-editing" data-zone="edit">
              <textarea
                ref={editInputRef}
                className="dictation-editor"
                aria-label="编辑语音文字"
                placeholder="编辑或输入文字…"
                rows={4}
                value={editText}
                onCompositionStart={markEdited}
                onChange={event => { markEdited(); setEditText(event.currentTarget.value); }}
                onKeyDown={event => {
                  if ((event.metaKey || event.ctrlKey) && event.key === "Enter" && !event.nativeEvent.isComposing) {
                    event.preventDefault();
                    commitEdit(true);
                  }
                }}
              />
            </div>
            {editError && <p className="dictation-cue" role="alert">{editError}</p>}
            <div className="dictation-edit-actions">
              <button type="button" className="dictation-edit-btn is-cancel" onClick={cancel}>取消</button>
              <button type="button" className="dictation-edit-btn is-confirm" disabled={!canCommitEdit} onClick={() => commitEdit(false)}>确认</button>
              <button type="button" className="dictation-edit-btn is-send" disabled={!canCommitEdit || !directSendSupported} onClick={() => commitEdit(true)}>发送</button>
            </div>
          </>
        ) : (
          <>
            <div className="dictation-bubble" data-zone={zone} data-empty={!hasPreview || undefined}>
              {hasPreview ? (
                <>
                  <div ref={previewRef} className="dictation-bubble-scroll">
                    <span className="dictation-bubble-text">{preview}</span>
                  </div>
                  <div className="dictation-bubble-live">
                    {waveBars}
                    <span className="dictation-bubble-live-label">识别中</span>
                  </div>
                </>
              ) : (
                <div className="dictation-bubble-empty">
                  {waveBars}
                  <span className="dictation-bubble-placeholder">{bubbleStatus}</span>
                </div>
              )}
            </div>
            <p className="dictation-cue" role="status" data-zone={zone}>{cueWithLimit}</p>
          </>
        )}
      </div>

      {!editing && (
        <div className="dictation-dock-wrap" aria-hidden="true">
          <div className="dictation-zones">
            <div ref={cancelPillRef} className="dictation-zone-pill is-cancel" data-active={zone === "cancel" || undefined}>
              <span>取消</span>
            </div>
            <div className="dictation-zone-spacer"/>
            <div ref={sendPillRef} className="dictation-zone-pill is-send" data-active={zone === "send" || undefined} data-disabled={!directSendSupported || undefined}>
              <span>发送</span>
            </div>
          </div>
          <div className="dictation-arc" data-active={zone === "edit" || undefined}>
            <AudioLines size={22} className="dictation-arc-icon"/>
          </div>
        </div>
      )}
    </div>
  ) : null;

  const showFieldBar = touchPrimary && holdField && fieldIdle && !active && !disabled && Boolean(composerHost) && Boolean(fieldBox);
  const fieldBar = showFieldBar && fieldBox ? (
    <span
      className="dictation-field-bar"
      aria-hidden="true"
      style={{ top: `${fieldBox.top}px`, left: `${fieldBox.left}px`, width: `${fieldBox.width}px`, height: `${fieldBox.height}px` }}
    >
      <span className="dictation-field-icon"><AudioLines size={15}/></span>
      <span className="dictation-field-label">可按住 转文字</span>
    </span>
  ) : null;

  return <span className="dictation-control" data-hands-free={active && handsFree || undefined}>
    {active && handsFree ? (
      <span className="dictation-listening-bar" data-finishing={finishing || undefined}>
        <button
          type="button"
          className="dictation-cancel-mini"
          aria-label="取消听写"
          title="取消听写"
          onClick={() => cancel()}
        >
          <X size={14} aria-hidden="true"/>
        </button>
        <button
          type="button"
          className="dictation-listening-pill"
          aria-label={finishing ? "等待识别结果" : "正在听，点击结束听写"}
          title={finishing ? "等待识别结果" : "点击结束听写"}
          aria-pressed={!finishing}
          aria-busy={finishing}
          disabled={finishing}
          onClick={() => release("draft")}
        >
          <span
            className="dictation-listening-dot"
            data-connecting={!micReady || finishing || undefined}
            style={micReady && !finishing ? { "--dic-level": (0.85 + Math.min(1, level * 1.4) * 0.45).toFixed(3) } as CSSProperties : undefined}
            aria-hidden="true"
          />
          <span>{finishing ? "识别中" : nearLimit ? `正在听 · ${remainSec}s` : "正在听"}</span>
        </button>
      </span>
    ) : (
      <button
        type="button"
        className="dictation-key"
        aria-label={editing ? "编辑语音文字" : finishing ? "等待识别结果" : active ? "结束听写" : "轻点听写，长按说话"}
        title="轻点听写，长按说话"
        aria-pressed={active && !finishing && !editing}
        aria-busy={finishing}
        aria-disabled={disabled || finishing || editing}
        disabled={finishing || editing}
        onPointerDown={pointerDown}
        onContextMenu={event => event.preventDefault()}
        onKeyDown={event => key(event, true)}
        onKeyUp={event => key(event, false)}
        onClick={event => {
          if (event.detail !== 0) return;
          if (hold.current?.input === "accessible") release("draft");
          else begin("accessible");
        }}
      >
        <Mic size={17} aria-hidden="true"/>
      </button>
    )}
    {fieldBar && composerHost && createPortal(fieldBar, composerHost)}
    {overlay && (typeof document !== "undefined" ? createPortal(overlay, document.body) : overlay)}
  </span>;
}
