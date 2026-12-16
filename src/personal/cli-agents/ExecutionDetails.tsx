import { createContext, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowDown, Blocks, Brain, ChevronRight, FilePenLine, FileText, MessageSquare, Search, SquareTerminal, Wrench } from "lucide-react";
import { CLI_AGENT_MESSAGE_TOOL, type CliItem } from "../../../shared/cli-agents";
import { parseFileRef } from "../../../shared/cli-files";
import { useTranscriptScroll } from "../../lib/bottom-follow";
import { cliErrorText, fetchTurnDetails } from "./api";
import { FileRefInline } from "./file-open";
import type { CliStream } from "./stream";
import { prependItems, toolSummary, type ActivityItem, type ConversationTurn } from "./transcript";
import { cachedDetails, rememberDetails, type DetailPage } from "./transcript-cache";
import type { ExecutionTarget } from "./use-side-chats";

// The tab owns navigation. Its content stays under the source transcript's
// providers so file actions and revisions can never follow a different session.
export const ExecutionDock = createContext<{
  target?: ExecutionTarget;
  host: HTMLDivElement | null;
  open(target: ExecutionTarget): void;
  back(): void;
} | undefined>(undefined);

const icons = { shell: SquareTerminal, read: FileText, edit: FilePenLine, search: Search, mcp: Blocks, message: MessageSquare, thinking: Brain, other: Wrench };
export function toolCategory(item: ActivityItem): keyof typeof icons {
  if (item.kind === "thinking") return "thinking";
  if (item.name === CLI_AGENT_MESSAGE_TOOL) return "message";
  const name = item.name.toLowerCase();
  if (/^(bash|shell|exec|terminal|command|run_command|device\.exec)/.test(name)) return "shell";
  if (/^(read|view|cat|ls|list|glob|file_read|read_file)/.test(name)) return "read";
  if (/^(edit|write|multiedit|notebookedit|patch|apply_patch|replace|create|edit_file|write_file)/.test(name)) return "edit";
  if (/^(grep|search|find|websearch|web_search|ripgrep)/.test(name)) return "search";
  if (/^(mcp|connector\.)/.test(name)) return "mcp";
  return "other";
}

const clock = new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
function timeLabel(ts: number) { return ts > 0 && Number.isFinite(new Date(ts).getTime()) ? clock.format(ts) : "—"; }

const ExecutionRecord = memo(function ExecutionRecord({ item, searching, detach }: {
  item: CliItem; searching: boolean; detach(): void;
}) {
  const [expanded, setExpanded] = useState(searching);
  const time = <time title={item.ts > 0 ? new Date(item.ts).toLocaleString("zh-CN") : undefined}>{timeLabel(item.ts)}</time>;
  if (item.kind === "turn") return null;
  if (item.kind !== "tool" && item.kind !== "thinking") {
    return item.text ? <div className="na-execution-note" data-error={item.kind === "notice" && item.level === "error" || undefined}>
      {time}<span>{item.text}</span>
    </div> : null;
  }
  const category = toolCategory(item);
  const Icon = icons[category];
  const tool = item.kind === "tool" ? item : undefined;
  const peer = category === "message";
  const input = tool?.input.trim() ?? "";
  const output = item.kind === "thinking" ? item.text : item.output;
  const line = peer ? [input, toolSummary(output ?? "")].filter(Boolean).join(" · ") : tool ? toolSummary(input) || tool.name : "思考过程";
  const path = category === "read" || category === "edit";
  return <details className="cli-step na-step" data-status={tool?.status} open={expanded}>
    <summary onClick={event => { event.preventDefault(); detach(); setExpanded(value => !value); }}>
      {time}<Icon className="na-step-icon" size={14} aria-hidden="true"/>
      <span className="na-step-line" title={line}>{line}</span>
      {tool?.status === "error" ? <small>失败</small> : tool?.status === "running" ? <small>运行中</small> : null}
      <ChevronRight size={13} className="na-step-chevron" aria-hidden="true"/>
    </summary>
    {expanded && <div className="na-step-card">
      {tool && <div className="na-step-card-head">{peer ? `来自 ${input || "协作者"}` : tool.name}</div>}
      <div className="na-step-card-body">
        {!peer && input ? <pre className="na-step-input">{category === "shell" ? `$ ${input}` : path ? input.split("\n").map((part, i) => {
          const ref = parseFileRef(part.trim(), { loose: true });
          return <span key={i}>{i ? "\n" : ""}{ref ? <FileRefInline fileRef={ref}>{part}</FileRefInline> : part}</span>;
        }) : input}</pre> : null}
        {output ? <pre className="na-step-output">{output}</pre> : null}
      </div>
      {tool && !peer && <div className="na-step-card-foot" data-status={tool.status}>{tool.status === "ok" ? "成功" : tool.status === "error" ? "失败" : "运行中"}</div>}
    </div>}
  </details>;
});

/** Replace the live tail, keeping only a contiguous history before it. A
 * provisional message can move in or out of this page during the turn. */
export function refreshDetailPage(previous: DetailPage | undefined, page: DetailPage): DetailPage {
  if (!previous || !page.more) return page;
  const overlap = previous.items.findIndex(item => item.id === page.items[0]?.id);
  if (overlap <= 0) return page;
  return { ...page, items: prependItems(page.items, previous.items.slice(0, overlap)), more: previous.more };
}

// Mounted only for the selected tab/page, keyed by session, epoch and turn.
export function ExecutionDetails({ stream, target, turn, back }: {
  stream: CliStream; target: ExecutionTarget; turn: ConversationTurn; back(): void;
}) {
  const { key, turnId, epoch } = target;
  const { revision } = turn.info;
  const legacy = turn.legacyDetails;
  const [page, setPage] = useState(() => legacy ? undefined : cachedDetails(stream, key, epoch, turnId));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ text: string; revision: string; before?: string }>();
  const [query, setQuery] = useState("");
  const [following, setFollowing] = useState(true);
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const scroll = useTranscriptScroll({ scrollRef, contentRef, observeKey: turnId, onFollowingChange: setFollowing });
  const request = useRef<AbortController | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const initial = useRef(!page);
  const latest = useRef({ page, revision });
  latest.current = { page, revision };

  useLayoutEffect(() => {
    const trigger = document.activeElement;
    if (!trigger?.closest(".na-side-tabs")) scrollRef.current?.focus({ preventScroll: true });
    return () => {
      if (trigger instanceof HTMLElement && trigger.isConnected && document.activeElement?.closest(".na-execution")) {
        trigger.focus({ preventScroll: true });
      }
      request.current?.abort();
      request.current = null;
      clearTimeout(timer.current);
      timer.current = undefined;
    };
  }, []);

  const load = useCallback(async (before?: string) => {
    if (request.current) return;
    clearTimeout(timer.current);
    timer.current = undefined;
    const controller = new AbortController();
    request.current = controller;
    const { page: previous, revision: version } = latest.current;
    setBusy(true);
    setError(undefined);
    try {
      const result = await fetchTurnDetails(key, turnId, epoch, before, controller.signal);
      // A single reader owns this session/epoch/turn. Publish its page even if
      // another step arrived in flight; the revision then schedules one follow-up.
      if (controller.signal.aborted) return;
      const next = before && previous
        ? { ...previous, items: prependItems(previous.items, result.items), more: result.more }
        : refreshDetailPage(previous, { ...result, revision: version });
      if (next.more && (!next.items.length || (before && next.items[0]?.id === before))) throw new Error("未能读取更早的记录");
      rememberDetails(stream, key, epoch, turnId, next);
      if (before) scroll.capturePrependAnchor();
      setPage(next);
    } catch (cause) {
      if (!controller.signal.aborted && latest.current.revision === version) {
        setError({ text: cliErrorText(cause, "执行详情读取失败"), revision: version, before });
      }
    } finally {
      if (!controller.signal.aborted) { request.current = null; setBusy(false); }
    }
  }, [key, turnId, epoch, stream, scroll.capturePrependAnchor]);

  // One read in flight. A burst of revisions schedules just one trailing read;
  // do not restart the timer for each operation or a busy turn will starve it.
  useEffect(() => {
    if (legacy || busy || page?.revision === revision || error?.revision === revision || timer.current !== undefined) return;
    if (initial.current) {
      initial.current = false;
      void load();
    } else timer.current = setTimeout(() => void load(), 300);
  }, [legacy, busy, page, revision, error, load]);

  const needle = query.trim().toLowerCase();
  const records = useMemo(() => {
    const items = legacy ?? page?.items ?? [];
    if (!needle) return items;
    return items.filter(item => {
      const text = item.kind === "tool" ? [item.name, item.input, item.output].join("\n") : "text" in item ? item.text : "";
      return text.toLowerCase().includes(needle) || timeLabel(item.ts).includes(needle);
    });
  }, [legacy, page, needle]);
  useLayoutEffect(() => { scroll.applyLayout(); }, [records, scroll.applyLayout]);

  return <section className="na-execution" aria-label="执行记录" onKeyDown={event => {
    if (event.nativeEvent.isComposing) return;
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f") {
      event.preventDefault(); input.current?.focus(); input.current?.select();
    } else if (event.key === "Escape") {
      event.preventDefault(); event.stopPropagation();
      if (query) { setQuery(""); scroll.pinToBottom(); } else back();
    }
  }}>
    <label className="na-execution-search"><Search size={14} aria-hidden="true"/>
      <input ref={input} type="search" placeholder="搜索执行记录" aria-label="搜索执行记录" value={query} onChange={event => {
        setQuery(event.target.value);
        if (event.target.value.trim()) {
          scroll.detach();
          if (scrollRef.current) scrollRef.current.scrollTop = 0;
        } else scroll.pinToBottom();
      }}/>
    </label>
    {error && <div className="cli-notice" role="alert" data-level="error">{error.text}
      <button type="button" className="text-button" onClick={() => void load(error.before)}>重试</button>
    </div>}
    <div className="na-execution-scroll" ref={scrollRef} onScroll={scroll.onScroll} tabIndex={0} aria-label="本轮执行记录">
      <div className="cli-steps" ref={contentRef}>
        {page?.more && <button type="button" className="cli-older" disabled={busy} onClick={() => {
          scroll.detach(); void load(page.items[0]?.id);
        }}>加载更早的记录</button>}
        {records.map(item => <ExecutionRecord key={`${!!needle}:${item.id}`} item={item} searching={!!needle} detach={scroll.detach}/>)}
        {!records.length && !error && <div className="cli-empty" role="status">{busy ? "正在读取…" : needle ? "没有匹配的记录" : "暂无执行记录"}</div>}
      </div>
    </div>
    {!following && !needle && <button type="button" className="na-execution-latest" onClick={() => scroll.pinToBottom()}><ArrowDown size={13}/>回到最新</button>}
  </section>;
}
