import { MoreContent } from "../components/MoreContent";
import { applyTranscriptHighlights, clearTranscriptHighlights, SessionFindBar, useSessionFindShortcut } from "../components/SessionFindBar";
import { searchTranscriptEntries, type SearchableEntry } from "../transcript-search";
import { transcriptRows } from "./transcript";
// The chat-style record of a session: the newest page over HTTP, then pushes
// from the stream. Older pages load on request and keep the reader's place.
import { lazy, memo, Suspense, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { CLI_AGENT_MESSAGE_TOOL, canOfferManualCliTranslation, completedCliReplies, hasTranslatableEnglishCandidate, isInterruptRecord, isPlainUserMessageParts, normalizeCliTaskItem, parseSentAnnotations, parseUserMessageParts, translatableCliReplies, unwrapPastedContent, type CliEngine, type CliItem, type CliSentAnnotation, type CliSessionKey, type CliTranslationVerdictRecord } from "../../../shared/cli-agents";
import { MessageImages } from "../components/MessageImages";
import { parseMessageMedia, type MessageImage } from "../message-media";
import { localImageURL } from "./composer-additions";
import { AGENT_LABEL } from "./session-model";
import { useTranscriptScroll } from "../../lib/bottom-follow";
import {HarnessMark} from "./tokendance/HarnessMark";
import { Blocks, Brain, Check, ChevronDown, ChevronRight, Copy, FilePenLine, FileText, GitBranch, Languages, LoaderCircle, MessageSquare, MessageSquareText, Quote, Search, SquareTerminal, Wrench, X, type LucideIcon } from "lucide-react";
import { useCopyFeedback } from "../../lib/copy-text";
import { useChineseReply } from "./use-chinese-reply";
import { AnnotatedMessage } from "./AnnotatedMessage";
import { useReview, type Note } from "./WorkbenchReview";
import { cliErrorText, fetchItems, fetchTranslationEnabled, translateReply } from "./api";
import type { CliStream } from "./stream";
import { isLaunchKey } from "./launch-key";
import { localCacheScope } from "../local-content-cache";
import { cachedTranscript, persistTranscript, readTail, rememberTranscript, type ReadingPosition, type StoredTail } from "./transcript-cache";
import type { CliQueueEntry } from "./api";
import { applyTranscriptDelta, applyTranscriptSnapshot, findPendingInsertIndex, guideTimeline, type GuideMessage, activityStats, groupItems, replyTails, mergeItems, oldestId, prependItems, settlePending, toolSummary, userTurns, type ActivityItem, type Block, type TranscriptDelta, type TranscriptSyncState } from "./transcript";
import { parseTeamCard } from "./team";
import { TeamMessageCard } from "./TeamMessageCard";
import { extractTimelineTurns, MessageTimeline } from "./MessageTimeline";
import { fileName, parseFileRef, type FileRef } from "../../../shared/cli-files";
import { CliFileOpenContext, FileRefInline, SessionFileContext, useSessionFileOpener } from "./file-open";
import { PageCards } from "./PageCard";

type MessageEcho = { text: string; images?: readonly File[] };
const NO_PENDING: readonly (MessageEcho & { id: string })[] = [];
const NO_LOCAL_IMAGES: readonly MessageImage[] = [];
const NO_HIDDEN: ReadonlySet<string> = new Set();
const NO_NOTES: Note[] = [];
const EMPTY_TRANSCRIPT: TranscriptSyncState = { items: [], epoch: 0, more: false };

function readingPosition(scroller: HTMLElement): ReadingPosition | undefined {
  const top = scroller.getBoundingClientRect().top;
  for (const row of scroller.querySelectorAll<HTMLElement>("[data-find-id]")) {
    const rect = row.getBoundingClientRect();
    if (rect.bottom > top && row.dataset.findId) return { id: row.dataset.findId, offset: rect.top - top };
  }
}

/** Leaves out messages being edited or already resent, and the "interrupted" line their resend caused. */
export function withoutHidden(blocks: readonly Block[], hidden: ReadonlySet<string>): Block[] {
  if (!hidden.size) return blocks as Block[];
  const out: Block[] = [];
  let afterHidden = false;
  for (const block of blocks) {
    if (hidden.has(block.id)) { afterHidden = true; continue; }
    const interrupted = (block.kind === "user" && isInterruptRecord(block.item.text)) || (block.kind === "notice" && block.text === "已中断");
    if (afterHidden && interrupted) continue;
    afterHidden = false;
    out.push(block);
  }
  return out;
}

/** Earlier turns load on their own until this many user messages are in view. */
const MIN_TURNS_IN_VIEW = 3;
const MAX_AUTO_PAGES = 6;
/** Scrolling this close to the top loads the next older page. */
const OLDER_SCROLL_PX = 160;

// AgentDesktop imports this page, so its message renderer is loaded lazily.
const RichText = lazy(() => import("../AgentDesktop").then((module) => ({ default: module.RichText })));

type ToolCategory = "shell" | "read" | "edit" | "search" | "mcp" | "message" | "thinking" | "other";

function toolCategory(item: ActivityItem): ToolCategory {
  if (item.kind === "thinking") return "thinking";
  if (item.name === CLI_AGENT_MESSAGE_TOOL) return "message";
  const name = item.name.toLowerCase();
  if (/^(bash|shell|exec|terminal|command|run_command|device\.exec)/.test(name)) return "shell";
  if (/^(read|view|cat|ls|list|glob|file_read|read_file)/.test(name)) return "read";
  // Codex reports its file changes as `apply_patch`
  if (/^(edit|write|multiedit|notebookedit|patch|apply_patch|replace|create|edit_file|write_file)/.test(name)) return "edit";
  if (/^(grep|search|find|websearch|web_search|ripgrep)/.test(name)) return "search";
  if (/^(mcp|connector\.)/.test(name)) return "mcp";
  return "other";
}

const CATEGORY_ICON: Record<ToolCategory, LucideIcon> = {
  shell: SquareTerminal,
  read: FileText,
  edit: FilePenLine,
  search: Search,
  mcp: Blocks,
  message: MessageSquare,
  thinking: Brain,
  other: Wrench,
};

const CATEGORY_DONE_LABEL: Record<ToolCategory, string> = {
  shell: "运行了命令",
  read: "读取了文件",
  edit: "编辑了文件",
  search: "搜索了内容",
  mcp: "调用了工具集成",
  message: "收到协作者消息",
  thinking: "思考过程",
  other: "执行了操作",
};

const CATEGORY_LIVE_LABEL: Record<ToolCategory, string> = {
  shell: "正在执行命令",
  read: "正在执行读取",
  edit: "正在执行编辑",
  search: "正在执行搜索",
  mcp: "正在执行工具集成",
  message: "正在接收协作者消息",
  thinking: "正在执行思考",
  other: "正在执行操作",
};

function activityHeading(items: readonly ActivityItem[], live: boolean): { icon: LucideIcon; label: string } {
  const categories = [...new Set(items.map(toolCategory))];
  const primary: ToolCategory = categories.length === 1 ? categories[0] : (categories.find((c) => c !== "thinking") ?? "other");
  if (categories.length === 1) {
    return {
      icon: CATEGORY_ICON[primary],
      label: live ? CATEGORY_LIVE_LABEL[primary] : CATEGORY_DONE_LABEL[primary],
    };
  }
  return {
    icon: CATEGORY_ICON[primary],
    label: live ? `正在执行 · ${items.length} 项操作` : `执行了 ${items.length} 项操作`,
  };
}

function Activity({ items }: { items: ActivityItem[] }) {
  const stats = activityStats(items);
  const failed = items.filter((item) => item.kind === "tool" && item.status === "error").length;
  const heading = activityHeading(items, stats.live);
  const HeadIcon = heading.icon;
  return (
    <details data-testid="tool-activity" data-live={stats.live || undefined} className="na-activity">
      <summary className="na-activity-summary">
        <HeadIcon size={14} strokeWidth={1.75} className="na-activity-icon" aria-hidden="true" />
        <span className="na-activity-label">{heading.label}</span>
        {failed > 0 ? <span className="na-activity-failed">· {failed} 项失败</span> : null}
        <ChevronDown size={13} strokeWidth={1.75} className="na-activity-chevron" aria-hidden="true" />
      </summary>
      <div className="na-activity-list cli-steps">
        {items.map((item) => {
          const category = toolCategory(item);
          const StepIcon = CATEGORY_ICON[category];
          if (item.kind === "thinking") {
            return (
              <details key={item.id} className="cli-step na-step">
                <summary>
                  <StepIcon size={13.5} strokeWidth={1.75} className="na-step-icon" aria-hidden="true" />
                  <span className="na-step-line">思考过程</span>
                  <ChevronRight size={13} className="na-step-chevron" aria-hidden="true" />
                </summary>
                <div className="na-step-card">
                  <div className="na-step-card-head">思考</div>
                  <div className="na-step-card-body">
                    <pre className="na-step-output">{item.text}</pre>
                  </div>
                </div>
              </details>
            );
          }
          if (category === "message") {
            const sender = item.input.trim() || "协作者";
            const body = item.output?.trim() ?? "";
            const preview = toolSummary(body);
            return (
              <details key={item.id} className="cli-step na-step is-peer-message">
                <summary>
                  <StepIcon size={13.5} strokeWidth={1.75} className="na-step-icon" aria-hidden="true" />
                  <span className="na-step-line">{preview ? `${sender} · ${preview}` : sender}</span>
                  <ChevronRight size={13} className="na-step-chevron" aria-hidden="true" />
                </summary>
                <div className="na-step-card">
                  <div className="na-step-card-head">来自 {sender}</div>
                  {body ? (
                    <div className="na-step-card-body">
                      <pre className="na-step-output na-step-message">{body}</pre>
                    </div>
                  ) : null}
                </div>
              </details>
            );
          }
          const isShell = category === "shell";
          const inputText = item.input.trim();
          const line = toolSummary(item.input) || item.name;
          const lineRef = category === "read" || category === "edit" ? parseFileRef(line, { loose: true }) : undefined;
          // a Codex patch lists every changed path, one per line
          const inputRefs = category === "edit" && inputText.includes("\n") ? inputText.split("\n").map((entry) => parseFileRef(entry.trim(), { loose: true })) : undefined;
          const cardTitle = isShell ? "Shell" : item.name;
          const outputText = item.output?.trim() ?? "";
          return (
            <details key={item.id} className="cli-step na-step" data-status={item.status}>
              <summary>
                <StepIcon size={13.5} strokeWidth={1.75} className="na-step-icon" aria-hidden="true" />
                <code className="na-step-line">{item.status === "error" && isShell ? `Command failed (${line})` : lineRef ? <FileRefInline fileRef={lineRef}>{line}</FileRefInline> : line}</code>
                <ChevronRight size={13} className="na-step-chevron" aria-hidden="true" />
              </summary>
              <div className="na-step-card">
                <div className="na-step-card-head">{cardTitle}</div>
                <div className="na-step-card-body">
                  {inputText ? <pre className="na-step-input">{isShell ? `$ ${inputText}` : inputRefs?.every(Boolean)
                    ? inputRefs.map((ref, index) => <span key={index}>{index ? "\n" : ""}<FileRefInline fileRef={ref!}>{ref!.path}</FileRefInline></span>)
                    : inputText}</pre> : null}
                  {outputText ? <pre className="na-step-output">{outputText}</pre> : null}
                </div>
                <div className="na-step-card-foot" data-status={item.status}>
                  {item.status === "ok" ? <><Check size={12} strokeWidth={2.2} aria-hidden="true" />成功</>
                    : item.status === "error" ? <><X size={12} strokeWidth={2.2} aria-hidden="true" />失败</>
                    : <><LoaderCircle size={12} className="na-busy-icon" aria-hidden="true" />运行中</>}
                </div>
              </div>
            </details>
          );
        })}
      </div>
    </details>
  );
}

/** The HTML pages each turn wrote or changed, keyed by the turn's final reply (its page cards). */
export function htmlPagesByReply(blocks: readonly Block[], tails: ReadonlySet<string>): Map<string, string[]> {
  const byReply = new Map<string, string[]>();
  let pages: string[] = [];
  for (const block of blocks) {
    if (block.kind === "user") pages = [];
    else if (block.kind === "activity") {
      for (const item of block.items) {
        if (item.kind !== "tool" || toolCategory(item) !== "edit" || item.status === "error") continue;
        for (const line of item.input.split("\n")) {
          const ref = parseFileRef(line.trim(), { loose: true });
          if (!ref || !/\.html?$/i.test(ref.path)) continue;
          const same = pages.findIndex((page) => page.toLowerCase() === ref.path.toLowerCase());
          if (same >= 0) pages.splice(same, 1);
          pages.push(ref.path);
        }
      }
    } else if (block.kind === "assistant" && tails.has(block.id) && pages.length) byReply.set(block.id, [...pages].reverse());
  }
  return byReply;
}

/** Streaming text must stay unchanged this long before Core auto-translation runs on an in-flight block. */
export const CORE_STREAM_STABLE_MS = 1500;

interface CoreReply { key: CliSessionKey; id: string; auto?: boolean; debounce?: boolean; verdict?: CliTranslationVerdictRecord }

export function ReplyText({ source, supplied, local = true, core, actions, onBranch, branching = false, after }: {
  source: string; supplied?: string; local?: boolean; core?: CoreReply; actions?: boolean; onBranch?(): void; branching?: boolean;
  /** shown under the text, above copy and branch (the turn's page cards) */
  after?: ReactNode;
}) {
  const [originalSource, setOriginalSource] = useState("");
  const original = originalSource === source;
  const localReply = useChineseReply(local && !core ? source : "", supplied);
  const [remote, setRemote] = useState<{ source: string; text?: string; status: "idle" | "working" | "failed"; manualEmpty?: boolean; offerManual?: boolean }>({ source: "", status: "idle" });
  const [manualReq, setManualReq] = useState<{ source: string; attempt: number }>({ source: "", attempt: 0 });
  const translatedRef = useRef<{ key?: string; itemId?: string; source?: string }>({});
  const key = core?.key, itemId = core?.id, auto = core ? core.auto !== false : false;
  const persistedVerdict = core?.verdict;
  const manualAttempt = manualReq.source === source ? manualReq.attempt : 0;
  const mode: "none" | "auto" | "debounce" | "manual" = !key || !itemId || supplied
    ? "none"
    : manualAttempt > 0 ? "manual"
    : auto ? "auto"
    : core?.debounce ? "debounce" : "none";
  useEffect(() => {
    if (!key || !itemId || supplied || mode === "none") return;
    const manual = mode === "manual";
    const debounced = mode === "debounce";
    if (!manual && persistedVerdict?.verdict === "chinese") return;
    if (!manual && translatedRef.current.key === key && translatedRef.current.itemId === itemId && translatedRef.current.source === source) return;
    if (!manual && !hasTranslatableEnglishCandidate(source)) return;
    if (manual && !/[a-z]{3,}/i.test(source)) {
      setRemote({ source, status: "idle", manualEmpty: true });
      return;
    }
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const run = () => {
      if (controller.signal.aborted) return;
      setRemote({ source, status: "working" });
      void translateReply(
        key,
        itemId,
        source,
        controller.signal,
        manual ? { manual: true } : debounced ? { settled: true } : undefined,
      ).then(result => {
        if (controller.signal.aborted) return;
        if (result.translation) {
          translatedRef.current = { key, itemId, source };
          setRemote({ source, text: result.translation, status: "idle" });
        } else {
          if (result.verdict) translatedRef.current = { key, itemId, source };
          setRemote({
            source,
            status: "idle",
            ...(manual ? { manualEmpty: true } : {}),
            ...(result.verdict !== undefined ? { offerManual: result.offerManual === true } : {}),
          });
        }
      }, () => {
        if (!controller.signal.aborted) setRemote({ source, status: "failed" });
      });
    };
    if (debounced) timer = setTimeout(run, CORE_STREAM_STABLE_MS);
    else run();
    return () => {
      if (timer !== undefined) clearTimeout(timer);
      controller.abort();
    };
  }, [key, itemId, source, supplied, mode, manualAttempt, persistedVerdict]);
  const remoteReply = remote.source === source ? remote.text : undefined;
  const remoteStatus = remote.source === source ? remote.status : "idle";
  const manualEmpty = remote.source === source && remote.manualEmpty === true;
  const translation = localReply.translation ?? (core ? remoteReply : undefined);
  const status = core ? remoteStatus : localReply.status;
  const triggerManual = () => setManualReq(prev => ({ source, attempt: prev.source === source ? prev.attempt + 1 : 1 }));
  const request = core ? triggerManual : localReply.request;
  const resolvedOfferManual = remote.source === source && remote.offerManual !== undefined
    ? remote.offerManual
    : persistedVerdict !== undefined
      ? persistedVerdict.offerManual
      : canOfferManualCliTranslation(source);
  const offerManual = !!core && !supplied && !translation && status === "idle" && !manualEmpty && resolvedOfferManual;
  const shown = original ? source : translation || source;
  const copied = useCopyFeedback(shown);
  const media = useMemo(() => parseMessageMedia(shown, true), [shown]);
  const text = media.images.length ? media.text : shown;
  const CopyIcon = copied.state === "copied" ? Check : copied.state === "failed" ? X : Copy;
  const openFile = useSessionFileOpener();
  return <>
    <MessageImages images={media.images} fitImage/>
    {text ? <Suspense fallback={<p className="cli-plain">{text}</p>}><RichText value={text} onOpenFile={openFile}/></Suspense> : null}
    {translation ? <button type="button" className="text-button na-original" onClick={() => setOriginalSource(original ? "" : source)}>
      <Languages size={12}/>{original ? "查看中文" : "查看原文"}
    </button> : status !== "idle" ? <button type="button" className="text-button na-original" disabled={status === "working"} onClick={request}>
      <Languages size={12}/>{status === "working" ? "正在翻译…" : status === "failed" ? "重试翻译" : "翻译成中文"}
    </button> : offerManual ? <button type="button" className="text-button na-original" onClick={triggerManual}>
      <Languages size={12}/>翻译成中文
    </button> : manualEmpty ? <span className="na-original">无需翻译</span> : null}
    {after}
    {actions && <div className="na-reply-actions">
      <button type="button" aria-label="复制" title={copied.state === "copied" ? "已复制" : copied.state === "failed" ? "复制失败" : "复制"} onClick={copied.copy}>
        <CopyIcon size={13} strokeWidth={1.75} aria-hidden="true" />
        <span>{copied.state === "copied" ? "已复制" : copied.state === "failed" ? "复制失败" : "复制"}</span>
      </button>
      {onBranch && <button type="button" aria-label="分支到新会话" title="分支到新会话" disabled={branching} onClick={onBranch}>
        {branching ? <LoaderCircle size={13} strokeWidth={1.75} className="na-busy-icon" aria-hidden="true" /> : <GitBranch size={13} strokeWidth={1.75} aria-hidden="true" />}
        <span>{branching ? "分支中…" : "分支"}</span>
      </button>}
    </div>}
  </>;
}

function Byline({ engine, ts }: { engine?: CliEngine; ts?: number }) {
  return (
    <div className="na-byline">
      <HarnessMark agentId={engine ?? "claude"} />
      <b>{engine ? AGENT_LABEL[engine] : "助手"}</b>
      {ts && ts > 0 ? <time>{new Date(ts).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" })}</time> : null}
    </div>
  );
}

function progressTimestamp(blocks: readonly Block[]): number | undefined {
  let latest = 0;
  for (const block of blocks) {
    if (block.kind === "assistant" && block.item.ts > latest) latest = block.item.ts;
    else if (block.kind === "activity") {
      for (const item of block.items) if (item.ts > latest) latest = item.ts;
    }
  }
  return latest > 0 ? latest : undefined;
}

interface BlockViewProps {
  block: Block;
  engine?: CliEngine;
  translations?: Record<string, string>;
  onEdit?: (messageId: string, text: string) => void;
  onSelectSession?: (key: CliSessionKey) => void;
  guideStatus?: string;
  byline?: boolean;
  actions?: boolean;
  local: boolean;
  coreKey?: CliSessionKey;
  coreAuto?: boolean;
  coreDebounce?: boolean;
  coreVerdict?: CliTranslationVerdictRecord;
  onBranch?: (messageId: string) => void;
  branching?: boolean;
  progress?: ReactNode;
  canAnnotate?: boolean;
  notes?: Note[];
  onNotes?: (notes: Note[]) => void;
  onSide?: (quote: string, message: string) => Promise<void>;
  flash?: boolean;
  findHit?: boolean;
  findActive?: boolean;
  pagesKey?: CliSessionKey;
  pagePaths?: readonly string[];
}

const BlockView = memo(function BlockView({
  block,
  engine,
  translations,
  onEdit,
  onSelectSession,
  guideStatus,
  byline = true,
  actions = true,
  local,
  coreKey,
  coreAuto,
  coreDebounce,
  coreVerdict,
  onBranch,
  branching = false,
  progress,
  canAnnotate = false,
  notes = NO_NOTES,
  onNotes,
  onSide,
  flash = false,
  findHit = false,
  findActive = false,
  pagesKey,
  pagePaths,
}: BlockViewProps) {
  const core = useMemo<CoreReply | undefined>(
    () => (coreKey ? { key: coreKey, id: block.id, auto: coreAuto, debounce: coreDebounce, verdict: coreVerdict } : undefined),
    [coreKey, block.id, coreAuto, coreDebounce, coreVerdict],
  );
  const handleBranch = useMemo(
    () => (onBranch ? () => onBranch(block.id) : undefined),
    [onBranch, block.id],
  );
  // onEdit is passed only for a message that may still be revised
  const findAttrs = {
    "data-find-id": block.id,
    "data-find-hit": findHit ? "1" : undefined,
    "data-find-active": findActive ? "1" : undefined,
  };
  const wrapAnnotated = (node: ReactNode) =>
    canAnnotate && onNotes
      ? <AnnotatedMessage onSide={onSide} id={block.id} notes={notes} onNotes={onNotes}>{node}</AnnotatedMessage>
      : node;

  switch (block.kind) {
    case "user": {
      if (isInterruptRecord(block.item.text)) return wrapAnnotated(<div className="cli-notice">你已中断本次请求</div>);
      const teamCard = parseTeamCard(block.item.text);
      if (teamCard) return wrapAnnotated(<div {...findAttrs}><TeamMessageCard card={teamCard} onSelectSession={onSelectSession} /></div>);
      const fullUserText = [block.item.text, ...(block.item.images ?? []).filter(path => path.startsWith("/api/cli-agents/images/") && !block.item.text.includes(path))].filter(Boolean).join("\n");
      return wrapAnnotated(
        <div className="cli-msg is-user" data-testid="cli-user" data-turn-id={block.id} {...findAttrs} data-timeline-flash={flash ? "1" : undefined}>
          <UserMessageContent text={fullUserText}/>
          {onEdit ? <div className="na-user-actions"><button type="button" className="text-button na-edit-resend" aria-label="编辑并重发这条消息" title="编辑并重发" onClick={() => onEdit(block.item.id, fullUserText)}>编辑并重发</button></div> : null}
          {guideStatus && <small>{guideStatus}</small>}
          {block.item.queued ? <small>排队中</small> : null}
        </div>,
      );
    }
    case "assistant": {
      const reply = (
        <ReplyText
          actions={actions}
          onBranch={handleBranch}
          branching={branching}
          source={block.item.text}
          local={local}
          core={core}
          supplied={translations && Object.hasOwn(translations, block.item.text) ? translations[block.item.text] : undefined}
          after={pagesKey && pagePaths?.length ? <PageCards sessionKey={pagesKey} paths={pagePaths}/> : undefined}
        />
      );
      return (
        <div className="cli-msg is-assistant markdown" data-testid="cli-assistant" {...findAttrs}>
          {byline ? <Byline engine={engine} ts={block.item.ts}/> : null}
          {progress}
          {wrapAnnotated(reply)}
        </div>
      );
    }
    case "activity":
      return wrapAnnotated(
        <div className="cli-msg is-activity" {...findAttrs}>
          {byline ? <Byline engine={engine} ts={block.items[0]?.ts}/> : null}
          <Activity items={block.items} />
        </div>,
      );
    case "notice": {
      const teamCard = parseTeamCard(block.text);
      if (teamCard) return wrapAnnotated(<div {...findAttrs}><TeamMessageCard card={teamCard} onSelectSession={onSelectSession} /></div>);
      return wrapAnnotated(<div className="cli-notice" {...findAttrs} data-level={block.level} role={block.level === "error" ? "alert" : undefined}>{block.text}</div>);
    }
  }
});

const CLAUDE_OFFICIAL_STARBURST_PATH =
  "m19.6 66.5 19.7-11 .3-1-.3-.5h-1l-3.3-.2-11.2-.3L14 53l-9.5-.5-2.4-.5L0 49l.2-1.5 2-1.3 2.9.2 6.3.5 9.5.6 6.9.4L38 49.1h1.6l.2-.7-.5-.4-.4-.4L29 41l-10.6-7-5.6-4.1-3-2-1.5-2-.6-4.2 2.7-3 3.7.3.9.2 3.7 2.9 8 6.1L37 36l1.5 1.2.6-.4.1-.3-.7-1.1L33 25l-6-10.4-2.7-4.3-.7-2.6c-.3-1-.4-2-.4-3l3-4.2L28 0l4.2.6L33.8 2l2.6 6 4.1 9.3L47 29.9l2 3.8 1 3.4.3 1h.7v-.5l.5-7.2 1-8.7 1-11.2.3-3.2 1.6-3.8 3-2L61 2.6l2 2.9-.3 1.8-1.1 7.7L59 27.1l-1.5 8.2h.9l1-1.1 4.1-5.4 6.9-8.6 3-3.5L77 13l2.3-1.8h4.3l3.1 4.7-1.4 4.9-4.4 5.6-3.7 4.7-5.3 7.1-3.2 5.7.3.4h.7l12-2.6 6.4-1.1 7.6-1.3 3.5 1.6.4 1.6-1.4 3.4-8.2 2-9.6 2-14.3 3.3-.2.1.2.3 6.4.6 2.8.2h6.8l12.6 1 3.3 2 1.9 2.7-.3 2-5.1 2.6-6.8-1.6-16-3.8-5.4-1.3h-.8v.4l4.6 4.5 8.3 7.5L89 80.1l.5 2.4-1.3 2-1.4-.2-9.2-7-3.6-3-8-6.8h-.5v.7l1.8 2.7 9.8 14.7.5 4.5-.7 1.4-2.6 1-2.7-.6-5.8-8-6-9-4.7-8.2-.5.4-2.9 30.2-1.3 1.5-3 1.2-2.5-2-1.4-3 1.4-6.2 1.6-8 1.3-6.4 1.2-7.9.7-2.6v-.2H49L43 72l-9 12.3-7.2 7.6-1.7.7-3-1.5.3-2.8L24 86l10-12.8 6-7.9 4-4.6-.1-.5h-.3L17.2 77.4l-4.7.6-2-2 .2-3 1-1 8-5.5Z";

const CODEX_CHATGPT_BLOSSOM_PATH =
  "M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z";

const GEMINI_SPARKLE_PATH =
  "M12 1C12 7.075 7.075 12 1 12C7.075 12 12 16.925 12 23C12 16.925 16.925 12 23 12C16.925 12 12 7.075 12 1Z";

function GeminiSparkleSvg() {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "") || "gem";
  return (
    <svg viewBox="0 0 24 24" focusable="false">
      <defs>
        <radialGradient id={`${uid}-r`} cx="19" cy="5" r="12" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#EA4335" /><stop offset="62%" stopColor="#EA4335" stopOpacity="0.85" /><stop offset="100%" stopColor="#EA4335" stopOpacity="0" />
        </radialGradient>
        <radialGradient id={`${uid}-y`} cx="5" cy="5" r="12" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#FBBC04" /><stop offset="62%" stopColor="#FBBC04" stopOpacity="0.88" /><stop offset="100%" stopColor="#FBBC04" stopOpacity="0" />
        </radialGradient>
        <radialGradient id={`${uid}-g`} cx="5" cy="19" r="12" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#34A853" /><stop offset="62%" stopColor="#34A853" stopOpacity="0.88" /><stop offset="100%" stopColor="#34A853" stopOpacity="0" />
        </radialGradient>
      </defs>
      <path d={GEMINI_SPARKLE_PATH} fill="#4285F4" />
      <path d={GEMINI_SPARKLE_PATH} fill={`url(#${uid}-r)`} />
      <path d={GEMINI_SPARKLE_PATH} fill={`url(#${uid}-y)`} />
      <path d={GEMINI_SPARKLE_PATH} fill={`url(#${uid}-g)`} />
    </svg>
  );
}

const NEXAGENT_COMPANION_PATH =
  "M64 267C64 153 138 78 249 78C291 78 330 91 360 111C382 104 402 85 419 64C430 100 427 138 413 166C438 194 450 230 448 271C444 378 367 440 257 440C143 440 64 382 64 267Z";

function NexAgentCompanionSvg() {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "") || "na";
  return (
    <svg viewBox="0 0 512 512" focusable="false">
      <defs>
        <linearGradient id={`${uid}-g`} x1="150" y1="85" x2="346" y2="435" gradientUnits="userSpaceOnUse">
          <stop stopColor="#38BA72" />
          <stop offset="1" stopColor="#097246" />
        </linearGradient>
      </defs>
      <path fill={`url(#${uid}-g)`} d={NEXAGENT_COMPANION_PATH} />
      <g className="na-companion-eyes" fill="#F4FFF6">
        <rect x="174" y="212" width="43" height="82" rx="21.5" />
        <rect x="285" y="212" width="43" height="82" rx="21.5" />
      </g>
    </svg>
  );
}

/** Concise one-line description of what the agent is currently executing in the active turn. */
export function liveWorkingCommand(items: readonly CliItem[]): string | undefined {
  let latestItem: CliItem | undefined;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    if (item.kind === "user") break;
    if (!latestItem) latestItem = item;
    if (item.kind === "tool" && item.status === "running") {
      const category = toolCategory(item);
      const summary = toolSummary(category === "message" ? (item.output ?? item.input) : item.input);
      switch (category) {
        case "shell": return summary ? `运行 ${summary}` : "运行命令";
        case "read": return summary ? `读取 ${summary}` : "读取文件";
        case "edit": return summary ? `编辑 ${summary}` : "编辑文件";
        case "search": return summary ? `搜索 ${summary}` : "搜索内容";
        case "message": {
          const sender = item.input.trim() || "协作者";
          return summary ? `${sender} · ${summary}` : `接收 ${sender} 消息`;
        }
        default: return summary ? `${item.name} · ${summary}` : item.name;
      }
    }
  }
  if (latestItem?.kind === "thinking") return "正在思考…";
  return undefined;
}

/** Style 1: soft luminance shimmer sweep with clean two-phase non-overlapping swap. */
function LiveWorkingCommand({ text }: { text: string }) {
  const [shown, setShown] = useState(text);
  const [phase, setPhase] = useState<"idle" | "out" | "in">("idle");
  const shownRef = useRef(text);
  const timerRef = useRef<number | null>(null);
  const raf1Ref = useRef<number | null>(null);
  const raf2Ref = useRef<number | null>(null);

  useEffect(() => {
    if (text === shownRef.current) return;
    if (timerRef.current !== null) { window.clearTimeout(timerRef.current); timerRef.current = null; }
    if (raf1Ref.current !== null) { cancelAnimationFrame(raf1Ref.current); raf1Ref.current = null; }
    if (raf2Ref.current !== null) { cancelAnimationFrame(raf2Ref.current); raf2Ref.current = null; }

    if (typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) {
      shownRef.current = text;
      setShown(text);
      setPhase("idle");
      return;
    }

    setPhase("out");
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      shownRef.current = text;
      setShown(text);
      setPhase("in");
      raf1Ref.current = requestAnimationFrame(() => {
        raf1Ref.current = null;
        raf2Ref.current = requestAnimationFrame(() => {
          raf2Ref.current = null;
          setPhase("idle");
        });
      });
    }, 110);
  }, [text]);

  useEffect(() => () => {
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    if (raf1Ref.current !== null) cancelAnimationFrame(raf1Ref.current);
    if (raf2Ref.current !== null) cancelAnimationFrame(raf2Ref.current);
  }, []);

  return (
    <span className="na-working-cmd-viewport" title={shown}>
      <span className="na-working-cmd" data-phase={phase === "idle" ? undefined : phase}>
        {shown}
      </span>
    </span>
  );
}

/** The agent is working on the turn: Claude uses Anthropic's hand-drawn starburst with warm ember breathing;
 * Codex uses classic ChatGPT blossom with damped 60° step; Antigravity uses Google Gemini sparkle with damped 90° step;
 * ZCode and default engines use the NexAgent companion with attentive blink and subtle thinking glance.
 * The agent's name heads it only when nothing of this reply is shown yet. */
export function WorkingRow({ engine, label, command, byline }: { engine?: CliEngine; label: string; command?: string; byline: boolean }) {
  const activeEngine = engine ?? "claude";
  const displayCommand = command?.trim() || label;
  return (
    <div className="cli-msg is-assistant na-working" data-testid="cli-working" data-engine={activeEngine}>
      {byline ? <div className="na-byline"><HarnessMark agentId={activeEngine} /><b>{engine ? AGENT_LABEL[engine] : "助手"}</b></div> : null}
      <div className="na-working-indicator">
        {activeEngine === "claude" ? (
          <div className="na-working-dots" data-kind="claude-ember" role="status" aria-label={label}>
            <span className="na-claude-halo" aria-hidden="true" />
            <span className="na-claude-halo-inner" aria-hidden="true" />
            <span className="na-claude-mark" aria-hidden="true">
              <svg viewBox="0 0 100 100" focusable="false">
                <path fill="currentColor" d={CLAUDE_OFFICIAL_STARBURST_PATH} />
              </svg>
            </span>
          </div>
        ) : activeEngine === "codex" ? (
          <div className="na-working-dots" data-kind="codex-step" role="status" aria-label={label}>
            <span className="na-codex-halo" aria-hidden="true" />
            <span className="na-codex-halo-inner" aria-hidden="true" />
            <span className="na-codex-mark" aria-hidden="true">
              <svg viewBox="0 0 24 24" focusable="false">
                <path fill="currentColor" d={CODEX_CHATGPT_BLOSSOM_PATH} />
              </svg>
            </span>
          </div>
        ) : activeEngine === "agy" ? (
          <div className="na-working-dots" data-kind="agy-gemini" role="status" aria-label={label}>
            <span className="na-agy-halo" aria-hidden="true" />
            <span className="na-agy-halo-inner" aria-hidden="true" />
            <span className="na-agy-mark" aria-hidden="true">
              <GeminiSparkleSvg />
            </span>
          </div>
        ) : (
          <div className="na-working-dots" data-kind="nexagent-companion" role="status" aria-label={label}>
            <span className="na-companion-halo" aria-hidden="true" />
            <span className="na-companion-halo-inner" aria-hidden="true" />
            <span className="na-companion-mark" aria-hidden="true">
              <NexAgentCompanionSvg />
            </span>
          </div>
        )}
        {displayCommand ? <LiveWorkingCommand text={displayCommand} /> : null}
      </div>
    </div>
  );
}

/** Which assistant blocks head their reply: the first one after each user message. */
export function replyHeads(blocks: readonly Block[]): { heads: Set<string>; replying: boolean } {
  const heads = new Set<string>();
  let replying = false;
  for (const block of blocks) {
    if (block.kind === "user") replying = false;
    else if (block.kind === "assistant" && !replying) { heads.add(block.id); replying = true; }
  }
  return { heads, replying };
}

/** How long after sending a message may still be edited and resent once the turn is no longer active. */
export const EDIT_WINDOW_MS = 20_000;

/** The latest user message may be edited while the session is active (even after the model begins answering)
 * or within EDIT_WINDOW_MS of sending. `next` is when the time window expires while idle. */
export function editableMessages(blocks: readonly Block[], now: number, active = false): { ids: Set<string>; next: number | null } {
  const ids = new Set<string>();
  let next: number | null = null;
  for (let i = blocks.length - 1; i >= 0; i--) {
    const block = blocks[i];
    if (block.kind !== "user" || block.item.queued || isInterruptRecord(block.item.text) || parseTeamCard(block.item.text)) continue;
    const until = block.item.ts + EDIT_WINDOW_MS;
    if (active || (block.item.ts > 0 && until > now)) {
      ids.add(block.id);
      if (!active && block.item.ts > 0 && until > now) next = until;
    }
    break;
  }
  return { ids, next };
}

function UserQuoteCard({ text }: { text: string }) {
  const long = text.length > 120 || text.split("\n").length > 3;
  const [expanded, setExpanded] = useState(false);
  const toggle = () => {
    if (!long) return;
    if (window.getSelection?.()?.toString()) return;
    setExpanded((value) => !value);
  };
  return (
    <blockquote
      className="na-user-quote"
      data-collapsible={long ? "1" : undefined}
      data-expanded={expanded ? "1" : undefined}
      title={long ? (expanded ? "点击收起引用" : "点击展开完整引用") : undefined}
      onClick={toggle}
    >
      <span className="na-user-quote-body">{text}</span>
    </blockquote>
  );
}

function SentAnnotationsPill({ annotations }: { annotations: readonly CliSentAnnotation[] }) {
  const [open, setOpen] = useState(false);
  const [placement, setPlacement] = useState<"top" | "bottom">("top");
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const outside = (event: Event) => {
      if (!wrapRef.current?.contains(event.target as Node)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  const toggle = () => {
    if (open) {
      setOpen(false);
      return;
    }
    const el = wrapRef.current;
    if (el) {
      const rect = el.getBoundingClientRect();
      const scrollHost = el.closest(".cli-transcript");
      const topLimit = scrollHost ? scrollHost.getBoundingClientRect().top : 0;
      setPlacement(rect.top - topLimit < 220 ? "bottom" : "top");
    }
    setOpen(true);
  };

  return (
    <div ref={wrapRef} className="na-sent-annotations" data-open={open ? "1" : undefined}>
      {open ? (
        <div
          className="na-sent-notes-popover"
          data-placement={placement}
          role="dialog"
          aria-label="已发送注释"
        >
          <div className="na-notes-list is-readonly" role="list">
            {annotations.map((ann, index) => (
              <div key={`${index}-${ann.quote.slice(0, 24)}`} className="na-note-row" role="listitem">
                <span className="na-note-index">{index + 1}.</span>
                <div className="na-note-content">
                  <div className="na-note-label">所选文本:</div>
                  <div className="na-note-quote">{ann.quote}</div>
                  <div className="na-note-label is-comment">用户评论:</div>
                  <div className="na-note-comment">{ann.body}</div>
                </div>
              </div>
            ))}
          </div>
        </div>
      ) : null}
      <button
        type="button"
        className="na-sent-notes-pill"
        aria-expanded={open}
        onClick={toggle}
      >
        <MessageSquareText size={14} aria-hidden="true"/>
        <span>{annotations.length} 条注释</span>
      </button>
    </div>
  );
}

function UserMessageContent({ text: raw, localImages = NO_LOCAL_IMAGES }: { text: string; localImages?: readonly MessageImage[] }) {
  const text = unwrapPastedContent(raw);
  const media = useMemo(() => parseMessageMedia(text, true), [text]);
  const caption = media.images.length ? media.text : text;
  const parsedAnn = useMemo(() => (caption ? parseSentAnnotations(caption) : { text: "", annotations: [] }), [caption]);
  const bodyText = parsedAnn.annotations.length ? parsedAnn.text : caption;
  const parts = useMemo(() => (bodyText ? parseUserMessageParts(bodyText) : []), [bodyText]);
  const images = localImages.length ? [...localImages, ...media.images] : media.images;
  const hasMedia = images.length > 0;
  // the pictures sit in the message's top-left corner, outside the bubble so they never inflate it;
  // without words they stand on their own
  const plain = parts.length === 0 || isPlainUserMessageParts(parts);
  return <>
    {hasMedia ? <MessageImages images={images} fitImage/> : null}
    {bodyText ? (
      <div className="cli-bubble" data-media={hasMedia ? true : undefined}>
        {plain ? bodyText : (
          <div className="na-user-parts">
            {parts.map((part, index) => (
              part.kind === "quote"
                ? <UserQuoteCard key={`q-${index}`} text={part.text}/>
                : <div key={`t-${index}`} className="na-user-text">
                    {part.segments.map((seg, segIndex) => (
                      seg.kind === "quoteChip"
                        ? <span key={`c-${segIndex}`} className="na-user-quote-chip">
                            <Quote size={10} aria-hidden="true"/>
                            <span>引用</span>
                          </span>
                        : <span key={`s-${segIndex}`}>{seg.text}</span>
                    ))}
                  </div>
            ))}
          </div>
        )}
      </div>
    ) : null}
    {parsedAnn.annotations.length ? <SentAnnotationsPill annotations={parsedAnn.annotations}/> : null}
  </>;
}

/** A message the user sent that the session's records do not hold yet. */
export function EchoMessage({ text, images }: MessageEcho) {
  const [local, setLocal] = useState<{ files: readonly File[]; images: MessageImage[] }>();
  useEffect(() => {
    if (!images?.length) return;
    let live = true;
    void Promise.all(images.map(async (file, index) => ({
      id: `local-${index}`, previewUrl: await localImageURL(file), url: "", name: "图片", alt: "图片",
    }))).then(previews => {
      if (live) setLocal({ files: images, images: previews.filter(item => item.previewUrl) });
    });
    return () => { live = false; };
  }, [images]);
  return (
    <div className="cli-msg is-user" data-testid="cli-user-echo">
      <UserMessageContent text={text} localImages={local?.files === images ? local?.images : undefined}/>
    </div>
  );
}

export const TranscriptView = memo(function TranscriptView({ stream, sessionKey, engine, notes = NO_NOTES, onNotes, onSide, onItems, onEdit, onBranch, branching = false, onSelectSession, onEchoSettled, echo, guides, queueEntries, pending = NO_PENDING, hidden = NO_HIDDEN, working, deliveryLabel, scrollPinNonce = 0, active = false, running = active, compact = false }: { deliveryLabel?: string; scrollPinNonce?: number; guides?: readonly GuideMessage[]; queueEntries?: readonly CliQueueEntry[]; active?: boolean; running?: boolean; compact?: boolean; hidden?: ReadonlySet<string>; echo?: MessageEcho & { at: number }; pending?: readonly (MessageEcho & { id: string; at?: number; known?: ReadonlySet<string> })[]; working?: { label: string }; onItems?(items: CliItem[]): void; onSide?(quote: string, message: string): Promise<void>; onEdit?(messageId: string, text: string): void; onBranch?(messageId: string): void; branching?: boolean; onSelectSession?(key: CliSessionKey): void; onEchoSettled?(key: CliSessionKey): void; engine?: CliEngine; stream: CliStream; sessionKey: CliSessionKey; notes?: Note[]; onNotes?(notes: Note[]): void }) {
  const review=useReview(), details=review?.records[sessionKey];
  const openFileIn = useContext(CliFileOpenContext);
  // Agents often name a file by its bare name ("items.ts"): use the full path the session's own tools touched.
  const touchedFiles = useRef(new Map<string, string>());
  const openFile = useMemo(() => openFileIn ? (ref: FileRef, external: boolean) => {
    const known = /[\\/]/.test(ref.path) || ref.path.startsWith("~") ? undefined : touchedFiles.current.get(ref.path.toLowerCase());
    openFileIn(sessionKey, known ? { ...ref, path: known } : ref, external);
  } : undefined, [openFileIn, sessionKey]);
  const memory = useMemo(() => cachedTranscript(stream, sessionKey), [stream, sessionKey]);
  const [transcript, setTranscript] = useState<TranscriptSyncState>(() => memory ?? EMPTY_TRANSCRIPT);
  // Disk pages omit tool calls and thinking. Never use that sparse preview as a pagination cursor
  // or merge it with a live page: the first authoritative response replaces it, even if empty.
  const [preview, setPreview] = useState<CliItem[] | null>(null);
  const items = transcript.items.length ? transcript.items : preview ?? transcript.items;
  const more = transcript.more;
  useEffect(() => {
    const byName = new Map<string, string>();
    for (const item of items) {
      if (item.kind !== "tool") continue;
      for (const line of item.input.split("\n")) {
        const ref = parseFileRef(line.trim(), { loose: true });
        if (ref && /[\\/]/.test(ref.path)) byName.set(fileName(ref.path).toLowerCase(), ref.path);
      }
    }
    touchedFiles.current = byName;
  }, [items]);
  const [translationEnabled, setTranslationEnabled] = useState(memory?.translationEnabled);
  const [translationVerdicts, setTranslationVerdicts] = useState<Record<string, CliTranslationVerdictRecord>>(() => memory?.translationVerdicts ?? {});
  useEffect(() => { onItems?.(transcript.items); }, [transcript.items, onItems]);
  const [loading, setLoading] = useState(true);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [olderError, setOlderError] = useState("");
  const [error, setError] = useState("");
  const scrollRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const scroll = useTranscriptScroll({ scrollRef, contentRef: listRef, observeKey: sessionKey });
  const prevSessionKeyRef = useRef<CliSessionKey | null>(null);
  const itemsRef = useRef(transcript.items);
  itemsRef.current = transcript.items;
  const latestTranscript = useRef({ sessionKey, ...transcript, translationEnabled, translationVerdicts });
  latestTranscript.current = { sessionKey, ...transcript, translationEnabled, translationVerdicts };
  const position = useRef<ReadingPosition | undefined>(undefined);
  useLayoutEffect(() => {
    const scroller = scrollRef.current;
    const anchor = memory?.position;
    if (scroller && anchor) {
      const row = [...scroller.querySelectorAll<HTMLElement>("[data-find-id]")].find(el => el.dataset.findId === anchor.id);
      if (row) {
        scroll.reset(false);
        scroller.scrollTop += row.getBoundingClientRect().top - scroller.getBoundingClientRect().top - anchor.offset;
      }
    }
    return () => {
      position.current = scroller && !scroll.followingRef.current ? readingPosition(scroller) : undefined;
    };
  }, [sessionKey, memory, scroll.followingRef, scroll.reset]);
  const fetchedAt = useRef(0);
  const streamResets = useRef(0);
  const refreshDeltas = useRef<TranscriptDelta[] | null>(null);
  const generation = useRef(0);
  const localTail = useRef<StoredTail | undefined>(undefined);

  const loadFirst = useCallback(async () => {
    const mine = ++generation.current;
    const resetAtStart = streamResets.current;
    const pushed: TranscriptDelta[] = [];
    refreshDeltas.current = pushed;
    setLoading(true);
    setError("");
    try {
      const page = await fetchItems(sessionKey);
      if (generation.current !== mine) return;
      // Pushes that arrived while the page was loading stay.
      if (streamResets.current === resetAtStart) {
        setPreview(null);
        setTranscript((current) => {
          let next = applyTranscriptSnapshot(current, { items: page.items, more: page.more, epoch: page.epoch });
          for (const delta of pushed) next = applyTranscriptDelta(next, delta);
          return next;
        });
      }
      setTranslationEnabled(page.translationEnabled ?? null);
      if (page.translationVerdicts) {
        setTranslationVerdicts(prev => ({ ...prev, ...page.translationVerdicts }));
      }
      fetchedAt.current = Date.now();
    } catch (cause) {
      if (generation.current === mine && streamResets.current === resetAtStart) setError(cliErrorText(cause, "记录读取失败"));
    } finally {
      if (generation.current === mine) { refreshDeltas.current = null; setLoading(false); }
    }
  }, [sessionKey]);

  useEffect(() => {
    const prevKey = prevSessionKeyRef.current;
    prevSessionKeyRef.current = sessionKey;
    const promotedFromLaunch = prevKey !== null && isLaunchKey(prevKey) && !isLaunchKey(sessionKey);
    fetchedAt.current = memory?.refreshedAt ?? 0;
    setPreview(null);
    if (!promotedFromLaunch || memory?.items.length) {
      setTranscript(memory ?? EMPTY_TRANSCRIPT);
    } else {
      setTranscript((current) => (current.more ? { ...current, more: false } : current));
    }
    setTranslationEnabled(memory?.translationEnabled);
    setTranslationVerdicts(memory?.translationVerdicts ?? {});
    setOlderError("");
    setError("");
    if (!promotedFromLaunch && !memory?.position) scroll.reset(true);
    const scope = localCacheScope();
    localTail.current = undefined;
    let stopped = false, removed = false, release: (() => void) | undefined, fallback: ReturnType<typeof setTimeout> | undefined;
    const settingsController = new AbortController();
    const onSettingsChanged = (event: Event) => {
      const enabled = (event as CustomEvent<boolean | null>).detail;
      if (enabled !== true && enabled !== false && enabled !== null) return;
      settingsController.abort();
      setTranslationEnabled(enabled);
    };
    window.addEventListener("nex-translation-settings", onSettingsChanged);
    const open = (cached?: StoredTail) => {
      if (stopped || removed || release || scope !== localCacheScope()) return;
      if (isLaunchKey(sessionKey)) { setLoading(false); return; }
      localTail.current = cached;
      if (cached && !memory) {
        setPreview(cached.items);
        setTranslationEnabled(cached.translationEnabled ?? null);
        setTranslationVerdicts(cached.translationVerdicts ?? {});
      }
      release = stream.subscribeSession(sessionKey, scope ? cached?.marks.filter(Boolean) ?? [] : undefined);
      if (!cached) {
        void loadFirst();
        return;
      }
      if (!memory || memory.translationEnabled === undefined || Date.now() - memory.refreshedAt >= 30_000) {
        void fetchTranslationEnabled(settingsController.signal).then(enabled => {
          if (!stopped && !settingsController.signal.aborted) setTranslationEnabled(enabled);
        }, () => { /* A transient failure keeps the cached preference. */ });
      }
      fallback = setTimeout(() => void loadFirst(), 1200);
    };
    if (memory || !scope) open(memory);
    else void readTail(scope, sessionKey).then(open);
    let batch: { items: CliItem[]; more?: boolean; epoch?: number } | undefined;
    const acceptPage = (items: CliItem[], more: boolean, epoch?: number) => {
      clearTimeout(fallback);
      streamResets.current++;
      fetchedAt.current = Date.now();
      setPreview(null);
      setError("");
      setLoading(false);
      setTranscript(current => applyTranscriptSnapshot(current, { items, more, epoch }));
    };
    const off = stream.on((event) => {
      if (event.type === "status") batch = undefined;
      if (event.type !== "message") return;
      const message = event.message;
      if ((message.type === "list.delta" && message.removes.includes(sessionKey)) ||
          (message.type === "list" && !message.sessions.some(row => row.key === sessionKey))) {
        removed = true;
        clearTimeout(fallback);
        return;
      }
      if (removed || message.type !== "items" || message.key !== sessionKey) return;
      if (message.snapshot) {
        batch = undefined;
        clearTimeout(fallback);
        const previous = localTail.current;
        const byMark = new Map(previous?.marks.map((mark, index) => [mark, previous.items[index]]));
        const changed = new Map(message.items.map(item => [item.id, item]));
        const rebuilt = message.snapshot.map(mark => {
          const entry = changed.get(mark.slice(65)) ?? byMark.get(mark);
          return entry ? normalizeCliTaskItem(entry) : undefined;
        });
        if (!rebuilt.every((item): item is CliItem => item !== undefined)) {
          void loadFirst();
          return;
        }
        const tail: StoredTail = {
          marks: message.snapshot,
          items: rebuilt,
          ...(message.epoch !== undefined ? { epoch: message.epoch } : {}),
          translationEnabled: previous?.translationEnabled,
        };
        localTail.current = tail;
        stream.updateSessionKnown(sessionKey, tail.marks);
        acceptPage(rebuilt, message.more === true, message.epoch);
        return;
      }
      if (message.reset) {
        batch = { items: [], more: message.more, epoch: message.epoch };
      }
      if (!batch) {
        const delta: TranscriptDelta = {
          items: message.items,
          ...(message.removeIds?.length ? { removeIds: message.removeIds } : {}),
          ...(message.epoch !== undefined ? { epoch: message.epoch } : {}),
          ...(message.more !== undefined ? { more: message.more } : {}),
        };
        refreshDeltas.current?.push(delta);
        setTranscript((current) => applyTranscriptDelta(current, delta));
        return;
      }
      batch.items.push(...message.items);
      if (message.continues) return;
      const page = batch;
      batch = undefined;
      acceptPage(page.items, page.more === true, page.epoch ?? message.epoch);
    });
    return () => {
      const last = latestTranscript.current;
      if (!removed && last.sessionKey === sessionKey && fetchedAt.current && scope === localCacheScope()) {
        rememberTranscript(stream, sessionKey, last, localTail.current, fetchedAt.current, position.current);
        persistTranscript(scope, sessionKey, last, localTail.current);
      }
      generation.current++;
      stopped = true;
      settingsController.abort();
      window.removeEventListener("nex-translation-settings", onSettingsChanged);
      clearTimeout(fallback);
      off();
      release?.();
    };
  }, [stream, sessionKey, memory, loadFirst, scroll.reset]);

  useEffect(() => {
    const scope = localCacheScope();
    if (!scope || loading || !fetchedAt.current) return;
    const timer = setTimeout(() => {
      const last = latestTranscript.current;
      if (last.sessionKey === sessionKey) persistTranscript(scope, sessionKey, last, localTail.current);
    }, 500);
    return () => clearTimeout(timer);
  }, [sessionKey, loading, transcript, translationEnabled, translationVerdicts]);

  const settledPending = useMemo(() => settlePending(pending, transcript.items), [pending, transcript.items]);
  const echoShown = !!echo && !transcript.items.some((item) => item.kind === "user");
  useEffect(() => {
    if (echo && !echoShown && !isLaunchKey(sessionKey)) {
      onEchoSettled?.(sessionKey);
    }
  }, [echo, echoShown, onEchoSettled, sessionKey]);

  // after a render: keep the tail in view while following, or hold the reader's
  // place after older items were put in front
  useLayoutEffect(() => {
    scroll.applyLayout();
  }, [items, !!working, settledPending.length, guides?.length, echoShown, deliveryLabel, scroll.applyLayout]);

  useLayoutEffect(() => {
    if (scrollPinNonce > 0) scroll.pinToBottom("auto");
  }, [scrollPinNonce, scroll.pinToBottom]);

  const olderBusy = useRef(false);
  const loadOlder = useCallback(async () => {
    const before = oldestId(itemsRef.current);
    const scroller = scrollRef.current;
    if (!before || !scroller || olderBusy.current) return;
    const mine = generation.current;
    olderBusy.current = true;
    setLoadingOlder(true);
    setOlderError("");
    try {
      const page = await fetchItems(sessionKey, before);
      if (generation.current !== mine || oldestId(itemsRef.current) !== before) return;
      const shownIds = new Set(itemsRef.current.map(item => item.id));
      if (page.more && page.items.every(item => shownIds.has(item.id))) {
        setOlderError("历史游标未前进，请重试");
        return;
      }
      scroll.capturePrependAnchor();
      setTranscript((current) => ({ ...current, items: prependItems(current.items, page.items), more: page.more }));
      if (page.translationVerdicts) {
        setTranslationVerdicts(prev => ({ ...page.translationVerdicts, ...prev }));
      }
    } catch (cause) {
      if (generation.current === mine && oldestId(itemsRef.current) === before) {
        setOlderError(cliErrorText(cause, "更早的记录读取失败"));
      }
    } finally {
      olderBusy.current = false;
      setLoadingOlder(false);
    }
  }, [sessionKey, scroll.capturePrependAnchor]);

  const [activeTurnId, setActiveTurnId] = useState<string | null>(null);
  const [flashTurnId, setFlashTurnId] = useState<string | null>(null);
  const scrollRafRef = useRef<number | null>(null);
  const flashTimerRef = useRef<number | null>(null);

  const syncActiveTurn = useCallback(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const nodes = scroller.querySelectorAll<HTMLElement>("[data-turn-id]");
    if (!nodes.length) return;
    const scrollerTop = scroller.getBoundingClientRect().top;
    const threshold = scrollerTop + Math.min(140, Math.max(72, scroller.clientHeight * 0.25));
    let current = nodes[0]!.dataset.turnId ?? null;
    for (const node of nodes) {
      if (node.getBoundingClientRect().top <= threshold) {
        current = node.dataset.turnId ?? current;
      } else {
        break;
      }
    }
    setActiveTurnId((prev) => (prev === current ? prev : current));
  }, []);

  useEffect(() => () => {
    if (scrollRafRef.current !== null) cancelAnimationFrame(scrollRafRef.current);
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
  }, []);

  const onScroll = () => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    scroll.onScroll();
    // reading upwards loads earlier records without a click
    if (!loading && more && !error && !olderError && scroller.scrollTop < OLDER_SCROLL_PX) void loadOlder();
    if (!compact && scrollRafRef.current === null) {
      scrollRafRef.current = requestAnimationFrame(() => {
        scrollRafRef.current = null;
        syncActiveTurn();
      });
    }
  };

  const jumpToTurn = useCallback((turnId: string) => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    for (const node of scroller.querySelectorAll<HTMLElement>("[data-turn-id]")) {
      if (node.dataset.turnId === turnId) {
        scroll.detach();
        setActiveTurnId(turnId);
        node.scrollIntoView({ behavior: "smooth", block: "start" });
        setFlashTurnId(turnId);
        if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
        flashTimerRef.current = window.setTimeout(() => {
          setFlashTurnId((prev) => (prev === turnId ? null : prev));
          flashTimerRef.current = null;
        }, 1200);
        break;
      }
    }
  }, [scroll.detach]);

  // A page is 40 items, which one busy turn can fill: earlier turns load until a few are in view.
  const autoLoads = useRef(0);
  useEffect(() => { autoLoads.current = 0; }, [sessionKey]);
  useEffect(() => {
    if (loading || loadingOlder || !more || error || olderError || autoLoads.current >= MAX_AUTO_PAGES) return;
    if (userTurns(items) >= MIN_TURNS_IN_VIEW) return;
    autoLoads.current++;
    void loadOlder();
  }, [items, more, loading, loadingOlder, error, olderError, loadOlder]);

  const translations = useMemo(() => ({ ...review?.translations, ...details?.translations }), [review?.translations, details?.translations]);
  const { itemsWithPending, tailPending } = useMemo(() => {
    const inline: Array<MessageEcho & { id: string; at?: number; known: ReadonlySet<string> }> = [];
    const tail: Array<MessageEcho & { id: string; at?: number; known?: ReadonlySet<string> }> = [];
    for (const entry of settledPending) {
      if (entry.known && !entry.images?.length && findPendingInsertIndex(items, entry.known, entry.at) >= 0) {
        inline.push(entry as MessageEcho & { id: string; at?: number; known: ReadonlySet<string> });
      } else {
        tail.push(entry);
      }
    }
    if (!inline.length) return { itemsWithPending: items, tailPending: tail };
    const merged: CliItem[] = [...items];
    for (const entry of inline) {
      const insertAt = findPendingInsertIndex(merged, entry.known, entry.at);
      const synthetic: CliItem = { kind: "user", id: "pending:" + entry.id, ts: entry.at ?? 0, text: entry.text };
      if (insertAt < 0) merged.push(synthetic);
      else merged.splice(insertAt, 0, synthetic);
    }
    return { itemsWithPending: merged, tailPending: tail };
  }, [items, settledPending]);
  const timeline = useMemo(() => guideTimeline(details?.history?.length ? mergeItems(details.history, itemsWithPending) : itemsWithPending, guides ?? []), [itemsWithPending, details?.history, guides]);
  const blocks = useMemo(() => withoutHidden(groupItems(timeline), hidden), [timeline, hidden]);
  const timelineTurns = useMemo(() => (compact ? [] : extractTimelineTurns(blocks)), [blocks, compact]);
  useEffect(() => {
    if (compact) return;
    const id = requestAnimationFrame(syncActiveTurn);
    return () => cancelAnimationFrame(id);
  }, [compact, timelineTurns.length, sessionKey, syncActiveTurn]);
  const rows = useMemo(() => transcriptRows(timeline, active).flatMap(row => row.kind === "progress" ? [{ ...row, blocks: withoutHidden(row.blocks, hidden) }] : withoutHidden([row], hidden) as import("./transcript").TranscriptRow[]), [timeline, active, hidden]);
  const { heads } = useMemo(() => replyHeads(rows.filter(row => row.kind !== "progress")), [rows]);
  const tails = useMemo(() => replyTails(blocks), [blocks]);
  const turnPages = useMemo(() => htmlPagesByReply(blocks, tails), [blocks, tails]);
  const completed = useMemo(() => completedCliReplies(itemsWithPending, active), [itemsWithPending, active]);
  const translatable = useMemo(() => translatableCliReplies(itemsWithPending, running), [itemsWithPending, running]);
  // edit-and-resend: latest user message while active or within EDIT_WINDOW_MS
  const [now, setNow] = useState(() => Date.now());
  const latestUserId = useMemo(() => {
    for (let i = blocks.length - 1; i >= 0; i--) {
      if (blocks[i]!.kind === "user") return blocks[i]!.id;
    }
    return null;
  }, [blocks]);
  useEffect(() => {
    if (!active) setNow(Date.now());
  }, [active, latestUserId]);
  const editable = useMemo(() => onEdit ? editableMessages(blocks, now, active) : { ids: new Set<string>(), next: null }, [blocks, now, active, onEdit]);
  useEffect(() => {
    if (editable.next === null) return;
    const timer = setTimeout(() => setNow(Date.now()), Math.max(0, editable.next - Date.now()) + 50);
    return () => clearTimeout(timer);
  }, [editable.next]);
  const workingCommand = useMemo(() => (working ? liveWorkingCommand(itemsWithPending) : undefined), [working, itemsWithPending]);
  const hadLiveGuideRef = useRef(false);
  const prevActiveRef = useRef(active);
  const [keptExpandedProgressIds, setKeptExpandedProgressIds] = useState<ReadonlySet<string>>(() => new Set());
  useEffect(() => {
    setKeptExpandedProgressIds(new Set());
    hadLiveGuideRef.current = false;
    prevActiveRef.current = active;
  }, [sessionKey]);
  useEffect(() => {
    if (guides && guides.length > 0) {
      hadLiveGuideRef.current = true;
    }
  }, [guides]);
  useEffect(() => {
    const wasActive = prevActiveRef.current;
    prevActiveRef.current = active;
    if (wasActive && !active && hadLiveGuideRef.current) {
      hadLiveGuideRef.current = false;
      const tailProgressIds: string[] = [];
      for (let i = rows.length - 1; i >= 0; i--) {
        const row = rows[i]!;
        if (row.kind === "progress") tailProgressIds.push(row.id);
        else if (row.kind === "user" && !row.id.startsWith("guide:") && tailProgressIds.length > 0) break;
      }
      if (tailProgressIds.length > 0) {
        setKeptExpandedProgressIds((prev) => {
          const next = new Set(prev);
          for (const id of tailProgressIds) next.add(id);
          return next;
        });
      }
    }
  }, [active, rows]);
  const visibleRows = useMemo(() => {
    const nonEmpty = rows.filter(row => row.kind !== "progress" || row.blocks.length > 0);
    if (!compact || !active) return nonEmpty;
    let lastUserIdx = -1;
    for (let i = nonEmpty.length - 1; i >= 0; i--) {
      if (nonEmpty[i]!.kind === "user") { lastUserIdx = i; break; }
    }
    const tailStart = lastUserIdx + 1;
    const streamingTail = nonEmpty.slice(tailStart);
    if (streamingTail.length === 0) return nonEmpty;
    const latest = streamingTail[streamingTail.length - 1]!;
    const trimmedLatest = latest.kind === "activity" && latest.items.length > 1
      ? { ...latest, items: [latest.items[latest.items.length - 1]!] }
      : latest;
    return [...nonEmpty.slice(0, tailStart), trimmedLatest];
  }, [rows, compact, active]);

  // PC in-session fuzzy search (Ctrl+F on Windows/Linux, Command+F on macOS)
  const [findOpen, setFindOpen] = useState(false);
  const [findQuery, setFindQuery] = useState("");
  const [findFocusNonce, setFindFocusNonce] = useState(0);
  const [findSelectedId, setFindSelectedId] = useState<string | null>(null);
  const [findNavNonce, setFindNavNonce] = useState(0);
  const lastScrolledFindRef = useRef<{ id: string | null; nav: number; query: string }>({ id: null, nav: -1, query: "" });

  const closeFind = useCallback(() => {
    setFindOpen(false);
    setFindQuery("");
    setFindSelectedId(null);
    clearTranscriptHighlights();
  }, []);

  useEffect(() => {
    closeFind();
  }, [sessionKey, closeFind]);

  useEffect(() => () => clearTranscriptHighlights(), []);

  useSessionFindShortcut(!compact, (selected) => {
    if (selected) setFindQuery(selected);
    setFindOpen(true);
    setFindFocusNonce((n) => n + 1);
  });

  useEffect(() => {
    if (!findOpen) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      closeFind();
    };
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, [findOpen, closeFind]);

  const searchableEntries = useMemo<SearchableEntry[]>(() => {
    if (!findOpen || !findQuery.trim()) return [];
    const domTextById = new Map<string, string>();
    const scroller = scrollRef.current;
    if (scroller) {
      for (const el of scroller.querySelectorAll<HTMLElement>("[data-find-id]")) {
        const id = el.dataset.findId;
        if (id && el.textContent) domTextById.set(id, el.textContent);
      }
    }
    const pushBlock = (out: SearchableEntry[], block: Block, progressId?: string) => {
      switch (block.kind) {
        case "user": {
          if (isInterruptRecord(block.item.text)) return;
          const text = unwrapPastedContent(block.item.text);
          if (text.trim()) out.push({ id: block.id, ...(progressId ? { progressId } : {}), text });
          return;
        }
        case "assistant": {
          const text = block.item.text;
          const supplied = translations && Object.hasOwn(translations, text) ? translations[text] : undefined;
          const domText = domTextById.get(block.id);
          const altText = supplied || (domText && domText !== text ? domText : undefined);
          if (text.trim() || altText?.trim()) {
            out.push({ id: block.id, ...(progressId ? { progressId } : {}), text, ...(altText ? { altText } : {}) });
          }
          return;
        }
        case "activity": {
          const parts: string[] = [];
          for (const item of block.items) {
            if (item.kind === "thinking") {
              if (item.text.trim()) parts.push(item.text);
            } else {
              const line = [item.name, item.input, item.output ?? ""].filter((s) => s.trim()).join("\n");
              if (line) parts.push(line);
            }
          }
          if (parts.length) {
            out.push({ id: block.id, ...(progressId ? { progressId } : {}), activityId: block.id, text: parts.join("\n") });
          }
          return;
        }
        case "notice": {
          if (block.text.trim()) out.push({ id: block.id, ...(progressId ? { progressId } : {}), text: block.text });
        }
      }
    };
    const entries: SearchableEntry[] = [];
    for (const row of visibleRows) {
      if (row.kind === "progress") {
        for (const block of row.blocks) pushBlock(entries, block, row.id);
      } else {
        pushBlock(entries, row);
      }
    }
    return entries;
  }, [findOpen, findQuery, visibleRows, translations]);

  const findMatches = useMemo(
    () => (findOpen ? searchTranscriptEntries(searchableEntries, findQuery) : []),
    [findOpen, searchableEntries, findQuery],
  );
  const findMatchedIds = useMemo(() => new Set(findMatches.map((m) => m.id)), [findMatches]);
  const findIndex = useMemo(() => {
    if (!findMatches.length) return 0;
    if (findSelectedId) {
      const existing = findMatches.findIndex((m) => m.id === findSelectedId);
      if (existing >= 0) return existing;
    }
    return findMatches.length - 1;
  }, [findMatches, findSelectedId]);
  const activeFindMatch = findMatches[findIndex] ?? null;

  const stepFind = useCallback((dir: 1 | -1) => {
    if (!findMatches.length) return;
    const nextIndex = (findIndex + dir + findMatches.length) % findMatches.length;
    setFindSelectedId(findMatches[nextIndex]!.id);
    setFindNavNonce((n) => n + 1);
  }, [findMatches, findIndex]);

  useEffect(() => {
    if (!findOpen || !findQuery.trim() || !findMatches.length) {
      clearTranscriptHighlights();
      lastScrolledFindRef.current = { id: null, nav: -1, query: "" };
      return;
    }
    const activeId = activeFindMatch?.id ?? null;
    const raf = requestAnimationFrame(() => {
      const scroller = scrollRef.current;
      if (!scroller) return;
      let activeEl: HTMLElement | null = null;
      if (activeId) {
        for (const el of scroller.querySelectorAll<HTMLElement>("[data-find-id]")) {
          if (el.dataset.findId === activeId) { activeEl = el; break; }
        }
      }
      if (activeEl) {
        let cur: HTMLElement | null = activeEl;
        while (cur && cur !== scroller) {
          if (cur.tagName === "DETAILS") (cur as HTMLDetailsElement).open = true;
          cur = cur.parentElement;
        }
        if (activeFindMatch?.activityId) {
          const outer = activeEl.querySelector<HTMLDetailsElement>("details.na-activity");
          if (outer) outer.open = true;
          for (const step of activeEl.querySelectorAll<HTMLDetailsElement>("details.cli-step")) {
            if (searchTranscriptEntries([{ id: "step", text: step.textContent ?? "" }], findQuery).length > 0) {
              step.open = true;
            }
          }
        }
      }
      const anchor = applyTranscriptHighlights(scroller, findMatchedIds, activeId, findQuery);
      const last = lastScrolledFindRef.current;
      if (activeId && (last.id !== activeId || last.nav !== findNavNonce || last.query !== findQuery)) {
        lastScrolledFindRef.current = { id: activeId, nav: findNavNonce, query: findQuery };
        scroll.detach();
        (anchor ?? activeEl)?.scrollIntoView?.({ behavior: "smooth", block: "center" });
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [findOpen, findQuery, findMatches, findMatchedIds, activeFindMatch, findNavNonce, scroll.detach]);

  function renderBlock(block: Block, folded: boolean, showByline: boolean, progress?: ReactNode) {
    const localOnly = preview !== null || block.id.startsWith("guide:") || block.id.startsWith("after-guide:") || block.id.startsWith("pending:");
    const sameSource = preview === null && block.kind === "assistant" && (!guides?.length || items.some(item => item.kind === "assistant" && item.id === block.id && item.text === block.item.text));
    const complete = sameSource && completed.has(block.id);
    const settled = sameSource && translatable.has(block.id);

    const hasCore = sameSource && translationEnabled === true && !localOnly;
    const guide = block.kind === "user" ? guides?.find(row => "guide:" + row.id === block.id) : undefined;
    const status = guide && queueEntries?.find(entry => entry.id === guide.id)?.status;
    const guideStatus = status === "failed" ? "发送失败" : status === "uncertain" || guide?.uncertain ? "待确认" : undefined;
    // copy and branch: only on a finished reply's conclusion, not on what the agent wrote while working
    const conclusion = !folded && complete && tails.has(block.id);
    const isFindHit = findOpen && findMatchedIds.has(block.id);
    const isFindActive = findOpen && activeFindMatch?.id === block.id;
    const pagePaths = !folded && preview === null ? turnPages.get(block.id) : undefined;
    return (
      <BlockView
        key={block.id}
        block={block}
        engine={engine}
        translations={translations}
        guideStatus={guideStatus}
        coreKey={hasCore ? sessionKey : undefined}
        coreAuto={hasCore ? settled : undefined}
        coreDebounce={hasCore ? (!settled && running) : undefined}
        coreVerdict={hasCore ? translationVerdicts[block.id] : undefined}
        local={translationEnabled === null && settled}
        onEdit={!localOnly && editable.ids.has(block.id) ? onEdit : undefined}
        onSelectSession={onSelectSession}
        actions={conclusion}
        onBranch={conclusion ? onBranch : undefined}
        branching={branching}
        byline={showByline}
        progress={progress}
        canAnnotate={!!onNotes && !localOnly}
        notes={notes}
        onNotes={onNotes}
        onSide={onSide}
        flash={flashTurnId === block.id}
        findHit={isFindHit}
        findActive={isFindActive}
        pagesKey={pagePaths?.length ? sessionKey : undefined}
        pagePaths={pagePaths}
      />
    );
  }
  const renderedRows: ReactNode[] = [];
  let seenAssistant = false;
  for (let i = 0; i < visibleRows.length; i++) {
    const row = visibleRows[i]!;
    if (row.kind === "progress") {
      const next = visibleRows[i + 1];
      if (next && next.kind === "assistant" && heads.has(next.id)) continue;
      const showByline = !seenAssistant;
      seenAssistant = true;
      const disclosure = <MoreContent key={row.id} durationMs={row.durationMs} defaultOpen={Boolean(row.expanded || keptExpandedProgressIds.has(row.id))} forceOpen={findOpen && activeFindMatch?.progressId === row.id} onDetach={scroll.detach}>{() => row.blocks.map(block => renderBlock(block, true, false))}</MoreContent>;
      renderedRows.push(showByline
        ? <div key={row.id} className="cli-msg is-assistant"><Byline engine={engine} ts={progressTimestamp(row.blocks)}/>{disclosure}</div>
        : disclosure);
      continue;
    }
    if (row.kind === "user") {
      seenAssistant = false;
      renderedRows.push(renderBlock(row, false, false));
      continue;
    }
    if (row.kind === "activity") {
      const showByline = !seenAssistant;
      seenAssistant = true;
      renderedRows.push(renderBlock(row, false, showByline));
      continue;
    }
    let attachedProgress: ReactNode;
    let showByline = false;
    if (row.kind === "assistant") {
      showByline = !seenAssistant;
      if (heads.has(row.id)) {
        const previous = visibleRows[i - 1];
        if (previous?.kind === "progress") {
          attachedProgress = <MoreContent key={previous.id} durationMs={previous.durationMs} defaultOpen={Boolean(previous.expanded || keptExpandedProgressIds.has(previous.id))} forceOpen={findOpen && activeFindMatch?.progressId === previous.id} onDetach={scroll.detach}>{() => previous.blocks.map(block => renderBlock(block, true, false))}</MoreContent>;
        }
      }
      seenAssistant = true;
    }
    renderedRows.push(renderBlock(row, false, showByline, attachedProgress));
  }
  return (
    <SessionFileContext.Provider value={openFile}>
      {!compact && findOpen ? (
        <SessionFindBar
          query={findQuery}
          onQuery={setFindQuery}
          index={findIndex}
          total={findMatches.length}
          focusNonce={findFocusNonce}
          onStep={stepFind}
          onClose={closeFind}
          hasOlder={more}
          loadingOlder={loadingOlder}
          onLoadOlder={() => void loadOlder()}
        />
      ) : null}
      <div className="cli-transcript" ref={scrollRef} onScroll={onScroll} data-testid="cli-transcript">
        <div className="cli-transcript-list" ref={listRef}>
          {more ? <button type="button" className="cli-older" disabled={loading || loadingOlder} onClick={() => void loadOlder()}>
            {loadingOlder ? "正在读取…" : olderError ? "重试加载更早的记录" : "加载更早的记录"}
          </button> : null}
          {more && olderError ? <div className="cli-notice" data-level="error" role="alert">{olderError}</div> : null}
          {renderedRows}
          {echoShown && echo ? <EchoMessage text={echo.text} images={echo.images}/> : null}
          {tailPending.map((entry) => <EchoMessage key={entry.id} text={entry.text} images={entry.images}/>)}
          {deliveryLabel ? <small className="cli-notice" role="status">{deliveryLabel}</small> : null}
          {working ? <WorkingRow engine={engine} label={working.label} command={workingCommand} byline={echoShown || tailPending.length > 0 || !seenAssistant}/> : null}
          {loading && !items.length && !echo ? <div className="cli-empty" role="status">正在读取…</div> : null}
          {!loading && !error && !items.length && !echo && !settledPending.length ? <div className="cli-empty">暂无记录</div> : null}
          {error ? <div className="cli-notice" data-level="error" role="alert">{error}<button type="button" className="text-button" onClick={() => void loadFirst()}>重试</button></div> : null}
        </div>
      </div>
      {!compact ? <MessageTimeline sessionKey={sessionKey} turns={timelineTurns} activeTurnId={activeTurnId} onJump={jumpToTurn} /> : null}
    </SessionFileContext.Provider>
  );
});
