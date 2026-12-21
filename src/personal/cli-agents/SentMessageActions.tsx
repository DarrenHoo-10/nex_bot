import { useEffect, useRef, useState } from "react";
import { Check, Copy, RotateCcw, X } from "lucide-react";
import { MAX_SEND_TEXT, stripLeadingMemoryContext, unwrapPastedContent, utf8ByteLength } from "../../../shared/cli-agents";
import { useCopyFeedback } from "../../lib/copy-text";
import { CliApiError, cliErrorText } from "./api";
import { extractRestoredAttachments } from "./composer-additions";
import "./sent-message-actions.css";

export type Regenerate = (messageId: string, text: string, requestId: string) => Promise<void>;
export interface MessageSelection {
  id: string;
  edit?: { text: string; turnId?: string; ts: number; epoch: number };
}

export function CopyMessage({ text, draft = false }: { text: string; draft?: boolean }) {
  const { state, copy } = useCopyFeedback(text);
  const Icon = state === "copied" ? Check : state === "failed" ? X : Copy;
  const label = state === "copied" ? "已复制" : state === "failed" ? "复制失败" : draft ? "复制草稿" : "复制";
  return <button type="button" className="na-sent-icon" aria-label={label} title={label} onClick={copy} disabled={!text.trim()}>
    <Icon size={16} strokeWidth={1.7} aria-hidden="true"/>
  </button>;
}

export function EditMessageButton({ onEdit }: { onEdit(): void }) {
  return <button type="button" className="na-sent-icon" aria-label="编辑并重新生成" title="编辑并重新生成" onClick={onEdit}>
    <RotateCcw size={16} strokeWidth={1.7} aria-hidden="true"/>
  </button>;
}

export function SentMessageActions({ text, onEdit }: { text: string; onEdit?: () => void }) {
  return <div className="na-sent-actions">
    <CopyMessage text={stripLeadingMemoryContext(unwrapPastedContent(text))}/>
    {onEdit && <EditMessageButton onEdit={onEdit}/>}
  </div>;
}

/** This draft must never overwrite the main composer's text, files, or annotations. */
export function RegenerationEditor({ id, text, current, regenerate, close }: {
  id: string; text: string; current: boolean; regenerate?: Regenerate; close(): void;
}) {
  const [original] = useState(() => {
    const raw = stripLeadingMemoryContext(unwrapPastedContent(text));
    return { raw, ...extractRestoredAttachments(raw) };
  });
  const [draft, setDraft] = useState(original.body);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [expired, setExpired] = useState(false);
  const request = useRef<{ id: string; text: string } | null>(null);
  const sending = useRef(false);
  const field = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    field.current?.focus({ preventScroll: true });
    field.current?.setSelectionRange(original.body.length, original.body.length);
    field.current?.scrollIntoView?.({ block: "nearest" });
  }, [original]);
  useEffect(() => { if (!current) setExpired(true); }, [current]);
  const stale = expired || !current;
  const status = stale ? "本轮已结束，仍可复制草稿" : !regenerate ? "暂时无法重新生成，仍可复制草稿" : "";
  const body = draft === original.body ? original.raw.trim() : [draft.trim(), ...original.attachments.map(item => item.reference)].filter(Boolean).join("\n\n");
  const invalid = utf8ByteLength(body) > MAX_SEND_TEXT ? "内容太长" : /^\/[\w-]+(?:\s|$)/.test(body) ? "不能将消息改为命令" : "";
  async function submit() {
    if (sending.current || stale || !regenerate || !body || invalid) return;
    sending.current = true;
    setBusy(true);
    setError("");
    if (request.current?.text !== body) request.current = { id: crypto.randomUUID(), text: body };
    try {
      await regenerate(id, body, request.current.id);
      close();
    } catch (cause) {
      if (cause instanceof CliApiError && cause.code === "turn_changed") setExpired(true);
      // Only a definitive rejection permits a new id. A lost reply must deduplicate.
      if (cause instanceof CliApiError && cause.status && cause.status < 500 && cause.code !== "unknown") request.current = null;
      setError(cliErrorText(cause));
    } finally {
      sending.current = false;
      setBusy(false);
    }
  }
  return <form className="na-regenerate" aria-busy={busy} onSubmit={event => { event.preventDefault(); void submit(); }}>
    <textarea aria-label="编辑消息" rows={3} ref={field} value={draft} readOnly={busy || stale}
      onChange={event => { setDraft(event.target.value); setError(""); }}/>
    {original.attachments.map(item => <small key={item.id}>{item.name}</small>)}
    {(busy || error || invalid || status) && <small role="status">{busy ? "正在重新生成…" : error || invalid || status}</small>}
    <div className="na-sent-actions">
      {!busy && (stale || !regenerate || error) && <CopyMessage text={draft.trim() ? draft : body} draft/>}
      <button type="button" disabled={busy} onClick={close}>取消</button>
      <button type="submit" disabled={busy || stale || !regenerate || !body || !!invalid}>重新生成</button>
    </div>
  </form>;
}
