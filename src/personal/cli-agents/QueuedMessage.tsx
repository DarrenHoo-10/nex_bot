import { useLayoutEffect, useMemo, useRef, useState, type ComponentProps } from "react";
import { MessageImages } from "../components/MessageImages";
import { parseMessageMedia } from "../message-media";
import { Check, CornerUpRight, Pencil, Trash2, X, type LucideIcon } from "lucide-react";
import { CliApiError, cliErrorText, type CliQueueEntry } from "./api";
import "./QueuedMessage.css";

export interface QueuedMessageProps {
  entry: CliQueueEntry;
  engine: string;
  steerLabel?: string;
  onSteer?(id: string, version: number): Promise<unknown>;
  onEdit?(id: string, version: number, text: string): Promise<unknown>;
  onWithdraw?(id: string, version: number): Promise<unknown>;
  onEditingChange?(editing: boolean): void;
}

const statusLabels = {
  pending: "排队中", claimed: "投递中", uncertain: "待确认", failed: "发送失败",
  sent: "已投递", confirmed: "已投递", withdrawn: "已撤销",
} satisfies Record<CliQueueEntry["status"], string>;

function Action({ icon: Icon, label, type = "button", ...props }: ComponentProps<"button"> & { icon: LucideIcon; label: string }) {
  return <button {...props} type={type} title={label} aria-label={label}>
    <Icon size={16} strokeWidth={1.7} aria-hidden="true" />
  </button>;
}

export function QueuedMessage(props: QueuedMessageProps) {
  return <QueueBubble key={props.entry.id} {...props} />;
}

function QueueBubble({ entry, engine, steerLabel, onSteer, onEdit, onWithdraw, onEditingChange }: QueuedMessageProps) {
  const [draft, setDraft] = useState<{ text: string; version: number; status: CliQueueEntry["status"] } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [conflictVersion, setConflictVersion] = useState<number | null>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  const row = useRef<HTMLElement>(null);
  const pencil = useRef<HTMLButtonElement>(null);
  const restoreFocus = useRef(false);
  const notify = useRef(onEditingChange);
  useLayoutEffect(() => { notify.current = onEditingChange; }, [onEditingChange]);

  const media = useMemo(() => parseMessageMedia(entry.text, true), [entry.text]);
  const caption = media.images.length ? media.text : entry.text;
  const editing = draft !== null;
  useLayoutEffect(() => {
    if (editing) {
      notify.current?.(true);
      const input = field.current;
      input?.focus();
      input?.setSelectionRange(input.value.length, input.value.length);
      input?.form?.scrollIntoView?.({ block: "nearest" });
      return () => notify.current?.(false);
    }
    if (restoreFocus.current) {
      (pencil.current ?? row.current)?.focus({ preventScroll: true });
      restoreFocus.current = false;
    }
  }, [editing]);

  const mutable = entry.version > 0 && conflictVersion !== entry.version && (entry.status === "pending" || entry.status === "failed");
  const stale = draft && (!mutable || draft.version !== entry.version || draft.status !== entry.status);
  const statusLabel = statusLabels[entry.status];
  const statusDetail = engine !== "codex" ? undefined
    : entry.status === "uncertain" ? "Codex 投递待确认，请勿重复发送"
    : entry.status === "failed" && entry.errorCode === "read_only" ? entry.errorMessage ?? "Codex 未就绪，请检查终端"
    : undefined;
  const terminal = entry.status === "sent" || entry.status === "confirmed" || entry.status === "withdrawn";

  function closeEditor() {
    restoreFocus.current = !!row.current?.contains(document.activeElement);
    setError("");
    setDraft(null);
  }

  async function run(action: () => Promise<unknown>) {
    if (busy || !mutable || stale) return;
    setBusy(true);
    setError("");
    try {
      await action();
      if (editing) closeEditor();
    } catch (cause) {
      if (cause instanceof CliApiError && cause.code === "conflict") setConflictVersion(entry.version);
      setError(cliErrorText(cause));
    } finally {
      setBusy(false);
    }
  }

  if (!editing && entry.status === "withdrawn") return null;
  return <article className="na-queue-message" ref={row} tabIndex={-1} data-testid={entry.version === 0 ? "cli-user-echo" : undefined}>
    {draft ? <form className="na-queue-editor" aria-label="编辑排队消息" aria-busy={busy}
      onSubmit={event => {
        event.preventDefault();
        const text = draft.text.trim();
        if (onEdit && text) void run(() => onEdit(entry.id, draft.version, text));
      }}
      onKeyDown={event => {
        if (event.key === "Escape" && !event.nativeEvent.isComposing) {
          event.stopPropagation();
          event.preventDefault();
          if (!busy) closeEditor();
        }
      }}>
      <div className="na-queue-surface">
        <span aria-hidden="true">{draft.text}{"​"}</span>
        <textarea ref={field} rows={1} aria-label="编辑排队消息" readOnly={busy || !!stale || !onEdit} value={draft.text}
          onChange={event => setDraft({ ...draft, text: event.target.value })} />
      </div>
      {stale && <div className="na-queue-note" role="status">{terminal || !["pending", "failed"].includes(entry.status) ? statusLabel : "消息已更新"}，草稿仍可复制</div>}
      <div className="na-queue-tools">
        {!stale && onWithdraw && <Action className="na-queue-withdraw" icon={Trash2} label="撤销排队" disabled={busy}
          onClick={() => void run(() => onWithdraw(entry.id, draft.version))} />}
        <Action icon={X} label={stale ? "关闭" : "取消修改"} disabled={busy} onClick={closeEditor} />
        <Action icon={Check} className="na-queue-save" type="submit" label="保存修改" disabled={busy || !!stale || !onEdit || !draft.text.trim()} />
      </div>
    </form> : <>
      <MessageImages images={media.images} fitImage/>
      {caption && <div className="na-queue-text">{caption}</div>}
      {!terminal && <div className="na-queue-tools" aria-busy={busy}>
        <output data-warning={entry.status === "uncertain" || entry.status === "failed" ? true : undefined}>{statusDetail ?? statusLabel}</output>
        {mutable && entry.status === "pending" && steerLabel && onSteer && <Action icon={CornerUpRight} label={steerLabel} disabled={busy}
          onClick={() => void run(() => onSteer(entry.id, entry.version))} />}
        {mutable && onEdit && <Action ref={pencil} icon={Pencil} label="编辑排队消息" disabled={busy} onClick={() => {
          setError("");
          setDraft({ text: entry.text, version: entry.version, status: entry.status });
        }} />}
        {mutable && !onEdit && onWithdraw && <Action icon={Trash2} label="撤销排队" disabled={busy}
          onClick={() => void run(() => onWithdraw(entry.id, entry.version))} />}
      </div>}
    </>}
    {error && <div className="na-queue-note" role="alert">{error}</div>}
  </article>;
}
