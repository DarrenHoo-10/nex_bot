import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import { Select } from "../ui";
import { api, desktop } from "../api";
import { userErrorText } from "../../lib/http-errors";
import "./message-selection.css";

export interface MessageQuote { author: string; text: string; isSelection: boolean }

export function quotePrefix({ author, text, isSelection }: MessageQuote): string {
  // Only a whole-message reply is a preview. Keep every selected line in the quote.
  const body = isSelection ? text.replace(/\r\n?|\n/g, "\n> ") : text.replace(/\s+/g, " ").slice(0, 140);
  return `> ${author}：${body}\n\n`;
}

export function useMessageActions(scope: string, disabled: boolean) {
  const [active, setActive] = useState<string>();
  const toggle = useCallback((id: string) => setActive(current => current === id ? undefined : id), []);
  useEffect(() => { setActive(undefined); }, [scope, disabled]);
  useEffect(() => {
    if (!active) return;
    const outside = (event: Event) => {
      if (!(event.target instanceof Element && event.target.closest('[data-message-actions="open"]'))) setActive(undefined);
    };
    const escape = (event: globalThis.KeyboardEvent) => { if (event.key === "Escape") setActive(undefined); };
    document.addEventListener("click", outside, true);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("click", outside, true);
      document.removeEventListener("keydown", escape);
    };
  }, [active]);
  return { active: disabled ? undefined : active, toggle };
}

export function messageActionTarget(id: string, open: boolean, toggle: (id: string) => void) {
  return {
    "data-message-actions": open ? "open" : "closed",
    tabIndex: 0,
    "aria-keyshortcuts": "Enter Space",
    onClick(event: MouseEvent<HTMLElement>) {
      if (event.defaultPrevented || event.button !== 0 || event.detail > 1 || window.getSelection()?.isCollapsed === false) return;
      if (event.target instanceof Element && event.target.closest('button, a, input, textarea, select, summary, [role="button"], [role="link"], [contenteditable], audio, video, img, .message-tools, .html-preview, .na-note-editor, .na-ann-badge, .na-sent-annotations')) return;
      toggle(id);
    },
    onKeyDown(event: KeyboardEvent<HTMLElement>) {
      if (event.target !== event.currentTarget || event.repeat || (event.key !== "Enter" && event.key !== " ")) return;
      event.preventDefault(); toggle(id);
    },
  };
}

export function SelectableMessage({ id, selection, toggle, children, disabled }: {
  id: string; selection: Set<string> | null; toggle: (id: string) => void; children: ReactNode; disabled?: boolean;
}) {
  const press = useRef<{ timer: ReturnType<typeof setTimeout>; x: number; y: number } | null>(null);
  const held = useRef(false);
  const touchText = useRef(false);
  const cancel = () => { if (press.current) clearTimeout(press.current.timer); press.current = null; };
  useEffect(() => cancel, []);
  const selecting = !!selection && !disabled;
  return <div className={selecting ? "selectable-message selecting" : "selectable-message"}
    onPointerDown={event => {
      cancel(); held.current = false;
      // Let the browser start a range, even when the pointer rests before
      // dragging. A touch contextmenu can arrive before selectionchange.
      const text = event.target instanceof Element && !!event.target.closest(".message .markdown");
      touchText.current = text && event.pointerType === "touch";
      if (disabled || selection || text || event.button !== 0 || !event.isPrimary) return;
      press.current = { x: event.clientX, y: event.clientY, timer: setTimeout(() => {
        held.current = true; toggle(id); window.getSelection()?.removeAllRanges(); cancel();
      }, 500) };
    }}
    onPointerMove={event => {
      if (press.current && Math.hypot(event.clientX - press.current.x, event.clientY - press.current.y) > 10) cancel();
    }}
    onPointerCancel={cancel} onPointerLeave={cancel} onPointerUp={cancel}
    onContextMenu={event => {
      cancel();
      if (disabled || event.defaultPrevented || touchText.current) return;
      const range = window.getSelection();
      if (range && !range.isCollapsed && range.containsNode(event.currentTarget, true)) return;
      event.preventDefault();
      if (!selection && !held.current) { held.current = true; toggle(id); }
    }}
    onClickCapture={event => {
      if (disabled || (!selection && !held.current)) return;
      event.preventDefault(); event.stopPropagation();
      if (!held.current) toggle(id);
      held.current = false;
    }}
    onKeyDown={event => {
      if (!disabled && event.target === event.currentTarget && (event.key === " " || event.key === "Enter")) {
        event.preventDefault(); toggle(id);
      }
    }} tabIndex={disabled || selection ? undefined : 0} aria-label={disabled || selection ? undefined : "选择消息"}>
    {selecting && <input type="checkbox" aria-label="选择消息" checked={selection.has(id)} readOnly/>}
    <div className="selectable-message-content" inert={selecting}>{children}</div>
  </div>;
}

type Destination = { botId: string | null; groupId: string | null; conversationId: string | null; name: string };
type Mode = "individual" | "merged";

async function exportPdf(content: string) {
  if (desktop?.platform === "android" && desktop.saveTranscriptPdf) { await desktop.saveTranscriptPdf(content); return; }
  const page = document.createElement("article");
  page.className = "history-print";
  page.textContent = content;
  const cleanup = () => page.remove();
  document.body.append(page);
  if (desktop?.saveTranscriptPdf) {
    try { await desktop.saveTranscriptPdf(content); } finally { cleanup(); }
    return;
  }
  window.addEventListener("afterprint", cleanup, { once: true });
  try { window.print(); } catch (error) { cleanup(); throw error; }
}

export function MessageSelectionBar({ botId, groupId, ids, close, deleted, updated }: {
  botId?: string; groupId?: string; ids: string[]; close: () => void; deleted: (ids: string[]) => void; updated: () => void | Promise<unknown>;
}) {
  const [mode, setMode] = useState<Mode | "delete" | null>(null);
  const [targets,setTargets] = useState<Destination[]>([]);
  const [target,setTarget] = useState("");
  const [busy,setBusy] = useState(false), [error,setError] = useState("");
  const request = useRef<{ key: string; id: string } | null>(null);
  const perform = async (action: () => Promise<void>) => {
    setError(""); setBusy(true);
    try { await action(); } catch (failure) { setError(userErrorText(failure, "操作失败")); }
    finally { setBusy(false); }
  };
  const forward = (kind: Mode) => perform(async () => {
    const result = await api<{destinations: Destination[]}>("agents/messages/destinations");
    setTargets(result.destinations); setTarget(""); setMode(kind);
  });
  const submit = () => perform(async () => {
    if (mode === "delete") {
      await api("agents/messages/delete", { botId, groupId, messageIds:ids });
      deleted(ids);
    } else {
      const destination = targets[Number(target)];
      if (!destination || !target) return;
      const key = JSON.stringify([ids,mode,destination]);
      if (request.current?.key !== key) request.current = { key, id:crypto.randomUUID() };
      await api("agents/messages/forward", { botId, groupId, messageIds:ids, mode, targetBotId:destination.botId, targetGroupId:destination.groupId,
        targetConversationId:destination.conversationId, clientId:request.current.id });
    }
    await updated(); close();
  });
  return <div className="message-selection-bar" role="toolbar" aria-label="聊天记录操作">
    <span>已选 {ids.length} 条</span>
    {mode ? <>
      {mode !== "delete" && <Select aria-label="目标会话" value={target} onChange={setTarget}
        options={[{ value: "", label: "选择目标会话" }, ...targets.map((item, index) => ({ value: String(index), label: item.name }))]}/>}
      <button disabled={busy || !ids.length || (mode !== "delete" && !target)} onClick={() => void submit()}>{mode === "delete" ? "确认删除" : "确认转发"}</button>
      <button disabled={busy} onClick={() => setMode(null)}>返回</button>
    </> : <>
      <button disabled={busy || !ids.length} onClick={() => setMode("delete")}>删除</button>
      <button disabled={busy || !ids.length} onClick={() => void perform(async () => {
        const result = await api<{ text:string }>("agents/messages/export", { botId,groupId,messageIds:ids });
        await exportPdf(result.text);
      })}>导出 PDF</button>
      <button disabled={busy || !ids.length} onClick={() => void forward("individual")}>{ids.length > 1 ? "逐条转发" : "单条转发"}</button>
      <button disabled={busy || !ids.length} onClick={() => void forward("merged")}>合并转发</button>
      <button disabled={busy} onClick={close}>取消</button>
    </>}
    {error && <span role="alert">{error}</span>}
  </div>;
}
