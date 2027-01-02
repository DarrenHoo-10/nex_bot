import { usePhoneWidth } from "./use-phone-width";
import { deviceDisplayName } from "./device-directory";
import { userErrorText } from "../../lib/http-errors";
import { Fragment, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type DragEvent as ReactDragEvent, type MutableRefObject, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { AlignJustify, Archive, ArchiveRestore, CheckCheck, Copy, GitFork, GripVertical, LoaderCircle, MessagesSquare, Pencil, Pin, Trash2, ChevronDown, ChevronRight, Ellipsis, Eye, EyeOff, Monitor, Plus, Search, X, ChartGantt, } from "lucide-react";
import { FeltTaskMark } from "../components/FeltTaskMark";
import { computeSessionSortUpdates, parseCliKey, type CliSessionKey, type CliSessionView } from "../../../shared/cli-agents";
import { AGENT_LABEL, RECENT_MS, askedSession, forkParentKey, foldHistory, hiddenProjectsOf, isChildSession, listTitle, matchesTerms, moveProject, orderProjects, orderRecentChildren, orderSessions, indexSessionTree, projectGroups, projectOf, readHiddenProjects, rememberProjects, sessionStatusLabel, sessionTone, setHiddenProjects, recentSessionOutline, writeHiddenProjects, type DeviceGroup, type HiddenProjects } from "./session-model";
import { buildHoverCardModel, buildProjectOverviewLayout, fallbackRepoProjectName, OTHER_GROUP_KEY, resolveLayoutDBrief, resolveMainRowPlace, resolveMainRowProgress, resolveMainRowTitle, resolveVisibleOverview, safeSidebarSummary, shortenTitleUrls, usesLegacyRepoProjectFallback, type LayoutDBrief, type MainRowPlace, type MainRowProgress, type MainRowTeamCounts } from "./session-overview";
import { SessionHoverCard } from "./SessionHoverCard";
import { activeWorkingWorkers, isRunLive, isWorkerLive, isWorkerVisible, isWorkerWorking, teamSessionTitle, TEAM_WORKER_STATUS_LABEL, visibleTeamWorkers, type TeamIndex, type TeamWorkerBinding } from "./team";
import { TeamHistory } from "./TeamHistory";
import { reorderSessions, searchSessions } from "./api";
import { COPY_FEEDBACK_MS, copyText, type CopyResult } from "../../lib/copy-text";
import {HarnessMark} from "./tokendance/HarnessMark";
import { engineAccounts, resolveAccount } from "./AccountWeeklyQuota";
import { useReview } from "./WorkbenchReview";
import type { BackStep } from "../android-back";
import { isUnreadResult, type AttentionSnapshot, type CliAttentionPhase } from "./attention";
import { AttentionStatus, DispatchMenuItems, ResultDot, focusMenuItem, type DispatchActions } from "./SessionDispatch";
import { SESSION_LIST_LAYOUT_EVENT } from "./SessionPeek";
import { isLaunchKey } from "./launch-key";
import { formatRelativeTime } from "./board";
import { WorkerHistoryDialog } from "./WorkerHistoryDialog";
import { workerHistoryText } from "./worker-history-i18n";

/** One logical-session row as the list sees it, from the review fixture or from Core. */
export interface WorkbenchMeta {
  title: string;
  parent?: CliSessionKey | null;
  /** Kept when a workbench parent has not published its native session yet. */
  parentId?: string | null;
  kind?: "fork" | "side" | "worker";
  archived?: boolean;
  /** Core never lists a deleted row; only the review fixture carries this */
  deleted?: boolean;
  /** logical id and version, for the Core mutation routes */
  id?: string;
  version?: number;
  activeAccountId?: string;
  hasPendingHandoff?: boolean;
}

/** What the list runs when no review fixture serves it: the real Core contracts. */
export interface WorkbenchActions {
  fork(parent: CliSessionView, title: string): Promise<{ key?: CliSessionKey }>;
  /** `row` is absent for a session the workbench has not touched yet */
  rename(session: CliSessionView, row: WorkbenchMeta | undefined, title: string): Promise<void>;
  archive(session: CliSessionView, row: WorkbenchMeta | undefined, archived: boolean): Promise<void>;
  remove(session: CliSessionView, row: WorkbenchMeta | undefined): Promise<void>;
}

export interface SessionListProps extends Pick<DispatchActions, "onCancelDispatch"> {
  groups: readonly DeviceGroup[];
  onReadAll?(): void;
  /** Phone: the search button lives in the shared bottom bar. */
  searchRef?: MutableRefObject<(() => void) | null>;
  /** Session state and open dispatches, without changing the user’s tree order. */
  attention?: AttentionSnapshot;
  onVisibleOrder?(keys: CliSessionKey[]): void;
  /** Directory feedback belongs below the navigation and search controls. */
  emptyMessage?: string;
  selectedKey: CliSessionKey | null;
  /** pending requests per session */
  pending?: ReadonlyMap<string, number>;
  /** concise one-line waiting summary per session (for mobile amber subtitle) */
  waitingLines?: ReadonlyMap<CliSessionKey, string>;
  timeline?: { open(): void; waiting: number; selected: boolean };
  /** the 「任务」 overview: open dispatches plus live collaborations */
  tasks?: { open(): void; count: number; selected: boolean };
  /** logical-session rows from Core; absent in the isolated preview */
  workbench?: ReadonlyMap<CliSessionKey, WorkbenchMeta>;
  /** collaboration runs index (leads and workers) */
  teams?: TeamIndex;
  onWorkbenchAction?: WorkbenchActions;
  onSelect(key: CliSessionKey): void;
  /** Opens the read-only session peek anchored to the triggering element. */
  onPeek?(key: CliSessionKey, anchor: HTMLElement | null): void;
  /** Pins a session as a tab in the right workspace (desktop >=1024px only). */
  onPin?(key: CliSessionKey): void;
  /** Enables Space key peek on focused rows (desktop viewports). */
  canSpacePeek?: boolean;
  /** `cwd` is the project the new session starts in, when it came from a project's + */
  onNew(deviceId: string, cwd?: string): void;
  /** hide every session of one project (project-level hide); failure reverts in the caller */
  onHideProjectSessions?(device: string, sessions: readonly CliSessionView[], hidden: boolean): Promise<void>;
  /** the list's own 新建会话 button: a new session on the computer and folder in view */
  onCreate?(): void;
  reloadSessions(): Promise<void>;
  /** Android's back gesture: the open search closes first, then the archive returns to the list */
  back?: BackStep;
  /** False when the list stays mounted behind the mobile detail pane or collapsed sidebar; closes portalled menus and defers updates. */
  active?: boolean;
  /** Keep background fork-completion tracking synchronized while the list stays hidden. */
  syncWhileHidden?: boolean;
  onForkPendingChange?(pending: boolean): void;
}


const HARNESS_SAMPLES = {
  "claude-code":"Claude Code",codex:"Codex",agy:"Antigravity CLI",cursor:"Cursor","grok-build":"Grok Build",
  "deepseek-harness":"DeepSeek Harness",opencode:"OpenCode",pi:"Pi",workbuddy:"WorkBuddy",
  "doubao-work":"Doubao Work",droid:"Droid",qoder:"Qoder",zcode:"Zcode"
};
/** Which copy of a row is being renamed (every session is listed once, in its project). */
type RowSlot = "tree";
type Selection = {row:CliSessionView;x:number;y:number;slot:RowSlot};
const actionIcons={rename:Pencil,fork:GitFork,archive:Archive,delete:Trash2};
interface PendingFork {
  parent: CliSessionView;
  title: string;
  known: Set<CliSessionKey>;
  key?: CliSessionKey;
}
type Action = "rename"|"fork"|"archive"|"delete";
type AttentionFilter = "error" | "needs_you" | "decide" | "done" | "dispatched";
const ATTENTION_FILTERS: readonly { id: AttentionFilter; label: string; matches: (phase: CliAttentionPhase | undefined) => boolean }[] = [
  { id: "error", label: "出错", matches: (p) => p === "error" },
  { id: "needs_you", label: "等你处理", matches: (p) => p === "needs_you" },
  { id: "decide", label: "待你决定", matches: (p) => p === "decide" },
  { id: "done", label: "新结果", matches: isUnreadResult },
  { id: "dispatched", label: "派活中", matches: (p) => p === "dispatched" },
];

const ORDER_KEY="nexagent.projectOrder", TIME_KEY="nexagent.timeSort", MOBILE_TIME_KEY="nexagent.mobileTimeSort", EXPANDED_GROUPS_KEY="nexagent.sidebarExpandedGroups";
type OrderMap = Record<string, string[]>;
function readOrderMap(key:string):OrderMap{
  try{const value=JSON.parse(localStorage.getItem(key)||"{}");return value&&typeof value==="object"&&!Array.isArray(value)?Object.fromEntries(Object.entries(value as OrderMap).map(([entryKey,list])=>[entryKey,Array.isArray(list)?list.filter((item):item is string=>typeof item==="string"):[]])):{} }catch{return {}}
}
function writeOrderMap(key:string,order:OrderMap){try{localStorage.setItem(key,JSON.stringify(order))}catch{/* the order lasts for the page */}}
function readExpandedGroups():Set<string>{
  try{const value=JSON.parse(localStorage.getItem(EXPANDED_GROUPS_KEY)||"[]");return Array.isArray(value)?new Set(value.filter((item):item is string=>typeof item==="string")):new Set()}catch{return new Set()}
}
function writeExpandedGroups(groups:ReadonlySet<string>){try{localStorage.setItem(EXPANDED_GROUPS_KEY,JSON.stringify([...groups]))}catch{/* lasts for the page */}}
function readTimeSort(key:string, fallback:boolean){try{const v=localStorage.getItem(key);return v===null?fallback:v==="1"}catch{return fallback}}
const sameList=(a:readonly string[],b:readonly string[])=>a.length===b.length&&a.every((entry,i)=>entry===b[i]);
const EMPTY_SESSIONS: CliSessionView[] = [];
const RECENT_ROOT_PAGE_SIZE = 60;
const treeIndent = (depth: number, narrow: boolean) => narrow
  ? 35 + (depth > 1 ? 35 : 0) + Math.min(Math.max(depth - 2, 0), 2) * 11
  : 31 + (depth > 1 ? 23 : 0) + Math.min(Math.max(depth - 2, 0), 2) * 10;

type OutlineEntry = { session: CliSessionView; depth: number; childCount: number; guides: number[] };

function partitionOutlineRoots(items: readonly OutlineEntry[]): Array<{ start: number; end: number; keys: Set<CliSessionKey> }> {
  const branches: Array<{ start: number; end: number; keys: Set<CliSessionKey> }> = [];
  for (let i = 0; i < items.length;) {
    let end = i + 1;
    const keys = new Set<CliSessionKey>([items[i]!.session.key]);
    while (end < items.length && items[end]!.depth > 0) {
      keys.add(items[end]!.session.key);
      end++;
    }
    branches.push({ start: i, end, keys });
    i = end;
  }
  return branches;
}

function sliceOutlineByRoots(
  items: readonly OutlineEntry[],
  rootLimit: number,
  protectedKeys: readonly CliSessionKey[],
): { visible: readonly OutlineEntry[]; effectiveLimit: number; totalRoots: number; remainingRoots: number } {
  const branches = partitionOutlineRoots(items);
  let effectiveLimit = rootLimit;
  if (protectedKeys.length && branches.length > effectiveLimit) {
    for (const target of protectedKeys) {
      for (let idx = effectiveLimit; idx < branches.length; idx++) {
        if (branches[idx]!.keys.has(target)) {
          effectiveLimit = idx + 1;
          break;
        }
      }
    }
  }
  if (branches.length <= effectiveLimit) {
    return { visible: items, effectiveLimit, totalRoots: branches.length, remainingRoots: 0 };
  }
  const cutoff = branches[effectiveLimit - 1]!.end;
  return {
    visible: items.slice(0, cutoff),
    effectiveLimit,
    totalRoots: branches.length,
    remainingRoots: branches.length - effectiveLimit,
  };
}

function findScrollContainer(el: HTMLElement | null): HTMLElement | null {
  let node = el?.parentElement ?? null;
  while (node) {
    const style = getComputedStyle(node);
    if (/(auto|scroll)/.test(style.overflowY)) return node;
    node = node.parentElement;
  }
  return null;
}

interface SessionRowHandlers {
  onSelect(key: CliSessionKey): void;
  onToggle(key: CliSessionKey): void;
  onEdit(key: CliSessionKey): void;
  onEditChange(key: CliSessionKey, title: string): void;
  onEditSave(key: CliSessionKey): void;
  onEditCancel(): void;
  onPeek(key: CliSessionKey, anchor: HTMLElement): void;
  onHoverStart(key: CliSessionKey, anchor: HTMLElement): void;
  onHoverEnd(key: CliSessionKey): void;
  onContextMenu(key: CliSessionKey, x: number, y: number, rowEl: HTMLElement): void;
  onMoreClick(key: CliSessionKey, anchor: HTMLButtonElement): void;
  onDragStart(key: CliSessionKey, device: string, project: string, parent: CliSessionKey | null, event: ReactDragEvent<HTMLDivElement>): void;
  onDragEnd(): void;
}

interface SessionRowProps {
  sessionKey: CliSessionKey;
  engine: CliSessionView["engine"];
  title: string;
  tone: "offline" | "running" | "waiting" | "idle" | "stopped" | "failed" | "reported";
  status: string;
  waiting: boolean;
  asked: number;
  place?: MainRowPlace;
  layoutDVariant?: "now" | "default" | "compact";
  layoutDMuted?: boolean;
  layoutDBrief?: LayoutDBrief;
  layoutDProjectName?: string;
  layoutDDeviceTag?: string;
  mainProgress?: MainRowProgress;
  remoteDeviceName?: string;
  accountName?: string;
  isWorker: boolean;
  hasBinding: boolean;
  workerRole: string;
  childStatus: string;
  mobileWaitingLine?: string;
  detail?: string;
  hasChildWaiting: boolean;
  snippet?: string;
  timeText: string;
  attentionPhase?: CliAttentionPhase;
  attentionCounted: boolean;
  dispatchReworkCount?: number;
  selected: boolean;
  historyStyle: boolean;
  depth: number;
  childCount: number;
  historyCount: number;
  isOpen: boolean;
  filterActive: boolean;
  guidesKey: string;
  narrow: boolean;
  editingTitle: string | null;
  menuOpen: boolean;
  draggable: boolean;
  dragging: boolean;
  dragDevice: string;
  dragProject: string;
  dragParent: CliSessionKey | null;
  canSpacePeek: boolean;
  handlers: SessionRowHandlers;
}

const SessionRow = memo(function SessionRow({
  sessionKey, engine, title, tone, status, waiting, asked, place, layoutDVariant, layoutDMuted, layoutDBrief, layoutDProjectName, layoutDDeviceTag, mainProgress, remoteDeviceName, accountName,
  isWorker, hasBinding, workerRole, childStatus, mobileWaitingLine, detail, hasChildWaiting,
  snippet, timeText, attentionPhase, attentionCounted, dispatchReworkCount,
  selected, historyStyle, depth, childCount, historyCount, isOpen, filterActive,
  guidesKey, narrow, editingTitle, menuOpen, draggable, dragging,
  dragDevice, dragProject, dragParent, canSpacePeek, handlers,
}: SessionRowProps) {
  const child = isWorker;
  // Count live branches when present. History-only leads use the same compact control.
  const hasChildren = childCount > 0 || historyCount > 0;
  const branchSummary = [
    childCount && `${childCount} 个子会话`,
    historyCount && `${historyCount} 次协作记录`,
  ].filter(Boolean).join("和");
  const guides = guidesKey ? guidesKey.split(",").map(Number) : undefined;
  const displayTitle = shortenTitleUrls(title);
  const titleNode = <span className="cli-row-title">{displayTitle}</span>;
  const isLayoutDMain = !child && depth === 0 && Boolean(layoutDVariant);
  const rowClass = "cli-row " + (selected ? "is-selected" : "") + (hasBinding ? " is-worker" : "") + (historyStyle ? " is-team-history" : "") + (isLayoutDMain && layoutDMuted ? " is-d-muted" : "");
  const showMobileWaitingLine = child && narrow && Boolean(mobileWaitingLine);
  const isMobileErrorLine = showMobileWaitingLine && (
    attentionPhase === "error"
    || (tone === "failed" && !waiting)
    || Boolean(mobileWaitingLine?.startsWith("出错了："))
  );
  const mainErrorEmphasis = !child && (mainProgress?.emphasis === "error" || (isLayoutDMain && layoutDBrief?.kind === "error"));
  const mainWaitingEmphasis = !child && mainProgress?.emphasis === "waiting";
  const engineTone = isMobileErrorLine || mainErrorEmphasis
    ? "failed"
    : (narrow && (showMobileWaitingLine || mainWaitingEmphasis) && tone !== "waiting")
      ? "waiting"
      : tone;
  const engineMark = <span className={"na-engine " + engine} data-tone={engineTone} title={AGENT_LABEL[engine] + (status ? " · " + status : "")}>
    <HarnessMark agentId={engine} size={!depth && !isLayoutDMain ? "md" : "sm"}/>
  </span>;
  const rowLabel = layoutDProjectName
    ? `${title} · ${layoutDProjectName}`
    : place?.full ? `${title} · ${place.full}` : remoteDeviceName ? `${title} · ${remoteDeviceName}` : title;
  const isChildRow = child || depth > 0;
  const effectiveAttentionPhase = isChildRow && isUnreadResult(attentionPhase) ? "idle" : attentionPhase;
  const attentionView = child && !showMobileWaitingLine && effectiveAttentionPhase && effectiveAttentionPhase !== "idle" && effectiveAttentionPhase !== "working" && (!waiting || attentionCounted)
    ? {
      key: sessionKey,
      phase: effectiveAttentionPhase,
      since: 0,
      counted: attentionCounted,
      ...(dispatchReworkCount !== undefined ? { dispatch: { id: "", botId: "", title: "", reworkCount: dispatchReworkCount } } : {}),
    }
    : undefined;
  const attentionTag = !child || showMobileWaitingLine
    ? null
    : attentionView
      ? <AttentionStatus view={attentionView} asked={asked}/>
      : waiting ? <span className="cli-chip cli-waiting-tag" data-tone="waiting">{asked > 1 ? `等你处理 ${asked}` : "等你处理"}</span>
      : hasBinding && tone === "failed" ? <span className="cli-chip cli-waiting-tag" data-tone="failed">失败</span>
      : null;
  const attentionIsDoneDot = Boolean(attentionView) && effectiveAttentionPhase === "done";
  const accountBadge = accountName ? <span className="na-worker-role na-row-account" title={accountName}>{accountName}</span> : null;
  const progress = !child ? mainProgress : undefined;
  const placeOnBottom = !child && depth === 0 && place?.full ? place : undefined;
  const hasBottomLine = !isLayoutDMain && !child && Boolean(progress?.showDoneDot || progress?.statusLabel || progress?.text || placeOnBottom || hasChildren);
  const statusClass = progress?.isAttentionTag ? "cli-chip cli-waiting-tag" : "na-sr cli-chip";
  const mainSubClass = `na-row-sub${narrow && mainErrorEmphasis ? " is-error-line" : narrow && mainWaitingEmphasis ? " is-waiting-line" : ""}`;
  const hoverEnabled = !child && depth === 0 && !narrow && editingTitle === null && !isLaunchKey(sessionKey);
  const childCountButton = hasChildren ? (
    <button type="button" className="na-child-count" disabled={filterActive}
      aria-label={(isOpen ? "收起" : "展开") + title + "的 " + branchSummary + (hasChildWaiting ? "，有待处理" : "")}
      aria-expanded={isOpen} onClick={() => handlers.onToggle(sessionKey)}>
      <span>{narrow ? <GitFork size={12} className="na-child-fork" aria-hidden="true" /> : null}{childCount || historyCount}</span>
    </button>
  ) : null;
  const renderPlace = (p: MainRowPlace) => (
    <span className="na-row-place" title={hoverEnabled ? undefined : p.full}>
      {p.project ? <span className="na-row-place-project">{p.project}</span> : null}
      {p.device ? <span className={p.project ? "na-row-place-device" : "na-row-place-project"}>{p.device}</span> : null}
      {p.offlineTag ? <span className={p.project || p.device ? "na-row-place-device" : "na-row-place-project"}>{p.offlineTag}</span> : null}
    </span>
  );
  const mainBtnProps = {
    type: "button" as const,
    className: `cli-row-main${isLayoutDMain ? " na-d-main" : ""}`,
    title: hoverEnabled ? undefined : title,
    "aria-label": rowLabel,
    onDoubleClick: () => handlers.onEdit(sessionKey),
    onFocus: hoverEnabled ? (e: React.FocusEvent<HTMLButtonElement>) => {
      if (e.currentTarget.matches?.(":focus-visible")) {
        const rowEl = e.currentTarget.closest<HTMLElement>(".cli-row") ?? e.currentTarget;
        handlers.onHoverStart(sessionKey, rowEl);
      }
    } : undefined,
    onBlur: hoverEnabled ? () => handlers.onHoverEnd(sessionKey) : undefined,
    onKeyDown: (e: React.KeyboardEvent<HTMLButtonElement>) => {
      if (e.key === "Escape") { handlers.onHoverEnd(sessionKey); return; }
      if (e.key === "F2") { e.preventDefault(); handlers.onHoverEnd(sessionKey); handlers.onEdit(sessionKey); return; }
      if (e.key === " " && canSpacePeek && !isLaunchKey(sessionKey) && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey && !e.repeat) {
        e.preventDefault();
        handlers.onHoverEnd(sessionKey);
        handlers.onPeek(sessionKey, e.currentTarget);
      }
    },
    onKeyUp: (e: React.KeyboardEvent<HTMLButtonElement>) => {
      if (e.key === " " && canSpacePeek && !isLaunchKey(sessionKey)) {
        e.preventDefault();
      }
    },
    "aria-current": (selected ? "true" : undefined) as "true" | undefined,
    onClick: () => { handlers.onHoverEnd(sessionKey); handlers.onSelect(sessionKey); },
  };
  const placeFooter = [layoutDProjectName, layoutDDeviceTag].filter(Boolean).join(" · ");
  const hasNowProgress = Boolean(progress?.statusLabel || progress?.text);
  const hasTailMeta = Boolean(hasChildren || timeText);
  const renderFlowMeta = (inlineDevice?: string) => (
    (inlineDevice || hasTailMeta) ? (
      <span className="na-d-tail-right na-d-flow-meta">
        {inlineDevice ? <span className="na-d-device-inline">{inlineDevice}</span> : null}
        {childCountButton}
        {timeText ? <time className="na-row-time">{timeText}</time> : null}
      </span>
    ) : null
  );
  const renderLayoutDProgress = () => (
    <span className="na-row-bottom na-d-progress">
      {progress?.statusLabel ? (
        <span
          className={statusClass}
          data-tone={progress.tone}
          data-sep={progress.text ? progress.separator : undefined}
        >
          {progress.statusLabel}
        </span>
      ) : null}
      {progress?.text ? <span className={mainSubClass}>{progress.text}</span> : null}
    </span>
  );
  const renderLayoutDBrief = () => layoutDBrief ? (
    <span className="na-d-brief" data-kind={layoutDBrief.kind}>
      {layoutDBrief.kind === "open" ? <span className="na-d-open-dot" aria-hidden /> : null}
      {layoutDBrief.items ? layoutDBrief.items.map((item, idx) => (
        <Fragment key={idx}>
          {idx > 0 ? " · " : null}
          {item.waiting ? <span className="na-d-brief-waiting">{item.text}</span> : item.text}
        </Fragment>
      )) : layoutDBrief.text}
    </span>
  ) : null;
  const hitBtnProps = { ...mainBtnProps, className: "cli-row-main na-d-main na-d-hit-btn" };
  return <>
    <div className={rowClass} data-session-key={sessionKey} data-level={depth}
      data-parent={hasChildren ? "1" : undefined} data-end={!guides?.length && (!hasChildren || !isOpen) ? "1" : undefined}
      data-waiting={waiting ? "1" : undefined}
      data-worker={child ? "1" : undefined}
      data-child-waiting={hasChildWaiting ? "1" : undefined}
      data-d-variant={isLayoutDMain ? layoutDVariant : undefined}
      style={depth ? { "--tree-indent": String(treeIndent(depth, narrow)) + "px" } as CSSProperties : undefined}
      draggable={draggable || undefined} data-dragging={dragging ? "1" : undefined}
      onDragStart={draggable ? (e) => handlers.onDragStart(sessionKey, dragDevice, dragProject, dragParent, e) : undefined}
      onDragEnd={draggable ? handlers.onDragEnd : undefined}
      onMouseEnter={hoverEnabled ? (e) => handlers.onHoverStart(sessionKey, e.currentTarget) : undefined}
      onMouseLeave={hoverEnabled ? () => handlers.onHoverEnd(sessionKey) : undefined}
      onPointerDown={hoverEnabled ? () => handlers.onHoverEnd(sessionKey) : undefined}
      onContextMenu={(e) => { e.preventDefault(); handlers.onHoverEnd(sessionKey); handlers.onContextMenu(sessionKey, e.clientX, e.clientY, e.currentTarget); }}>
      {guides?.map(level =>
        <span className="na-tree-guide" aria-hidden key={level}
          style={{ insetInlineStart: treeIndent(level, narrow) - 11, top: level === depth ? "var(--tree-joint)" : 0 }} />)}
      {editingTitle !== null ? <div className="cli-row-main na-editing-name">
        <input autoFocus aria-label="会话名称" maxLength={200} value={editingTitle}
          onFocus={e => e.target.select()} onChange={e => handlers.onEditChange(sessionKey, e.target.value)}
          onBlur={handlers.onEditCancel}
          onKeyDown={e => {
            if (e.nativeEvent.isComposing || e.keyCode === 229) return;
            if (e.key === "Enter") { e.preventDefault(); handlers.onEditSave(sessionKey); }
            if (e.key === "Escape") handlers.onEditCancel();
          }}/>
      </div> : isLayoutDMain ? (
        layoutDVariant === "compact" ? (
          placeFooter ? (
            <div className="na-d-stack">
              <button {...mainBtnProps}>
                <span className="na-d-title-wrap">
                  {progress?.showDoneDot ? <ResultDot/> : null}
                  {titleNode}
                  {accountBadge}
                </span>
              </button>
              <div className="na-d-tail-row" data-align="center">
                <span className="na-d-tail-left">
                  <span className="na-d-now-project">{placeFooter}</span>
                </span>
                {hasTailMeta ? (
                  <span className="na-d-tail-right">
                    {childCountButton}
                    {timeText ? <time className="na-row-time">{timeText}</time> : null}
                  </span>
                ) : null}
              </div>
            </div>
          ) : (
            <div className="na-d-compact-row">
              <button {...mainBtnProps}>
                <span className="na-d-title-wrap">
                  {progress?.showDoneDot ? <ResultDot/> : null}
                  {titleNode}
                  {accountBadge}
                </span>
              </button>
              {hasTailMeta ? (
                <span className="na-d-tail-right">
                  {childCountButton}
                  {timeText ? <time className="na-row-time">{timeText}</time> : null}
                </span>
              ) : null}
            </div>
          )
        ) : layoutDVariant === "now" ? (
          <div className="na-d-stack">
            {placeFooter ? (
              <>
                <button {...mainBtnProps}>
                  <span className="na-d-title-wrap">
                    {titleNode}
                    {accountBadge}
                  </span>
                  {hasNowProgress ? renderLayoutDProgress() : null}
                  {renderLayoutDBrief()}
                </button>
                <div className="na-d-tail-row" data-align="center">
                  <span className="na-d-tail-left">
                    <span className="na-d-now-project">{placeFooter}</span>
                  </span>
                  {hasTailMeta ? (
                    <span className="na-d-tail-right">
                      {childCountButton}
                      {timeText ? <time className="na-row-time">{timeText}</time> : null}
                    </span>
                  ) : null}
                </div>
              </>
            ) : layoutDBrief ? (
              <>
                <button {...mainBtnProps}>
                  <span className="na-d-title-wrap">
                    {titleNode}
                    {accountBadge}
                  </span>
                  {hasNowProgress ? renderLayoutDProgress() : null}
                </button>
                <div className="na-d-flow-wrap" data-flow="brief" data-kind={layoutDBrief.kind}>
                  <div className="na-d-flow-clamp">
                    <div className="na-d-flow-inner">
                      {renderFlowMeta()}
                      {renderLayoutDBrief()}
                    </div>
                  </div>
                </div>
              </>
            ) : hasNowProgress ? (
              <>
                <button {...mainBtnProps}>
                  <span className="na-d-title-wrap">
                    {titleNode}
                    {accountBadge}
                  </span>
                </button>
                <div className="na-d-flow-wrap" data-flow="progress">
                  <div className="na-d-flow-clamp">
                    <div className="na-d-flow-inner">
                      {renderFlowMeta()}
                      {renderLayoutDProgress()}
                    </div>
                  </div>
                </div>
              </>
            ) : (
              <>
                <button {...hitBtnProps}/>
                <div className="na-d-flow-wrap" data-flow="title">
                  <div className="na-d-flow-clamp">
                    <div className="na-d-flow-inner">
                      {renderFlowMeta()}
                      {titleNode}
                      {accountBadge}
                    </div>
                  </div>
                </div>
              </>
            )}
          </div>
        ) : (
          <div className="na-d-stack">
            {layoutDProjectName ? (
              <>
                <button {...mainBtnProps}>
                  <span className="na-d-title-wrap">
                    {!layoutDBrief && progress?.showDoneDot ? <ResultDot/> : null}
                    {titleNode}
                    {accountBadge}
                  </span>
                  {layoutDBrief ? (
                    <span className="na-d-brief-line">
                      {progress?.showDoneDot ? <ResultDot/> : null}
                      {renderLayoutDBrief()}
                    </span>
                  ) : null}
                </button>
                <div className="na-d-tail-row" data-align="center">
                  <span className="na-d-tail-left">
                    <span className="na-d-now-project">{placeFooter}</span>
                  </span>
                  {hasTailMeta ? (
                    <span className="na-d-tail-right">
                      {childCountButton}
                      {timeText ? <time className="na-row-time">{timeText}</time> : null}
                    </span>
                  ) : null}
                </div>
              </>
            ) : layoutDBrief ? (
              <>
                <button {...mainBtnProps}>
                  <span className="na-d-title-wrap">
                    {titleNode}
                    {accountBadge}
                  </span>
                </button>
                <div className="na-d-flow-wrap" data-flow="brief" data-kind={layoutDBrief.kind}>
                  <div className="na-d-flow-clamp">
                    <div className="na-d-flow-inner">
                      {renderFlowMeta(layoutDDeviceTag)}
                      {progress?.showDoneDot ? <ResultDot/> : null}
                      {renderLayoutDBrief()}
                    </div>
                  </div>
                </div>
              </>
            ) : layoutDDeviceTag ? (
              <>
                <button {...mainBtnProps}>
                  <span className="na-d-title-wrap">
                    {progress?.showDoneDot ? <ResultDot/> : null}
                    {titleNode}
                    {accountBadge}
                  </span>
                </button>
                <div className="na-d-tail-row" data-align="center">
                  <span className="na-d-tail-left">
                    <span className="na-d-now-project">{layoutDDeviceTag}</span>
                  </span>
                  {hasTailMeta ? (
                    <span className="na-d-tail-right">
                      {childCountButton}
                      {timeText ? <time className="na-row-time">{timeText}</time> : null}
                    </span>
                  ) : null}
                </div>
              </>
            ) : (
              <>
                <button {...hitBtnProps}/>
                <div className="na-d-flow-wrap" data-flow="title">
                  <div className="na-d-flow-clamp">
                    <div className="na-d-flow-inner">
                      {renderFlowMeta()}
                      {progress?.showDoneDot ? <ResultDot/> : null}
                      {titleNode}
                      {accountBadge}
                    </div>
                  </div>
                </div>
              </>
            )}
          </div>
        )
      ) : <button {...mainBtnProps}>
        {child ? (
          <span className="na-row-copy">
            {titleNode}
            {showMobileWaitingLine ? (
              <span className="na-row-bottom">
                <span className={`na-row-sub ${isMobileErrorLine ? "is-error-line" : "is-waiting-line"}`}>{mobileWaitingLine}</span>
              </span>
            ) : (
              <span className="na-worker-line">
                {attentionTag}
                {(!attentionTag || attentionIsDoneDot) && !(narrow && tone === "running") && <span data-tone={tone}>{childStatus}</span>}
                <span>{AGENT_LABEL[engine]}{workerRole && workerRole !== "协作" ? ` · ${workerRole}` : ""}{remoteDeviceName ? ` · ${remoteDeviceName}` : ""}</span>
                {accountBadge}
              </span>
            )}
            {!narrow && detail && detail !== title && (waiting || attentionPhase === "error") && <span className="na-row-sub">{detail}</span>}
          </span>
        ) : (
          <span className="na-row-copy">
            <span className="na-row-top">
              {titleNode}
              {accountBadge}
              {timeText ? <time className="na-row-time">{timeText}</time> : null}
            </span>
            {hasBottomLine ? (
              <span className="na-row-bottom">
                {progress?.showDoneDot ? <ResultDot/> : null}
                {progress?.statusLabel ? (
                  <span
                    className={statusClass}
                    data-tone={progress.tone}
                    data-sep={progress.text ? progress.separator : undefined}
                  >
                    {progress.statusLabel}
                  </span>
                ) : null}
                {progress?.text ? (
                  <span className={mainSubClass}>{progress.text}</span>
                ) : null}
                {placeOnBottom ? renderPlace(placeOnBottom) : null}
              </span>
            ) : null}
          </span>
        )}
      </button>}
      {!isLayoutDMain ? childCountButton : null}
      <button type="button" className="icon-button na-more" title={`会话操作 · ${AGENT_LABEL[engine]}`} aria-haspopup="menu" aria-expanded={menuOpen} aria-label={title + "的操作"} onClick={e => handlers.onMoreClick(sessionKey, e.currentTarget)}>{engineMark}</button>
    </div>
    {snippet ? <p className="na-snippet" title={snippet}>{snippet}</p> : null}
  </>;
});
interface SessionListBodyProps extends SessionListProps {
  active: boolean;
  activeRef: MutableRefObject<boolean>;
  closeMenusRef: MutableRefObject<(() => void) | null>;
}
function SessionListImpl({searchRef: openSearchRef, groups,emptyMessage,selectedKey,pending,waitingLines,timeline,tasks,workbench,teams,onWorkbenchAction,onSelect,onPeek,onPin,canSpacePeek,onNew,onHideProjectSessions,onCreate,reloadSessions,back,active,activeRef,closeMenusRef,onForkPendingChange,attention,onReadAll,onCancelDispatch,onVisibleOrder}:SessionListBodyProps) {
  const review=useReview();
  const narrow = usePhoneWidth();
  const wbActions = review ? undefined : onWorkbenchAction;
  const [hoverCard, setHoverCard] = useState<{ key: CliSessionKey; anchor: HTMLElement } | null>(null);
  const hoverTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clearHoverCard = useCallback((onlyKey?: CliSessionKey) => {
    if (hoverTimerRef.current !== null) {
      clearTimeout(hoverTimerRef.current);
      hoverTimerRef.current = null;
    }
    setHoverCard((cur) => (!cur || (onlyKey && cur.key !== onlyKey) ? cur : null));
  }, []);
  useEffect(() => () => {
    if (hoverTimerRef.current !== null) clearTimeout(hoverTimerRef.current);
  }, []);
  const [closed,setClosed]=useState<Set<string>>(()=>new Set());
  /** A single disclosure per session controls both native children and past runs. */
  const [openedChildren,setOpenedChildren]=useState<Set<CliSessionKey>>(()=>new Set());
  /** projects whose earlier history is expanded; collapsed by default */
  const [earlier,setEarlier]=useState<Set<string>>(()=>new Set());
  /** Layout D project groups (and "其他") expanded locally by the user. */
  const [expandedGroups,setExpandedGroups]=useState<Set<string>>(readExpandedGroups);
  const [searchText,setFilter]=useState(""),[archived,setArchived]=useState(false);
  const [statusFilter, setStatusFilter] = useState<AttentionFilter | null>(null);
  const activeFilter = !archived && attention && statusFilter ? ATTENTION_FILTERS.find(item => item.id === statusFilter) : undefined;
  const filter = !!(searchText || activeFilter);
  const [searchOpen,setSearchOpen]=useState(false);
  useEffect(()=>{
    if(!openSearchRef)return;
    const open=()=>{setSearchOpen(true);setTimeout(()=>searchRef.current?.focus())};
    openSearchRef.current=open;
    return()=>{if(openSearchRef.current===open)openSearchRef.current=null};
  },[openSearchRef]);
  /** sessions whose conversation matches the search, with the matching line */
  const [contentHits,setContentHits]=useState<ReadonlyMap<CliSessionKey,string>>(()=>new Map());
  /** Recent activity. Both desktop and mobile default to recent. */
  const [desktopByTime,setDesktopByTime]=useState(()=>readTimeSort(TIME_KEY,true));
  const [mobileByTime,setMobileByTime]=useState(()=>readTimeSort(MOBILE_TIME_KEY,true));
  const byTime=narrow?mobileByTime:desktopByTime;
  const [recentRootLimit,setRecentRootLimit]=useState(RECENT_ROOT_PAGE_SIZE);
  const moreSentinelRef=useRef<HTMLDivElement>(null);
  const pendingScrollKeyRef=useRef<CliSessionKey|null>(null);
  const prevSelectedKeyRef=useRef<CliSessionKey|null>(selectedKey);
  if (prevSelectedKeyRef.current !== selectedKey) {
    prevSelectedKeyRef.current = selectedKey;
    pendingScrollKeyRef.current = narrow ? null : (selectedKey ?? null);
  }
  if (narrow) pendingScrollKeyRef.current = null;
  const [deviceFilter,setDeviceFilter]=useState<string|null>(null);
  const deviceStripRef=useRef<HTMLDivElement>(null);
  const stripDragRef=useRef<{startX:number;startLeft:number;moved:boolean}|null>(null);
  const suppressStripClickRef=useRef(0);
  const [order,setOrder]=useState<OrderMap>(()=>readOrderMap(ORDER_KEY));
  /** Optimistic user-drag sortOrder overrides until Core broadcasts the updated list delta. */
  const [pendingOrders,setPendingOrders]=useState<ReadonlyMap<CliSessionKey,number>>(()=>new Map());
  const [drag,setDrag]=useState<{device:string;key:string}|null>(null);
  const [drop,setDrop]=useState<{key:string;after:boolean}|null>(null);
  const [sessionDrag,setSessionDrag]=useState<{device:string;project:string;parent:CliSessionKey|null;key:CliSessionKey}|null>(null);
  const [sessionDrop,setSessionDrop]=useState<{key:CliSessionKey;after:boolean}|null>(null);
  /** projects hidden from the list per computer; the manager and archive still show them */
  const [hiddenProjects,setHiddenProjectsState]=useState<HiddenProjects>(readHiddenProjects);
  /** the device whose projects the manager dialog is open for */
  const [managing,setManaging]=useState<string|null>(null);
  const [workerHistoryOpen,setWorkerHistoryOpen]=useState(false);
  const listRef=useRef<HTMLElement>(null);
  const activeBeforeCommitRef=useRef<HTMLElement|null>(null);
  const currentActiveEl=typeof document!=="undefined"?document.activeElement:null;
  activeBeforeCommitRef.current=currentActiveEl instanceof HTMLElement && listRef.current?.contains(currentActiveEl)?currentActiveEl:null;
  const searchRef=useRef<HTMLInputElement>(null);
  const [menu,setMenu]=useState<Selection|null>(null),[dialog,setDialog]=useState<{row:CliSessionView;action:Exclude<Action,"fork"|"rename">}|null>(null);
  /** the project row whose ⋮ menu is open, with its anchor position */
  const [projectMenu,setProjectMenu]=useState<{device:string;key:string;label:string;x:number;y:number}|null>(null);
  const [editing,setEditing]=useState<{key:CliSessionKey; title:string; slot:RowSlot}|null>(null);
  const [forking,setForking]=useState<PendingFork|null>(null);
  const forkPending=useRef(false);
  const saving=useRef(false);
  const [error,setError]=useState("");
  const [copyResult, setCopyResult] = useState<{ result: CopyResult; label: string } | null>(null);
  const [copyPending, setCopyPending] = useState(false);
  const copyTarget = useRef<CliSessionView | null>(null);
  const menuRef=useRef<HTMLDivElement>(null);
  const trigger=useRef<HTMLElement|null>(null);
  const menuDismissGuard=useRef(0);
  function dismissDialog(){setDialog(null);trigger.current?.focus()}
  function clearCopyNotice() {
    copyTarget.current = null;
    setCopyResult(null);
  }
  closeMenusRef.current=()=>{setMenu(current=>current===null?current:null);setProjectMenu(current=>current===null?current:null);clearCopyNotice()};
  useLayoutEffect(() => { if (menu || projectMenu) clearCopyNotice(); }, [menu, projectMenu]);
  useEffect(() => {
    if (!copyResult) return;
    const timer = setTimeout(() => setCopyResult(null), COPY_FEEDBACK_MS);
    return () => clearTimeout(timer);
  }, [copyResult]);
  const onForkPendingChangeRef=useRef(onForkPendingChange);
  onForkPendingChangeRef.current=onForkPendingChange;
  useEffect(()=>()=>{if(forkPending.current)onForkPendingChangeRef.current?.(false)},[]);
  useEffect(()=>{if(active&&menu)menuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({preventScroll:true})},[active,menu]);
  useEffect(()=>{if(active&&projectMenu)menuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({preventScroll:true})},[active,projectMenu]);
  useEffect(()=>{if(!active){setMenu(null);setProjectMenu(null);clearHoverCard()}},[active,clearHoverCard]);
  useEffect(()=>{setMenu(null);setProjectMenu(null);clearHoverCard()},[selectedKey,clearHoverCard]);
  useEffect(()=>{if(menu||projectMenu||dialog||editing||narrow)clearHoverCard()},[menu,projectMenu,dialog,editing,narrow,clearHoverCard]);
  useEffect(()=>{
    if(!hoverCard)return;
    const close=()=>clearHoverCard();
    const onKey=(e:KeyboardEvent)=>{if(e.key==="Escape")clearHoverCard()};
    window.addEventListener("scroll",close,{capture:true,passive:true});
    window.addEventListener("blur",close);
    document.addEventListener("keydown",onKey);
    return ()=>{
      window.removeEventListener("scroll",close,true);
      window.removeEventListener("blur",close);
      document.removeEventListener("keydown",onKey);
    };
  },[hoverCard,clearHoverCard]);
  useEffect(()=>{
    if(!menu&&!projectMenu&&!dialog)return;
    const hasMenu=Boolean(menu||projectMenu);
    const closeMenus=()=>{setMenu(null);setProjectMenu(null)};
    const outside=(e:Event)=>{
      const target=e.target;
      if(!(target instanceof Node))return;
      if(menuRef.current?.contains(target) || trigger.current?.contains(target))return;
      if(narrow)menuDismissGuard.current=Date.now()+350;
      closeMenus();
    };
    const onScroll=(e:Event)=>{
      if(e.target instanceof Node && menuRef.current?.contains(e.target))return;
      closeMenus();
    };
    const escape=(e:KeyboardEvent)=>{if(e.key==="Escape"){closeMenus();if(dialog)dismissDialog()}};
    if(hasMenu){
      window.addEventListener("pointerdown",outside,true);
      window.addEventListener("touchstart",outside,{capture:true,passive:true});
      window.addEventListener("mousedown",outside,true);
      window.addEventListener("scroll",onScroll,{capture:true,passive:true});
      window.addEventListener("resize",closeMenus);
      window.addEventListener("blur",closeMenus);
    }
    document.addEventListener("keydown",escape);
    return ()=>{
      if(hasMenu){
        window.removeEventListener("pointerdown",outside,true);
        window.removeEventListener("touchstart",outside,true);
        window.removeEventListener("mousedown",outside,true);
        window.removeEventListener("scroll",onScroll,true);
        window.removeEventListener("resize",closeMenus);
        window.removeEventListener("blur",closeMenus);
      }
      document.removeEventListener("keydown",escape);
    };
  },[menu,projectMenu,dialog,narrow]);
  useEffect(() => {
    const list = listRef.current;
    if (!list) return;
    const doc = list.ownerDocument;
    const clearOutsideSelection = (event: PointerEvent) => {
      if (!activeRef.current || event.button !== 0) return;
      const selection = doc.getSelection();
      if (!selection || selection.isCollapsed || !list.contains(selection.anchorNode)) return;
      const range = selection.getRangeAt(0);
      const { clientX, clientY, target } = event;
      if (target instanceof Node && range.intersectsNode(target) && Array.from(range.getClientRects()).some(
        ({ left, top, right, bottom }) => clientX >= left && clientX < right && clientY >= top && clientY < bottom,
      )) return;
      selection.removeAllRanges();
    };
    doc.addEventListener("pointerdown", clearOutsideSelection, true);
    return () => doc.removeEventListener("pointerdown", clearOutsideSelection, true);
  }, []);
  const meta=useCallback((key:CliSessionKey)=>review?.records[key] ?? workbench?.get(key),[review,workbench]);
  const workerBinding=useCallback((key:CliSessionKey):TeamWorkerBinding|undefined=>teams?.workerBySession.get(key),[teams]);
  const isWorker=useCallback((s:CliSessionView)=>meta(s.key)?.kind==="worker" || !!workerBinding(s.key),[meta,workerBinding]);
  const label=useCallback((s:CliSessionView)=>{
    const own=meta(s.key);
    const rename = own && "title" in own ? own.title : undefined;
    if (isWorker(s)) {
      return listTitle(s, teamSessionTitle(teams, s.key, rename));
    }
    const activeTeam = teams?.activeRunByLead.get(s.key);
    return resolveMainRowTitle({
      session: s,
      rename,
      teamTitle: activeTeam?.title,
    });
  },[meta,isWorker,teams]);
  const deviceById=useMemo(()=>new Map(groups.map(group=>[group.device.id,group.device])),[groups]);
  const allowRepoFallback = useMemo(
    () => usesLegacyRepoProjectFallback(
      groups.flatMap((group) => group.agents.flatMap((agent) => agent.sessions)),
    ),
    [groups],
  );
  const deviceOf=useCallback((deviceId:string)=>deviceById.get(deviceId),[deviceById]);
  // Native archive state from `sessionManage`-capable devices is authoritative; legacy hidden/workbench flags remain as fallback.
  const isArchived=useCallback((s:CliSessionView)=>{
    if(review)return Boolean(meta(s.key)?.archived);
    if(s.archived===true||s.hidden)return true;
    if(deviceOf(s.deviceId)?.cliAgents?.features?.includes("sessionManage"))return false;
    return Boolean(meta(s.key)?.archived);
  },[review,meta,deviceOf]);
  const ownRow=(key:CliSessionKey)=>{const own=meta(key);return own&&"id" in own&&own.id?own as WorkbenchMeta:undefined};
  function toggleChildren(key: CliSessionKey) {
    setOpenedChildren(previous => {
      const next = new Set(previous);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }
  function toggleFolder(id:string){
    setClosed(previous=>{const next=new Set(previous);if(next.has(id))next.delete(id);else next.add(id);return next});
  }
  function toggleEarlier(id:string){setEarlier(previous=>{const next=new Set(previous);if(next.has(id))next.delete(id);else next.add(id);return next})}
  function toggleExpandedGroup(groupKey:string){setExpandedGroups(previous=>{const next=new Set(previous);if(next.has(groupKey))next.delete(groupKey);else next.add(groupKey);writeExpandedGroups(next);return next})}
  const query=searchText.trim();
  useEffect(()=>{
    setContentHits(new Map());
    if(!query || review)return;
    const abort=new AbortController();
    const timer=setTimeout(()=>{
      searchSessions(query,abort.signal).then(hits=>setContentHits(new Map(hits.map(hit=>[hit.key,hit.snippet])))).catch(()=>{/* titles still match */});
    },300);
    return ()=>{clearTimeout(timer);abort.abort()};
  },[query,review]);
  function setByTimeMode(next:boolean){
    if(narrow){setMobileByTime(next);try{localStorage.setItem(MOBILE_TIME_KEY,next?"1":"0")}catch{/* lasts for the page */}}
    else{setDesktopByTime(next);try{localStorage.setItem(TIME_KEY,next?"1":"0")}catch{/* lasts for the page */}}
  }
  function closeSearch(){setSearchOpen(false);setFilter("");setStatusFilter(null)}
  useEffect(()=>{
    if(!back)return;
    back.current=()=>{if(searchOpen){closeSearch();return true}if(archived){setArchived(false);return true}return false};
    return ()=>{back.current=null};
  });
  function saveOrder(device:string,next:string[]){setOrder(current=>{const all={...current,[device]:next};writeOrderMap(ORDER_KEY,all);return all})}
  function saveHiddenProjects(next:HiddenProjects){setHiddenProjectsState(next);writeHiddenProjects(next)}
  function twist(id:string,name:string){const open=!!filter||!closed.has(id);return <button className="na-twist" disabled={!!filter} title={filter?"搜索时自动展开":undefined} aria-expanded={open} aria-label={(open?"收起":"展开")+name} onClick={()=>toggleFolder(id)}>{open?<ChevronDown size={13}/>:<ChevronRight size={13}/>}</button>}
  const forkKey=forking?.key;
  const forkReady=!!forkKey && meta(forkKey)?.parent===forking.parent.key &&
    groups.some(group=>group.agents.some(agent=>agent.sessions.some(session=>session.key===forkKey)));
  useEffect(()=>{
    if(!forkReady || !forkKey || !forking)return;
    forkPending.current=false;
    onForkPendingChangeRef.current?.(false);
    setForking(null);
    if(selectedKey===forking.parent.key)onSelect(forkKey);
  },[forkReady,forkKey,forking,selectedKey,onSelect]);

  function communicationId(row: CliSessionView | undefined) {
    if (!row || row.engine === "zcode" || review || archived || row.hidden || row.archived || row.state === "stopped" || isLaunchKey(row.key)
      || !row.deviceId || !row.nativeId?.trim() || row.key !== `${row.deviceId}:${row.engine}:${row.nativeId}`) return;
    const own = workbench?.get(row.key);
    if (own?.archived || own?.deleted || own?.hasPendingHandoff || attention?.byKey.get(row.key)?.dispatch
      || workerBinding(row.key) || isChildSession(row, own)) return;
    // Match Core's nex::managed, including sessions hosted by a background adapter.
    const managed = row.liveIn === "nexbot" || (row.liveIn === "background" && (
      (row.engine === "pi" && row.sendVia === "rpc") || (row.engine === "agy" && row.sendVia === "acp")
    ));
    if (managed) return own?.id?.trim() || row.key;
  }

  async function copySessionId(row: CliSessionView, kind: "native" | "communication") {
    setMenu(null);
    trigger.current?.focus({ preventScroll: true });
    const { key, nativeId } = row;
    const current = sessionsByKeyRef.current.get(key);
    const label = kind === "communication" ? "通信 ID" : "会话 ID";
    const value = kind === "communication" ? communicationId(current) : nativeId;
    if (!value?.trim() || isLaunchKey(key) || current?.nativeId !== nativeId) {
      setCopyResult({ result: "empty", label });
      return;
    }
    // Serialize clipboard fallbacks and discard feedback after a context switch.
    copyTarget.current = row;
    setCopyPending(true);
    const result = await copyText(value).catch(() => "failed" as const);
    setCopyPending(false);
    if (copyTarget.current === row && activeRef.current && sessionsByKeyRef.current.get(key)?.nativeId === nativeId) {
      setCopyResult({ result, label });
    }
    copyTarget.current = null;
  }
  async function choose(row:CliSessionView,action:Action,slot:RowSlot) {
    setMenu(null);
    setError("");
    // Touch screens have no double-click, so renaming is also offered here.
    if(action==="rename"){edit(row,slot);return}
    if(action!=="fork"){setDialog({row,action});return}
    if(forkPending.current)return;
    if(!review && !wbActions)return;
    forkPending.current=true;
    onForkPendingChangeRef.current?.(true);
    const title=label(row)+"（fork）";
    const known=new Set(groups.flatMap(group=>group.agents.flatMap(agent=>agent.sessions.map(session=>session.key))));
    setForking({parent:row,title,known});
    setOpenedChildren(current=>{const next=new Set(current);next.add(row.key);return next});
    onSelect(row.key);
    try {
      const key=review ? await review.run("fork",row.key,{title}) : (await wbActions!.fork(row,title)).key;
      if(!key)throw Error("没有收到新分支会话");
      setForking({parent:row,title,known,key});
      void reloadSessions();
    } catch(cause){
      setError(userErrorText(cause));
      forkPending.current=false;
      onForkPendingChangeRef.current?.(false);
      setForking(null);
    }
  }
  function edit(row:CliSessionView,slot:RowSlot) {
    if((!review && !wbActions) || saving.current)return;
    setEditing({key:row.key,title:label(row),slot});
    setError("");
  }
  async function saveName(row:CliSessionView) {
    if(!editing || saving.current || (!review && !wbActions))return;
    const title=editing.title.trim();
    if(!title){setError("请输入会话名称");return}
    saving.current=true;
    try {
      if(title!==label(row)){
        if(review)await review.rename(row.key,title);
        else await wbActions!.rename(row,ownRow(row.key),title);
      }
      setEditing(null);
      setError("");
    } catch(cause){setError(userErrorText(cause))}
    finally{saving.current=false}
  }
  function submit(){
    if(!dialog || (!review && !wbActions))return;
    const {row,action}=dialog;
    setError("");
    dismissDialog();
    const operation = review ? review.run(action,row.key)
      : action==="archive" ? wbActions!.archive(row,ownRow(row.key),true) : wbActions!.remove(row,ownRow(row.key));
    void operation.catch(cause=>setError(userErrorText(cause)));
  }
  // A collaboration run identifies the actual lead, even if the workbench
  // snapshot still points at a previous session. Normal forks keep their tree.
  const parentOf = useCallback((s: CliSessionView) => {
    const binding = workerBinding(s.key);
    if (binding) return binding.run.leadKey;
    const own = meta(s.key);
    if (own && "parentId" in own && own.parentId) return own.parent ?? null;
    return own?.parent ?? forkParentKey(s);
  }, [workerBinding, meta]);
  const indexRows = useCallback((rows: readonly CliSessionView[]) =>
    indexSessionTree(rows, parentOf, session => isChildSession(session, meta(session.key))),
  [parentOf, meta]);
  const workerLiveNow=useCallback((s:CliSessionView,binding:TeamWorkerBinding|undefined)=>{
    const asked=pending?.get(s.key)||0;
    const shown=askedSession(s,asked);
    if(asked>0 || (shown.online && shown.state==="waiting"))return true;
    if (binding?.isActiveRun) return isWorkerLive(binding.worker.status);
    return shown.online && shown.state==="running";
  },[pending]);
  type SessionOrderCtx={deviceId:string;projectKey:string};
  type SessionTreeIndex={byParent:Map<CliSessionKey|null,CliSessionView[]>};
  function sessions(rows:CliSessionView[],parents:ReadonlyMap<CliSessionKey,CliSessionKey|null>,parent:CliSessionKey|null,depth:number,ancestors:Set<string>,orderCtx:SessionOrderCtx, guides:number[]=[], treeIndex?:SessionTreeIndex):ReactNode {
    let index=treeIndex;
    if(!index){
      const byParent=new Map<CliSessionKey|null,CliSessionView[]>();
      for(const session of rows){
        const owner=parents.get(session.key);
        if (owner === undefined) continue;
        const bucket=byParent.get(owner);
        if(bucket)bucket.push(session);
        else byParent.set(owner,[session]);
      }
      index={byParent};
    }
    const {byParent}=index;
    const siblings=(byParent.get(parent)??EMPTY_SESSIONS).filter(s=>!ancestors.has(s.key));
    const ordered=orderSessions(siblings,pendingOrders);
    const hasCrossDeviceSibling=ordered.some(entry=>entry.deviceId!==orderCtx.deviceId);
    const renderNode=(s:CliSessionView,historyStyle=false,continues=false)=>{
      const creatingChild=forking?.parent.key===s.key && !forkReady;
      const kids=(byParent.get(s.key)??EMPTY_SESSIONS).filter(kid=>!ancestors.has(kid.key) && kid.key!==s.key);
      const childCount=kids.length + Number(creatingChild);
      const has=childCount > 0;
      const rails = depth > 0 && depth <= 4 && continues
        ? [...guides, depth] : guides;
      const isRemoteHosted=s.deviceId!==orderCtx.deviceId;
      const remoteDeviceName=isRemoteHosted?deviceDisplayName(deviceOf(s.deviceId)):undefined;
      const movableSession=!byTime && !filter && !archived && !historyStyle && !isLaunchKey(s.key) && editing?.key!==s.key && ordered.length>1 && !isRemoteHosted && !hasCrossDeviceSibling;
      const canDropSession=movableSession && !!sessionDrag && sessionDrag.device===orderCtx.deviceId && sessionDrag.project===orderCtx.projectKey && sessionDrag.parent===parent && sessionDrag.key!==s.key;
      const dropHere=canDropSession && sessionDrop?.key===s.key;
      const placeholderDepth = depth + 1;
      const placeholderGuides = kids.length > 0 && placeholderDepth <= 4 ? [...rails, placeholderDepth] : rails;
      return <div key={s.key} className="na-node" data-drop={dropHere?(sessionDrop.after?"after":"before"):undefined}
        onDragOver={canDropSession?e=>{e.preventDefault();e.stopPropagation();e.dataTransfer.dropEffect="move";const rowEl=e.currentTarget.querySelector(":scope > .cli-row");const box=(rowEl??e.currentTarget).getBoundingClientRect();const after=e.clientY>box.top+box.height/2;if(sessionDrop?.key!==s.key||sessionDrop.after!==after)setSessionDrop({key:s.key,after})}:undefined}
        onDrop={canDropSession?e=>{e.preventDefault();e.stopPropagation();const withOverrides=ordered.filter(entry=>!isLaunchKey(entry.key)&&entry.deviceId===orderCtx.deviceId).map(entry=>{const ov=pendingOrders.get(entry.key);return ov===undefined?entry:{...entry,sortOrder:ov}});const updates=computeSessionSortUpdates(withOverrides,sessionDrag.key,s.key,!!sessionDrop?.after);if(updates.length){setPendingOrders(current=>{const next=new Map(current);for(const {key,sortOrder} of updates){if(sortOrder===null)next.delete(key);else next.set(key,sortOrder)}return next});if(!review)void reorderSessions(updates).catch(cause=>{setPendingOrders(current=>{const next=new Map(current);for(const {key} of updates)next.delete(key);return next});setError(userErrorText(cause))})}setSessionDrag(null);setSessionDrop(null)}:undefined}>
        {row(s,undefined,{
          historyStyle, depth, childCount, guides: rails, remoteDeviceName,
          draggable:movableSession,
          dragging:sessionDrag?.key===s.key,
          dragDevice:orderCtx.deviceId,
          dragProject:orderCtx.projectKey,
          dragParent:parent,
        })}
        {has&&isChildBranchOpen(s.key)&&depth<24?<div className="na-branch">
          {creatingChild && <div className="na-node"><div className="cli-row" data-level={placeholderDepth} data-end={!kids.length && !rails.length ? "1" : undefined} role="status" aria-label="正在创建分支"
            style={{ "--tree-indent": String(treeIndent(placeholderDepth, narrow)) + "px" } as CSSProperties}>
            {placeholderGuides.map(level =>
              <span className="na-tree-guide" aria-hidden key={level}
                style={{ insetInlineStart: treeIndent(level, narrow) - 11, top: level === placeholderDepth ? "var(--tree-joint)" : 0 }} />)}
            <div className="cli-row-main"><LoaderCircle className="na-busy-icon" size={14}/><span className="cli-row-title">{forking.title}</span></div>
          </div></div>}
          {sessions(rows,parents,s.key,depth+1,new Set([...ancestors,s.key]),orderCtx,rails,index)}
        </div>:null}
        {isChildBranchOpen(s.key) && renderTeamHistory(s.key, depth)}
      </div>;
    };
    return ordered.map((s,i)=>renderNode(s,!!parent && workerBinding(s.key)?.isActiveRun === false,i < ordered.length - 1));
  }
  const previousOrder = useRef<CliSessionKey[] | null>(null);
  const previousLayoutSig = useRef<string | null>(null);
  const sectionSigRef = useRef<string>("");
  const spacePeek = (canSpacePeek ?? !narrow) && Boolean(onPeek);
  const now = Date.now();
  const sessionsByKeyRef = useRef<Map<CliSessionKey, CliSessionView>>(new Map());
  const rowActionCtxRef = useRef({
    narrow, activeFilter, matchesStatus: (_key: CliSessionKey): boolean => false, onSelect, onPeek,
    toggleChildren, edit, saveName, label, menu, setMenu, setProjectMenu, setEditing, setError,
    setSessionDrag, setSessionDrop, saving,
  });
  const rowHandlers = useMemo<SessionRowHandlers>(() => ({
    onSelect: (key) => {
      const ctx = rowActionCtxRef.current;
      if (ctx.narrow && Date.now() < menuDismissGuard.current) return;
      held.current = ctx.activeFilter && ctx.matchesStatus(key) ? { key, filter: ctx.activeFilter.id } : null;
      ctx.setMenu(null);
      ctx.setProjectMenu(null);
      ctx.onSelect(key);
    },
    onToggle: (key) => rowActionCtxRef.current.toggleChildren(key),
    onEdit: (key) => {
      const s = sessionsByKeyRef.current.get(key);
      if (s) rowActionCtxRef.current.edit(s, "tree");
    },
    onEditChange: (key, title) => {
      rowActionCtxRef.current.setEditing({ key, title, slot: "tree" });
      rowActionCtxRef.current.setError("");
    },
    onEditSave: (key) => {
      const s = sessionsByKeyRef.current.get(key);
      if (s) void rowActionCtxRef.current.saveName(s);
    },
    onEditCancel: () => {
      if (!rowActionCtxRef.current.saving.current) {
        rowActionCtxRef.current.setEditing(null);
        rowActionCtxRef.current.setError("");
      }
    },
    onPeek: (key, anchor) => rowActionCtxRef.current.onPeek?.(key, anchor),
    onHoverStart: (key, anchor) => {
      const ctx = rowActionCtxRef.current;
      if (ctx.narrow || !activeRef.current || ctx.menu) return;
      if (hoverTimerRef.current !== null) clearTimeout(hoverTimerRef.current);
      hoverTimerRef.current = setTimeout(() => {
        hoverTimerRef.current = null;
        if (!activeRef.current || !anchor.isConnected || rowActionCtxRef.current.menu) return;
        setHoverCard({ key, anchor });
      }, 400);
    },
    onHoverEnd: (key) => clearHoverCard(key),
    onContextMenu: (key, x, y, rowEl) => {
      if (!activeRef.current) return;
      const s = sessionsByKeyRef.current.get(key);
      if (!s) return;
      trigger.current = rowEl.querySelector(".na-more");
      rowActionCtxRef.current.setMenu({ row: s, x, y, slot: "tree" });
    },
    onMoreClick: (key, anchor) => {
      const ctx = rowActionCtxRef.current;
      if (!activeRef.current || (ctx.narrow && Date.now() < menuDismissGuard.current)) return;
      if (ctx.menu?.row.key === key) { ctx.setMenu(null); return; }
      const s = sessionsByKeyRef.current.get(key);
      if (!s) return;
      trigger.current = anchor;
      const b = anchor.getBoundingClientRect();
      ctx.setMenu({ row: s, x: b.left, y: b.bottom + 4, slot: "tree" });
    },
    onDragStart: (key, device, project, parent, e) => {
      const ctx = rowActionCtxRef.current;
      const s = sessionsByKeyRef.current.get(key);
      if (!s) return;
      e.stopPropagation();
      e.dataTransfer.effectAllowed = "move";
      e.dataTransfer.setData("text/plain", ctx.label(s));
      ctx.setSessionDrag({ device, project, parent, key });
    },
    onDragEnd: () => {
      rowActionCtxRef.current.setSessionDrag(null);
      rowActionCtxRef.current.setSessionDrop(null);
    },
  }), [activeRef]);

  /** One session row, and under it the conversation line a content search matched. */
  function row(s:CliSessionView,place?:MainRowPlace,options?:{depth?:number;childCount?:number;guides?:number[];historyStyle?:boolean;layoutDVariant?:"now"|"default"|"compact";layoutDMuted?:boolean;layoutDShowProjectName?:boolean;remoteDeviceName?:string;draggable?:boolean;dragging?:boolean;dragDevice?:string;dragProject?:string;dragParent?:CliSessionKey|null}):ReactNode {
      const view = attention?.byKey.get(s.key);
      const asked=pending?.get(s.key)||0;
      const binding=workerBinding(s.key);
      const shown=askedSession(s,asked);
      const baseTone=sessionTone(shown);
      // Native rows kept for selection or search must not inherit historical requests or outcomes.
      const participant=binding?.isActiveRun ? binding.worker : undefined;
      const workerState=participant?.status;
      const waiting=asked>0 || baseTone==="waiting" || workerState==="waiting" || Boolean(participant?.pendingRequest);
      const tone=waiting ? "waiting"
        : workerState && isWorkerWorking(workerState) ? "running"
        : workerState==="failed" ? "failed"
        : workerState==="reported" ? "reported"
        : workerState==="stopped" ? "stopped"
        : baseTone;
      const status=binding
        ? (tone==="running"||tone==="waiting"||tone==="reported"||tone==="failed" ? TEAM_WORKER_STATUS_LABEL[tone==="running"?"running":tone==="waiting"?"waiting":tone==="reported"?"reported":"failed"] : baseTone==="offline"?"电脑离线":"")
        : (["waiting","running","offline"].includes(baseTone)?sessionStatusLabel(shown):"");
      const snippet=query?contentHits.get(s.key):undefined;
      const detail = !snippet
        ? safeSidebarSummary(view?.error || (waiting && s.waitingFor) || view?.dispatch?.question || view?.dispatch?.title || participant?.summary)
        : undefined;
      const depth = options?.depth ?? 0;
      const workerRow = isWorker(s);
      const workerRole = participant?.role || (workerRow ? "协作" : "");
      const team = !filter && !archived ? teams?.activeRunByLead.get(s.key) : undefined;
      const counts = team ? activeWorkingWorkers(team, listedByKey, pending) : undefined;
      const teamWorkers = team ? visibleTeamWorkers(team.workers) : undefined;
      const teamProgress: MainRowTeamCounts | undefined = team && counts
        ? {
          status: team.status,
          working: counts.working,
          waiting: counts.waiting,
          done: teamWorkers ? teamWorkers.filter((w) => w.status === "reported").length : 0,
          total: teamWorkers ? teamWorkers.length : 0,
        }
        : undefined;
      const isOpen = isChildBranchOpen(s.key);
      const childCount = options?.childCount ?? 0;
      const historyCount = historyByLead?.get(s.key)?.length ?? 0;
      const childStatus = status || (workerState ? TEAM_WORKER_STATUS_LABEL[workerState] : sessionStatusLabel(shown));
      const devAccounts = deviceById.get(s.deviceId)?.accounts;
      const accList = engineAccounts(devAccounts, s.engine);
      const acc = accList.length > 1 ? resolveAccount(accList, s.engine, workbench?.get(s.key)?.activeAccountId ?? s.accountId) : undefined;
      const accountName = acc && !acc.isDefault ? acc.name : undefined;
      const timeText = !workerRow && depth === 0 && byTime && s.lastActivityAt > 1_000_000_000_000
        ? formatRelativeTime(s.lastActivityAt, now) : "";
      const hasChildWaiting = Boolean(counts?.waiting) || childWaitingKeys.has(s.key);
      const rowTitle = label(s);
      const directWaitingLine = waitingLines?.get(s.key)
        ?? (hasChildWaiting ? branchWaitingLineByRoot.get(s.key) : undefined);
      const isChildRow = workerRow || depth > 0 || isChildSession(s, meta(s.key));
      const effectiveView = view && isChildRow && isUnreadResult(view.phase)
        ? { ...view, phase: "idle" as const }
        : view;
      const mainProgress = !workerRow && !snippet
        ? resolveMainRowProgress({
          title: rowTitle,
          tone,
          waiting,
          asked,
          waitingFor: s.waitingFor,
          waitingLine: directWaitingLine,
          hasChildWaiting,
          attention: effectiveView,
          team: teamProgress,
          brief: s.brief,
          lastSummary: s.lastSummary,
          workerSummary: participant?.summary,
        })
        : undefined;
      const activeNowTeam = !archived && options?.layoutDVariant === "now"
        ? teams?.activeRunByLead.get(s.key)
        : undefined;
      const layoutDBrief = !workerRow && !snippet && depth === 0 && options?.layoutDVariant && options.layoutDVariant !== "compact"
        ? resolveLayoutDBrief({
          session: s,
          title: rowTitle,
          progressText: options.layoutDVariant === "now" ? mainProgress?.text : undefined,
          attentionError: effectiveView?.error,
          attentionPhase: effectiveView?.phase,
          ...(activeNowTeam && isRunLive(activeNowTeam.status)
            ? {
              teamWorkers: activeNowTeam.workers,
              sessionsByKey: listedByKey,
              pending,
            }
            : {}),
        })
        : undefined;
      const layoutDProjectName = (options?.layoutDVariant === "now" || options?.layoutDShowProjectName)
        ? fallbackRepoProjectName(s, allowRepoFallback)
        : undefined;
      const layoutDDeviceTag = options?.layoutDVariant && place
        ? ([place.device, place.offlineTag].filter(Boolean).join(" · ") || undefined)
        : undefined;
      const mobileWaitingLine = workerRow && narrow
        ? (waitingLines?.get(s.key)
          ?? (hasChildWaiting ? branchWaitingLineByRoot.get(s.key) : undefined)
          ?? (view?.phase === "decide" && view.dispatch?.question ? view.dispatch.question : undefined)
          ?? (view?.phase === "error" ? (detail ? `出错了：${detail}` : "出错了：上一轮执行出错") : undefined)
          ?? (waiting && detail ? detail : undefined))
        : undefined;
      return <SessionRow
        sessionKey={s.key}
        engine={s.engine}
        title={rowTitle}
        tone={tone}
        status={status}
        waiting={waiting}
        asked={asked}
        place={place}
        layoutDVariant={options?.layoutDVariant}
        layoutDMuted={Boolean(options?.layoutDMuted)}
        layoutDBrief={layoutDBrief}
        layoutDProjectName={layoutDProjectName}
        layoutDDeviceTag={layoutDDeviceTag}
        mainProgress={mainProgress}
        remoteDeviceName={options?.remoteDeviceName}
        accountName={accountName}
        isWorker={workerRow}
        hasBinding={Boolean(binding)}
        workerRole={workerRole}
        childStatus={childStatus}
        mobileWaitingLine={mobileWaitingLine}
        detail={detail}
        hasChildWaiting={hasChildWaiting}
        snippet={snippet}
        timeText={timeText}
        attentionPhase={effectiveView?.phase}
        attentionCounted={Boolean(effectiveView?.counted)}
        dispatchReworkCount={effectiveView?.dispatch?.reworkCount}
        selected={selectedKey === s.key}
        historyStyle={Boolean(options?.historyStyle)}
        depth={depth}
        childCount={childCount}
        historyCount={historyCount}
        isOpen={isOpen}
        filterActive={filter}
        guidesKey={options?.guides?.length ? options.guides.join(",") : ""}
        narrow={narrow}
        editingTitle={editing?.key === s.key && editing.slot === "tree" ? editing.title : null}
        menuOpen={menu?.row.key === s.key}
        draggable={Boolean(options?.draggable)}
        dragging={Boolean(options?.dragging)}
        dragDevice={options?.dragDevice ?? ""}
        dragProject={options?.dragProject ?? ""}
        dragParent={options?.dragParent ?? null}
        canSpacePeek={spacePeek}
        handlers={rowHandlers}
      />;
  }
  const checkout = useCallback((s:CliSessionView) => review?.checkouts?.[s.cwd] ?? {
    project:s.cwd, worktree:s.cwd, branch:s.gitBranch?.trim()
  }, [review]);
  // A selected historical worker may be shown at depth zero, but is still a child.
  const isUnread = useCallback((s: CliSessionView) =>
    isUnreadResult(attention?.byKey.get(s.key)?.phase) && !workerBinding(s.key) && !isChildSession(s, meta(s.key)),
  [attention, workerBinding, meta]);
  /** Worth showing without opening history: live, recent, or the open session. */
  const current = useCallback((s: CliSessionView, nowMs: number) => {
    const shown = askedSession(s, pending?.get(s.key) || 0);
    const view = attention?.byKey.get(s.key);
    return s.key === selectedKey || Boolean(view?.counted) || isUnread(s) || (shown.online && (shown.state === "running" || shown.state === "waiting")) || nowMs - s.lastActivityAt <= RECENT_MS;
  }, [pending, attention, selectedKey, isUnread]);
  const actions:Record<Action,string>={rename:"重命名",fork:"创建分支",archive:"归档会话",delete:"删除会话"};
  /** What a search looks at without asking the computers: names, folders, harness, role and branch. */
  const haystack=useCallback((s:CliSessionView,project:{label:string;root:string})=>{
    const binding=workerBinding(s.key);
    const leadDeviceId=binding?parseCliKey(binding.run.leadKey)?.deviceId:undefined;
    const remoteDevName=leadDeviceId&&leadDeviceId!==s.deviceId?deviceDisplayName(deviceOf(s.deviceId)):undefined;
    return [label(s),s.projectName,project.label,project.root,s.cwd,AGENT_LABEL[s.engine],checkout(s).worktree,checkout(s).branch,binding?.worker.role,binding?.worker.name,binding?.run.title,remoteDevName].filter(Boolean).join(" ");
  },[workerBinding,label,checkout,deviceOf]);
  // A visible result can be acknowledged as soon as it opens. Keep that row
  // selectable in the same filter until the user moves on.
  const held = useRef<{ key: CliSessionKey; filter: AttentionFilter } | null>(null);
  const heldFilterKey = activeFilter && selectedKey && held.current?.key === selectedKey && held.current.filter === activeFilter.id
    ? selectedKey : null;
  const matchesStatus = useCallback((key: CliSessionKey) => !activeFilter || activeFilter.matches(attention?.byKey.get(key)?.phase)
    || key === heldFilterKey, [activeFilter, attention, heldFilterKey]);
  useLayoutEffect(() => {
    // Internal state updates (e.g. async content search) while hidden still see stale selectedKey props;
    // keep the row recorded on click until the directory becomes active again.
    if (!activeRef.current) return;
    held.current = activeFilter && selectedKey && matchesStatus(selectedKey) ? { key: selectedKey, filter: activeFilter.id } : null;
  });
  // Old task names resolve to their run's reports, even when the native key now has another title.
  const historyByLead = useMemo(() => {
    if (!teams || archived || activeFilter) return undefined;
    if (!query) return teams.historyByLead;
    const matches = new Map<CliSessionKey, typeof teams.runs>();
    for (const [key, runs] of teams.historyByLead) {
      const hits = runs.filter(run => matchesTerms(run.title, query) || run.workers.some(worker =>
        matchesTerms([run.title, worker.title, worker.role, worker.name, worker.cwd, AGENT_LABEL[worker.engine]].join(" "), query)));
      if (hits.length) matches.set(key, hits);
    }
    return matches;
  }, [teams, archived, activeFilter, query]);
  function renderTeamHistory(key: CliSessionKey, depth: number) {
    const history = historyByLead?.get(key);
    if (!history?.length) return null;
    const indent = depth ? treeIndent(depth + 1, narrow) - 11 : undefined;
    return <TeamHistory key={"team-history:" + key} runs={history} deviceById={deviceById} indent={indent}/>;
  }
  const found=useCallback((s:CliSessionView,project:{label:string;root:string})=>matchesStatus(s.key) && (!query||contentHits.has(s.key)||historyByLead?.has(s.key)||matchesTerms(haystack(s,project),query)),[matchesStatus,query,contentHits,historyByLead,haystack]);
  // The device may publish an unlabelled new session before the fork response identifies it.
  const visibleDuringFork=useCallback((s:CliSessionView)=>!forking || forking.known.has(s.key) ||
    s.deviceId!==forking.parent.deviceId || s.engine!==forking.parent.engine || s.cwd!==forking.parent.cwd ||
    (forking.key ? s.key!==forking.key || forkReady : !!meta(s.key)?.parent && meta(s.key)?.parent!==forking.parent.key),[forking,forkReady,meta]);
  const isFailedWorker=useCallback((s:CliSessionView)=>{const binding=workerBinding(s.key);return !!binding && !isWorkerVisible(binding.worker);},[workerBinding]);
  const eligible=useCallback((agents:DeviceGroup["agents"])=>agents.flatMap(a=>a.sessions).filter(visibleDuringFork).filter(s=>!meta(s.key)?.deleted && meta(s.key)?.kind!=="side" && !s.sideOf && !isFailedWorker(s)),[visibleDuringFork,meta,isFailedWorker]);
  // Group the branch in its root's project without changing any row's device or working directory.
  const groupProjects = useCallback((rows: readonly CliSessionView[], roots = indexRows(rows).roots) =>
    projectGroups(rows.filter(row => roots.has(row.key)), undefined, row => {
      const root = roots.get(row.key)!;
      return projectOf(root, review?.checkouts?.[root.cwd]?.project);
    }), [review, indexRows]);
  /** Project-level hide/show flips every session of the matched project(s) in one batch. */
  function setProjectsHidden(device:string,keys:readonly string[],hidden:boolean){
    const group=groups.find(entry=>entry.device.id===device);
    const allProjects=group?groupProjects(eligible(group.agents)):[];
    const keySet=new Set(keys);
    const matched=allProjects.filter(project=>keySet.has(project.key)||project.members.some(member=>keySet.has(member)));
    const recordKeys=matched.length?matched.flatMap(project=>[project.key,...project.members]):[...keys];
    saveHiddenProjects(setHiddenProjects(hiddenProjects,device,recordKeys,hidden));
    const mine=matched.flatMap(project=>project.rows).filter(session=>isArchived(session)!==hidden);
    if(mine.length&&onHideProjectSessions)void onHideProjectSessions(device,mine,hidden).catch(cause=>setError(userErrorText(cause)));
  }
  // one computer that is online needs no computer row: its projects are the list
  const single=groups.length===1&&groups[0].device.online;
  const activeDeviceId=!single&&deviceFilter&&deviceById.has(deviceFilter)?deviceFilter:null;
  useLayoutEffect(() => {
    clearCopyNotice();
    return () => { copyTarget.current = null; };
  }, [selectedKey, archived, activeDeviceId, active]);
  // Resolve parent chains across all devices first. A device filter selects entire
  // branches, including descendants that actually run on another computer.
  const directory = useMemo(() => {
    const rows = groups.flatMap(({ agents }) => eligible(agents)).filter(s => isArchived(s) === archived);
    const { parents, roots } = indexRows(rows);
    const counts = new Map<string, number>();
    const byDevice = new Map<string, CliSessionView[]>();
    let total = 0;
    for (const row of rows) {
      const root = roots.get(row.key);
      if (!root) continue;
      if (root.key === row.key) {
        counts.set(root.deviceId, (counts.get(root.deviceId) ?? 0) + 1);
        total++;
      }
      const bucket = byDevice.get(root.deviceId);
      if (bucket) bucket.push(row);
      else byDevice.set(root.deviceId, [row]);
    }
    return { parents, roots, counts, byDevice, total };
  }, [groups, eligible, isArchived, archived, indexRows]);
  const scopedGroups=useMemo(
    ()=>activeDeviceId?groups.filter(g=>g.device.id===activeDeviceId):groups,
    [activeDeviceId,groups],
  );
  const allListedSessions = useMemo(() => activeDeviceId
    ? directory.byDevice.get(activeDeviceId) ?? EMPTY_SESSIONS
    : scopedGroups.flatMap(({ device }) => directory.byDevice.get(device.id) ?? EMPTY_SESSIONS),
  [activeDeviceId, directory, scopedGroups]);
  const showDeviceBar=!single&&groups.length>0&&!emptyMessage&&!archived;
  const manageDeviceId=single?groups[0].device.id:(activeDeviceId??null);
  const listedByKey=useMemo(
    ()=>new Map(allListedSessions.map(s => [s.key, s] as const)),
    [allListedSessions],
  );
  const allParents = directory.parents;
  const childParentKeys=useMemo(()=>new Set([...allParents.values()].filter((key):key is CliSessionKey=>Boolean(key))),[allParents]);
  // Use the same native rows in Recent, Directory and keyboard navigation. Run disclosures
  // are separate from the session tree, so opening one never adds a selectable session.
  const treeSessions = useMemo(() => {
    if (!teams?.historyByLead.size || archived) return allListedSessions;
    return allListedSessions.filter(session => {
      const binding = workerBinding(session.key);
      if (!binding || binding.inPrimaryGroup
        || childParentKeys.has(session.key) || teams.historyByLead.has(session.key)) return true;
      if (session.key === selectedKey || workerLiveNow(session, binding) || attention?.byKey.get(session.key)?.counted) return true;
      return filter && (Boolean(activeFilter) || contentHits.has(session.key) || !historyByLead?.has(binding.run.leadKey));
    });
  }, [teams, archived, allListedSessions, workerBinding, childParentKeys, selectedKey, workerLiveNow, attention, filter, activeFilter, contentHits, historyByLead]);
  const isChildBranchOpen = useCallback((key: CliSessionKey) =>
    filter || openedChildren.has(key), [filter, openedChildren]);
  const { childWaitingKeys, branchWaitingLineByRoot } = useMemo(() => {
    const childWaiting = new Set<CliSessionKey>();
    const branchWaitingLine = new Map<CliSessionKey, string>();
    for (const s of allListedSessions) {
      const asked = pending?.get(s.key) || 0;
      const shown = askedSession(s, asked);
      const binding = workerBinding(s.key);
      const participant = binding?.isActiveRun ? binding.worker : undefined;
      const view = attention?.byKey.get(s.key);
      const activeRun = teams?.activeRunByLead.get(s.key);
      const leadWaiting = Boolean(activeRun && isRunLive(activeRun.status) && activeWorkingWorkers(activeRun, listedByKey, pending).waiting > 0);
      const needs = asked > 0 || sessionTone(shown) === "waiting" || Boolean(participant && (participant.status === "waiting" || participant.pendingRequest)) || Boolean(view?.counted) || leadWaiting;
      if (!needs) continue;
      const ownLine = waitingLines?.get(s.key) ?? (s.state === "waiting" ? safeSidebarSummary(s.waitingFor) : undefined);
      const seen = new Set<CliSessionKey>([s.key]);
      for (let p = allParents.get(s.key); p && !seen.has(p); p = allParents.get(p)) {
        seen.add(p);
        childWaiting.add(p);
        if (ownLine && !branchWaitingLine.has(p)) branchWaitingLine.set(p, ownLine);
      }
    }
    return { childWaitingKeys: childWaiting, branchWaitingLineByRoot: branchWaitingLine };
  }, [allListedSessions, allParents, pending, waitingLines, workerBinding, attention, teams, listedByKey]);
  const filterPills=useMemo(()=>(searchOpen && !archived && attention ? ATTENTION_FILTERS
    .map(item => ({ ...item, count: allListedSessions.filter(s => item.matches(attention.byKey.get(s.key)?.phase)).length }))
    .filter(item => item.count || item.id === activeFilter?.id) : []),[searchOpen,archived,attention,allListedSessions,activeFilter?.id]);
  const directorySections=useMemo(()=>{
    if(byTime||emptyMessage)return null;
    const remembered:OrderMap={};
    const visible = new Set(treeSessions.map(session => session.key));
    const sections = scopedGroups.map(({device, agents}) => {
      const rows = directory.byDevice.get(device.id) ?? EMPTY_SESSIONS;
      const grouped = groupProjects(rows.filter(row => visible.has(row.key)), directory.roots);
      const saved=order[device.id]??[];
      if(!archived)remembered[device.id]=rememberProjects(grouped,saved);
      const projects=orderProjects(grouped,saved).map(project=>({
        project,
        parents:allParents,
      }));
      const hostedOnly = !projects.length && agents.some(agent => agent.sessions.length > 0);
      return {device,hostedOnly,grouped,saved,projects};
    });
    return {sections,remembered};
  },[byTime,emptyMessage,scopedGroups,treeSessions,directory,allParents,groupProjects,order,archived]);
  /** new projects to remember in front, per computer, once this render is on screen */
  useEffect(()=>{
    const remembered=directorySections?.remembered;
    if(!remembered)return;
    const changed=Object.entries(remembered).filter(([device,next])=>!sameList(next,order[device]??[]));
    if(changed.length)setOrder(current=>{const all={...current,...Object.fromEntries(changed)};writeOrderMap(ORDER_KEY,all);return all});
  },[directorySections,order]);
  useEffect(()=>{
    if(!pendingOrders.size)return;
    const byKey=new Map(groups.flatMap(({agents})=>agents.flatMap(a=>a.sessions.map(s=>[s.key,s.sortOrder] as const))));
    let changed=false;
    for(const [key,value] of pendingOrders){
      if(!byKey.has(key) || byKey.get(key)===value){changed=true;break}
    }
    if(changed)setPendingOrders(current=>{const next=new Map(current);for(const [key,value] of current){if(!byKey.has(key) || byKey.get(key)===value)next.delete(key)}return next});
  },[groups,pendingOrders]);
  const sessionPlace = useCallback((s: CliSessionView): MainRowPlace => {
    const baseProject = projectOf(s, review?.checkouts?.[s.cwd]?.project);
    const resolvedProjectName = byTime ? fallbackRepoProjectName(s, allowRepoFallback) : undefined;
    const project = byTime
      ? (resolvedProjectName
        ? { ...baseProject, label: resolvedProjectName, scratch: false }
        : { ...baseProject, label: "", scratch: true })
      : baseProject;
    return resolveMainRowPlace({
      project,
      online: s.online,
      device: deviceOf(s.deviceId),
      deviceCount: groups.length,
      activeDeviceId,
    });
  }, [byTime, review, allowRepoFallback, deviceOf, groups.length, activeDeviceId]);
  const sortedRecent=useMemo(
    ()=>(byTime&&!emptyMessage?[...treeSessions].sort((a,b)=>b.lastActivityAt-a.lastActivityAt):EMPTY_SESSIONS),
    [byTime,emptyMessage,treeSessions],
  );
  const flat=useMemo(()=>{
    if(!byTime||emptyMessage)return EMPTY_SESSIONS;
    if(!filter)return sortedRecent;
    return sortedRecent.filter(s=>found(s,projectOf(s,review?.checkouts?.[s.cwd]?.project)));
  },[byTime,emptyMessage,filter,sortedRecent,found,review]);
  const outline=useMemo(()=>{
    if(!byTime||emptyMessage)return null;
    return recentSessionOutline(
      treeSessions,
      flat,
      parentOf,
      key=>!isChildBranchOpen(key),
      siblings=>orderRecentChildren(siblings,pendingOrders),
    );
  },[byTime,emptyMessage,treeSessions,flat,parentOf,pendingOrders,isChildBranchOpen]);
  const layoutDNowMinute = Math.floor(now / 60_000);
  const layoutDOutline = useMemo(() => {
    if (!outline || archived) return null;
    const isWaitingSession = (s: CliSessionView) => {
      const asked = pending?.get(s.key) || 0;
      const shown = askedSession(s, asked);
      const binding = workerBinding(s.key);
      const participant = binding?.isActiveRun ? binding.worker : undefined;
      const view = attention?.byKey.get(s.key);
      const activeRun = teams?.activeRunByLead.get(s.key);
      const leadWaiting = Boolean(activeRun && isRunLive(activeRun.status) && activeWorkingWorkers(activeRun, listedByKey, pending).waiting > 0);
      return asked > 0
        || sessionTone(shown) === "waiting"
        || Boolean(participant && (participant.status === "waiting" || participant.pendingRequest))
        || view?.phase === "needs_you"
        || view?.phase === "decide"
        || view?.phase === "asked"
        || leadWaiting;
    };
    const isLiveSession = (s: CliSessionView) => {
      const view = attention?.byKey.get(s.key);
      if (view?.phase === "working" || view?.phase === "dispatched") return true;
      if (workerLiveNow(s, workerBinding(s.key))) return true;
      const activeRun = teams?.activeRunByLead.get(s.key);
      if (activeRun && isRunLive(activeRun.status)) {
        const counts = activeWorkingWorkers(activeRun, listedByKey, pending);
        if (counts.working > 0 || counts.waiting > 0) return true;
      }
      return false;
    };
    const isError = (s: CliSessionView) =>
      attention?.byKey.get(s.key)?.phase === "error" || s.briefKind === "error";
    const isOpen = (s: CliSessionView) => s.briefKind === "open";
    const byParent = new Map<CliSessionKey, CliSessionView[]>();
    for (const session of allListedSessions) {
      const parent = allParents.get(session.key);
      if (!parent) continue;
      const kids = byParent.get(parent);
      if (kids) kids.push(session);
      else byParent.set(parent, [session]);
    }
    const hasDescendant = (rootKey: CliSessionKey, predicate: (s: CliSessionView) => boolean) => {
      const stack = [rootKey];
      const seen = new Set<CliSessionKey>();
      while (stack.length) {
        const key = stack.pop()!;
        if (seen.has(key)) continue;
        seen.add(key);
        const kids = byParent.get(key);
        if (!kids) continue;
        for (const kid of kids) {
          if (predicate(kid)) return true;
          stack.push(kid.key);
        }
      }
      return false;
    };
    return buildProjectOverviewLayout(outline, {
      isWaiting: (root, entries) =>
        entries.some((e) => isWaitingSession(e.session)) || hasDescendant(root.key, isWaitingSession),
      isLive: (root, entries) =>
        entries.some((e) => isLiveSession(e.session)) || hasDescendant(root.key, isLiveSession),
      isUnread,
      isError,
      isOpen,
      titleOf: label,
      allowRepoFallback,
      now: Date.now(),
    });
  }, [outline, archived, pending, workerBinding, attention, teams, listedByKey, workerLiveNow, allListedSessions, allParents, label, allowRepoFallback, layoutDNowMinute, isUnread]);
  sectionSigRef.current = `${byTime ? (layoutDOutline ? `d:${layoutDOutline.nowBranches.length}:${layoutDOutline.groups.length}:${layoutDOutline.otherBranches.length}:${expandedGroups.size}` : "flat") : "dir"}:${Number(showDeviceBar)}:${Number(searchOpen)}:${filterPills.length}`;
  // Keep latest session lookup & callbacks fresh for memoized SessionRow handlers.
  const allSessionsByKey = listedByKey;
  sessionsByKeyRef.current = allSessionsByKey;
  rowActionCtxRef.current = {
    narrow, activeFilter, matchesStatus, onSelect, onPeek,
    toggleChildren, edit, saveName, label, menu, setMenu, setProjectMenu, setEditing, setError,
    setSessionDrag, setSessionDrop, saving,
  };
  useEffect(() => {
    setRecentRootLimit(RECENT_ROOT_PAGE_SIZE);
  }, [byTime, activeDeviceId, archived, filter]);

  const outlineKeySet = useMemo(() => new Set(outline?.map(entry => entry.session.key) ?? []), [outline]);
  const resolveVisibleAnchor = useCallback((target: CliSessionKey | null | undefined): CliSessionKey | null => {
    if (!target) return null;
    if (outlineKeySet.has(target)) return target;
    const visited = new Set<CliSessionKey>([target]);
    let cur = allSessionsByKey.get(target);
    while (cur) {
      const parentKey = parentOf(cur);
      if (!parentKey || visited.has(parentKey)) break;
      visited.add(parentKey);
      if (outlineKeySet.has(parentKey)) return parentKey;
      cur = allSessionsByKey.get(parentKey);
    }
    return null;
  }, [outlineKeySet, allSessionsByKey, parentOf]);

  const layoutDSelectedKey = useMemo(
    () => (layoutDOutline ? (resolveVisibleAnchor(selectedKey) ?? selectedKey) : null),
    [layoutDOutline, resolveVisibleAnchor, selectedKey],
  );
  const visibleOverview = useMemo(
    () =>
      layoutDOutline
        ? resolveVisibleOverview(layoutDOutline, {
          expandedKeys: expandedGroups,
          showAll: filter || archived,
          selectedKey: layoutDSelectedKey,
          allowRepoFallback,
        })
        : null,
    [layoutDOutline, expandedGroups, filter, archived, layoutDSelectedKey, allowRepoFallback],
  );

  const protectedOutlineKeys = useMemo(() => {
    if (!byTime || filter || !outline?.length) return [] as CliSessionKey[];
    const out: CliSessionKey[] = [];
    const candidates = narrow
      ? [editing?.key, menu?.row.key]
      : [pendingScrollKeyRef.current, selectedKey, editing?.key, menu?.row.key];
    for (const raw of candidates) {
      const resolved = resolveVisibleAnchor(raw);
      if (resolved && !out.includes(resolved)) out.push(resolved);
    }
    return out;
  }, [narrow, byTime, filter, outline, selectedKey, editing?.key, menu?.row.key, resolveVisibleAnchor]);

  const recentPagination = useMemo(() => {
    if (!byTime || !outline) return null;
    if (layoutDOutline || filter) {
      return {
        restItems: outline,
        effectiveLimit: recentRootLimit,
        remainingRoots: 0,
      };
    }
    const sliced = sliceOutlineByRoots(outline, recentRootLimit, protectedOutlineKeys);
    return {
      restItems: sliced.visible,
      effectiveLimit: sliced.effectiveLimit,
      remainingRoots: sliced.remainingRoots,
    };
  }, [byTime, outline, layoutDOutline, filter, recentRootLimit, protectedOutlineKeys]);

  const remainingRecentRoots = recentPagination?.remainingRoots ?? 0;
  const effectiveRecentLimit = recentPagination?.effectiveLimit ?? recentRootLimit;

  useEffect(() => {
    if (!active || !byTime || filter || remainingRecentRoots <= 0) return;
    const sentinel = moreSentinelRef.current;
    if (!sentinel || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setRecentRootLimit((current) => Math.max(current, effectiveRecentLimit) + RECENT_ROOT_PAGE_SIZE);
        }
      },
      { root: findScrollContainer(listRef.current), rootMargin: "240px 0px" },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [active, byTime, filter, remainingRecentRoots, effectiveRecentLimit]);

  // One-shot scroll-into-view when an external selection / keyboard step mounts its target or ancestor on desktop.
  useEffect(() => {
    if (!active || narrow) return;
    const pendingTarget = pendingScrollKeyRef.current;
    if (!pendingTarget) return;
    const anchor = byTime ? resolveVisibleAnchor(pendingTarget) : pendingTarget;
    if (!anchor) return;
    const container = listRef.current;
    if (!container) return;
    const rows = container.querySelectorAll<HTMLElement>("[data-session-key]");
    for (const el of rows) {
      if (el.dataset.sessionKey === anchor) {
        pendingScrollKeyRef.current = null;
        el.scrollIntoView?.({ block: "nearest" });
        break;
      }
    }
  }, [active, narrow, byTime, selectedKey, effectiveRecentLimit, outline, resolveVisibleAnchor]);

  // Pure data-driven keyboard order (full un-truncated outline in Recent mode, actual folded tree in Directory mode).
  const visibleOrder = useMemo<CliSessionKey[]>(() => {
    if (emptyMessage) return [];
    const seen = new Set<CliSessionKey>();
    const add = (key: CliSessionKey) => { if (!seen.has(key)) seen.add(key); };
    if (byTime) {
      if (!outline) return [];
      if (visibleOverview) {
        for (const branch of visibleOverview.visibleBranches) {
          for (const entry of branch.entries) add(entry.session.key);
        }
        return [...seen];
      }
      for (const entry of outline) add(entry.session.key);
      return [...seen];
    }
    if (!directorySections) return [];
    const nowMs = Date.now();
    for (const { device, projects } of directorySections.sections) {
      const hideDeviceHeader = single || showDeviceBar || !!activeDeviceId;
      if (!(hideDeviceHeader || filter || !closed.has(device.id))) continue;
      for (const { project, parents } of projects) {
        const entries = project.rows;
        const id = JSON.stringify([device.id, project.key]);
        const hits = entries.filter(s => found(s, project));
        const matched = new Set(hits.map(s => s.key));
        for (const { key } of hits) for (let p = parents.get(key); p && !matched.has(p); p = parents.get(p)) matched.add(p);
        const visible = entries.filter(s => matched.has(s.key));
        if (!visible.length) continue;
        if (!(filter || !closed.has(id))) continue;
        const keep = !filter && !archived ? foldHistory(visible, parents, s => current(s, nowMs)) : null;
        const shown = keep && !earlier.has(id) ? visible.filter(s => keep.has(s.key)) : visible;
        const childCounts = new Map<CliSessionKey, number>();
        const byParent = new Map<CliSessionKey | null, CliSessionView[]>();
        for (const s of shown) {
          const owner = parents.get(s.key);
          if (owner === undefined) continue;
          if (owner) childCounts.set(owner, (childCounts.get(owner) ?? 0) + 1);
          const bucket = byParent.get(owner);
          if (bucket) bucket.push(s); else byParent.set(owner, [s]);
        }
        const walk = (parent: CliSessionKey | null, depth: number, ancestors: Set<string>) => {
          const siblings = (byParent.get(parent) ?? EMPTY_SESSIONS).filter(s => !ancestors.has(s.key));
          for (const s of orderSessions(siblings, pendingOrders)) {
            add(s.key);
            if (childCounts.has(s.key) && isChildBranchOpen(s.key) && depth < 24) {
              walk(s.key, depth + 1, new Set([...ancestors, s.key]));
            }
          }
        };
        walk(null, 0, new Set());
      }
    }
    return [...seen];
  }, [emptyMessage, byTime, outline, visibleOverview, directorySections, single, showDeviceBar, activeDeviceId, filter, closed, found, archived, current, earlier, isChildBranchOpen, pendingOrders]);

  useLayoutEffect(() => {
    const prev = activeBeforeCommitRef.current;
    if (prev && prev.isConnected && listRef.current?.contains(prev) && document.activeElement !== prev && (document.activeElement === document.body || document.activeElement === null)) {
      prev.focus({ preventScroll: true });
    }
    const layoutSig = `${sectionSigRef.current}|${effectiveRecentLimit}|${visibleOrder.join(",")}`;
    if (previousLayoutSig.current !== null && previousLayoutSig.current !== layoutSig) {
      window.dispatchEvent(new Event(SESSION_LIST_LAYOUT_EVENT));
    }
    previousLayoutSig.current = layoutSig;
    if (!onVisibleOrder) return;
    if (previousOrder.current && sameList(previousOrder.current, visibleOrder)) return;
    previousOrder.current = visibleOrder;
    onVisibleOrder(visibleOrder);
  });

  function renderOutlineNodes(
    items: readonly OutlineEntry[],
    layoutDOpts?: { variant: "now" | "default" | "compact"; muted?: boolean; showProjectName?: boolean },
  ): ReactNode[] {
    const out: ReactNode[] = [];
    const histories: Array<{ depth: number; node: ReactNode }> = [];
    for (const { session, childCount, depth, guides } of items) {
      // The recent outline is flat. Insert history after the last visible descendant.
      while (histories.length && histories[histories.length - 1]!.depth >= depth) out.push(histories.pop()!.node);
      const creatingChild = forking?.parent.key === session.key && !forkReady;
      const totalChildren = childCount + Number(creatingChild);
      const binding = workerBinding(session.key);
      const historyStyle = depth > 0 && Boolean(binding) && !binding!.isActiveRun;
      const root = directory.roots.get(session.key);
      const remoteDeviceName = root && root.deviceId !== session.deviceId
        ? deviceDisplayName(deviceOf(session.deviceId)) : undefined;
      out.push(
        <div key={session.key} className="na-node">
          {row(session, depth === 0 ? sessionPlace(session) : undefined, {
            childCount: totalChildren,
            depth,
            guides,
            historyStyle,
            layoutDVariant: depth === 0 ? layoutDOpts?.variant : undefined,
            layoutDMuted: depth === 0 ? Boolean(layoutDOpts?.muted) : undefined,
            layoutDShowProjectName: depth === 0 ? Boolean(layoutDOpts?.showProjectName) : undefined,
            remoteDeviceName,
          })}
        </div>,
      );
      if (creatingChild && isChildBranchOpen(session.key)) {
        const placeholderDepth = depth + 1;
        const placeholderGuides = childCount > 0 && placeholderDepth <= 4 ? [...guides, placeholderDepth] : guides;
        out.push(
          <div key={`fork:${session.key}`} className="na-node">
            <div className="cli-row" data-level={placeholderDepth} data-end={!childCount && !guides.length ? "1" : undefined} role="status" aria-label="正在创建分支"
              style={{ "--tree-indent": String(treeIndent(placeholderDepth, narrow)) + "px" } as CSSProperties}>
              {placeholderGuides.map(level =>
                <span className="na-tree-guide" aria-hidden key={level}
                  style={{ insetInlineStart: treeIndent(level, narrow) - 11, top: level === placeholderDepth ? "var(--tree-joint)" : 0 }} />)}
              <div className="cli-row-main"><LoaderCircle className="na-busy-icon" size={14}/><span className="cli-row-title">{forking.title}</span></div>
            </div>
          </div>,
        );
      }
      if (isChildBranchOpen(session.key)) {
        const history = renderTeamHistory(session.key, depth);
        if (history) histories.push({ depth, node: history });
      }
    }
    while (histories.length) out.push(histories.pop()!.node);
    return out;
  }
  const canCopyCommunicationId = Boolean(menu && communicationId(listedByKey.get(menu.row.key)));
  const menuHeight = (onPeek || onPin ? 320 : 265) + (canCopyCommunicationId ? 40 : 0);
  const menuTop = menu ? Math.max(5, Math.min(menu.y, innerHeight - menuHeight)) : 0;
  const menuActions: Action[] = !menu || (!review && !wbActions) ? []
    : archived ? ["delete"] : isWorker(menu.row) ? ["rename", "archive", "delete"] : ["rename", "fork", "archive", "delete"];
  const updateDeviceStripMask=()=>{
    const strip=deviceStripRef.current;
    if(!strip)return;
    const max=strip.scrollWidth-strip.clientWidth;
    if(max<=1){strip.style.maskImage="";strip.style.webkitMaskImage="";return}
    const left=strip.scrollLeft>2, right=strip.scrollLeft<max-2;
    const mask=left&&right
      ?"linear-gradient(90deg,transparent 0,#000 28px,#000 calc(100% - 28px),transparent 100%)"
      :left?"linear-gradient(90deg,transparent 0,#000 28px,#000 100%)"
      :"linear-gradient(90deg,#000 0,#000 calc(100% - 28px),transparent 100%)";
    strip.style.maskImage=mask;strip.style.webkitMaskImage=mask;
  };
  useEffect(()=>{if(active&&showDeviceBar)updateDeviceStripMask()},[active,showDeviceBar,groups.length]);
  const taskEntry = tasks && <button type="button" className="na-tasks-entry" aria-pressed={tasks.selected} onClick={tasks.open}>
      <FeltTaskMark size={20}/><span>任务</span>
      {narrow && attention && attention.needsYou > 0
        ? <small className="na-tasks-count" data-waiting="1">{attention.needsYou} 待处理</small>
        : attention && attention.needsYou > 0
          ? <small className="na-tasks-count" data-waiting="1">{attention.needsYou}</small>
          : tasks.count > 0 && <small className="na-tasks-count" aria-label={tasks.count+" 项进行中"}>{narrow ? `${tasks.count} 项进行中` : tasks.count}</small>}
      <ChevronRight size={narrow ? 16 : 13} aria-hidden/>
    </button>;
  const layoutDNowKeys = useMemo(
    () => (layoutDOutline ? new Set(layoutDOutline.nowBranches.map((branch) => branch.root.key)) : null),
    [layoutDOutline],
  );
  const hoverCardModel = useMemo(() => {
    if (!hoverCard || narrow || !active || menu || projectMenu || dialog || editing) return null;
    const s = allSessionsByKey.get(hoverCard.key);
    if (!s || isWorker(s)) return null;
    const view = attention?.byKey.get(s.key);
    const asked = pending?.get(s.key) || 0;
    const shown = askedSession(s, asked);
    const baseTone = sessionTone(shown);
    const waiting = asked > 0 || baseTone === "waiting";
    const tone = waiting ? "waiting" : baseTone;
    const team = teams?.activeRunByLead.get(s.key);
    const counts = team ? activeWorkingWorkers(team, listedByKey, pending) : undefined;
    const teamWorkers = team ? visibleTeamWorkers(team.workers) : undefined;
    const teamProgress: MainRowTeamCounts | undefined = team && counts
      ? {
        status: team.status,
        working: counts.working,
        waiting: counts.waiting,
        done: teamWorkers ? teamWorkers.filter((w) => w.status === "reported").length : 0,
        total: teamWorkers ? teamWorkers.length : 0,
      }
      : undefined;
    const hasChildWaiting = Boolean(counts?.waiting) || childWaitingKeys.has(s.key);
    const rowTitle = label(s);
    const directWaitingLine = waitingLines?.get(s.key) ?? (hasChildWaiting ? branchWaitingLineByRoot.get(s.key) : undefined);
    const progress = resolveMainRowProgress({
      title: rowTitle,
      tone,
      waiting,
      asked,
      waitingFor: s.waitingFor,
      waitingLine: directWaitingLine,
      hasChildWaiting,
      attention: view,
      team: teamProgress,
      brief: s.brief,
      lastSummary: s.lastSummary,
    });
    const childSessions = treeSessions
      .filter((entry) => allParents.get(entry.key) === s.key)
      .map((entry) => ({ key: entry.key, title: label(entry), state: entry.state }));
    const timeText = byTime && s.lastActivityAt > 1_000_000_000_000 ? formatRelativeTime(s.lastActivityAt, now) : "";
    const isLayoutDNow = Boolean(layoutDNowKeys?.has(s.key));
    return buildHoverCardModel({
      session: s,
      title: rowTitle,
      place: sessionPlace(s),
      timeText,
      progress,
      waitingLine: directWaitingLine,
      attention: view,
      teamWorkers,
      childSessions,
      ...(isLayoutDNow
        ? {
          useActiveWorkerBrief: true,
          sessionsByKey: listedByKey,
          pending,
        }
        : {}),
    });
  }, [hoverCard, narrow, active, menu, projectMenu, dialog, editing, allSessionsByKey, isWorker, attention, pending, teams, listedByKey, childWaitingKeys, label, waitingLines, branchWaitingLineByRoot, treeSessions, allParents, byTime, now, sessionPlace, layoutDNowKeys]);

  return <nav ref={listRef} className="cli-list" aria-label="Agent 会话">
    {!archived&&onCreate?<button type="button" className="na-new-session" onClick={onCreate}><Plus size={15}/><span>新建会话</span></button>:null}
    {timeline && <button type="button" className="na-timeline-entry" aria-pressed={timeline.selected} onClick={timeline.open}>
      <ChartGantt size={15} aria-hidden/><span>时间线</span>{timeline.waiting > 0 && <small className="timeline-count" aria-label={timeline.waiting+" 个等你处理"}>{timeline.waiting}</small>}
    </button>}
    {archived && taskEntry}
    {narrow && !searchOpen ? <h1 className="phone-title">{archived ? "已归档" : "Agent"}</h1> : null}
    {searchOpen ? (
      <div className="phone-dir-toolbar na-nav-tools is-searching">
        <label className="phone-inline-search">
          <Search size={14}/>
          <input ref={searchRef} aria-label="搜索会话" value={searchText} placeholder="搜索会话标题或内容" onChange={e=>setFilter(e.target.value)} onKeyDown={e=>{if(e.key==="Escape"){e.stopPropagation();closeSearch()}}}/>
          {searchText?<button type="button" className="phone-inline-search-clear" aria-label="清除搜索" onClick={()=>{setFilter("");searchRef.current?.focus()}}><X size={12}/></button>:null}
        </label>
        <button type="button" className="phone-inline-search-cancel" onClick={closeSearch}>取消</button>
      </div>
    ) : (
      <div className="na-nav-tools">{!archived && taskEntry ? taskEntry : <strong>{archived?"已归档":byTime?"最近":"目录"}</strong>}
        <span className="na-nav-icons">
          {!archived && attention && attention.unread > 0 && onReadAll ?
            <button type="button" className="icon-button na-nav-icon na-read-all" aria-label="全部已读" title="全部已读" onClick={onReadAll}><CheckCheck size={15}/></button> : null}
          {!archived ? <div className="na-mode-seg" role="group" aria-label="列表视图">
            <button type="button" aria-pressed={byTime} onClick={()=>setByTimeMode(true)}>最近</button>
            <button type="button" aria-pressed={!byTime} onClick={()=>setByTimeMode(false)}>目录</button>
          </div> : null}
          <button type="button" className="icon-button na-nav-icon" aria-pressed={searchOpen} aria-label="搜索会话" title="搜索会话" onClick={()=>{setSearchOpen(true);setTimeout(()=>searchRef.current?.focus())}}><Search size={narrow ? 19 : 16}/></button>
        </span>
      </div>
    )}
    {showDeviceBar && <div ref={deviceStripRef} className="na-device-pills" role="group" aria-label="按设备筛选"
      onScroll={updateDeviceStripMask}
      onWheel={e=>{
        const strip=e.currentTarget;
        if(strip.scrollWidth<=strip.clientWidth)return;
        if(Math.abs(e.deltaY)>Math.abs(e.deltaX)){e.preventDefault();strip.scrollLeft+=e.deltaY;updateDeviceStripMask()}
      }}
      onPointerDown={e=>{
        if(e.pointerType==="mouse"&&e.button!==0)return;
        stripDragRef.current={startX:e.clientX,startLeft:e.currentTarget.scrollLeft,moved:false};
      }}
      onPointerMove={e=>{
        const drag=stripDragRef.current;
        if(!drag)return;
        const dx=e.clientX-drag.startX;
        if(!drag.moved&&Math.abs(dx)>4){drag.moved=true;e.currentTarget.classList.add("is-dragging");try{e.currentTarget.setPointerCapture?.(e.pointerId)}catch{/* unsupported */}}
        if(drag.moved){e.currentTarget.scrollLeft=drag.startLeft-dx;updateDeviceStripMask()}
      }}
      onPointerUp={e=>{
        const drag=stripDragRef.current;stripDragRef.current=null;
        if(drag?.moved){e.currentTarget.classList.remove("is-dragging");suppressStripClickRef.current=Date.now()+120;try{e.currentTarget.releasePointerCapture?.(e.pointerId)}catch{/* unsupported */}}
      }}
      onPointerCancel={e=>{
        const drag=stripDragRef.current;stripDragRef.current=null;
        if(drag?.moved)e.currentTarget.classList.remove("is-dragging");
      }}
      onClickCapture={e=>{if(Date.now()<suppressStripClickRef.current){e.preventDefault();e.stopPropagation()}}}>
      <button type="button" aria-pressed={activeDeviceId===null} onClick={()=>setDeviceFilter(null)}><span>全部</span><small>{directory.total}</small></button>
      {groups.map(({device})=>{
        const count=directory.counts.get(device.id)??0;
        return <button key={device.id} type="button" aria-pressed={activeDeviceId===device.id} onClick={()=>setDeviceFilter(device.id)}>
          <i className="na-device-dot" data-online={device.online?"1":"0"} aria-hidden/>
          <span>{device.name}</span>
          <small>{count}</small>
        </button>;
      })}
    </div>}
    {filterPills.length > 0 && <div className="na-attention-filters" role="group" aria-label="按状态筛选"
      onKeyDown={event => { if (event.key === "Escape") { setStatusFilter(null); searchRef.current?.focus(); } }}>
      {filterPills.map(item => <button key={item.id} type="button" data-filter={item.id} aria-pressed={activeFilter?.id === item.id}
        onClick={() => setStatusFilter(current => current === item.id ? null : item.id)}>
        <span>{item.label}</span><small>{item.count}</small>
      </button>)}
    </div>}
    {emptyMessage ? <div className="cli-empty" role="status">{emptyMessage}</div> : byTime?<div className="na-flat">{outline && recentPagination ? (() => {
      const flatNodes: ReactNode[] = [];
      if (visibleOverview) {
        if (visibleOverview.nowBranches.length > 0) {
          flatNodes.push(
            <section key="__d:now" className="na-d-now" aria-label="现在">
              <div className="na-d-now-head">现在</div>
              <div className="na-d-rows">
                {visibleOverview.nowBranches.flatMap((branch) =>
                  renderOutlineNodes(branch.entries, { variant: "now" }),
                )}
              </div>
            </section>,
          );
        }
        for (const visibleGroup of visibleOverview.groups) {
          const { group, primaryBranches, expandedBranches, foldedCount, expanded, showFoldToggle } = visibleGroup;
          flatNodes.push(
            <section key={`__d:grp:${group.key}`} className="na-d-group" data-project-group={group.name}>
              <div className="na-d-group-head">
                <span className="na-d-group-name">{group.name}</span>
                {group.openCount > 0 ? (
                  <span className="na-d-group-open">{group.openCount} 件没做完</span>
                ) : null}
              </div>
              <div className="na-d-rows">
                {primaryBranches.flatMap((branch) =>
                  renderOutlineNodes(branch.entries, { variant: "default" }),
                )}
                {showFoldToggle ? (
                  <button
                    type="button"
                    className="na-d-fold-toggle"
                    aria-expanded={expanded}
                    onClick={() => toggleExpandedGroup(group.key)}
                  >
                    {expanded ? <ChevronDown size={13} aria-hidden/> : <ChevronRight size={13} aria-hidden/>}
                    <span>{expanded ? `收起另外 ${expandedBranches.length} 个` : `另外 ${foldedCount} 个`}</span>
                  </button>
                ) : null}
                {expandedBranches.length > 0
                  ? expandedBranches.flatMap((branch) =>
                    renderOutlineNodes(
                      branch.entries,
                      {
                        variant: branch.duplicateTitle ? "default" : "compact",
                        muted: true,
                      },
                    ),
                  )
                  : null}
              </div>
            </section>,
          );
        }
        const { other } = visibleOverview;
        if (other.visibleBranches.length > 0 || other.showFoldToggle) {
          flatNodes.push(
            <section key="__d:other" className="na-d-group na-d-other">
              {other.primaryBranches.length > 0 ? (
                <div className="na-d-rows">
                  {other.primaryBranches.flatMap((branch) =>
                    renderOutlineNodes(
                      branch.entries,
                      {
                        variant: "default",
                        showProjectName: true,
                      },
                    ),
                  )}
                </div>
              ) : null}
              {other.showFoldToggle ? (
                <button
                  type="button"
                  className="na-d-fold-toggle na-d-other-toggle"
                  aria-expanded={other.expanded}
                  onClick={() => toggleExpandedGroup(OTHER_GROUP_KEY)}
                >
                  {other.expanded ? <ChevronDown size={13} aria-hidden/> : <ChevronRight size={13} aria-hidden/>}
                  <span>其他 · {other.expanded ? other.expandedBranches.length : other.foldedCount} 个</span>
                </button>
              ) : null}
              {other.expandedBranches.length > 0 ? (
                <div className="na-d-rows">
                  {other.expandedBranches.flatMap((branch) =>
                    renderOutlineNodes(
                      branch.entries,
                      {
                        variant: branch.duplicateTitle ? "default" : "compact",
                        muted: true,
                        showProjectName: true,
                      },
                    ),
                  )}
                </div>
              ) : null}
            </section>,
          );
        }
      } else {
        flatNodes.push(...renderOutlineNodes(recentPagination.restItems));
      }
      return flatNodes;
    })() : null}
      {remainingRecentRoots > 0 ? <div ref={moreSentinelRef} className="na-more-sentinel">
        <button type="button" className="na-older" onClick={() => setRecentRootLimit(current => Math.max(current, effectiveRecentLimit) + RECENT_ROOT_PAGE_SIZE)}>
          <ChevronDown size={13}/><span>显示更多（剩余 {remainingRecentRoots}）</span>
        </button>
      </div> : null}
      {!flat.length&&!archived?<p className="cli-empty">{filter?"没有匹配的会话":<>{groups.length===1||activeDeviceId?"这台电脑上还没有会话":"电脑上还没有会话"}{onCreate?<button type="button" className="text-button cli-empty-action" onClick={()=>activeDeviceId?onNew(activeDeviceId):onCreate()}>新建会话</button>:null}</>}</p>:null}
    </div>:directorySections?.sections.map(({device,hostedOnly,grouped,saved,projects})=>{
      const hideDeviceHeader=single||showDeviceBar||!!activeDeviceId;
      if(showDeviceBar && !activeDeviceId && hostedOnly && directory.total > 0)return null;
      return <section className="cli-device" key={device.id} data-single={hideDeviceHeader||undefined}>{hideDeviceHeader?null:<header>{twist(device.id,device.name)}<Monitor size={15}/><strong>{device.name}</strong><small className={device.online?"na-online":undefined}>{device.online?"在线":device.wakeable?"休眠":"离线"}</small><button className="icon-button" aria-label={"管理 "+device.name+" 的项目"} title="管理项目" aria-haspopup="dialog" onClick={()=>setManaging(device.id)}><AlignJustify size={15}/></button></header>}
      {!projects.length&&!archived&&!filter&&(hideDeviceHeader||!closed.has(device.id))?<p className="cli-empty">这台电脑上还没有会话{device.online||device.wakeable?<button type="button" className="text-button cli-empty-action" onClick={()=>onNew(device.id)}>新建会话</button>:null}</p>:null}
      {(hideDeviceHeader||filter||!closed.has(device.id))&&projects.map(({project,parents})=>{
        const entries=project.rows;
        const id=JSON.stringify([device.id,project.key]);
        const hits=entries.filter(s=>found(s,project));
        // a match shows its whole path up to the top
        const matched=new Set(hits.map(s=>s.key));
        for(const {key} of hits)for(let p=parents.get(key);p&&!matched.has(p);p=parents.get(p))matched.add(p);
        const visible=entries.filter(s=>matched.has(s.key));if(!visible.length)return null;
        // history folds away unless searching or looking at the archive
        const keep=!filter&&!archived?foldHistory(visible,parents,s=>current(s,now)):null;
        const olderCount=keep?visible.filter(s=>!keep.has(s.key)).length:0;
        const open=earlier.has(id);
        const shown=keep&&!open?visible.filter(s=>keep.has(s.key)):visible;
        // projects reorder by dragging their folder row; the scratch group stays last
        const movable=!project.scratch&&!filter&&!archived;
        const dropHere=drag?.device===device.id&&drag.key!==project.key&&drop?.key===project.key;
        return <div className="na-project" key={id} data-drop={dropHere?(drop.after?"after":"before"):undefined}
          onDragOver={movable&&drag?.device===device.id?e=>{e.preventDefault();e.dataTransfer.dropEffect="move";const box=e.currentTarget.getBoundingClientRect();const after=e.clientY>box.top+Math.min(box.height,31)/2;if(drop?.key!==project.key||drop.after!==after)setDrop({key:project.key,after})}:undefined}
          onDrop={movable&&drag?.device===device.id?e=>{e.preventDefault();const full=[...rememberProjects(grouped,saved)];if(!full.includes(drag.key))full.unshift(drag.key);saveOrder(device.id,moveProject(full,drag.key,project.key,!!drop?.after));setDrag(null);setDrop(null)}:undefined}>
          <div className="na-folder" draggable={movable} data-dragging={drag?.key===project.key&&drag.device===device.id?"1":undefined}
            onDragStart={movable?e=>{e.dataTransfer.effectAllowed="move";e.dataTransfer.setData("text/plain",project.label);setDrag({device:device.id,key:project.key})}:undefined}
            onDragEnd={()=>{setDrag(null);setDrop(null)}}>
            {twist(id,project.label)}<strong title={project.roots.length>1?project.roots.join("\n"):project.root||project.label}>{project.label}</strong>
            {!single&&!activeDeviceId?<small className="na-folder-dev">· {device.name}{device.online?"":device.wakeable?" (休眠)":" (离线)"}</small>:null}
            {closed.has(id)&&!filter?<small className="na-folder-count">{visible.length}</small>:null}
            {!project.scratch&&project.root?<button type="button" className="icon-button na-folder-new" aria-label={"在 "+project.label+" 中新建会话"} title="新建会话" onClick={()=>onNew(device.id,project.root)}><Plus size={14}/></button>:null}
            <button type="button" className="icon-button na-project-more" aria-label={project.label+" 的项目操作"} title="项目操作" aria-haspopup="menu" aria-expanded={projectMenu?.device===device.id&&projectMenu.key===project.key} onClick={e=>{e.stopPropagation();if(!activeRef.current||(narrow&&Date.now()<menuDismissGuard.current))return;if(projectMenu?.device===device.id&&projectMenu.key===project.key){setProjectMenu(null);return}trigger.current=e.currentTarget;const b=e.currentTarget.getBoundingClientRect();setProjectMenu({device:device.id,key:project.key,label:project.label,x:b.right,y:b.bottom})}}><Ellipsis size={15}/></button></div>{filter||!closed.has(id)?<div className="na-branch">{sessions(shown,parents,null,0,new Set(),{deviceId:device.id,projectKey:project.key})}
          {olderCount>0?<button type="button" className="na-older" aria-expanded={open} onClick={()=>toggleEarlier(id)}>{open?<ChevronDown size={13}/>:<ChevronRight size={13}/>}<span>更早 {olderCount}</span></button>:null}
        </div>:null}</div>
      })}</section>
    })}
    {!byTime && !filter && !archived && !emptyMessage && manageDeviceId ? (
      <button type="button" className="na-manage-projects-link" onClick={()=>setManaging(manageDeviceId)}>
        <span>管理项目</span><ChevronRight size={14} aria-hidden/>
      </button>
    ) : null}
    {archived && !emptyMessage && !allListedSessions.length ? <p className="cli-empty">没有已归档的会话</p> : null}
    {review && !archived && !filter && <details className="na-harness-samples" open>
      <summary><ChevronRight size={13}/>Harness 图标示例<small>{Object.keys(HARNESS_SAMPLES).length}</small></summary>
      <ul>{Object.entries(HARNESS_SAMPLES).map(([id,label])=><li key={id}><HarnessMark agentId={id} size="sm"/><span>{label}</span></li>)}</ul>
    </details>}
    {archived && !review && wbActions ? (
      <button type="button" className="text-button na-archive-toggle na-worker-history-toggle" onClick={() => setWorkerHistoryOpen(true)}>
        <ArchiveRestore size={14} aria-hidden="true" />
        <span>{workerHistoryText("workerHistory.entry")}</span>
      </button>
    ) : null}
    {review||wbActions?<button className="text-button na-archive-toggle" onClick={()=>{setStatusFilter(null);setArchived(!archived)}}><Archive size={14}/>{archived?"返回会话目录":"已归档"}</button>:null}
    {active&&menu&&createPortal(<div className="na-menu" ref={menuRef} role="menu" aria-label="会话操作" onKeyDown={focusMenuItem}
      onBlur={e=>{if(e.relatedTarget && !e.currentTarget.contains(e.relatedTarget) && !trigger.current?.contains(e.relatedTarget))setMenu(null)}}
      style={{left:Math.max(8,Math.min(menu.x,innerWidth-198)),top:menuTop,
        maxHeight:Math.max(0, innerHeight-menuTop-5), overflowY:"auto"}}>
      <small>{AGENT_LABEL[menu.row.engine]}</small>
      {onPeek && !isLaunchKey(menu.row.key) && <button type="button" role="menuitem" onClick={() => {
        const anchor = trigger.current;
        setMenu(null);
        onPeek(menu.row.key, anchor);
      }}><Eye size={14}/>速览</button>}
      {onPin && !archived && !isLaunchKey(menu.row.key) && <button type="button" role="menuitem" onClick={() => {
        setMenu(null);
        onPin(menu.row.key);
      }}><Pin size={14}/>在右侧打开</button>}
      {attention && onCancelDispatch && !archived && !isLaunchKey(menu.row.key) && <DispatchMenuItems
        view={attention.byKey.get(menu.row.key)} sessionKey={menu.row.key} onCancelDispatch={onCancelDispatch}
        close={() => { setMenu(null); trigger.current?.focus(); }}/>}
      {(review||wbActions)&&archived?(()=>{
        const dev=deviceOf(menu.row.deviceId);
        const legacyHiddenOnly=menu.row.hidden&&!menu.row.archived&&!ownRow(menu.row.key)?.archived;
        const manageBlocked=!review&&!legacyHiddenOnly&&!!dev&&(!dev.online||!dev.cliAgents?.features?.includes("sessionManage"));
        const manageHint=!dev?.online?"电脑离线":"电脑端版本过旧，升级后可用";
        return <button role="menuitem" disabled={manageBlocked} title={manageBlocked?manageHint:undefined} onClick={()=>{const run=review?review.run("restore",menu.row.key):wbActions!.archive(menu.row,ownRow(menu.row.key),false);void run.then(()=>setArchived(false)).catch(e=>setError(e.message));setMenu(null)}}><ArchiveRestore size={14}/>恢复会话</button>;
      })():null}
      <button type="button" role="menuitem" disabled={copyPending} onClick={()=>void copySessionId(menu.row,"native")}><Copy size={14}/>复制会话 ID</button>
      {canCopyCommunicationId && <button type="button" role="menuitem" disabled={copyPending} onClick={()=>void copySessionId(menu.row,"communication")}><MessagesSquare size={14}/>复制通信 ID</button>}
      {menuActions.map(action=>{
        const p=meta(menu.row.key)?.parent,limit=action==="fork"&&p&&meta(p)?.parent;
        const dev=deviceOf(menu.row.deviceId);
        // a real fork needs an executor that lists the engine; an older one would open a blank session
        const forkEngines=dev?.cliAgents?.forkEngines;
        const forkUnavailable=action==="fork" && (review ? menu.row.engine!=="claude" : !forkEngines?.includes(menu.row.engine));
        const manageUnavailable=(action==="archive"||action==="delete")&&!review&&!!dev&&(!dev.online||!dev.cliAgents?.features?.includes("sessionManage"));
        const unavailable=forkUnavailable||manageUnavailable;
        const forkHint=review?"测试设备未安装该 Harness":forkEngines?"该 Harness 暂不支持分支":"电脑端版本过旧，升级后可分叉会话";
        const manageHint=!dev?.online?"电脑离线":"电脑端版本过旧，升级后可用";
        const hint=forkUnavailable?forkHint:manageHint;
        const Icon=actionIcons[action];
        return <button key={action} role="menuitem" className={action==="delete"?"na-danger":""} disabled={!!limit||unavailable||(action==="fork" && !!forking)} title={unavailable?hint:undefined} onClick={()=>choose(menu.row,action,menu.slot)}><Icon size={14}/>{limit?"已达两级分支上限":actions[action]}</button>
      })}
    </div>,document.body)}
    {active&&projectMenu&&createPortal(<div className="na-menu" ref={menuRef} role="menu" aria-label="项目操作" onKeyDown={e=>{
      if(!["ArrowDown","ArrowUp","Home","End"].includes(e.key))return;
      e.preventDefault();
      const buttons=Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
      const index=buttons.indexOf(document.activeElement as HTMLButtonElement);
      const next=e.key==="Home"?0:e.key==="End"?buttons.length-1:(index+(e.key==="ArrowDown"?1:-1)+buttons.length)%buttons.length;buttons[next]?.focus();
    }} onBlur={e=>{if(e.relatedTarget && !e.currentTarget.contains(e.relatedTarget) && !trigger.current?.contains(e.relatedTarget))setProjectMenu(null)}} style={{left:Math.max(5,Math.min(projectMenu.x-140,innerWidth-198)),top:Math.max(5,Math.min(projectMenu.y,innerHeight-120))}}>
      <small>{projectMenu.label}</small>
      <button role="menuitem" onClick={()=>{setProjectsHidden(projectMenu.device,[projectMenu.key],true);setProjectMenu(null)}}><EyeOff size={14}/>隐藏项目</button>
    </div>,document.body)}
    {managing?(()=>{
      const group=groups.find(entry=>entry.device.id===managing);
      const saved=order[managing]??[];
      const hiddenList=hiddenProjectsOf(hiddenProjects,managing);
      const rawGrouped=group?groupProjects(eligible(group.agents)):[];
      const isProjectHidden=(project:typeof rawGrouped[number])=>onHideProjectSessions
        ? project.rows.length>0 && project.rows.every(isArchived)
        : hiddenList.includes(project.key)||project.members.some(member=>hiddenList.includes(member))||(project.rows.length>0 && project.rows.every(isArchived));
      const savedSet=new Set(saved);
      const isKnown=(project:typeof rawGrouped[number])=>savedSet.has(project.key)||project.members.some(member=>savedSet.has(member));
      // Unremembered hidden projects stay below visible/known ones instead of jumping to the top as "brand new".
      const visibleOrKnown=orderProjects(rawGrouped.filter(project=>!project.scratch&&(isKnown(project)||!isProjectHidden(project))),saved);
      const unrememberedHidden=rawGrouped.filter(project=>!project.scratch&&!isKnown(project)&&isProjectHidden(project)).sort((a,b)=>b.latest-a.latest||a.label.localeCompare(b.label));
      const scratchGroups=rawGrouped.filter(project=>project.scratch);
      const grouped=[...visibleOrKnown,...unrememberedHidden,...scratchGroups];
      const managed:ManagedProject[]=grouped.map(project=>({
        key:project.key,
        members:project.members,
        label:project.label,
        root:project.root,
        roots:project.roots,
        scratch:project.scratch,
        sessions:project.rows.length,
        hidden:isProjectHidden(project),
      }));
      const host=listRef.current?.closest(".cli-app");
      const themeVars:Record<string,string>={};
      if(host){
        const computed=getComputedStyle(host);
        for(const name of PM_THEME_VARS){
          const value=computed.getPropertyValue(name).trim();
          if(value)themeVars[name]=value;
        }
      }
      const dark=(document.documentElement.dataset.dark??host?.getAttribute("data-dark"))==="1";
      return <ProjectManager
        deviceName={group?.device.name??""}
        projects={managed}
        order={saved}
        themeVars={themeVars as CSSProperties}
        dark={dark}
        onReorder={next=>saveOrder(managing,next)}
        onSetHidden={(keys,next)=>setProjectsHidden(managing,keys,next)}
        onClose={()=>setManaging(null)}/>;
    })():null}
    {workerHistoryOpen?(()=>{
      const host=listRef.current?.closest(".cli-app");
      const themeVars:Record<string,string>={};
      if(host){
        const computed=getComputedStyle(host);
        for(const name of PM_THEME_VARS){
          const value=computed.getPropertyValue(name).trim();
          if(value)themeVars[name]=value;
        }
      }
      const dark=(document.documentElement.dataset.dark??host?.getAttribute("data-dark"))==="1";
      return <WorkerHistoryDialog
        open={workerHistoryOpen}
        themeVars={themeVars as CSSProperties}
        dark={dark}
        onSessionsChanged={reloadSessions}
        onClose={()=>setWorkerHistoryOpen(false)}/>;
    })():null}
    {dialog&&createPortal(<div className="modal-backdrop"><form className="modal na-dialog" role="dialog" aria-modal="true" onKeyDown={e=>{
      if(e.key!=="Tab")return;
      const controls=Array.from(e.currentTarget.querySelectorAll<HTMLElement>("button:not(:disabled),input:not(:disabled)"));
      const first=controls[0],last=controls.at(-1);if(!first||!last)return;
      if(e.shiftKey && document.activeElement===first){e.preventDefault();last.focus()}else if(!e.shiftKey && document.activeElement===last){e.preventDefault();first.focus()}
    }} aria-label={actions[dialog.action]} onSubmit={e=>{e.preventDefault();void submit()}}>
      <h3>{actions[dialog.action]}</h3><p>{AGENT_LABEL[dialog.row.engine]} · {label(dialog.row)}</p>
      <small>{review?"本次操作作用于隔离评审会话。子会话单独保留。":dialog.action==="archive"?(teams?.workerKeysByLead.get(dialog.row.key)?.length?"归档后会同步归档其协作工人会话，可在「已归档」中一起恢复。":"归档后会同步隐藏电脑上的原生会话，可在「已归档」中恢复。"):"将永久删除此会话和它通过协作创建的子会话，无法恢复。其他分支和侧聊会保留。"}</small>
      {error?<p role="alert">{error}</p>:null}
      <footer><button type="button" autoFocus onClick={dismissDialog}>关闭</button><button className={dialog.action==="delete"?"na-confirm-delete":"primary"}>{actions[dialog.action]}</button></footer>
    </form></div>,document.body)}
    {!dialog&&error?<small role="alert">{error}</small>:null}
    {active && hoverCard && hoverCardModel ? <SessionHoverCard model={hoverCardModel} anchor={hoverCard.anchor} /> : null}
    {active&&copyResult&&createPortal(<div className="image-notice" role={copyResult.result==="copied"?"status":"alert"}>
      {copyResult.result==="copied" ? `已复制${copyResult.label}` : copyResult.result==="empty" ? `${copyResult.label} 不可用` : `复制${copyResult.label} 失败`}
    </div>,listRef.current?.closest(".rk-workspace")??document.body)}
  </nav>;
}

const SessionListBody = memo(SessionListImpl, (prev, next) => {
  if (!next.active && !prev.syncWhileHidden && !next.syncWhileHidden) {
    return prev.pending === next.pending && prev.back === next.back;
  }
  const keys = Object.keys(next) as (keyof SessionListBodyProps)[];
  return keys.length === Object.keys(prev).length && keys.every(key => Object.hasOwn(prev, key) && Object.is(prev[key], next[key]));
});

export function SessionList(props: SessionListProps) {
  const active = props.active !== false;
  const activeRef = useRef(active);
  activeRef.current = active;
  const closeMenusRef = useRef<(() => void) | null>(null);
  useEffect(() => {
    if (!active) closeMenusRef.current?.();
  }, [active]);
  return <SessionListBody {...props} active={active} activeRef={activeRef} closeMenusRef={closeMenusRef} />;
}

const PM_THEME_VARS = [
  "--na-paper", "--na-inset", "--na-ink", "--na-muted", "--na-line", "--na-line-strong",
  "--na-hover", "--na-soft", "--na-accent", "--na-accent-hover", "--na-accent-solid",
  "--na-accent-solid-hover", "--na-shadow-float",
] as const;

/** One project of the manager dialog: label, root path(s), session count and whether it is hidden. */
interface ManagedProject {
  key: string;
  members: readonly string[];
  label: string;
  root: string;
  roots: readonly string[];
  scratch: boolean;
  sessions: number;
  hidden: boolean;
}

interface ActiveDrag {
  key: string;
  pointerId: number;
  grabOffset: number;
  clientY: number;
  offsetY: number;
  baseOrder: string[];
  order: string[];
}

/** Merge a reordered visible list back into the saved order so unknown saved keys are preserved. */
function mergeProjectOrder(reordered: readonly string[], saved: readonly string[]): string[] {
  const seen = new Set(reordered);
  return [...reordered, ...saved.filter((key) => !seen.has(key))];
}

/** Device-level project manager: pointer-based drag reordering (touch-friendly on Android/iOS),
 * batch hide or show, and merged-project parity with the sidebar. */
function ProjectManager({deviceName,projects,order,themeVars,dark,onReorder,onSetHidden,onClose}:{
  deviceName:string;
  projects:readonly ManagedProject[];
  order:readonly string[];
  themeVars?:CSSProperties;
  dark?:boolean;
  onReorder(next:string[]):void;
  onSetHidden(keys:string[],hidden:boolean):void;
  onClose():void;
}) {
  const [picked,setPicked]=useState<ReadonlySet<string>>(()=>new Set());
  const [dragState,setDragState]=useState<{key:string;offsetY:number;order:string[]}|null>(null);
  const listRef=useRef<HTMLDivElement>(null);
  const selectAllRef=useRef<HTMLInputElement>(null);
  const rowRefs=useRef(new Map<string,HTMLDivElement>());
  const dragRef=useRef<ActiveDrag|null>(null);
  const scrollRaf=useRef<number|null>(null);
  const savedOrderRef=useRef(order);
  savedOrderRef.current=order;
  const onReorderRef=useRef(onReorder);
  onReorderRef.current=onReorder;

  // Drop selections for projects that disappeared from the list.
  useEffect(()=>{
    const valid=new Set(projects.map(project=>project.key));
    setPicked(current=>{
      let changed=false;
      for(const key of current)if(!valid.has(key)){changed=true;break}
      if(!changed)return current;
      const next=new Set<string>();
      for(const key of current)if(valid.has(key))next.add(key);
      return next;
    });
  },[projects]);

  useEffect(()=>{
    const onKey=(e:KeyboardEvent)=>{if(e.key==="Escape")onClose()};
    document.addEventListener("keydown",onKey);
    return ()=>document.removeEventListener("keydown",onKey);
  },[onClose]);

  const displayedProjects=useMemo(()=>{
    if(!dragState)return projects;
    const byKey=new Map(projects.map(project=>[project.key,project]));
    const ordered:ManagedProject[]=[];
    for(const key of dragState.order){
      const item=byKey.get(key);
      if(item&&!item.scratch){ordered.push(item);byKey.delete(key)}
    }
    for(const item of projects)if(byKey.has(item.key))ordered.push(item);
    return ordered;
  },[projects,dragState]);

  const stopAutoScroll=()=>{
    if(scrollRaf.current!==null){cancelAnimationFrame(scrollRaf.current);scrollRaf.current=null}
  };

  const updateDragAt=(clientY:number)=>{
    const active=dragRef.current;
    if(!active)return;
    active.clientY=clientY;
    const curIndex=active.order.indexOf(active.key);
    const draggedEl=rowRefs.current.get(active.key);
    if(curIndex<0||!draggedEl)return;
    const naturalBox=(key:string)=>{
      const el=rowRefs.current.get(key);
      if(!el)return null;
      const rect=el.getBoundingClientRect();
      const top=key===active.key?rect.top-active.offsetY:rect.top;
      return {top,height:rect.height,bottom:top+rect.height,mid:top+rect.height/2};
    };
    const curBox=naturalBox(active.key);
    if(!curBox)return;
    let target=curIndex;
    while(target<active.order.length-1){
      const nextBox=naturalBox(active.order[target+1]);
      if(!nextBox||clientY<=nextBox.mid)break;
      target++;
    }
    while(target>0){
      const prevBox=naturalBox(active.order[target-1]);
      if(!prevBox||clientY>=prevBox.mid)break;
      target--;
    }
    let nextUntransformedTop=curBox.top;
    let nextOrder=active.order;
    if(target!==curIndex){
      const targetBox=naturalBox(active.order[target]);
      if(targetBox){
        const shift=target>curIndex?targetBox.bottom-curBox.bottom:targetBox.top-curBox.top;
        nextUntransformedTop=curBox.top+shift;
      }
      nextOrder=[...active.order];
      const [moved]=nextOrder.splice(curIndex,1);
      nextOrder.splice(target,0,moved);
      active.order=nextOrder;
    }
    const offsetY=clientY-active.grabOffset-nextUntransformedTop;
    active.offsetY=offsetY;
    setDragState({key:active.key,offsetY,order:nextOrder});
  };

  const stepAutoScroll=()=>{
    const active=dragRef.current;
    const list=listRef.current;
    if(!active||!list){scrollRaf.current=null;return}
    const rect=list.getBoundingClientRect();
    const edge=36;
    let delta=0;
    if(active.clientY<rect.top+edge&&list.scrollTop>0){
      delta=-Math.ceil(((rect.top+edge-active.clientY)/edge)*8);
    }else if(active.clientY>rect.bottom-edge&&list.scrollTop+list.clientHeight<list.scrollHeight){
      delta=Math.ceil(((active.clientY-(rect.bottom-edge))/edge)*8);
    }
    if(delta!==0){
      list.scrollTop+=delta;
      updateDragAt(active.clientY);
      scrollRaf.current=requestAnimationFrame(stepAutoScroll);
    }else{
      scrollRaf.current=null;
    }
  };

  const finishDrag=(commit:boolean)=>{
    stopAutoScroll();
    const active=dragRef.current;
    dragRef.current=null;
    setDragState(null);
    if(commit&&active&&!sameList(active.baseOrder,active.order)){
      onReorderRef.current(mergeProjectOrder(active.order,savedOrderRef.current));
    }
  };

  useEffect(()=>{
    const onMove=(e:PointerEvent)=>{
      const active=dragRef.current;
      if(!active||e.pointerId!==active.pointerId)return;
      e.preventDefault();
      updateDragAt(e.clientY);
      if(scrollRaf.current===null)scrollRaf.current=requestAnimationFrame(stepAutoScroll);
    };
    const onUp=(e:PointerEvent)=>{
      const active=dragRef.current;
      if(!active||e.pointerId!==active.pointerId)return;
      finishDrag(true);
    };
    const onCancel=(e:PointerEvent)=>{
      const active=dragRef.current;
      if(!active||e.pointerId!==active.pointerId)return;
      finishDrag(false);
    };
    window.addEventListener("pointermove",onMove,{passive:false});
    window.addEventListener("pointerup",onUp);
    window.addEventListener("pointercancel",onCancel);
    return ()=>{
      stopAutoScroll();
      window.removeEventListener("pointermove",onMove);
      window.removeEventListener("pointerup",onUp);
      window.removeEventListener("pointercancel",onCancel);
    };
  },[]);

  function startDrag(e:ReactPointerEvent<HTMLButtonElement>,key:string){
    if(e.pointerType==="mouse"&&e.button!==0)return;
    const rowEl=rowRefs.current.get(key);
    if(!rowEl)return;
    e.preventDefault();
    e.stopPropagation();
    try{e.currentTarget.setPointerCapture?.(e.pointerId)}catch{/* unsupported in some environments */}
    const baseOrder=projects.filter(project=>!project.scratch).map(project=>project.key);
    const rect=rowEl.getBoundingClientRect();
    dragRef.current={
      key,
      pointerId:e.pointerId,
      grabOffset:e.clientY-rect.top,
      clientY:e.clientY,
      offsetY:0,
      baseOrder,
      order:baseOrder,
    };
    setDragState({key,offsetY:0,order:baseOrder});
  }

  function nudgeOrder(key:string,delta:-1|1){
    const base=projects.filter(project=>!project.scratch).map(project=>project.key);
    const index=base.indexOf(key);
    const nextIndex=index+delta;
    if(index<0||nextIndex<0||nextIndex>=base.length)return;
    const next=[...base];
    const [moved]=next.splice(index,1);
    next.splice(nextIndex,0,moved);
    onReorder(mergeProjectOrder(next,order));
  }

  function toggle(key:string){
    setPicked(current=>{
      const next=new Set(current);
      if(next.has(key))next.delete(key);
      else next.add(key);
      return next;
    });
  }

  const allPicked=projects.length>0&&picked.size===projects.length;
  const somePicked=picked.size>0&&picked.size<projects.length;
  useEffect(()=>{if(selectAllRef.current)selectAllRef.current.indeterminate=somePicked},[somePicked]);
  function toggleAll(){
    if(allPicked)setPicked(new Set());
    else setPicked(new Set(projects.map(project=>project.key)));
  }

  const pickedProjects=projects.filter(project=>picked.has(project.key));
  const pickedVisible=pickedProjects.filter(project=>!project.hidden);
  const pickedHidden=pickedProjects.filter(project=>project.hidden);

  return createPortal(<div className="modal-backdrop na-pm-backdrop" data-dark={dark?"1":undefined} onPointerDown={e=>{if(e.target===e.currentTarget)onClose()}}>
    <div className="modal na-project-manager" style={themeVars} role="dialog" aria-modal="true" aria-label="管理项目">
      <header className="na-pm-head">
        <div className="na-pm-title">
          <h3>管理项目</h3>
          {deviceName?<span className="na-pm-device" title={deviceName}>{deviceName}</span>:null}
        </div>
        <button type="button" className="na-pm-close" aria-label="关闭管理项目" onClick={onClose}><X size={16}/></button>
      </header>
      {projects.length>0?<div className="na-pm-toolbar">
        <label className="na-pm-select-all">
          <input ref={selectAllRef} type="checkbox" checked={allPicked} onChange={toggleAll} aria-label="全选项目"/>
          <span>全选</span>
        </label>
        <span className="na-pm-summary">{picked.size?`已选 ${picked.size} / ${projects.length}`:`${projects.length} 个项目`}</span>
      </div>:null}
      <div className="na-pm-list" ref={listRef} data-dragging-list={dragState?"1":undefined}>
        {displayedProjects.map(project=>{
          const isDragging=dragState?.key===project.key;
          const isPicked=picked.has(project.key);
          const title=project.roots.length>1?project.roots.join("\n"):project.root||project.label;
          return <div key={project.key}
            ref={el=>{if(el)rowRefs.current.set(project.key,el);else rowRefs.current.delete(project.key)}}
            className="na-pm-row"
            data-pm-key={project.key}
            data-hidden={project.hidden||undefined}
            data-picked={isPicked||undefined}
            data-dragging={isDragging||undefined}
            draggable={false}
            style={isDragging?{transform:`translate3d(0, ${dragState.offsetY}px, 0)`}:undefined}
            onClick={()=>{if(!dragRef.current)toggle(project.key)}}>
            {project.scratch?<span className="na-pm-grip is-empty" aria-hidden="true"/>:<button
              type="button"
              className="na-pm-grip"
              draggable={false}
              aria-label={"拖动调整 "+project.label+" 的顺序"}
              title="按住拖动排序"
              onContextMenu={e=>e.preventDefault()}
              onClick={e=>e.stopPropagation()}
              onPointerDown={e=>startDrag(e,project.key)}
              onKeyDown={e=>{
                if(e.key==="ArrowUp"){e.preventDefault();nudgeOrder(project.key,-1)}
                else if(e.key==="ArrowDown"){e.preventDefault();nudgeOrder(project.key,1)}
              }}><GripVertical size={15}/></button>}
            <input type="checkbox" checked={isPicked} onClick={e=>e.stopPropagation()} onChange={()=>toggle(project.key)} aria-label={"选择 "+project.label}/>
            <span className="na-pm-name" title={title}>{project.label}</span>
            <span className="na-pm-meta">
              {project.hidden?<span className="na-pm-flag" data-tone="hidden">已隐藏</span>:null}
              <small className="na-pm-count" aria-label={project.sessions+" 个会话"}>{project.sessions}</small>
            </span>
          </div>;
        })}
        {!projects.length?<p className="cli-empty">这台电脑还没有项目</p>:null}
      </div>
      <footer className="na-pm-footer">
        <div className="na-pm-actions">
          <button type="button" className="na-pm-btn" disabled={!pickedVisible.length} onClick={()=>{onSetHidden(pickedVisible.map(project=>project.key),true);setPicked(new Set())}}><EyeOff size={14}/><span>{pickedVisible.length?`隐藏 (${pickedVisible.length})`:"隐藏"}</span></button>
          <button type="button" className="na-pm-btn" disabled={!pickedHidden.length} onClick={()=>{onSetHidden(pickedHidden.map(project=>project.key),false);setPicked(new Set())}}><Eye size={14}/><span>{pickedHidden.length?`显示 (${pickedHidden.length})`:"显示"}</span></button>
        </div>
        <button type="button" className="na-pm-btn na-pm-done" onClick={onClose}>完成</button>
      </footer>
    </div>
  </div>,document.body);
}
