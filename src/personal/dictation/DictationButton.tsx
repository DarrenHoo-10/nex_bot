import { useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type RefObject } from "react";
import { createPortal } from "react-dom";
import { LoaderCircle, Mic } from "lucide-react";
import { DictationRecording } from "./recording";
import { DictationAudioCache } from "./audio-context";
import "./dictation.css";

interface Props {
  field: RefObject<HTMLTextAreaElement | null>;
  change(value: string): void;
  error(message: string): void;
  disabled?: boolean;
  activeChange?(active: boolean): void;
}

type Input = number | "keyboard" | "accessible";
interface Hold {
  recording: DictationRecording;
  input: Input;
  editor: HTMLTextAreaElement;
  original: string;
  selectionStart: number;
  selectionEnd: number;
  startY: number;
  released: boolean;
  final?: string;
}

const restingLevels = [0, 0, 0, 0, 0, 0, 0];
const cancelDistance = 64;

export function DictationButton({ field, change, error, disabled, activeChange }: Props) {
  const hold = useRef<Hold | null>(null);
  const [audioCache] = useState(() => new DictationAudioCache());
  const [phase, setPhase] = useState<"idle" | "holding" | "finishing">("idle");
  const [cancelling, setCancelling] = useState(false);
  const [levels, setLevels] = useState(restingLevels);
  const callbacks = useRef({ change, error, activeChange });
  useLayoutEffect(() => { callbacks.current = { change, error, activeChange }; });

  function clear() {
    hold.current = null;
    setPhase("idle");
    setCancelling(false);
    callbacks.current.activeChange?.(false);
  }

  function cancel() {
    if (!hold.current) return;
    hold.current.recording.cancel();
    clear();
  }

  useLayoutEffect(() => {
    const leave = () => { cancel(); audioCache.clear(); };
    const hidden = () => { if (document.hidden) leave(); };
    const escape = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && hold.current) { event.preventDefault(); event.stopPropagation(); cancel(); }
    };
    window.addEventListener("blur", leave);
    window.addEventListener("pagehide", leave);
    window.addEventListener("keydown", escape, true);
    document.addEventListener("visibilitychange", hidden);
    return () => {
      window.removeEventListener("blur", leave);
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("keydown", escape, true);
      document.removeEventListener("visibilitychange", hidden);
      if (hold.current) { hold.current.recording.cancel(); hold.current = null; callbacks.current.activeChange?.(false); }
      audioCache.clear();
    };
  }, [audioCache]);
  useLayoutEffect(() => { if (disabled) cancel(); }, [disabled]);

  function complete(session: Hold, text: string) {
    clear();
    const { editor } = session;
    if (!text.trim() || field.current !== editor) return;
    const value = editor.value;
    const unchanged = value === session.original;
    const start = unchanged ? session.selectionStart : editor.selectionStart;
    const end = unchanged ? session.selectionEnd : editor.selectionEnd;
    const next = value.slice(0, start) + text + value.slice(end);
    callbacks.current.change(next);
    requestAnimationFrame(() => {
      if (field.current === editor && editor.value === next && !hold.current) {
        editor.setSelectionRange(start + text.length, start + text.length);
      }
    });
  }

  function begin(input: Input, startY = 0) {
    const editor = field.current;
    if (disabled || hold.current || !editor) return;
    const recording = new DictationRecording({
      level: value => {
        if (hold.current?.recording === recording && !hold.current.released) setLevels(history => [...history.slice(1), value]);
      },
      done: (text, problem) => {
        const session = hold.current;
        if (session?.recording !== recording) return;
        if (problem) { clear(); callbacks.current.error(problem); return; }
        // A provider can finish while the finger is down. The user's release still decides.
        if (session.released) complete(session, text);
        else session.final = text;
      },
    }, audioCache);
    hold.current = {
      recording, input, startY, released: false, editor,
      original: editor.value, selectionStart: editor.selectionStart, selectionEnd: editor.selectionEnd,
    };
    setLevels(restingLevels);
    setCancelling(false);
    setPhase("holding");
    callbacks.current.activeChange?.(true);
    void recording.start();
  }

  function release(discard: boolean) {
    const session = hold.current;
    if (!session || session.released) return;
    if (discard) { cancel(); return; }
    session.released = true;
    setPhase("finishing");
    if (session.final !== undefined) complete(session, session.final);
    else session.recording.stop();
  }

  function pointerDown(event: PointerEvent<HTMLButtonElement>) {
    if (!event.isPrimary || event.button !== 0 || disabled || hold.current) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    begin(event.pointerId, event.clientY);
  }

  function key(event: KeyboardEvent<HTMLButtonElement>, down: boolean) {
    if (event.key !== " " && event.key !== "Enter") return;
    event.preventDefault();
    if (down && !event.repeat) begin("keyboard");
    if (!down && hold.current?.input === "keyboard") release(false);
  }

  const input = hold.current?.input;
  const keyboard = input === "keyboard";
  const accessible = input === "accessible";
  const hint = cancelling ? "松开取消" : accessible ? "再次激活以填入草稿" : keyboard ? "松开输入，Esc 取消" : "松开输入，上滑取消";

  return <span className="dictation-control">
    <button type="button" className="dictation-key" aria-label={phase === "finishing" ? "等待识别结果" : phase === "holding" ? "结束听写" : "按住说话"} title="按住说话"
      aria-pressed={phase === "holding"} aria-busy={phase === "finishing"} disabled={disabled || phase === "finishing"}
      onPointerDown={pointerDown}
      onPointerMove={event => {
        const session = hold.current;
        if (session?.input === event.pointerId && !session.released) setCancelling(session.startY - event.clientY >= cancelDistance);
      }}
      onPointerUp={event => {
        const session = hold.current;
        if (session?.input === event.pointerId) release(session.startY - event.clientY >= cancelDistance);
      }}
      onPointerCancel={event => { if (hold.current?.input === event.pointerId && !hold.current.released) cancel(); }}
      onLostPointerCapture={event => { if (hold.current?.input === event.pointerId && !hold.current.released) cancel(); }}
      onContextMenu={event => event.preventDefault()}
      onKeyDown={event => key(event, true)} onKeyUp={event => key(event, false)}
      onBlur={() => { if (hold.current?.input === "keyboard" && !hold.current.released) cancel(); }}
      onClick={event => {
        if (event.detail !== 0) return;
        if (hold.current?.input === "accessible") release(false);
        else begin("accessible");
      }}>{phase === "finishing" ? <LoaderCircle size={17} aria-hidden="true"/> : <Mic size={17} aria-hidden="true"/>}</button>
    {phase === "holding" && createPortal(
      <div className="dictation-overlay" data-cancelling={cancelling || undefined}>
        <div className="dictation-feedback">
          <div className="dictation-wave" aria-hidden="true">{levels.map((level, i) =>
            <i key={i} style={{ height: 6 + 48 * level }}/>)}</div>
          <span className="dictation-hint" role="status">{hint}</span>
          {accessible && <div className="dictation-actions">
            <button type="button" onClick={() => release(false)}>填入草稿</button>
            <button type="button" onClick={cancel}>取消听写</button>
          </div>}
        </div>
      </div>, document.body)}
  </span>;
}
