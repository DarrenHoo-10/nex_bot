import { useLayoutEffect, useRef, useState, type RefObject } from "react";
import { Mic, Square, X } from "lucide-react";
import { DictationRecording } from "./recording";
import "./dictation.css";

interface Props {
  field: RefObject<HTMLTextAreaElement | null>;
  change(value: string): void;
  error(message: string): void;
  disabled?: boolean;
  activeChange?(active: boolean): void;
}

/** Interim words stay separate until stop. Cancelling never rewrites the user's draft. */
export function DictationButton({ field, change, error, disabled, activeChange }: Props) {
  const current = useRef<DictationRecording | null>(null);
  const [phase, setPhase] = useState<"idle" | "starting" | "listening" | "finishing">("idle");
  const [heard, setHeard] = useState("");
  const callbacks = useRef({ change, error, activeChange });
  useLayoutEffect(() => { callbacks.current = { change, error, activeChange }; });
  function cancel() {
    if (!current.current) return;
    current.current.cancel(); current.current = null;
    setPhase("idle"); setHeard("");
    callbacks.current.activeChange?.(false);
  }
  useLayoutEffect(() => {
    const hidden = () => { if (document.hidden) cancel(); };
    window.addEventListener("pagehide", cancel);
    document.addEventListener("visibilitychange", hidden);
    return () => {
      window.removeEventListener("pagehide", cancel);
      document.removeEventListener("visibilitychange", hidden);
      current.current?.cancel();
      if (current.current) callbacks.current.activeChange?.(false);
      current.current = null;
    };
  }, []);
  useLayoutEffect(() => { if (disabled) cancel(); }, [disabled]);

  function start() {
    const input = field.current;
    if (current.current || !input || disabled) return;
    const original = input.value, startAt = input.selectionStart, endAt = input.selectionEnd;
    const recording = new DictationRecording({
      phase: setPhase, transcript: setHeard,
      done: (text, problem) => {
        if (current.current !== recording) return;
        current.current = null;
        setPhase("idle"); setHeard(""); callbacks.current.activeChange?.(false);
        if (text && field.current === input) {
          const unchanged = input.value === original;
          const start = unchanged ? startAt : input.selectionStart, end = unchanged ? endAt : input.selectionEnd;
          callbacks.current.change(input.value.slice(0, start) + text + input.value.slice(end));
          requestAnimationFrame(() => { if (field.current === input) input.setSelectionRange(start + text.length, start + text.length); });
        }
        if (problem) callbacks.current.error(problem);
      },
    });
    current.current = recording; setPhase("starting"); callbacks.current.activeChange?.(true);
    void recording.start();
  }
  const listening = phase === "listening";
  const label = phase === "idle" ? "开始听写" : listening ? "结束听写" : phase === "starting" ? "正在连接听写" : "正在完成听写";
  return <span className="dictation-control">
    {phase !== "idle" && <span className="dictation-preview">
      <span role="status">{heard || (listening ? "正在听写…" : label)}</span>
      <button type="button" className="dictation-key" aria-label="取消听写" title="取消听写" onClick={cancel}><X size={15}/></button>
    </span>}
    <button type="button" className="dictation-key" aria-label={label} title={label} aria-pressed={phase !== "idle"}
      disabled={disabled || phase === "starting" || phase === "finishing"} onMouseDown={event => event.preventDefault()}
      onClick={() => listening ? current.current?.stop() : start()}>{phase === "idle" ? <Mic size={17}/> : <Square size={13} fill="currentColor"/>}</button>
  </span>;
}
