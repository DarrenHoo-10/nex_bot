import { ThinkingAvatar } from "../components/AgentAvatar";
import { FailureNotice } from "../components/FailureNotice";
import { createPortal } from "react-dom";
import { formatWorkDuration } from "../components/MoreContent";
import { ExecutionDock, ExecutionDetails, toolCategory } from "./ExecutionDetails";
import { applyTranscriptHighlights, clearTranscriptHighlights, SessionFindBar, useSessionFindShortcut } from "../components/SessionFindBar";
import { searchTranscriptEntries, type SearchableEntry } from "../transcript-search";
// The chat-style record of a session: the newest page over HTTP, then pushes
// from the stream. Older pages load on request and keep the reader's place.
import { lazy, memo, Suspense, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { cliRegenerationTarget, completedCliReplies, hasTranslatableEnglishCandidate, isCliCommandRecord, isInterruptRecord, normalizeCliTaskItem, parseLeadingMemoryContext, splitCliPastes, stripLeadingMemoryContext, translatableCliReplies, unwrapPastedContent, type CliEngine, type CliItem, type CliPasteRange, type CliSessionKey, type CliTranslationVerdictRecord, type CliTurnPlan } from "../../../shared/cli-agents";
import { ImageGalleryContext, MessageImages, toLightboxImageItem, type ImageGalleryController } from "../components/MessageImages";
import { ImageLightbox, type LightboxImageItem } from "../components/ImageLightbox";
import { parseMessageMedia } from "../message-media";
import { AGENT_LABEL } from "./session-model";
import { useTranscriptScroll } from "../../lib/bottom-follow";
import { SCROLL_TO_BOTTOM_HIDE_THRESHOLD, SCROLL_TO_BOTTOM_THRESHOLD } from "../transcript-session";
import {HarnessMark} from "./tokendance/HarnessMark";
import { ArrowDown, Check, ChevronRight, Copy, GitBranch, Languages, LoaderCircle, X } from "lucide-react";
import { useCopyFeedback } from "../../lib/copy-text";
import { useChineseReply } from "./use-chinese-reply";
import { AnnotatedMessage } from "./AnnotatedMessage";
import { useReview, type Note } from "./WorkbenchReview";
import { cliErrorText, fetchItems, fetchTranslationPolicy } from "./api";
import { useCoreReply, type CoreReply } from "./use-core-reply";
import { CLOSE_UNAUTHORIZED, type CliStream } from "./stream";
import { isLaunchKey } from "./launch-key";
import { agentWorkspaceScope, localCacheScope } from "../local-content-cache";
import { cachedTranscript, persistOlderPage, persistTranscript, readOlderPage, readTail, rememberTranscript, type ReadingPosition, type StoredTail } from "./transcript-cache";
import type { CliQueueEntry } from "./api";
import { applyTranscriptDelta, applyTranscriptSnapshot, findPendingInsertIndex, guidePreview, guideTimeline, hasNewAgentItem, isGuideSnapshot, type GuideMessage, conversationTurns, groupItems, replyTails, mergeItems, oldestId, prependItems, settlePending, shouldLoadEarlierTurns, type ConversationTurn, type Block, type TranscriptDelta, type TranscriptSyncState } from "./transcript";
import { createTeamCardResolver, createTeamDispatchCursor, isRunLive, parseTeamCard, teamDispatchCard, teamDispatchCutoffForBlock, visibleTeamWorkers, type CliTeamRunView, type CliTeamWorkerView, type ResolveTeamCardSession } from "./team";
import { TeamMessageCard } from "./TeamMessageCard";
import { extractTimelineTurns, MessageTimeline, type TimelineTurn } from "./MessageTimeline";
import { fileName, parseFileRef, type FileRef } from "../../../shared/cli-files";
import { CliFileOpenContext, SessionFileContext, useSessionFileOpener } from "./file-open";
import { UserMessageContent } from "./UserMessageContent";
import { RecalledMemoryStrip } from "./RecalledMemoryStrip";
import { QueuedMessage, type QueuedMessageProps } from "./QueuedMessage";
import { useQueueTranscript } from "./queue-transcript";
import { RegenerationEditor, SentMessageActions, type MessageSelection, type Regenerate } from "./SentMessageActions";
import { PageCards } from "./PageCard";
import { hasTurnPlan, LiveTurnPlan, SettledTurnPlan, TurnPlanToggle, turnPlanTitle } from "./TurnPlan";

type MessageEcho = { text: string; pasteRanges?: CliPasteRange[]; images?: readonly File[] };
const NO_PENDING: readonly (MessageEcho & { id: string })[] = [];
const NO_NOTES: Note[] = [];
const EMPTY_STRING_SET: ReadonlySet<string> = new Set();
const EMPTY_STRINGS: readonly string[] = [];
const EMPTY_TIMELINE_TURNS: readonly TimelineTurn[] = [];
const EMPTY_BLOCKS: readonly Block[] = [];
const EMPTY_PAGE_MAP = new Map<string, string[]>();
const EMPTY_TRANSCRIPT: TranscriptSyncState = { items: [], epoch: 0, more: false };

/** Computes the clamped scrollTop inside `scroller` needed to align `target` without scrolling ancestor containers. */
function scrollTopForChild(scroller: HTMLElement, target: Element, block: "start" | "center"): number {
  const maxTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
  const scrollerRect = scroller.getBoundingClientRect();
  const targetRect = target.getBoundingClientRect();
  const offset = block === "center"
    ? targetRect.top - scrollerRect.top - (scrollerRect.height - targetRect.height) / 2
    : targetRect.top - scrollerRect.top;
  return Math.max(0, Math.min(maxTop, scroller.scrollTop + offset));
}

function scrollScrollerTo(scroller: HTMLElement, top: number, behavior: ScrollBehavior = "smooth"): void {
  if (typeof scroller.scrollTo === "function") {
    scroller.scrollTo({ top, behavior });
  } else {
    scroller.scrollTop = top;
  }
}

/** Rightmost index in a vertically sorted turn list with `topAt(i) <= threshold` (or `0` when all are below).
 * Checks around `hint` first so steady scrolling measures only 1–3 turns instead of the full transcript. */
export function findActiveTurnIndex(
  count: number,
  topAt: (index: number) => number,
  threshold: number,
  hint = -1,
): number {
  if (count <= 0) return -1;
  if (count === 1) return 0;
  let lo = 0;
  let hi = count - 1;
  if (hint >= 0 && hint < count) {
    if (topAt(hint) <= threshold) {
      if (hint === count - 1 || topAt(hint + 1) > threshold) return hint;
      if (hint + 1 === count - 1 || topAt(hint + 2) > threshold) return hint + 1;
      lo = hint + 2;
    } else {
      if (hint === 0) return 0;
      if (topAt(hint - 1) <= threshold) return hint - 1;
      hi = hint - 2;
    }
  }
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (topAt(mid) <= threshold) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

function sameBlock(a: Block, b: Block): boolean {
  if (a === b) return true;
  if (a.kind !== b.kind || a.id !== b.id) return false;
  if (a.kind === "user" && b.kind === "user") return a.item === b.item;
  if (a.kind === "assistant" && b.kind === "assistant") return a.item === b.item;
  if (a.kind === "notice" && b.kind === "notice") return a.level === b.level && a.text === b.text && a.failure === b.failure;
  if (a.kind === "activity" && b.kind === "activity") {
    return a.items.length === b.items.length && a.items.every((item, i) => item === b.items[i]);
  }
  return false;
}

interface TurnsCache {
  sessionKey: CliSessionKey;
  timeline: readonly CliItem[];
  active: boolean;
  turns: ConversationTurn[];
  tailStart: number;
  prefixBlocks: Map<string, Block>;
  tailBlocks: Map<string, Block>;
}

function computeTailStart(timeline: readonly CliItem[], turns: readonly ConversationTurn[]): number {
  if (turns.length < 2 || timeline.length < 2) return -1;
  const lastTurnId = timeline[timeline.length - 1]!.turnId;
  if (!lastTurnId || lastTurnId !== turns[turns.length - 1]!.id) return -1;
  let start = timeline.length - 1;
  while (start > 0 && timeline[start - 1]!.turnId === lastTurnId) start--;
  if (start <= 0) return -1;
  const prevItem = timeline[start - 1]!;
  if (!prevItem.turnId || prevItem.turnId === lastTurnId) return -1;
  if (normalizeCliTaskItem(prevItem) !== prevItem) return -1;
  for (let i = start; i < timeline.length; i++) {
    if (normalizeCliTaskItem(timeline[i]!) !== timeline[i]) return -1;
  }
  // Guard against cross-turn compact-notice merging mutating the previous turn's trailing block.
  for (let i = turns.length - 2; i >= 0; i--) {
    const blocks = turns[i]!.blocks;
    if (blocks.length > 0) return blocks[blocks.length - 1]!.kind === "notice" ? -1 : start;
  }
  return start;
}

function indexTurnBlocks(turns: readonly ConversationTurn[]): Map<string, Block> {
  const map = new Map<string, Block>();
  for (const turn of turns) {
    for (const block of turn.blocks) map.set(block.id, block);
  }
  return map;
}

function reuseBlocks(turns: readonly ConversationTurn[], prev: TurnsCache | null): void {
  if (!prev) return;
  for (const turn of turns) {
    for (let i = 0; i < turn.blocks.length; i++) {
      const next = turn.blocks[i]!;
      const existing = prev.tailBlocks.get(next.id) ?? prev.prefixBlocks.get(next.id);
      if (existing && sameBlock(existing, next)) turn.blocks[i] = existing;
    }
  }
}

function reconcileTurns(
  sessionKey: CliSessionKey,
  timeline: readonly CliItem[],
  active: boolean,
  prev: TurnsCache | null,
): TurnsCache {
  const sameSession = prev?.sessionKey === sessionKey ? prev : null;
  if (sameSession && sameSession.timeline === timeline && sameSession.active === active) {
    return sameSession;
  }
  if (sameSession && sameSession.tailStart > 0 && sameSession.turns.length >= 2 && timeline.length > sameSession.tailStart) {
    const cut = sameSession.tailStart;
    const prevBoundaryId = sameSession.timeline[cut - 1]!.turnId!;
    let prefixSame = true;
    for (let i = 0; i < cut; i++) {
      if (timeline[i] !== sameSession.timeline[i]) {
        prefixSame = false;
        break;
      }
    }
    let suffixSafe = prefixSame && timeline[cut]!.turnId !== undefined;
    if (suffixSafe) {
      for (let i = cut; i < timeline.length; i++) {
        const item = timeline[i]!;
        if (item.turnId === prevBoundaryId || normalizeCliTaskItem(item) !== item) {
          suffixSafe = false;
          break;
        }
      }
    }
    if (suffixSafe) {
      const tailTurns = conversationTurns(timeline.slice(cut), active);
      reuseBlocks(tailTurns, sameSession);
      const turns = [...sameSession.turns.slice(0, -1), ...tailTurns];
      const tailStart = computeTailStart(timeline, turns);
      const sameTail = tailStart === cut && tailTurns.length === 1;
      return {
        sessionKey,
        timeline,
        active,
        turns,
        tailStart,
        prefixBlocks: sameTail ? sameSession.prefixBlocks : indexTurnBlocks(turns.slice(0, -1)),
        tailBlocks: indexTurnBlocks(turns.slice(-1)),
      };
    }
  }
  const turns = conversationTurns(timeline, active);
  reuseBlocks(turns, sameSession);
  return {
    sessionKey,
    timeline,
    active,
    turns,
    tailStart: computeTailStart(timeline, turns),
    prefixBlocks: indexTurnBlocks(turns.slice(0, -1)),
    tailBlocks: indexTurnBlocks(turns.slice(-1)),
  };
}

function readingPosition(scroller: HTMLElement): ReadingPosition | undefined {
  const top = scroller.getBoundingClientRect().top;
  for (const row of scroller.querySelectorAll<HTMLElement>("[data-find-id]")) {
    const rect = row.getBoundingClientRect();
    if (rect.bottom > top && row.dataset.findId) return { id: row.dataset.findId, offset: rect.top - top };
  }
}

/** Scrolling this close to the top loads the next older page. */
const OLDER_SCROLL_PX = 160;

// AgentDesktop imports this page, so its message renderer is loaded lazily.
const RichText = lazy(() => import("../AgentDesktop").then((module) => ({ default: module.RichText })));

const htmlPathsByTool = new WeakMap<Extract<CliItem, { kind: "tool" }>, readonly string[]>();
function editToolHtmlPaths(item: Extract<CliItem, { kind: "tool" }>): readonly string[] {
  const cached = htmlPathsByTool.get(item);
  if (cached) return cached;
  const paths: string[] = [];
  for (const line of item.input.split("\n")) {
    const ref = parseFileRef(line.trim(), { loose: true });
    if (ref && /\.html?$/i.test(ref.path)) paths.push(ref.path);
  }
  htmlPathsByTool.set(item, paths);
  return paths;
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
        for (const path of editToolHtmlPaths(item)) {
          const same = pages.findIndex((page) => page.toLowerCase() === path.toLowerCase());
          if (same >= 0) pages.splice(same, 1);
          pages.push(path);
        }
      }
    } else if (block.kind === "assistant" && tails.has(block.id) && pages.length) byReply.set(block.id, [...pages].reverse());
  }
  return byReply;
}

export { CORE_STREAM_STABLE_MS } from "./use-core-reply";

export function ReplyText({ source, supplied, messageKey, local = true, localAuto = false, core, actions, onBranch, branching = false, after, execution, wrapContent }: {
  source: string; supplied?: string; messageKey?: string; local?: boolean; localAuto?: boolean; core?: CoreReply; actions?: boolean; onBranch?(): void; branching?: boolean;
  execution?: ReactNode;
  wrapContent?(body: ReactNode): ReactNode;
  /** shown under the text, above copy and branch (the turn's page cards) */
  after?: ReactNode;
}) {
  const [originalSource, setOriginalSource] = useState("");
  const original = originalSource === source;
  const localReply = useChineseReply(local && !core ? source : "", supplied && hasTranslatableEnglishCandidate(source) ? supplied : undefined, localAuto);
  const remote = useCoreReply(source, supplied ? undefined : core);
  const { translation, status, request } = core && !supplied ? remote : localReply;
  const { manualEmpty, offerManual } = remote;
  const shown = original ? source : translation || source;
  const copied = useCopyFeedback(shown);
  const media = useMemo(() => parseMessageMedia(shown, true), [shown]);
  const text = media.images.length ? media.text : shown;
  const CopyIcon = copied.state === "copied" ? Check : copied.state === "failed" ? X : Copy;
  const openFile = useSessionFileOpener();
  const body = <>
    {text ? <Suspense fallback={<p className="cli-plain">{text}</p>}><RichText value={text} onOpenFile={openFile}/></Suspense> : null}
    <MessageImages images={media.images} fitImage messageKey={messageKey}/>
  </>;
  const translationAction = translation || status !== "idle" || offerManual ? (
    <button type="button" className="na-original" disabled={status === "working"}
      onClick={translation ? () => setOriginalSource(original ? "" : source) : request}>
      <Languages size={13} strokeWidth={1.75} aria-hidden="true"/>
      {translation ? (original ? "查看中文" : "查看原文") : status === "working" ? "正在翻译…" : status === "failed" ? "重试翻译" : "翻译成中文"}
    </button>
  ) : manualEmpty ? <span className="na-original">无需翻译</span> : null;
  const copyLabel = copied.state === "copied" ? "已复制" : copied.state === "failed" ? "复制失败" : "复制";
  return <>
    {wrapContent ? wrapContent(body) : body}
    {after}
    {(actions || translationAction) && <div className="na-reply-actions">
      {translationAction}
      {actions && <>
        <button type="button" aria-label="复制" title={copyLabel} onClick={copied.copy}>
          <CopyIcon size={13} strokeWidth={1.75} aria-hidden="true" />
          <span>{copyLabel}</span>
        </button>
        {onBranch && <button type="button" aria-label="分支到新会话" title="分支到新会话" disabled={branching} onClick={onBranch}>
          {branching ? <LoaderCircle size={13} strokeWidth={1.75} className="na-busy-icon" aria-hidden="true" /> : <GitBranch size={13} strokeWidth={1.75} aria-hidden="true" />}
          <span>{branching ? "分支中…" : "分支"}</span>
        </button>}
        {execution}
      </>}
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

const TurnExecution = memo(function TurnExecution({
  turnId,
  hasDetails,
  duration,
  onOpen,
  plan,
  planOpen,
  onTogglePlan,
}: {
  turnId: string;
  hasDetails: boolean;
  duration?: string;
  onOpen?: (turnId: string) => void;
  plan?: CliTurnPlan;
  planOpen: boolean;
  onTogglePlan?: (turnId: string) => void;
}) {
  const planNode = plan && onTogglePlan
    ? <TurnPlanToggle plan={plan} open={planOpen} onToggle={() => onTogglePlan(turnId)}/>
    : null;
  if (!onOpen) return planNode;
  if (!hasDetails) return duration || planNode ? <>{duration ? <span className="na-duration">{duration}</span> : null}{planNode}</> : null;
  return <>
    <button type="button" aria-label="执行详情" title="执行详情" onClick={() => onOpen(turnId)}>
      {duration ?? "执行详情"}<ChevronRight size={13} strokeWidth={1.75} aria-hidden="true"/>
    </button>
    {planNode}
  </>;
});

interface BlockViewProps {
  block: Block;
  engine?: CliEngine;
  translations?: Record<string, string>;
  editableEpoch?: number;
  selected?: boolean;
  selectMessage?(selection: MessageSelection | null): void;
  onSelectSession?: (key: CliSessionKey) => void;
  resolveTeamCardSession: ResolveTeamCardSession;
  guideStatus?: string;
  byline?: boolean;
  actions?: boolean;
  local: boolean;
  localAuto?: boolean;
  coreKey?: CliSessionKey;
  coreGeneration?: number;
  coreAuto?: boolean;
  coreDebounce?: boolean;
  coreVerdict?: CliTranslationVerdictRecord;
  onBranch?: (messageId: string, turnId?: string) => void;
  branching?: boolean;
  executionTurnId?: string;
  executionHasDetails?: boolean;
  executionDuration?: string;
  onOpenExecution?: (turnId: string) => void;
  executionPlan?: CliTurnPlan;
  executionPlanOpen?: boolean;
  onTogglePlan?: (turnId: string) => void;
  onTurnNode?: (id: string, node: HTMLElement | null) => void;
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
  editableEpoch,
  selected,
  selectMessage,
  onSelectSession,
  resolveTeamCardSession,
  guideStatus,
  byline = true,
  actions = true,
  local,
  localAuto = false,
  coreKey,
  coreGeneration,
  coreAuto,
  coreDebounce,
  coreVerdict,
  onBranch,
  branching = false,
  executionTurnId,
  executionHasDetails = false,
  executionDuration,
  onOpenExecution,
  executionPlan,
  executionPlanOpen = false,
  onTogglePlan,
  onTurnNode,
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
    () => (coreKey ? { key: coreKey, id: block.id, generation: coreGeneration, auto: coreAuto, debounce: coreDebounce, verdict: coreVerdict } : undefined),
    [coreKey, block.id, coreGeneration, coreAuto, coreDebounce, coreVerdict],
  );
  const handleBranch = useMemo(
    // the reply and its turn: a branch made here ends at this reply
    () => (onBranch ? () => onBranch(block.id, block.kind === "assistant" ? block.item.turnId : undefined) : undefined),
    [onBranch, block],
  );
  const setTurnRef = useCallback(
    (node: HTMLDivElement | null) => { onTurnNode?.(block.id, node); },
    [onTurnNode, block.id],
  );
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
      const teamCard = block.item.pasteRanges ? null : parseTeamCard(block.item.text);
      if (teamCard) return wrapAnnotated(<div {...findAttrs}><TeamMessageCard card={teamCard} onSelectSession={onSelectSession} resolveSession={resolveTeamCardSession} /></div>);
      const parsedMemory = parseLeadingMemoryContext(unwrapPastedContent(block.item.text));
      const fullUserText = [block.item.text, ...(block.item.images ?? []).filter(path => path.startsWith("/api/cli-agents/images/") && !block.item.text.includes(path))].filter(Boolean).join("\n");
      const cleanUserText = [parsedMemory.text, ...(block.item.images ?? []).filter(path => path.startsWith("/api/cli-agents/images/") && !parsedMemory.text.includes(path))].filter(Boolean).join("\n");
      const edit = editableEpoch === undefined ? undefined : () =>
        selectMessage?.({ id: block.id, edit: { text: cleanUserText, turnId: block.item.turnId, ts: block.item.ts, epoch: editableEpoch } });
      const toggle = selectMessage && !block.item.queued ? () => {
        if (!window.getSelection()?.toString()) selectMessage(selected ? null : { id: block.id });
      } : undefined;
      const userNode = wrapAnnotated(
        <div ref={setTurnRef} className="cli-msg is-user" data-testid="cli-user" data-turn-id={block.id} {...findAttrs}
          data-message-selected={selected ? "1" : undefined} data-timeline-flash={flash ? "1" : undefined}
          onClick={event => {
            // Image-only prompts have no text bubble. Keep preview as the primary action.
            if (event.target instanceof Element && event.target.closest(".message-media") && !event.currentTarget.querySelector(".cli-bubble")) toggle?.();
          }}>
          <UserMessageContent text={fullUserText} pasteRanges={block.item.pasteRanges} messageKey={block.id} toggle={toggle} expanded={!!selected} onEdit={edit}/>
          {selected && <SentMessageActions text={cleanUserText} onEdit={edit}/>}
          {guideStatus && <small>{guideStatus}</small>}
          {block.item.queued ? <small>排队中</small> : null}
        </div>,
      );
      if (!parsedMemory.memory) return userNode;
      return <>
        {userNode}
        <RecalledMemoryStrip memory={parsedMemory.memory}/>
      </>;
    }
    case "assistant": {
      const executionNode = executionTurnId && (onOpenExecution ? (executionHasDetails || executionDuration || executionPlan) : executionPlan)
        ? <TurnExecution turnId={executionTurnId} hasDetails={executionHasDetails} duration={executionDuration} onOpen={onOpenExecution} plan={executionPlan} planOpen={executionPlanOpen} onTogglePlan={onTogglePlan} />
        : undefined;
      const reply = (
        <ReplyText
          wrapContent={wrapAnnotated}
          messageKey={block.id}
          actions={actions}
          execution={executionNode}
          onBranch={handleBranch}
          branching={branching}
          source={block.item.text}
          local={local}
          localAuto={localAuto}
          core={core}
          supplied={translations && Object.hasOwn(translations, block.item.text) ? translations[block.item.text] : undefined}
          after={pagesKey && pagePaths?.length ? <PageCards sessionKey={pagesKey} paths={pagePaths}/> : undefined}
        />
      );
      return (
        <div className="cli-msg is-assistant markdown" data-testid="cli-assistant" {...findAttrs}>
          {byline ? <Byline engine={engine} ts={block.item.ts}/> : null}
          {reply}
        </div>
      );
    }
    case "activity": return null;
    case "notice": {
      const teamCard = parseTeamCard(block.text);
      if (teamCard) return wrapAnnotated(<div {...findAttrs}><TeamMessageCard card={teamCard} onSelectSession={onSelectSession} resolveSession={resolveTeamCardSession} /></div>);
      return wrapAnnotated(<div className="cli-notice" {...findAttrs} data-level={block.level} role={block.level === "error" ? "alert" : undefined}>{block.level === "error" ? <FailureNotice text={block.text}/> : block.text}</div>);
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

/** Concise one-line description of what the agent is currently executing in the active turn. */
export function liveWorkingCommand(items: readonly CliItem[]): string | undefined {
  let latestItem: CliItem | undefined;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    if (item.kind === "user") break;
    if (!latestItem) latestItem = item;
    if (item.kind === "tool" && item.status === "running") {
      switch (toolCategory(item)) {
        case "shell": return "运行命令";
        case "read": return "读取文件";
        case "edit": return "编辑文件";
        case "search": return "搜索内容";
        case "message": return "接收协作消息";
        default: return "调用工具";
      }
    }
  }
  if (latestItem?.kind === "thinking") return "正在思考…";
  return undefined;
}

/** Style 1: soft luminance shimmer sweep with clean single-node non-overlapping fade-up swap. */
function LiveWorkingCommand({ text }: { text: string }) {
  return (
    <span className="na-working-cmd-viewport" title={text}>
      <span key={text} className="na-working-cmd">
        {text}
      </span>
    </span>
  );
}

/** The agent is working on the turn: Claude uses Anthropic's hand-drawn starburst with warm ember breathing;
 * Codex uses classic ChatGPT blossom with damped 60° step; Antigravity uses Google Gemini sparkle with damped 90° step;
 * ZCode and default engines use the NexAgent companion with attentive blink and subtle thinking glance.
 * The agent's name heads it only when nothing of this reply is shown yet. */
export function WorkingRow({ engine, label, command, byline, preview, onOpen }: {
  engine?: CliEngine; label: string; command?: string; byline: boolean; preview?: string; onOpen?(): void;
}) {
  const displayCommand = command?.trim() || label;
  const openFile = useSessionFileOpener();
  return (
    <div className="cli-msg is-assistant na-working" data-testid="cli-working" data-engine={engine}>
      {byline ? <Byline engine={engine}/> : null}
      {preview && (
        <div className="na-working-preview markdown">
          <Suspense fallback={<p className="cli-plain">{preview}</p>}>
            <RichText value={preview} pending onOpenFile={openFile} />
          </Suspense>
        </div>
      )}
      <button type="button" className="na-working-indicator" aria-label={onOpen ? "执行详情" : displayCommand}
        title={onOpen ? "执行详情" : undefined} disabled={!onOpen} onClick={onOpen}>
        <HarnessWorking engine={engine} label={label}/>
        {displayCommand ? <LiveWorkingCommand text={displayCommand} /> : null}
        {onOpen && <ChevronRight size={13} aria-hidden="true"/>}
      </button>
    </div>
  );
}

/** Each harness keeps its own working animation, also used in the head of a running plan card. */
export function HarnessWorking({ engine, label }: { engine?: CliEngine; label: string }) {
  return (
    <>
        {engine === "claude" ? (
          <span className="na-working-dots" data-kind="claude-ember" role="status" aria-label={label}>
            <span className="na-claude-halo" aria-hidden="true" />
            <span className="na-claude-halo-inner" aria-hidden="true" />
            <span className="na-claude-mark" aria-hidden="true">
              <svg viewBox="0 0 100 100" focusable="false">
                <path fill="currentColor" d={CLAUDE_OFFICIAL_STARBURST_PATH} />
              </svg>
            </span>
          </span>
        ) : engine === "codex" ? (
          <span className="na-working-dots" data-kind="codex-step" role="status" aria-label={label}>
            <span className="na-codex-halo" aria-hidden="true" />
            <span className="na-codex-halo-inner" aria-hidden="true" />
            <span className="na-codex-mark" aria-hidden="true">
              <svg viewBox="0 0 24 24" focusable="false">
                <path fill="currentColor" d={CODEX_CHATGPT_BLOSSOM_PATH} />
              </svg>
            </span>
          </span>
        ) : engine === "agy" ? (
          <span className="na-working-dots" data-kind="agy-gemini" role="status" aria-label={label}>
            <span className="na-agy-halo" aria-hidden="true" />
            <span className="na-agy-halo-inner" aria-hidden="true" />
            <span className="na-agy-mark" aria-hidden="true">
              <GeminiSparkleSvg />
            </span>
          </span>
        ) : (
          <span className="na-working-dots" data-kind="nexagent-companion" role="status" aria-label={label}>
            <ThinkingAvatar appearance={{ kind: "plush", id: "green" }} size={17}/>
          </span>
        )}
    </>
  );
}

/** A message the user sent that the session's records do not hold yet. */
export function EchoMessage({ text, images, messageKey, pasteRanges, turnId, onTurnNode, flash = false }: MessageEcho & { messageKey?: string; turnId?: string; onTurnNode?(id: string, node: HTMLElement | null): void; flash?: boolean }) {
  const local = images?.map((file, index) => ({
    id: `local-${index}`, localFile: file, previewUrl: "", url: "", name: file.name || "图片", alt: "图片",
  }));
  return (
    <div
      ref={turnId && onTurnNode ? (node) => onTurnNode(turnId, node) : undefined}
      className="cli-msg is-user"
      data-turn-id={turnId}
      data-timeline-flash={flash ? "1" : undefined}
      data-testid="cli-user-echo"
    >
      <UserMessageContent text={text} pasteRanges={pasteRanges} localImages={local} messageKey={messageKey}/>
    </div>
  );
}

export const TranscriptView = memo(function TranscriptView({ stream, sessionKey, engine, notes = NO_NOTES, onNotes, onSide, onItems, regenerate, dismissMessage, onBranch, branching = false, onSelectSession, onEchoSettled, echo, guides, queueEntries, queueActions, queueNotice, pending = NO_PENDING, working, scrollPinNonce = 0, notificationNonce, active = false, running = active, compact = false, hidden = false, paneVisible = true, teamRuns, onStop, onScrollPillChange }: { onStop?(): Promise<unknown>; onScrollPillChange?(visible: boolean): void; scrollPinNonce?: number; notificationNonce?: number; guides?: readonly GuideMessage[]; queueEntries?: readonly CliQueueEntry[]; queueActions?: Omit<QueuedMessageProps, "entry" | "engine" | "onEditingChange">; queueNotice?: ReactNode; active?: boolean; running?: boolean; compact?: boolean; hidden?: boolean; paneVisible?: boolean; teamRuns?: readonly CliTeamRunView[]; echo?: MessageEcho & { at: number }; pending?: readonly (MessageEcho & { id: string; at?: number; known?: ReadonlySet<string> })[]; working?: { label: string; waitingSince?: ReadonlySet<string>; /** a queued message is on its way to the CLI */ handingOver?: boolean }; onItems?(items: CliItem[]): void; onSide?(quote: string, message: string): Promise<void>; regenerate?: Regenerate; dismissMessage?: { current: (() => boolean) | null }; onBranch?(messageId: string, turnId?: string): void; branching?: boolean; onSelectSession?(key: CliSessionKey): void; onEchoSettled?(key: CliSessionKey): void; engine?: CliEngine; stream: CliStream; sessionKey: CliSessionKey; notes?: Note[]; onNotes?(notes: Note[]): void }) {
  const review=useReview(), details=review?.records[sessionKey];
  const openFileIn = useContext(CliFileOpenContext);
  // Agents often name a file by its bare name ("items.ts"): index touched paths lazily on bare-name click.
  const latestItemsRef = useRef<readonly CliItem[]>(EMPTY_TRANSCRIPT.items);
  const touchedFilesCacheRef = useRef<{ sessionKey: CliSessionKey; items: readonly CliItem[]; map: Map<string, string> } | null>(null);
  const openFile = useMemo(() => openFileIn ? (ref: FileRef, external: boolean) => {
    let known: string | undefined;
    if (!/[\\/]/.test(ref.path) && !ref.path.startsWith("~")) {
      const currentItems = latestItemsRef.current;
      let cache = touchedFilesCacheRef.current;
      if (!cache || cache.sessionKey !== sessionKey || cache.items !== currentItems) {
        const byName = new Map<string, string>();
        for (const item of currentItems) {
          for (const path of item.turnInfo?.pages ?? []) byName.set(fileName(path).toLowerCase(), path);
          for (const path of item.turnInfo?.files ?? []) byName.set(fileName(path).toLowerCase(), path);
          if (item.kind !== "tool") continue;
          for (const line of item.input.split("\n")) {
            const parsed = parseFileRef(line.trim(), { loose: true });
            if (parsed && /[\\/]/.test(parsed.path)) byName.set(fileName(parsed.path).toLowerCase(), parsed.path);
          }
        }
        cache = { sessionKey, items: currentItems, map: byName };
        touchedFilesCacheRef.current = cache;
      }
      known = cache.map.get(ref.path.toLowerCase());
    }
    openFileIn(sessionKey, known ? { ...ref, path: known } : ref, external);
  } : undefined, [openFileIn, sessionKey]);
  const memory = useMemo(() => cachedTranscript(stream, sessionKey), [stream, sessionKey]);
  const [transcript, setTranscript] = useState<TranscriptSyncState>(() => memory ?? EMPTY_TRANSCRIPT);
  // Disk pages omit tool calls and thinking. Never use that sparse preview as a pagination cursor
  // or merge it with a live page: the first authoritative response replaces it, even if empty.
  const [preview, setPreview] = useState<CliItem[] | null>(null);
  const paneVisibleRef = useRef(paneVisible);
  paneVisibleRef.current = paneVisible;
  const sessionKeyRef = useRef(sessionKey);
  sessionKeyRef.current = sessionKey;
  const liveTranscriptRef = useRef<TranscriptSyncState>(transcript);
  const livePreviewRef = useRef<CliItem[] | null>(preview);
  const renderedTranscriptItemsRef = useRef(transcript.items);
  renderedTranscriptItemsRef.current = transcript.items;
  const hasDeferredTranscriptRef = useRef(false);
  const pendingPrependAnchorRef = useRef<{ sessionKey: CliSessionKey; epoch: number } | null>(null);
  const deferredFlushTargetRef = useRef<CliItem[] | null>(null);
  const displayStatusRef = useRef({ sessionKey, active, running, working });
  if (paneVisible || displayStatusRef.current.sessionKey !== sessionKey) {
    const prev = displayStatusRef.current;
    if (prev.sessionKey !== sessionKey || prev.active !== active || prev.running !== running || prev.working !== working) {
      displayStatusRef.current = { sessionKey, active, running, working };
    }
  }
  const displayActive = displayStatusRef.current.active;
  const displayRunning = displayStatusRef.current.running;
  const displayWorking = displayStatusRef.current.working;
  const items = transcript.items.length ? transcript.items : preview ?? transcript.items;
  latestItemsRef.current = items;
  const more = transcript.more;
  const [translationEnabled, setTranslationEnabled] = useState(memory?.translationEnabled);
  const [translationAuto, setTranslationAuto] = useState(memory?.translationAuto === true);
  const [translationGeneration, setTranslationGeneration] = useState(0);
  const settingsRevision = useRef(0);
  const [translationVerdicts, setTranslationVerdicts] = useState<Record<string, CliTranslationVerdictRecord>>(() => memory?.translationVerdicts ?? {});
  useEffect(() => { onItems?.(transcript.items); }, [transcript.items, onItems]);
  const [loading, setLoading] = useState(true);
  const loadingRef = useRef(loading);
  loadingRef.current = loading;
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [olderError, setOlderError] = useState("");
  const [error, setError] = useState("");
  const scrollRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const [showScrollPill, setShowScrollPill] = useState(false);
  const onScrollPillChangeRef = useRef(onScrollPillChange);
  onScrollPillChangeRef.current = onScrollPillChange;
  useEffect(() => {
    onScrollPillChangeRef.current?.(showScrollPill);
  }, [showScrollPill]);
  useEffect(() => () => { onScrollPillChangeRef.current?.(false); }, []);
  const scheduleSyncActiveTurnRef = useRef<() => void>(() => {});
  const scheduleActiveTurnOnResizeRef = useRef<(viewportChanged: boolean, following: boolean) => void>(() => {});
  const scroll = useTranscriptScroll({
    scrollRef,
    contentRef: listRef,
    observeKey: paneVisible && !hidden ? sessionKey : null,
    pillShowDistance: compact ? 280 : SCROLL_TO_BOTTOM_THRESHOLD,
    pillHideDistance: compact ? 120 : SCROLL_TO_BOTTOM_HIDE_THRESHOLD,
    onFollowingChange: (following) => { if (following) scheduleSyncActiveTurnRef.current(); },
    onPillChange: setShowScrollPill,
    onResize: ({ viewportChanged, following }) => scheduleActiveTurnOnResizeRef.current(viewportChanged, following),
  });
  const prevSessionKeyRef = useRef<CliSessionKey | null>(null);
  const latestTranscript = useRef({ sessionKey, ...liveTranscriptRef.current, translationEnabled, translationAuto, translationVerdicts });
  latestTranscript.current = { sessionKey, ...liveTranscriptRef.current, translationEnabled, translationAuto, translationVerdicts };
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
  const refreshFromNotification = useRef<(() => void) | undefined>(undefined);
  const handledNotification = useRef<number | undefined>(undefined);
  const latestNotification = useRef(notificationNonce);
  latestNotification.current = notificationNonce;
  const generation = useRef(0);
  const localTail = useRef<StoredTail | undefined>(undefined);
  const persistTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clearPersistTimer = useCallback(() => {
    if (persistTimerRef.current !== null) {
      clearTimeout(persistTimerRef.current);
      persistTimerRef.current = null;
    }
  }, []);
  const schedulePersist = useCallback(() => {
    clearPersistTimer();
    const scope = localCacheScope();
    const key = sessionKeyRef.current;
    if (!scope || loadingRef.current || !fetchedAt.current) return;
    persistTimerRef.current = setTimeout(() => {
      persistTimerRef.current = null;
      const last = latestTranscript.current;
      if (last.sessionKey === key) persistTranscript(scope, key, last, localTail.current);
    }, 500);
  }, [clearPersistTimer]);
  useEffect(() => clearPersistTimer, [clearPersistTimer]);
  const commitTranscript = useCallback((
    updater: TranscriptSyncState | ((current: TranscriptSyncState) => TranscriptSyncState),
    immediate = false,
  ) => {
    const current = liveTranscriptRef.current;
    const next = typeof updater === "function" ? updater(current) : updater;
    if (!immediate && next === current) return;
    liveTranscriptRef.current = next;
    if (latestTranscript.current.sessionKey === sessionKeyRef.current) {
      latestTranscript.current = { ...latestTranscript.current, ...next };
    }
    if (immediate || paneVisibleRef.current) {
      hasDeferredTranscriptRef.current = false;
      if (immediate) {
        pendingPrependAnchorRef.current = null;
        deferredFlushTargetRef.current = null;
      } else if (deferredFlushTargetRef.current !== null) {
        deferredFlushTargetRef.current = next.items;
      }
      setTranscript(next);
    } else {
      hasDeferredTranscriptRef.current = true;
      schedulePersist();
    }
  }, [schedulePersist]);
  const commitPreview = useCallback((next: CliItem[] | null, immediate = false) => {
    livePreviewRef.current = next;
    if (immediate || paneVisibleRef.current) {
      setPreview(next);
    } else {
      hasDeferredTranscriptRef.current = true;
    }
  }, []);

  const loadFirst = useCallback(async () => {
    const mine = ++generation.current;
    const settingsAtStart = settingsRevision.current;
    const resetAtStart = streamResets.current;
    const pushed: TranscriptDelta[] = [];
    refreshDeltas.current = pushed;
    loadingRef.current = true;
    setLoading(true);
    setError("");
    try {
      const page = await fetchItems(sessionKey);
      if (generation.current !== mine) return;
      nextBeforeRef.current = page.nextBefore;
      // Pushes that arrived while the page was loading stay.
      if (streamResets.current === resetAtStart) {
        commitPreview(null);
        commitTranscript((current) => {
          let next = applyTranscriptSnapshot(current, page);
          for (const delta of pushed) next = applyTranscriptDelta(next, delta);
          const keptOldest = next.epoch === current.epoch
            && next.view === current.view
            && current.items.length > 0
            && next.items.length > 0
            && next.items[0]!.id === current.items[0]!.id;
          if (!keptOldest) pendingPrependAnchorRef.current = null;
          return next;
        });
      }
      if (settingsAtStart === settingsRevision.current) {
        setTranslationEnabled(page.translationEnabled ?? null);
        setTranslationAuto(page.translationAuto === true);
      }
      if (page.translationVerdicts) {
        setTranslationVerdicts(prev => ({ ...prev, ...page.translationVerdicts }));
      }
      fetchedAt.current = Date.now();
    } catch (cause) {
      if (generation.current === mine && streamResets.current === resetAtStart) setError(cliErrorText(cause, "记录读取失败"));
    } finally {
      if (generation.current === mine) {
        refreshDeltas.current = null;
        loadingRef.current = false;
        setLoading(false);
        if (!paneVisibleRef.current) schedulePersist();
      }
    }
  }, [sessionKey, commitPreview, commitTranscript, schedulePersist]);

  useEffect(() => {
    const prevKey = prevSessionKeyRef.current;
    prevSessionKeyRef.current = sessionKey;
    const promotedFromLaunch = prevKey !== null && isLaunchKey(prevKey) && !isLaunchKey(sessionKey);
    fetchedAt.current = memory?.refreshedAt ?? 0;
    commitPreview(null, true);
    if (!promotedFromLaunch || memory?.items.length) {
      commitTranscript(memory ?? EMPTY_TRANSCRIPT, true);
    } else {
      commitTranscript((current) => (current.more ? { ...current, more: false } : current), true);
    }
    setTranslationEnabled(memory?.translationEnabled);
    setTranslationAuto(memory?.translationAuto === true);
    setTranslationVerdicts(memory?.translationVerdicts ?? {});
    setError("");
    if (!promotedFromLaunch && !memory?.position) scroll.reset(true);
    const scope = localCacheScope(), workspace = agentWorkspaceScope();
    localTail.current = undefined;
    let stopped = false, removed = false, unauthorized = false, sawDisconnect = stream.status === "reconnecting", wasOnline: boolean | undefined;
    let release: (() => void) | undefined, fallback: ReturnType<typeof setTimeout> | undefined;
    const clearFallback = () => {
      clearTimeout(fallback);
      fallback = undefined;
    };
    const cancelPendingRead = () => {
      generation.current++;
      refreshDeltas.current = null;
      if (loadingRef.current) {
        loadingRef.current = false;
        setLoading(false);
      }
    };
    let priorityRead = false;
    let openingNonce = latestNotification.current;
    const readNow = () => {
      const read = loadFirst();
      const request = generation.current;
      void read.then(() => { if (generation.current === request) priorityRead = false; });
    };
    const scheduleFallback = () => {
      clearFallback();
      if (stopped || removed || unauthorized || isLaunchKey(sessionKey)) return;
      if (priorityRead) {
        if (!refreshDeltas.current) readNow();
        return;
      }
      fallback = setTimeout(() => {
        fallback = undefined;
        if (!stopped && !removed && !unauthorized) void loadFirst();
      }, 1200);
    };
    // A notification is evidence of a newer reply even when the cached tail is warm.
    // Keep the socket subscription and its reset/delta guards while HTTP catches up.
    refreshFromNotification.current = () => {
      if (stopped || removed || unauthorized || stream.status === "closed" || isLaunchKey(sessionKey)) return;
      clearFallback();
      priorityRead = true;
      // Reuse the cold read begun on this tap, never one started before the tap.
      if (release && (!refreshDeltas.current || openingNonce !== latestNotification.current)) readNow();
      openingNonce = undefined;
    };
    const settingsController = new AbortController();
    const onSettingsChanged = (event: Event) => {
      const detail = (event as CustomEvent<boolean | null | { enabled?: boolean | null; auto?: boolean }>).detail;
      const enabled = typeof detail === "object" && detail !== null ? detail.enabled : detail;
      if (enabled !== true && enabled !== false && enabled !== null) return;
      const auto = typeof detail === "object" && detail !== null ? detail.auto === true : false;
      settingsController.abort();
      setTranslationEnabled(enabled);
      setTranslationAuto(auto);
      setTranslationGeneration(++settingsRevision.current);
    };
    window.addEventListener("nex-translation-settings", onSettingsChanged);
    const open = (cached?: StoredTail) => {
      if (stopped || removed || unauthorized || release || workspace !== agentWorkspaceScope()) return;
      // Call retention can rotate the disk cache while this same session is still mounted.
      if (scope !== localCacheScope()) cached = undefined;
      if (isLaunchKey(sessionKey)) { loadingRef.current = false; setLoading(false); return; }
      localTail.current = cached;
      if (cached && !memory) {
        commitPreview(cached.items);
        if (!settingsController.signal.aborted) {
          setTranslationEnabled(cached.translationEnabled ?? null);
          setTranslationAuto(cached.translationAuto === true);
        }
        setTranslationVerdicts(cached.translationVerdicts ?? {});
      }
      release = stream.subscribeSession(sessionKey, scope ? cached?.marks.filter(Boolean) ?? [] : undefined);
      if (!cached || priorityRead) {
        readNow();
        return;
      }
      if (!memory || memory.translationEnabled === undefined || Date.now() - memory.refreshedAt >= 30_000) {
        void fetchTranslationPolicy(settingsController.signal).then(policy => {
          if (!stopped && !settingsController.signal.aborted) {
            setTranslationEnabled(policy.enabled);
            setTranslationAuto(policy.auto);
          }
        }, () => { /* A transient failure keeps the cached preference. */ });
      }
      scheduleFallback();
    };
    if (memory || !scope) open(memory);
    else void readTail(scope, sessionKey).then(open);
    let batch: { items: CliItem[]; more?: boolean; nextBefore?: string; epoch?: number; view?: "conversation" } | undefined;
    const acceptPage = (items: CliItem[], more: boolean, epoch?: number, view?: "conversation", nextBefore?: string, fromSnapshot = false) => {
      clearFallback();
      priorityRead = false;
      streamResets.current++;
      fetchedAt.current = Date.now();
      if (!fromSnapshot && localTail.current) {
        const tailEpoch = localTail.current.epoch ?? 0;
        const epochChanged = epoch !== undefined && tailEpoch > 0 && epoch !== tailEpoch;
        const viewChanged = view !== undefined && localTail.current.view !== undefined && view !== localTail.current.view;
        if (epochChanged || viewChanged) {
          localTail.current = undefined;
          stream.updateSessionKnown(sessionKey, []);
        }
      }
      commitPreview(null);
      setError("");
      loadingRef.current = false;
      setLoading(false);
      commitTranscript(current => {
        const next = applyTranscriptSnapshot(current, { items, more, epoch, view });
        const keptOldest = next.epoch === current.epoch
          && next.view === current.view
          && current.items.length > 0
          && next.items.length > 0
          && next.items[0].id === current.items[0].id;
        if (!keptOldest) pendingPrependAnchorRef.current = null;
        if (!keptOldest || !nextBeforeRef.current) {
          nextBeforeRef.current = nextBefore;
        }
        return next.more || !nextBeforeRef.current ? next : { ...next, more: true };
      });
    };
    const off = stream.on((event) => {
      if (event.type === "status") {
        batch = undefined;
        if (event.status === "closed" && event.code === CLOSE_UNAUTHORIZED) {
          unauthorized = true;
          priorityRead = false;
          sawDisconnect = false;
          clearFallback();
          cancelPendingRead();
        } else if (event.status === "reconnecting") {
          unauthorized = false;
          sawDisconnect = true;
          clearFallback();
          // Discard pre-disconnect HTTP reads so a late pre-restart page cannot overwrite post-reconnect state.
          cancelPendingRead();
        } else if (event.status === "connecting") {
          unauthorized = false;
        } else if (event.status === "open") {
          unauthorized = false;
          if (sawDisconnect && release) {
            sawDisconnect = false;
            scheduleFallback();
          }
        }
        return;
      }
      if (event.type !== "message" || unauthorized) return;
      const message = event.message;
      if (message.type === "list") {
        const found = message.sessions.find(row => row.key === sessionKey);
        if (found) {
          const recovered = removed || (wasOnline === false && found.online);
          removed = false;
          wasOnline = found.online;
          if (recovered && release) scheduleFallback();
          return;
        }
        // Ignore an incomplete empty list push while this session already has transcript state.
        if (message.devices.length === 0 && message.sessions.length === 0 && (liveTranscriptRef.current.items.length > 0 || localTail.current)) {
          return;
        }
        removed = true;
        clearFallback();
        cancelPendingRead();
        return;
      }
      if (message.type === "list.delta") {
        if (message.removes.includes(sessionKey)) {
          removed = true;
          clearFallback();
          cancelPendingRead();
          return;
        }
        const upserted = message.upserts.find(row => row.key === sessionKey);
        if (upserted) {
          const recovered = removed || (wasOnline === false && upserted.online);
          removed = false;
          wasOnline = upserted.online;
          if (recovered && release) scheduleFallback();
        }
        return;
      }
      if (message.type === "error") {
        if (!removed && release && message.message === sessionKey && fallback === undefined && !loadingRef.current) {
          scheduleFallback();
        }
        return;
      }
      if (removed || message.type !== "items" || message.key !== sessionKey) return;
      if (message.snapshot) {
        batch = undefined;
        clearFallback();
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
          view: message.view,
          ...(message.epoch !== undefined ? { epoch: message.epoch } : {}),
          translationEnabled: previous?.translationEnabled,
          translationAuto: previous?.translationAuto,
        };
        localTail.current = tail;
        stream.updateSessionKnown(sessionKey, tail.marks);
        acceptPage(rebuilt, message.more === true, message.epoch, message.view, message.nextBefore, true);
        return;
      }
      if (message.reset) {
        batch = { items: [], more: message.more, nextBefore: message.nextBefore, epoch: message.epoch, view: message.view };
      }
      if (!batch) {
        const delta: TranscriptDelta = {
          items: message.items,
          view: message.view,
          ...(message.removeIds?.length ? { removeIds: message.removeIds } : {}),
          ...(message.epoch !== undefined ? { epoch: message.epoch } : {}),
          ...(message.more !== undefined ? { more: message.more } : {}),
        };
        refreshDeltas.current?.push(delta);
        commitTranscript((current) => applyTranscriptDelta(current, delta));
        return;
      }
      batch.items.push(...message.items);
      if (message.continues) return;
      const page = batch;
      batch = undefined;
      acceptPage(page.items, page.more === true, page.epoch ?? message.epoch, page.view ?? message.view, page.nextBefore ?? message.nextBefore);
    });
    return () => {
      const last = latestTranscript.current;
      if (!removed && last.sessionKey === sessionKey && fetchedAt.current && workspace === agentWorkspaceScope()) {
        rememberTranscript(stream, sessionKey, last, localTail.current, fetchedAt.current, position.current);
        persistTranscript(localCacheScope(), sessionKey, last, localTail.current);
      }
      generation.current++;
      stopped = true;
      refreshDeltas.current = null;
      refreshFromNotification.current = undefined;
      settingsController.abort();
      window.removeEventListener("nex-translation-settings", onSettingsChanged);
      clearFallback();
      off();
      release?.();
    };
  }, [stream, sessionKey, memory, loadFirst, scroll.reset, commitPreview, commitTranscript]);

  useEffect(() => {
    if (!notificationNonce || notificationNonce === handledNotification.current || !paneVisible) return;
    handledNotification.current = notificationNonce;
    refreshFromNotification.current?.();
  }, [notificationNonce, paneVisible, sessionKey]);

  useEffect(() => {
    schedulePersist();
    return clearPersistTimer;
  }, [sessionKey, loading, transcript, translationEnabled, translationAuto, translationVerdicts, schedulePersist, clearPersistTimer]);

  useLayoutEffect(() => {
    if (!paneVisible || !hasDeferredTranscriptRef.current) return;
    hasDeferredTranscriptRef.current = false;
    const nextTranscript = liveTranscriptRef.current;
    const nextPreview = livePreviewRef.current;
    const renderedItems = renderedTranscriptItemsRef.current;
    const pendingPrepend = pendingPrependAnchorRef.current;
    pendingPrependAnchorRef.current = null;
    if (pendingPrepend
      && pendingPrepend.sessionKey === sessionKeyRef.current
      && pendingPrepend.epoch === nextTranscript.epoch
      && renderedItems.length > 0
      && nextTranscript.items !== renderedItems) {
      const oldestRenderedId = renderedItems[0]!.id;
      if (nextTranscript.items.findIndex((item) => item.id === oldestRenderedId) > 0) {
        scroll.capturePrependAnchor();
      }
    }
    deferredFlushTargetRef.current = nextTranscript.items !== renderedItems ? nextTranscript.items : null;
    setTranscript(nextTranscript);
    setPreview(nextPreview);
  }, [paneVisible, scroll.capturePrependAnchor]);

  const settledPending = useMemo(() => settlePending(pending, transcript.items), [pending, transcript.items]);
  const echoShown = !!echo && !transcript.items.some((item) => item.kind === "user");
  useEffect(() => {
    if (echo && !echoShown && !isLaunchKey(sessionKey)) {
      onEchoSettled?.(sessionKey);
    }
  }, [echo, echoShown, onEchoSettled, sessionKey]);

  const resolveTeamCardSession = useMemo(() => createTeamCardResolver(teamRuns ?? []), [teamRuns]);
  const activeRunId = teamRuns?.find(run => isRunLive(run.status))?.id;
  const dispatchWorkers = useMemo(() => {
    if (!teamRuns?.length) return [] as CliTeamWorkerView[];
    const out: CliTeamWorkerView[] = [];
    for (const run of teamRuns) {
      const seen = new Set<string>();
      for (const worker of visibleTeamWorkers(run.workers)) {
        if (worker.runId !== run.id || seen.has(worker.id) || worker.createdAt <= 0) continue;
        seen.add(worker.id);
        out.push(worker);
      }
    }
    out.sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id));
    return out;
  }, [teamRuns]);

  // after a render: keep the tail in view while following, or hold the reader's
  // place after older items were put in front
  useLayoutEffect(() => {
    if (!paneVisible) {
      deferredFlushTargetRef.current = null;
      return;
    }
    if (deferredFlushTargetRef.current !== null && transcript.items !== deferredFlushTargetRef.current) return;
    deferredFlushTargetRef.current = null;
    scroll.applyLayout();
  }, [paneVisible, transcript.items, items, !!displayWorking, settledPending.length, guides?.length, echoShown, dispatchWorkers.length, scroll.applyLayout]);

  useLayoutEffect(() => {
    if (scrollPinNonce > 0) {
      scroll.pinToBottom("auto");
      scheduleSyncActiveTurnRef.current();
    }
  }, [scrollPinNonce, scroll.pinToBottom]);

  useLayoutEffect(() => {
    if (notificationNonce && paneVisible && notificationNonce !== handledNotification.current) scroll.pinToBottom("auto");
  }, [notificationNonce, paneVisible, scroll.pinToBottom]);

  const olderBusy = useRef(false);
  const nextBeforeRef = useRef<string | undefined>(undefined);
  useEffect(() => { nextBeforeRef.current = undefined; }, [sessionKey]);
  const loadOlder = useCallback(async () => {
    const { items, epoch, view } = latestTranscript.current;
    const fallbackOldest = oldestId(items.filter((item) => !item.id.startsWith("evt:")));
    const before = nextBeforeRef.current ?? fallbackOldest;
    if (!before || !scrollRef.current || olderBusy.current) return;
    const crossSegment = before.startsWith("seg:");
    const isSegmentBoundary = crossSegment && before.endsWith(":");
    const anchorOldest = oldestId(items);
    const mine = generation.current;
    const stillCurrent = () => generation.current === mine && latestTranscript.current.sessionKey === sessionKey
      && latestTranscript.current.epoch === epoch && oldestId(latestTranscript.current.items) === anchorOldest;
    olderBusy.current = true;
    setLoadingOlder(true);
    setOlderError("");
    try {
      const scope = localCacheScope();
      const cached = scope ? await readOlderPage(scope, sessionKey, before) : undefined;
      if (!stillCurrent()) return;
      const cacheValid = cached && cached.view === view && (cached.epoch === undefined || epoch === 0 || cached.epoch === epoch);
      const page = cacheValid ? cached : await fetchItems(sessionKey, before);
      if (!stillCurrent()) return;
      if (page.view !== view || (!crossSegment && page.epoch !== undefined && epoch > 0 && page.epoch !== epoch)) {
        setOlderError("会话记录已变化，请重试");
        return;
      }
      if (!cacheValid && scope) {
        persistOlderPage(scope, sessionKey, before, {
          items: page.items,
          more: page.more,
          ...(page.epoch !== undefined ? { epoch: page.epoch } : {}),
          ...(page.view ? { view: page.view } : {}),
          ...(page.translationVerdicts ? { translationVerdicts: page.translationVerdicts } : {}),
          ...(page.nextBefore ? { nextBefore: page.nextBefore } : {}),
        });
      }
      const shownIds = new Set(latestTranscript.current.items.map(item => item.turnId ?? item.id));
      if (!isSegmentBoundary && page.more && page.items.every(item => shownIds.has(item.turnId ?? item.id))) {
        setOlderError("历史游标未前进，请重试");
        return;
      }
      nextBeforeRef.current = page.nextBefore;
      const older = view === "conversation" ? page.items.filter(item => !shownIds.has(item.turnId ?? item.id)) : page.items;
      let didPrepend = false;
      if (paneVisibleRef.current && older.length > 0) {
        scroll.capturePrependAnchor();
      }
      commitTranscript(current => {
        if (current.view !== view || current.epoch !== epoch || oldestId(current.items) !== anchorOldest) {
          return current;
        }
        const nextItems = prependItems(current.items, older);
        if (nextItems.length > current.items.length && current.items.length > 0) {
          didPrepend = true;
        }
        return { ...current, items: nextItems, more: page.more };
      });
      if (didPrepend && !paneVisibleRef.current) {
        pendingPrependAnchorRef.current = { sessionKey, epoch };
      }
      if (page.translationVerdicts) {
        setTranslationVerdicts(prev => ({ ...page.translationVerdicts, ...prev }));
      }
    } catch (cause) {
      if (stillCurrent()) {
        setOlderError(cliErrorText(cause, "更早的记录读取失败"));
      }
    } finally {
      olderBusy.current = false;
      setLoadingOlder(false);
    }
  }, [sessionKey, scroll.capturePrependAnchor, commitTranscript]);

  const [activeTurnId, setActiveTurnId] = useState<string | null>(null);
  const [flashTurnId, setFlashTurnId] = useState<string | null>(null);
  const scrollRafRef = useRef<number | null>(null);
  const flashTimerRef = useRef<number | null>(null);
  const turnNodesRef = useRef(new Map<string, HTMLElement>());
  const orderedTurnNodesRef = useRef<Array<{ id: string; node: HTMLElement }>>([]);
  const prevOrderedTurnIdsRef = useRef<{ sessionKey: CliSessionKey; ids: readonly string[] }>({ sessionKey, ids: EMPTY_STRINGS });
  const lastActiveIndexRef = useRef(-1);
  const activeTurnIdRef = useRef<string | null>(null);
  activeTurnIdRef.current = activeTurnId;
  const hasTimelineRef = useRef(false);
  const turnNodesDirtyRef = useRef(false);
  const registerTurnNode = useCallback((id: string, node: HTMLElement | null) => {
    const nodes = turnNodesRef.current;
    if (node) {
      if (nodes.get(id) === node) return;
      nodes.set(id, node);
    } else {
      if (!nodes.has(id)) return;
      nodes.delete(id);
    }
    if (orderedTurnNodesRef.current.length) {
      orderedTurnNodesRef.current = [];
      turnNodesDirtyRef.current = true;
    }
    lastActiveIndexRef.current = -1;
    if (node && turnNodesDirtyRef.current) {
      scheduleSyncActiveTurnRef.current();
    }
  }, []);

  const syncActiveTurn = useCallback(() => {
    const scroller = scrollRef.current;
    if (!hasTimelineRef.current || !scroller || !scroller.isConnected) return;
    let entries = orderedTurnNodesRef.current;
    if (!entries.length) {
      const nodes = turnNodesRef.current;
      if (!nodes.size || prevOrderedTurnIdsRef.current.sessionKey !== sessionKeyRef.current) return;
      const rebuilt: Array<{ id: string; node: HTMLElement }> = [];
      for (const id of prevOrderedTurnIdsRef.current.ids) {
        const node = nodes.get(id);
        if (node?.isConnected) rebuilt.push({ id, node });
      }
      orderedTurnNodesRef.current = rebuilt;
      turnNodesDirtyRef.current = false;
      entries = rebuilt;
    }
    if (!entries.length) return;
    if (entries.length === 1) {
      lastActiveIndexRef.current = 0;
      const only = entries[0]!.id;
      setActiveTurnId((prev) => (prev === only ? prev : only));
      return;
    }
    const scrollerTop = scroller.getBoundingClientRect().top;
    const scrollerBottom = scrollerTop + scroller.clientHeight;
    // While following the tail (after sending a message or scrolling to the bottom), highlight
    // the latest turn as soon as it is visible in the viewport instead of staying on the
    // previous turn when the newest reply is shorter than the viewport.
    if (scroll.followingRef.current && scroller.clientHeight > 0) {
      const lastIndex = entries.length - 1;
      if (entries[lastIndex]!.node.getBoundingClientRect().top < scrollerBottom) {
        lastActiveIndexRef.current = lastIndex;
        const latest = entries[lastIndex]!.id;
        setActiveTurnId((prev) => (prev === latest ? prev : latest));
        return;
      }
    }
    const threshold = scrollerTop + Math.min(140, Math.max(72, scroller.clientHeight * 0.25));
    const hint = lastActiveIndexRef.current >= 0
      ? lastActiveIndexRef.current
      : (scroll.followingRef.current ? entries.length - 1 : -1);
    const index = findActiveTurnIndex(
      entries.length,
      (i) => entries[i]!.node.getBoundingClientRect().top,
      threshold,
      hint,
    );
    if (index < 0) return;
    lastActiveIndexRef.current = index;
    const current = entries[index]!.id;
    setActiveTurnId((prev) => (prev === current ? prev : current));
  }, [scroll.followingRef]);

  const scheduleSyncActiveTurn = useCallback(() => {
    if (!hasTimelineRef.current || scrollRafRef.current !== null) return;
    scrollRafRef.current = requestAnimationFrame(() => {
      scrollRafRef.current = null;
      syncActiveTurn();
    });
  }, [syncActiveTurn]);
  scheduleSyncActiveTurnRef.current = scheduleSyncActiveTurn;
  scheduleActiveTurnOnResizeRef.current = (viewportChanged, following) => {
    if (!hasTimelineRef.current) return;
    if (viewportChanged || !following || lastActiveIndexRef.current < 0 || lastActiveIndexRef.current !== orderedTurnNodesRef.current.length - 1) {
      scheduleSyncActiveTurn();
    }
  };

  useEffect(() => {
    setActiveTurnId(null);
    lastActiveIndexRef.current = -1;
  }, [sessionKey]);

  useEffect(() => () => {
    if (scrollRafRef.current !== null) cancelAnimationFrame(scrollRafRef.current);
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
  }, []);

  const onScroll = () => {
    if (!paneVisible) return;
    const scroller = scrollRef.current;
    if (!scroller) return;
    scroll.onScroll();
    // reading upwards loads earlier records without a click
    if (!loading && more && !error && !olderError && scroller.scrollTop < OLDER_SCROLL_PX) void loadOlder();
    scheduleSyncActiveTurn();
  };

  const jumpToTurn = useCallback((turnId: string) => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const node = turnNodesRef.current.get(turnId);
    if (!node || !node.isConnected) return;
    const targetIndex = orderedTurnNodesRef.current.findIndex((entry) => entry.id === turnId);
    const maxTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
    const targetTop = scrollTopForChild(scroller, node, "start");
    const isLastTurn = prevOrderedTurnIdsRef.current.ids.at(-1) === turnId;
    // Scroll only the transcript container (never scrollIntoView into outer wrappers/WebView).
    if (isLastTurn && maxTop - targetTop <= 4) {
      scroll.pinToBottom("smooth");
    } else {
      scroll.detach();
      scrollScrollerTo(scroller, targetTop, "smooth");
    }
    setActiveTurnId(turnId);
    lastActiveIndexRef.current = targetIndex;
    setFlashTurnId(turnId);
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    flashTimerRef.current = window.setTimeout(() => {
      setFlashTurnId((prev) => (prev === turnId ? null : prev));
      flashTimerRef.current = null;
    }, 1200);
  }, [scroll.detach, scroll.pinToBottom]);

  const autoLoads = useRef(0);
  useEffect(() => {
    autoLoads.current = 0;
    setOlderError("");
  }, [stream, sessionKey, transcript.epoch]);
  useEffect(() => {
    if (!paneVisible || loading || loadingOlder || olderBusy.current || !more || error || olderError) return;
    if (transcript.view === "conversation" || !shouldLoadEarlierTurns(transcript.items, autoLoads.current)) return;
    autoLoads.current++;
    void loadOlder();
  }, [paneVisible, transcript.items, transcript.epoch, transcript.view, more, loading, loadingOlder, error, olderError, loadOlder]);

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
      const synthetic: CliItem = { kind: "user", id: "pending:" + entry.id, ts: entry.at ?? 0, text: entry.text, pasteRanges: entry.pasteRanges };
      if (insertAt < 0) merged.push(synthetic);
      else merged.splice(insertAt, 0, synthetic);
    }
    return { itemsWithPending: merged, tailPending: tail };
  }, [items, settledPending]);
  const timeline = useMemo<readonly CliItem[]>(() => {
    const source = details?.history?.length ? mergeItems(details.history, itemsWithPending) : itemsWithPending;
    return guides?.length ? guideTimeline(source, guides) : source;
  }, [itemsWithPending, details?.history, guides]);
  const guidedIds = useMemo<ReadonlySet<string>>(
    () => (guides?.length ? new Set(guides.map(guide => guide.id)) : EMPTY_STRING_SET),
    [guides],
  );
  const outbox = useQueueTranscript(sessionKey, queueEntries, timeline, guidedIds);
  const timelineTurnsCacheRef = useRef<{
    sessionKey: CliSessionKey;
    userItems: readonly Extract<CliItem, { kind: "user" }>[];
    turns: readonly TimelineTurn[];
  } | null>(null);
  const timelineTurns = useMemo<readonly TimelineTurn[]>(() => {
    if (compact) return EMPTY_TIMELINE_TURNS;
    const userItems: Extract<CliItem, { kind: "user" }>[] = [];
    for (const raw of outbox.timeline) {
      if (raw.kind !== "user") continue;
      const queued = outbox.bubbles.get(raw.id);
      if (queued?.status === "withdrawn") continue;
      const source = queued ? { ...raw, text: queued.text } : raw;
      const item = normalizeCliTaskItem(source);
      if (item.kind === "user" && !isCliCommandRecord(item.text)) userItems.push(item);
    }
    for (const entry of tailPending) {
      const text = entry.text || (entry.images?.length ? "图片消息" : "");
      if (isCliCommandRecord(text)) continue;
      userItems.push({ kind: "user", id: `pending:${entry.id}`, text, ts: entry.at ?? 0 });
    }
    const cached = timelineTurnsCacheRef.current;
    if (cached && cached.sessionKey === sessionKey && cached.userItems.length === userItems.length
      && cached.userItems.every((entry, i) => entry.id === userItems[i]!.id && entry.text === userItems[i]!.text && entry.ts === userItems[i]!.ts)) {
      return cached.turns;
    }
    const nextTurns = extractTimelineTurns(userItems.map((item) => ({ kind: "user" as const, id: item.id, item })));
    timelineTurnsCacheRef.current = { sessionKey, userItems, turns: nextTurns };
    return nextTurns;
  }, [compact, outbox.timeline, outbox.bubbles, tailPending, sessionKey]);
  hasTimelineRef.current = !compact && !hidden && paneVisible && timelineTurns.length >= 2;
  const directEcho = echoShown || tailPending.some(entry => entry.known);
  const pendingKnown = useMemo(() => {
    if (!tailPending.length) return displayWorking?.waitingSince;
    const merged = new Set<string>(displayWorking?.waitingSince);
    for (const entry of tailPending) {
      if (entry.known) for (const id of entry.known) merged.add(id);
    }
    return merged.size ? merged : undefined;
  }, [tailPending, displayWorking?.waitingSince]);
  // Remember already-settled replies/durations so a transient `active: true` flash
  // between sending a follow-up and the CLI writing the new user turn cannot hide
  // the previous reply's footer (`复制 · 用时 …`) and shift the transcript height.
  const settledConclusions = useRef<Set<string>>(new Set());
  const settledEndedAt = useRef<Map<string, number>>(new Map());
  const settledCheckedTurns = useRef<WeakSet<ConversationTurn>>(new WeakSet());
  useEffect(() => {
    settledConclusions.current = new Set();
    settledEndedAt.current = new Map();
    settledCheckedTurns.current = new WeakSet();
  }, [sessionKey, transcript.epoch]);
  const dock = useContext(ExecutionDock);
  const dockRef = useRef(dock);
  dockRef.current = dock;
  // While a newly sent direct message is still waiting in `directEcho`, the trailing
  // turn in `outbox.timeline` is the previous finished turn; keep it closed.
  const timelineActive = displayActive && !directEcho;
  const turnsCacheRef = useRef<TurnsCache | null>(null);
  const rawTurns = useMemo(() => {
    const next = reconcileTurns(sessionKey, outbox.timeline, timelineActive, turnsCacheRef.current);
    turnsCacheRef.current = next;
    return next.turns;
  }, [sessionKey, outbox.timeline, timelineActive]);
  const turns = useMemo(() => {
    const all = rawTurns;
    if (!compact || !timelineActive || !all.length) return all;
    const last = all[all.length - 1]!;
    if (last.info.state !== "running") return all;
    let lastUserIdx = -1;
    for (let i = last.blocks.length - 1; i >= 0; i--) {
      if (last.blocks[i]!.kind === "user") { lastUserIdx = i; break; }
    }
    const tailStart = lastUserIdx + 1;
    const streamingTail = last.blocks.slice(tailStart);
    if (streamingTail.length <= 1) return all;
    const latest = streamingTail[streamingTail.length - 1]!;
    return [...all.slice(0, -1), { ...last, blocks: [...last.blocks.slice(0, tailStart), latest] }];
  }, [rawTurns, timelineActive, compact]);
  const selectedDetail = dock?.target?.key === sessionKey ? dock.target : undefined;
  const selectedTurn = selectedDetail && selectedDetail.epoch === transcript.epoch && preview === null
    ? turns.find(turn => turn.id === selectedDetail.turnId) : undefined;
  const turnPagesCacheRef = useRef<{ sessionKey: CliSessionKey; map: Map<string, string[]> }>({
    sessionKey,
    map: EMPTY_PAGE_MAP,
  });
  const turnPages = useMemo(() => {
    if (preview !== null) return EMPTY_PAGE_MAP;
    const hasEditTool = timeline.some((item) => item.kind === "tool" && toolCategory(item) === "edit" && item.status !== "error");
    if (!hasEditTool) return EMPTY_PAGE_MAP;
    const blocks = groupItems(timeline);
    const next = htmlPagesByReply(blocks, replyTails(blocks));
    if (!next.size) return EMPTY_PAGE_MAP;
    const prev = turnPagesCacheRef.current.sessionKey === sessionKey ? turnPagesCacheRef.current.map : EMPTY_PAGE_MAP;
    let sameAll = prev.size === next.size;
    for (const [id, paths] of next) {
      const prevPaths = prev.get(id);
      if (prevPaths && prevPaths.length === paths.length && prevPaths.every((p, i) => p === paths[i])) {
        next.set(id, prevPaths);
      } else {
        sameAll = false;
      }
    }
    if (sameAll) return prev;
    turnPagesCacheRef.current = { sessionKey, map: next };
    return next;
  }, [preview, timeline, sessionKey]);
  const hasLegacyDetails = useMemo(() => turns.some((turn) => turn.legacyDetails !== undefined), [turns]);
  const completed = useMemo(
    () => (hasLegacyDetails ? completedCliReplies(itemsWithPending, displayActive) : EMPTY_STRING_SET),
    [hasLegacyDetails, itemsWithPending, displayActive],
  );
  const needsTranslatable = translationEnabled === true || translationEnabled === null;
  const translatable = useMemo(
    () => (needsTranslatable ? translatableCliReplies(itemsWithPending, displayRunning) : EMPTY_STRING_SET),
    [needsTranslatable, itemsWithPending, displayRunning],
  );
  useEffect(() => {
    const checked = settledCheckedTurns.current;
    for (let i = 0; i < turns.length; i++) {
      const turn = turns[i]!;
      if (checked.has(turn)) continue;
      if (turn.info.state !== "running" && turn.info.endedAt) {
        settledEndedAt.current.set(turn.id, turn.info.endedAt);
      }
      if (turn.conclusion) {
        const block = turn.blocks.find(b => b.id === turn.conclusion && b.kind === "assistant");
        if (block && block.kind === "assistant" && block.id !== turn.info.provisionalId) {
          const isDone = block.item.replyPhase === "final" || (turn.legacyDetails ? completed.has(block.id) : turn.info.state !== "running");
          if (isDone) settledConclusions.current.add(block.id);
        }
      }
      if (i < turns.length - 1 && turn.info.state !== "running") checked.add(turn);
    }
  }, [turns, completed]);
  const [selected, setSelected] = useState<MessageSelection | null>(null);
  const edit = selected?.edit;
  const orderedTurnIds = useMemo(() => {
    if (compact) return EMPTY_STRINGS;
    const next: string[] = [];
    for (const turn of turns) {
      for (const row of turn.blocks) {
        if (row.kind !== "user") continue;
        if (edit && edit.epoch === transcript.epoch && row.item.id === selected?.id &&
            row.item.ts === edit.ts && row.item.turnId === edit.turnId) continue;
        next.push(row.id);
      }
    }
    for (const entry of tailPending) {
      next.push(`pending:${entry.id}`);
    }
    const prev = prevOrderedTurnIdsRef.current;
    if (prev.sessionKey === sessionKey && prev.ids.length === next.length && prev.ids.every((id, i) => id === next[i])) {
      return prev.ids;
    }
    prevOrderedTurnIdsRef.current = { sessionKey, ids: next };
    return next;
  }, [compact, turns, tailPending, edit, transcript.epoch, selected?.id, sessionKey]);
  useLayoutEffect(() => {
    turnNodesDirtyRef.current = false;
    if (compact || hidden || !paneVisible) {
      orderedTurnNodesRef.current = [];
      lastActiveIndexRef.current = -1;
      return;
    }
    const entries: Array<{ id: string; node: HTMLElement }> = [];
    const nodes = turnNodesRef.current;
    for (const id of orderedTurnIds) {
      const node = nodes.get(id);
      if (node?.isConnected) entries.push({ id, node });
    }
    orderedTurnNodesRef.current = entries;
    const currentId = activeTurnIdRef.current;
    lastActiveIndexRef.current = currentId ? entries.findIndex((entry) => entry.id === currentId) : -1;
  }, [compact, hidden, paneVisible, orderedTurnIds, sessionKey]);
  useEffect(() => {
    if (compact || hidden || !paneVisible || timelineTurns.length < 2) {
      if (scrollRafRef.current !== null) {
        cancelAnimationFrame(scrollRafRef.current);
        scrollRafRef.current = null;
      }
      return;
    }
    scheduleSyncActiveTurn();
  }, [compact, hidden, paneVisible, timelineTurns.length, orderedTurnIds, sessionKey, scheduleSyncActiveTurn]);
  const selectMessage = useCallback((next: MessageSelection | null) => {
    if (next?.edit) scroll.detach();
    setSelected(current => current?.edit && next ? current : next);
  }, [scroll.detach]);
  const [lastSubmitted, setLastSubmitted] = useState<MessageSelection | null>(null);
  const currentPrompt = useMemo(() => cliRegenerationTarget(items, displayActive), [items, displayActive]);
  const alreadySent = lastSubmitted?.edit && lastSubmitted.edit.epoch === transcript.epoch && lastSubmitted.id === currentPrompt?.id &&
    lastSubmitted.edit.ts === currentPrompt.ts && lastSubmitted.edit.turnId === currentPrompt.turnId;
  const target = regenerate && !alreadySent && !echoShown && !settledPending.length && preview === null ? currentPrompt : undefined;
  useEffect(() => { setSelected(null); setLastSubmitted(null); }, [sessionKey]);
  useEffect(() => { setSelected(current => current?.edit ? current : null); }, [transcript.epoch]);
  useEffect(() => {
    if (!selected) return;
    const dismiss = () => {
      const row = listRef.current?.querySelector<HTMLElement>("[data-message-selected]");
      if (row?.querySelector('.na-regenerate[aria-busy="true"]')) return true;
      const bubble = row?.querySelector<HTMLElement>(".cli-bubble");
      setSelected(null);
      bubble?.focus({ preventScroll: true });
      return true;
    };
    const outside = (event: MouseEvent) => {
      if (selected.edit || !(event.target instanceof Element) || event.target.closest(".image-lightbox")) return;
      const inside = event.target.closest(".cli-bubble, .na-sent-actions, .message-media");
      if (!inside || !listRef.current?.querySelector("[data-message-selected]")?.contains(inside)) setSelected(null);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing && !event.defaultPrevented && !document.querySelector('[aria-modal="true"]')) {
        event.preventDefault();
        event.stopPropagation();
        dismiss();
      }
    };
    if (dismissMessage) dismissMessage.current = dismiss;
    document.addEventListener("click", outside, true);
    document.addEventListener("keydown", escape, true);
    return () => {
      if (dismissMessage) dismissMessage.current = null;
      document.removeEventListener("click", outside, true);
      document.removeEventListener("keydown", escape, true);
    };
  }, [selected, dismissMessage]);
  const latestTurn = turns.at(-1);
  const liveTurn = !directEcho && latestTurn?.info.state === "running" && preview === null ? latestTurn : undefined;
  const hasFinal = liveTurn?.blocks.some(block => block.kind === "assistant" && block.item.replyPhase === "final");
  // SessionPane receives this render's transcript in an effect. Check the current
  // frame too, so a final reply and the local indicator never overlap.
  const known = displayWorking?.waitingSince;
  const awaitingCodex = engine === "codex" && known && !hasNewAgentItem(transcript.items, known, engine);
  const tail = transcript.items.at(-1);
  const pendingTurn = awaitingCodex && tail && !known.has(tail.id) ? latestTurn : undefined;
  const showWorking = displayWorking && (displayWorking.handingOver || awaitingCodex || directEcho || (!hasFinal && (
    (engine !== "codex" && known) || liveTurn || !latestTurn || preview !== null
  )));
  const workingCommand = liveTurn?.info.activity ?? (liveTurn?.legacyDetails ? liveWorkingCommand(liveTurn.legacyDetails) : undefined);
  const openExecution = useCallback(
    (turnId: string) => dockRef.current?.open({ key: sessionKey, epoch: transcript.epoch, turnId }),
    [sessionKey, transcript.epoch],
  );
  // A finished turn's plan folds into its reply footer; these are the ones reopened.
  const [openPlans, setOpenPlans] = useState<ReadonlySet<string>>(() => new Set());
  useEffect(() => { setOpenPlans(new Set()); }, [sessionKey]);
  const togglePlan = useCallback((id: string) => setOpenPlans(current => {
    const next = new Set(current);
    if (!next.delete(id)) next.add(id);
    return next;
  }), []);
  const executionMeta = (turn: ConversationTurn, keptClosed = false) => {
    const plan = preview === null && turn.info.state !== "running" && hasTurnPlan(turn.info.plan) ? turn.info.plan : undefined;
    if (!dock || preview !== null) return { hasDetails: false, duration: undefined, plan, onOpen: undefined };
    const { startedAt, hasDetails } = turn.info;
    const endedAt = turn.info.endedAt ?? (keptClosed ? settledEndedAt.current.get(turn.id) : undefined);
    const duration = endedAt && startedAt > 0 ? formatWorkDuration(endedAt - startedAt) : undefined;
    return { hasDetails, duration, plan, onOpen: openExecution };
  };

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
  }, [sessionKey, hidden, closeFind]);

  useEffect(() => () => clearTranscriptHighlights(), []);

  useSessionFindShortcut(!compact && !hidden && paneVisible, (selected) => {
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

  const visibleRows = useMemo<readonly Block[]>(() => (findOpen ? turns.flatMap(turn => turn.blocks) : EMPTY_BLOCKS), [findOpen, turns]);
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
    const pushBlock = (out: SearchableEntry[], block: Block) => {
      switch (block.kind) {
        case "user": {
          if (isInterruptRecord(block.item.text)) return;
          const text = stripLeadingMemoryContext(unwrapPastedContent(block.item.text));
          if (text.trim()) out.push({ id: block.id, text });
          return;
        }
        case "assistant": {
          const text = block.item.text;
          const supplied = translations && Object.hasOwn(translations, text) ? translations[text] : undefined;
          const domText = domTextById.get(block.id);
          const altText = supplied || (domText && domText !== text ? domText : undefined);
          if (text.trim() || altText?.trim()) {
            out.push({ id: block.id, text, ...(altText ? { altText } : {}) });
          }
          return;
        }
        case "activity": return;
        case "notice": {
          if (block.text.trim()) out.push({ id: block.id, text: block.text });
        }
      }
    };
    const entries: SearchableEntry[] = [];
    for (const row of visibleRows) pushBlock(entries, row);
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
    if (!paneVisible) return;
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
      const anchor = applyTranscriptHighlights(scroller, findMatchedIds, activeId, findQuery);
      const last = lastScrolledFindRef.current;
      if (activeId && (last.id !== activeId || last.nav !== findNavNonce || last.query !== findQuery)) {
        lastScrolledFindRef.current = { id: activeId, nav: findNavNonce, query: findQuery };
        scroll.detach();
        const target = anchor ?? activeEl;
        if (target) scrollScrollerTo(scroller, scrollTopForChild(scroller, target, "center"), "smooth");
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [paneVisible, findOpen, findQuery, findMatches, findMatchedIds, activeFindMatch, findNavNonce, scroll.detach]);

  function renderBlock(block: Block, turn: ConversationTurn, showByline: boolean) {
    const localOnly = preview !== null || block.id.startsWith("guide:") || block.id.startsWith("after-guide:") ||
      block.id.startsWith("guide-preview:") || block.id.startsWith("pending:");
    const sameSource = !localOnly && block.kind === "assistant" && !isGuideSnapshot(block.item) &&
      (!guides?.length || items.some(item => item.kind === "assistant" && item.id === block.id && item.text === block.item.text));
    const keptClosed = Boolean(directEcho && settledConclusions.current.has(block.id) && (echoShown || pendingKnown?.has(block.id)));
    const complete = sameSource && (keptClosed || block.item.replyPhase === "final" || (turn.legacyDetails ? completed.has(block.id) : turn.info.state !== "running"));
    const settled = sameSource && (keptClosed || translatable.has(block.id) || (!turn.legacyDetails && turn.info.state === "ended"));

    const hasCore = sameSource && translationEnabled === true && !localOnly;
    const autoCore = hasCore && translationAuto;
    const guide = block.kind === "user" ? guides?.find(row => "guide:" + row.id === block.id) : undefined;
    const status = guide && queueEntries?.find(entry => entry.id === guide.id)?.status;
    const guideStatus = !guide ? undefined : status === "failed" || status === "uncertain" ? "发送失败"
      : guide.accepted || status === "sent" || status === "confirmed" ? "已引导本轮" : undefined;
    // copy and branch: only on a finished reply's conclusion, not on what the agent wrote while working
    const conclusion = complete && block.id === turn.conclusion && (keptClosed || block.id !== turn.info.provisionalId);
    const isFindHit = findOpen && findMatchedIds.has(block.id);
    const isFindActive = findOpen && activeFindMatch?.id === block.id;
    const pagePaths = preview === null && block.id === turn.conclusion ? turn.info.pages ?? turnPages.get(block.id) : undefined;
    const exec = conclusion ? executionMeta(turn, keptClosed) : undefined;
    return (
      <BlockView
        key={block.id}
        block={block}
        engine={engine}
        translations={translations}
        guideStatus={guideStatus}
        coreKey={hasCore ? sessionKey : undefined}
        coreGeneration={hasCore ? translationGeneration : undefined}
        coreAuto={autoCore ? settled : false}
        coreDebounce={autoCore ? (!settled && displayRunning) : false}
        coreVerdict={autoCore ? translationVerdicts[block.id] : undefined}
        local={translationEnabled === null && settled}
        localAuto={translationEnabled === null && translationAuto}
        selected={block.kind === "user" && !selected?.edit && selected?.id === block.id}
        selectMessage={block.kind === "user" && !selected?.edit ? selectMessage : undefined}
        editableEpoch={!localOnly && target?.id === block.id && turn.info.state === "running" ? transcript.epoch : undefined}
        onSelectSession={onSelectSession}
        resolveTeamCardSession={resolveTeamCardSession}
        actions={conclusion}
        onBranch={conclusion ? onBranch : undefined}
        branching={branching}
        byline={showByline}
        executionTurnId={exec ? turn.id : undefined}
        executionHasDetails={exec?.hasDetails}
        executionDuration={exec?.duration}
        onOpenExecution={exec?.onOpen}
        executionPlan={exec?.plan}
        executionPlanOpen={exec?.plan ? openPlans.has(turn.id) : false}
        onTogglePlan={exec?.plan ? togglePlan : undefined}
        onTurnNode={!compact && block.kind === "user" ? registerTurnNode : undefined}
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
  // Keep the keyed editor mounted even if a stream reset removes the original
  // message. A recycled id must neither receive the draft nor become editable.
  const matchesEdit = (item: CliItem) => edit && edit.epoch === transcript.epoch && item.id === selected?.id &&
    item.ts === edit.ts && item.turnId === edit.turnId;
  const editRow = selected && edit && <div key={`revision:${selected.id}`} className="cli-msg is-user" data-message-selected="1">
    <RegenerationEditor id={selected.id} text={edit.text} current={!!currentPrompt && !!matchesEdit(currentPrompt)} close={() => setSelected(null)}
      regenerate={regenerate && target && matchesEdit(target) ? async (...args) => {
        await regenerate(...args);
        setLastSubmitted(selected);
      } : undefined}/>
  </div>;
  const renderedRows: ReactNode[] = [];
  let placedEditor = false;
  let seenAssistant = false;
  let pendingStart: number | undefined;
  const turnStartTs = (turn: ConversationTurn): number => {
    for (const row of turn.blocks) {
      if ((row.kind === "user" || row.kind === "assistant") && row.item.ts > 0) return row.item.ts;
    }
    return turn.info.startedAt ?? 0;
  };
  let firstBlockTs = 0;
  for (const turn of turns) {
    const ts = turnStartTs(turn);
    if (ts > 0) { firstBlockTs = ts; break; }
  }
  const dispatchCursor = createTeamDispatchCursor(dispatchWorkers, firstBlockTs, more);
  const flushDispatches = (untilTs?: number, inclusive = false): number => {
    const batch = dispatchCursor.take(untilTs, inclusive);
    for (const worker of batch) {
      const current = worker.runId === activeRunId;
      renderedRows.push(
        <div key={JSON.stringify([worker.runId, worker.id])} className="na-dispatch-row" data-testid="cli-team-dispatch">
          <TeamMessageCard card={teamDispatchCard(worker, engine)} dispatch={{ current, status: worker.status }} onSelectSession={onSelectSession} resolveSession={resolveTeamCardSession} />
        </div>,
      );
    }
    return batch.length;
  };
  for (const turn of turns) {
    const startTs = turnStartTs(turn);
    if (startTs > 0) flushDispatches(startTs, false);
    seenAssistant = false;
    pendingStart = undefined;
    for (const row of turn.blocks) {
      const queued = outbox.bubbles.get(row.id);
      const blockTs = row.kind === "user" || row.kind === "assistant" ? row.item.ts : undefined;
      const cutoff = teamDispatchCutoffForBlock(
        { id: row.id, kind: row.kind, ts: blockTs },
        { conclusion: turn.conclusion, state: turn.info.state, endedAt: turn.info.endedAt },
      );
      if (cutoff && !(queued?.status === "pending" && pendingStart !== undefined)) {
        if (flushDispatches(cutoff.ts, cutoff.inclusive) > 0) seenAssistant = false;
      }
      if (queued?.status === "pending") pendingStart ??= renderedRows.length;
      else pendingStart = undefined;
      if (queued) {
        renderedRows.push(
          <QueuedMessage
            key={row.id}
            entry={queued}
            engine={engine ?? ""}
            turnId={!compact ? row.id : undefined}
            onTurnNode={!compact ? registerTurnNode : undefined}
            flash={flashTurnId === row.id}
            {...queueActions}
          />,
        );
        continue;
      }
      if (row.kind === "user") seenAssistant = false;
      if (editRow && row.kind === "user" && matchesEdit(row.item)) {
        renderedRows.push(editRow);
        placedEditor = true;
        continue;
      }
      renderedRows.push(renderBlock(row, turn, row.kind === "assistant" && !seenAssistant));
      if (row.kind === "assistant") seenAssistant = true;
    }
    // Tool-only or interrupted turns have no reply footer to host their files or detail link.
    if (!turn.conclusion && preview === null) {
      const pages = turn.info.pages;
      const keptTurnClosed = Boolean(directEcho && settledEndedAt.current.has(turn.id) && (echoShown || turn.blocks.some(b => pendingKnown?.has(b.id))));
      const meta = turn !== pendingTurn && turn.info.hasDetails && (turn.info.state !== "running" || keptTurnClosed) ? executionMeta(turn, keptTurnClosed) : null;
      const hasLink = Boolean(meta && (meta.onOpen ? (meta.hasDetails || meta.duration || meta.plan) : meta.plan));
      if (hasLink || pages?.length) {
        const footerCutoff = turn.info.endedAt ?? (keptTurnClosed ? settledEndedAt.current.get(turn.id) : undefined);
        if (footerCutoff && footerCutoff > 0 && flushDispatches(footerCutoff, true) > 0) seenAssistant = false;
        renderedRows.push(<div key={`delivery:${turn.id}`} className="cli-msg is-assistant">
          {pages?.length ? <PageCards sessionKey={sessionKey} paths={pages}/> : null}
          {hasLink && meta && <div className="na-reply-actions"><TurnExecution turnId={turn.id} hasDetails={meta.hasDetails} duration={meta.duration} onOpen={meta.onOpen} plan={meta.plan} planOpen={openPlans.has(turn.id)} onTogglePlan={togglePlan}/></div>}
        </div>);
      }
    }
    if (openPlans.has(turn.id) && turn.info.state !== "running" && hasTurnPlan(turn.info.plan)) {
      if (turn.info.endedAt && turn.info.endedAt > 0 && flushDispatches(turn.info.endedAt, true) > 0) seenAssistant = false;
      renderedRows.push(<SettledTurnPlan key={`plan:${turn.id}`} plan={turn.info.plan} title={turnPlanTitle(turn, "本轮任务")} info={turn.info}
        mark={<HarnessMark agentId={engine ?? "claude"} size="sm"/>}/>);
    }
  }
  if (flushDispatches(undefined, true) > 0) seenAssistant = false;
  if (editRow && !placedEditor) renderedRows.push(editRow);
  // Only the trailing queue belongs below the current stream. An explicit guide
  // or a later reply ends that suffix. Keep one keyed indicator across handoffs.
  const streamEnd = liveTurn && !directEcho ? pendingStart ?? renderedRows.length : undefined;
  if (echoShown && echo) renderedRows.push(<EchoMessage key="local:echo" text={echo.text} pasteRanges={echo.pasteRanges} images={echo.images} messageKey="echo"/>);
  for (const entry of tailPending) {
    const pendingId = `pending:${entry.id}`;
    renderedRows.push(
      <EchoMessage
        key={pendingId}
        text={entry.text}
        pasteRanges={entry.pasteRanges}
        images={entry.images}
        messageKey={pendingId}
        turnId={!compact ? pendingId : undefined}
        onTurnNode={!compact ? registerTurnNode : undefined}
        flash={flashTurnId === pendingId}
      />,
    );
  }
  // A running turn with a task list shows it as the plan card, which carries the harness's own
  // working mark and the current activity, so the working row steps aside.
  const livePlan = liveTurn && hasTurnPlan(liveTurn.info.plan) ? liveTurn.info.plan : undefined;
  const livePreview = guidePreview(liveTurn, guides);
  if (showWorking && !(livePlan?.steps.length && !livePreview)) {
    renderedRows.splice(streamEnd ?? renderedRows.length, 0, <WorkingRow key="local:working" engine={engine} label={displayWorking.label} command={workingCommand}
      preview={livePreview}
      onOpen={dock && liveTurn && (liveTurn.info.hasDetails || !liveTurn.legacyDetails) ? () => openExecution(liveTurn.id) : undefined}
      byline={directEcho || !seenAssistant}/>);
  }
  if (liveTurn && livePlan) {
    renderedRows.splice(streamEnd ?? renderedRows.length, 0, <LiveTurnPlan key="local:plan" plan={livePlan} title={turnPlanTitle(liveTurn, "本轮任务")}
      startedAt={liveTurn.info.startedAt} activity={workingCommand} onStop={onStop}
      mark={<HarnessWorking engine={engine} label={displayWorking?.label ?? "运行中"}/>}/>);
  }
  const [imageGallery, setImageGallery] = useState<{ items: LightboxImageItem[]; index: number } | null>(null);
  useEffect(() => { setImageGallery(null); }, [sessionKey]);
  const galleryRef = useRef({ turns, bubbles: outbox.bubbles, translations, echo: echoShown ? echo : undefined, tailPending });
  galleryRef.current = { turns, bubbles: outbox.bubbles, translations, echo: echoShown ? echo : undefined, tailPending };
  const galleryController = useMemo<ImageGalleryController>(() => ({
    openImage({ messageKey, image, source }) {
      const { turns: currentTurns, bubbles, translations: trans, echo: activeEcho, tailPending: pendingList } = galleryRef.current;
      const galleryItems: LightboxImageItem[] = [];
      let matchIndex = -1;
      const pushImages = (key: string, list: readonly import("../message-media").MessageImage[]) => {
        for (const item of list) {
          if (item.kind === "video") continue;
          const isClicked = (messageKey ? key === messageKey : true) && item.id === image.id;
          if (isClicked && matchIndex < 0) matchIndex = galleryItems.length;
          galleryItems.push(toLightboxImageItem(item, {
            key: `${key}:${item.id}`,
            src: isClicked ? source : undefined,
          }));
        }
      };
      for (const turn of currentTurns) {
        for (const row of turn.blocks) {
          const queued = bubbles.get(row.id);
          if (queued) {
            pushImages(`queue:${queued.id}`, parseMessageMedia(unwrapPastedContent(splitCliPastes(queued.text, queued.pasteRanges).text), true).images);
            continue;
          }
          if (row.kind === "user") {
            if (isInterruptRecord(row.item.text) || parseTeamCard(row.item.text)) continue;
            const fullUserText = [row.item.text, ...(row.item.images ?? []).filter(path => path.startsWith("/api/cli-agents/images/") && !row.item.text.includes(path))].filter(Boolean).join("\n");
            pushImages(row.id, parseMessageMedia(stripLeadingMemoryContext(unwrapPastedContent(splitCliPastes(fullUserText, row.item.pasteRanges).text)), true).images);
          } else if (row.kind === "assistant") {
            if (parseTeamCard(row.item.text)) continue;
            const shown = (trans && Object.hasOwn(trans, row.item.text) ? trans[row.item.text] : undefined) || row.item.text;
            pushImages(row.id, parseMessageMedia(shown, true).images);
          }
        }
      }
      const pushEcho = (key: string, entry: MessageEcho) => {
        const local = (entry.images ?? []).map((file, idx) => ({
          id: `local-${idx}`, localFile: file, previewUrl: "", url: "", name: file.name || "图片", alt: "图片",
        }));
        const parsed = parseMessageMedia(unwrapPastedContent(splitCliPastes(entry.text, entry.pasteRanges).text), true).images;
        pushImages(key, local.length ? [...local, ...parsed] : parsed);
      };
      if (activeEcho) pushEcho("echo", activeEcho);
      for (const entry of pendingList) pushEcho(`pending:${entry.id}`, entry);

      if (!galleryItems.length) {
        galleryItems.push(toLightboxImageItem(image, { key: `${messageKey ?? ""}:${image.id}`, src: source }));
        matchIndex = 0;
      } else if (matchIndex < 0) {
        matchIndex = Math.max(0, galleryItems.findIndex((item) => item.key?.endsWith(`:${image.id}`)));
      }
      setImageGallery({ items: galleryItems, index: matchIndex });
    },
  }), []);

  return (
    <SessionFileContext.Provider value={openFile}>
      <ImageGalleryContext.Provider value={galleryController}>
      {dock?.host && selectedDetail && createPortal(selectedTurn ? (
        <ExecutionDetails key={JSON.stringify([sessionKey, transcript.epoch, selectedTurn.id, transcript.view])}
          stream={stream} target={selectedDetail} turn={selectedTurn} back={dock.back}/>
      ) : <div className="cli-empty">{loading ? "正在读取…" : "本轮记录已变化"}</div>, dock.host)}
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
          {more && olderError ? <div className="cli-notice" data-level="error" role="alert"><FailureNotice text={olderError}/></div> : null}
          {renderedRows}
          {queueNotice}
          {loading && !showWorking && !items.length && !echo ? <div className="cli-empty" role="status">正在读取…</div> : null}
          {!loading && !showWorking && !error && !items.length && !echo && !settledPending.length && !outbox.bubbles.size && !dispatchCursor.total ? <div className="cli-empty">暂无记录</div> : null}
          {error ? <div className="cli-notice" data-level="error" role="alert"><FailureNotice text={error}/><button type="button" className="text-button" onClick={() => void loadFirst()}>重试</button></div> : null}
        </div>
      </div>
      {showScrollPill ? (
        <button
          type="button"
          className={`na-scroll-pill${compact ? " is-compact" : ""}`}
          aria-label="回到底部"
          onClick={() => scroll.pinToBottom("smooth")}
        >
          <ArrowDown size={15} strokeWidth={2.2} aria-hidden="true"/>
          <span>回到底部</span>
        </button>
      ) : null}
      {!compact ? <MessageTimeline sessionKey={sessionKey} turns={timelineTurns} activeTurnId={activeTurnId} onJump={jumpToTurn} /> : null}
      {imageGallery ? <ImageLightbox items={imageGallery.items} initialIndex={imageGallery.index} onClose={() => setImageGallery(null)}/> : null}
      </ImageGalleryContext.Provider>
    </SessionFileContext.Provider>
  );
});
