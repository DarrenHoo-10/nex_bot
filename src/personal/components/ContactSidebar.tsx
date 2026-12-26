import { messagePreviewText } from "../../../shared/public-errors";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import { GroupContacts } from "../GroupContacts";
import { AssistantActions } from "./AssistantActions";
import { Fragment, memo, useCallback, useEffect, useMemo, useRef, useState, type FocusEvent, type PointerEvent, type ReactNode } from "react";
import { FeltLibraryMark } from "./FeltLibraryMark";
import { FeltTaskMark } from "./FeltTaskMark";
import { ChevronRight, Plus, Search, X } from "lucide-react";
import { SidebarToggleIcon } from "./SidebarToggleIcon";
import { BrandMark } from "./BrandMark";
import { appearanceOf, companionState, firstCreatedBotId } from "../avatars/appearance";
import { AgentAvatar as Avatar } from "./AgentAvatar";
import { agentModeAvailable, busyJob, desktop, str, taskPhrase, type Job, type RecordRow, type State } from "../api";
import { collaborationState, jobEngines } from "../bot-collaborations";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import { messagePreview } from "../message-media";
import { botApprovalSince, formatBotApprovalLine } from "../cli-agents/waiting-queue";

import { ConversationSearch, SEARCH_LIST_ID, type ConversationMatch, type SearchKeys } from "./ConversationSearch";
import { RollText, useHoverLens } from "../ui/motion";

const MAX_SIDEBAR_JOBS = 2;

export function ContactJobRows({
  ownerName,
  jobs,
  onOpenJob,
  onOpenOwner,
}: {
  ownerName: string;
  jobs?: readonly BotCollaboration[];
  onOpenJob?(item: BotCollaboration): void;
  onOpenOwner(): void;
}) {
  if (!jobs || jobs.length === 0) return null;
  const shown = jobs.slice(0, MAX_SIDEBAR_JOBS);
  const more = jobs.length - shown.length;
  return (
    <div className="contact-jobs" role="group" aria-label={`${ownerName} 进行中的活`}>
      {shown.map((job) => {
        const state = collaborationState(job);
        const engines = jobEngines(job, 2);
        return (
          <button
            type="button"
            key={job.id}
            className="contact-job"
            data-tone={state.tone}
            aria-label={`${ownerName}，${job.title}，${state.label}`}
            onClick={() => onOpenJob?.(job)}
          >
            {engines.length ? (
              <span className="contact-job-marks" aria-hidden="true">
                {engines.map((engine) => <HarnessMark key={engine} agentId={engine} size="sm" />)}
              </span>
            ) : null}
            <em className="contact-job-title">{job.title}</em>
            <span className="contact-job-state">{state.label}</span>
          </button>
        );
      })}
      {more > 0 ? (
        <button
          type="button"
          className="contact-job is-more"
          aria-label={`${ownerName} 还有 ${more} 件进行中的活`}
          onClick={onOpenOwner}
        >
          还有 {more} 件
        </button>
      ) : null}
    </div>
  );
}

interface Props {
  onAction:(id:string,action:"delete"|"reset_memory")=>void;
  state: Pick<State, "bots" | "tasks" | "jobs" | "approvals" | "todoSummary"> & {
    sync: Pick<State["sync"], "coreId" | "bootId" | "privacyEpoch">;
  };
  selectedId: string; page: string; search: string | null; pinned: string[];
  bottomBar?: ReactNode; userName: string; connected: boolean; open: boolean; collapsed: boolean; visible: boolean;
  /** Desktop main navigation: Bot | Agent at the top and the account row at the bottom. */
  modeSwitch?(compact: boolean): ReactNode; accountBar?: ReactNode | ((compact: boolean) => ReactNode);
  /** Dot indicator on the collapsed expand button when hidden items need attention. */
  railBadge?: boolean; railBadgeTone?: "bot" | "agent";
  onSearch(value: string | null): void; onSelect(id: string): void; onPage(page: string): void;
  onExternalDevice?(botId: string, anchor: HTMLElement): void;
  onSearchResult(match: ConversationMatch): void;
  groupId?: string; onGroup?(id: string, seq?: number): void; onCreateMenu?(): void;
  /** What the Agents of each Bot, or of `group:<id>`, are doing, and whether they wait for the user. */
  work?: ReadonlyMap<string, { text: string; wait: boolean }>;
  /** Open collaborations grouped by Bot id or `group:<id>`, shown indented below the row. */
  jobsByOwner?: ReadonlyMap<string, BotCollaboration[]>;
  onOpenCollaboration?(item: BotCollaboration): void;
  onCreate(): void; onClose(): void; onToggle(): void;
  /** NexAgent mode: the session list and "new session" take the place of the contacts */
  agent?: AgentSidebarSlot;
}
export interface AgentSidebarSlot { list: ReactNode; compactList?: ReactNode; onCreate(): void; }
const modes = agentModeAvailable;
const ended = new Set(["succeeded", "failed", "cancelled", "rejected"]);
function time(value: string | number | null | undefined) {
  if (!value) return "";
  const date = new Date(Number(value));
  return date.toDateString() === new Date().toDateString() ? date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" }) : date.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
}
export function indexContactActivity({ tasks, jobs, approvals }: Pick<State, "tasks" | "jobs" | "approvals">) {
  const chats = new Map<RecordRow["id"], RecordRow>();
  const background = new Map<RecordRow["id"], Job>();
  const pending = new Set<RecordRow["id"]>();
  const approvalLines = new Map<RecordRow["id"], { since: number; line: string }>();
  for (const task of tasks) {
    if (task.origin === "owner" && !ended.has(str(task.status)) && Number(task.external_group) !== 1 && !chats.has(task.bot_id)) {
      chats.set(task.bot_id, task);
    }
  }
  for (const job of jobs ?? []) {
    if (!job.externalGroup && busyJob(job) && !background.has(job.botId)) background.set(job.botId, job);
  }
  for (const approval of approvals) {
    if (Number(approval.external_group) === 1) continue;
    pending.add(approval.bot_id);
    const since = botApprovalSince(approval);
    const prev = approvalLines.get(approval.bot_id);
    if (!prev || since < prev.since) {
      approvalLines.set(approval.bot_id, { since, line: formatBotApprovalLine(approval) });
    }
  }
  return { chats, background, pending, approvalLines };
}

export const ContactSidebar = memo(function ContactSidebar(props: Props) {
  const { state, selectedId, page, pinned, collapsed } = props;
  const [peeking, setPeeking] = useState(false);
  const suppressHover = useRef(false);
  const enterTimer = useRef<number | null>(null);
  const leaveTimer = useRef<number | null>(null);
  const clearPeekTimers = useCallback(() => {
    if (enterTimer.current !== null) { window.clearTimeout(enterTimer.current); enterTimer.current = null; }
    if (leaveTimer.current !== null) { window.clearTimeout(leaveTimer.current); leaveTimer.current = null; }
  }, []);
  useEffect(() => {
    if (!collapsed) {
      clearPeekTimers();
      suppressHover.current = false;
      setPeeking(false);
    }
  }, [collapsed, clearPeekTimers]);
  useEffect(() => () => clearPeekTimers(), [clearPeekTimers]);
  useEffect(() => {
    if (!collapsed || !peeking) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
      if (aside.current?.contains(document.activeElement) && document.activeElement?.tagName === "INPUT") return;
      clearPeekTimers();
      setPeeking(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [collapsed, peeking, clearPeekTimers]);
  const railCollapsed = collapsed && !peeking;
  const unifiedToolbar = !railCollapsed;
  const searchOpen = props.search !== null;
  const search = props.search ?? "";
  const searchInput = useRef<HTMLInputElement>(null);
  const searchKeys = useRef<SearchKeys>(null), [activeResult, setActiveResult] = useState<string>();
  const aside = useRef<HTMLElement>(null), lens = useRef<HTMLSpanElement>(null);
  useHoverLens(aside, lens, ".contact-item, .cli-row, .conversation-search-result");
  useEffect(() => { if (unifiedToolbar && searchOpen) searchInput.current?.focus(); }, [unifiedToolbar, searchOpen]);
  const closeSearch = () => props.onSearch(null);
  const handleToggle = () => {
    clearPeekTimers();
    if (!collapsed) {
      suppressHover.current = true;
      setPeeking(false);
    } else {
      suppressHover.current = false;
      setPeeking(false);
    }
    props.onToggle();
  };
  const handlePointerEnter = (event: PointerEvent<HTMLElement>) => {
    if (event.pointerType === "touch") return;
    if (leaveTimer.current !== null) { window.clearTimeout(leaveTimer.current); leaveTimer.current = null; }
    if (!collapsed || peeking || suppressHover.current) return;
    if (enterTimer.current !== null) window.clearTimeout(enterTimer.current);
    enterTimer.current = window.setTimeout(() => {
      enterTimer.current = null;
      if (!suppressHover.current) setPeeking(true);
    }, 110);
  };
  const hasOpenPortalMenu = () => Boolean(document.querySelector(".acct-menu, .na-menu, .assistant-menu"));
  const handlePointerLeave = (event: PointerEvent<HTMLElement>) => {
    if (event.pointerType === "touch") return;
    if (enterTimer.current !== null) { window.clearTimeout(enterTimer.current); enterTimer.current = null; }
    suppressHover.current = false;
    if (!collapsed || !peeking) return;
    if (aside.current?.contains(document.activeElement) && document.activeElement?.tagName === "INPUT") return;
    if (hasOpenPortalMenu()) return;
    if (leaveTimer.current !== null) window.clearTimeout(leaveTimer.current);
    leaveTimer.current = window.setTimeout(() => {
      leaveTimer.current = null;
      if (!aside.current?.matches(":hover") && !hasOpenPortalMenu()) setPeeking(false);
    }, 200);
  };
  const handleBlur = (_event: FocusEvent<HTMLElement>) => {
    if (!collapsed || !peeking) return;
    queueMicrotask(() => {
      if (!aside.current) return;
      if (aside.current.contains(document.activeElement) || aside.current.matches(":hover") || hasOpenPortalMenu()) return;
      if (leaveTimer.current !== null) window.clearTimeout(leaveTimer.current);
      leaveTimer.current = window.setTimeout(() => {
        leaveTimer.current = null;
        if (!aside.current?.matches(":hover") && !hasOpenPortalMenu()) setPeeking(false);
      }, 180);
    });
  };
  const contacts = state.bots;
  const summary = state.todoSummary;
  const agentMode = modes && (page === "cli" || Boolean(props.agent));
  const create = agentMode && props.agent ? { label: "新建会话", run: props.agent.onCreate } : { label: props.onCreateMenu ? "新建" : "添加助手", run: props.onCreateMenu ?? props.onCreate };
  const appearances = useMemo(() => {
    const firstId = firstCreatedBotId(contacts);
    return new Map(contacts.map(bot => [bot.id, appearanceOf(bot, firstId)]));
  }, [contacts]);
  const { chats, background, pending, approvalLines } = useMemo(() => indexContactActivity(state), [state.tasks, state.jobs, state.approvals]);
  const groups = useMemo(() => {
    const ids = new Set(pinned);
    const top: RecordRow[] = [], rest: RecordRow[] = [];
    for (const bot of contacts) (ids.has(str(bot.id)) ? top : rest).push(bot);
    return [{ title: "置顶", items: top }, { title: "我的助手", items: rest }];
  }, [contacts, pinned]);
  const toggleLabel = collapsed ? (peeking ? "固定展开左栏" : "展开左栏") : "收起左栏";
  const accountNode = typeof props.accountBar === "function" ? props.accountBar(railCollapsed) : props.accountBar;
  return <>
    {props.open && <button className="sidebar-scrim" aria-label="关闭联系人列表" onClick={props.onClose}/>}
    {collapsed && peeking ? <div className="rail-peek-scrim" aria-hidden="true" onClick={() => { clearPeekTimers(); setPeeking(false); }}/> : null}
    <aside
      ref={aside}
      className={`contact-sidebar glass ${props.open ? "is-open" : ""}`}
      data-collapsed={collapsed || undefined}
      data-rail-collapsed={railCollapsed ? "1" : undefined}
      data-peeking={collapsed && peeking ? "1" : undefined}
      aria-label="联系人与导航"
      onPointerEnter={handlePointerEnter}
      onPointerLeave={handlePointerLeave}
      onBlur={handleBlur}
    >
      <span ref={lens} className="hover-lens" aria-hidden="true"/>
      {props.modeSwitch ? <div className="workspace-brand side-switch">
        <button type="button" className="icon-button rail-toggle" data-peeking={collapsed && peeking ? "1" : undefined} aria-label={toggleLabel} title={`${toggleLabel} (Ctrl+B)`} aria-expanded={!railCollapsed} onClick={handleToggle}><SidebarToggleIcon direction={collapsed ? "expand" : "collapse"} size={17}/></button>
        {props.modeSwitch(railCollapsed)}
        {!railCollapsed ? <button type="button" className="icon-button sidebar-create" aria-label={create.label} title={create.label} onClick={create.run}><Plus size={18}/></button> : null}
      </div> : <div className="workspace-brand">{railCollapsed ? null : <>{agentMode ? <div className="workspace-brand-title"><BrandMark size={26} agent/><strong>NexAgent</strong></div> : desktop ? <div className="workspace-brand-title"><BrandMark size={26}/><strong>NexBot</strong></div> : <a className="workspace-home-link" href="#home" aria-label="NexBot 首页" title="返回首页"><BrandMark size={26}/><strong>NexBot</strong></a>}<button className="icon-button sidebar-dismiss" aria-label="收起联系人列表" onClick={props.onClose}><SidebarToggleIcon direction="collapse" size={17}/></button>{/* NexAgent's list has its own 新建会话 button */}{agentMode && props.agent?.list ? null : <button className="icon-button" aria-label={create.label} title={create.label} onClick={create.run}><Plus size={19}/></button>}</>}<button type="button" className="icon-button rail-toggle" data-peeking={collapsed && peeking ? "1" : undefined} aria-label={toggleLabel} title={`${toggleLabel} (Ctrl+B)`} aria-expanded={!railCollapsed} onClick={handleToggle}><SidebarToggleIcon direction={collapsed ? "expand" : "collapse"} size={17}/></button></div>}
      {railCollapsed ? <div className="rail-divider" aria-hidden="true"/> : null}
      {agentMode ? <>
      <div className="contact-groups agent-session-groups" hidden={railCollapsed || undefined}>{props.agent?.list}</div>
      {railCollapsed ? <div className="contact-groups rail-session-groups">{props.agent?.compactList}</div> : null}
      </> : <>
      {unifiedToolbar ? (
        <div className="phone-dir-toolbar">
          {searchOpen ? <>
            <label className="phone-inline-search">
              <Search size={14}/>
              <input ref={searchInput} aria-label="搜索会话记录" placeholder="搜索会话记录" maxLength={200} value={search} onChange={(event) => props.onSearch(event.target.value)}
                role="combobox" aria-autocomplete="list" aria-expanded={Boolean(search.trim())} aria-controls={search.trim() ? SEARCH_LIST_ID : undefined} aria-activedescendant={search.trim() ? activeResult : undefined}
                onKeyDown={(event) => {
                  if (event.nativeEvent.isComposing || event.keyCode === 229) return;
                  if (event.key === "Escape") { event.preventDefault(); closeSearch(); return; }
                  if (searchKeys.current?.(event.key)) event.preventDefault();
                }}/>
              {search && <button type="button" className="phone-inline-search-clear" aria-label="清空搜索" onClick={() => { props.onSearch(""); searchInput.current?.focus(); }}><X size={12}/></button>}
            </label>
            <button type="button" className="phone-inline-search-cancel" onClick={closeSearch}>取消</button>
          </> : <>
            <button type="button" className={`phone-dir-pill todo-entry ${page === "todo" ? "is-selected" : ""}`} aria-label={summary?.total ? `待办，${summary.total} 项` : "待办"} aria-current={page === "todo" ? "page" : undefined} onClick={() => props.onPage("todo")}>
              <FeltTaskMark tone="blue" size={20}/><span>待办</span>
              {summary && summary.total > 0 && <span className={summary.attention ? "contact-unread todo-count" : "todo-count"}>{summary.total > 99 ? "99+" : summary.total}</span>}
              <ChevronRight size={13} className="phone-dir-chev" aria-hidden="true"/>
            </button>
            <button type="button" className={`phone-dir-pill ${page === "library" ? "is-selected" : ""}`} aria-label="知识库" aria-current={page === "library" ? "page" : undefined} onClick={() => props.onPage("library")}>
              <FeltLibraryMark/><span>知识库</span>
              <ChevronRight size={13} className="phone-dir-chev" aria-hidden="true"/>
            </button>
            <span className="phone-dir-spacer"/>
            <button type="button" className="phone-dir-search-btn" aria-label="搜索会话记录" title="搜索会话记录" onClick={() => props.onSearch("")}><Search size={17}/></button>
          </>}
        </div>
      ) : null}
      <div className="contact-groups">
        {props.onGroup && <GroupContacts key={state.sync.coreId} work={props.work} jobsByOwner={props.jobsByOwner} onOpenCollaboration={props.onOpenCollaboration} visible={props.visible} appearances={appearances} initial={props.userName} selected={page === "groups" ? props.groupId : undefined} query={search} collapsed={railCollapsed} open={props.onGroup}/>}
        {!railCollapsed && search.trim() ? <ConversationSearch key={JSON.stringify([search.trim(),state.sync.coreId])} query={search.trim()} sync={state.sync} onSelect={props.onSearchResult} keys={searchKeys} onActive={setActiveResult}/> : <>{groups.map((group) => group.items.length ? <section key={group.title}>{railCollapsed ? null : <div className={`sidebar-section-title ${group.title === "我的助手" ? "is-default-group" : ""}`}><span>{group.title}</span></div>}{group.items.map((bot) => {
          // Working: the main chat has an unfinished non-group task, or a non-group background job is running or queued.
          const chat = chats.get(bot.id);
          const job = chat ? undefined : background.get(bot.id);
          const task = chat ?? (job ? { id: job.taskId ?? job.id, bot_id: bot.id, status: job.stage === "approval" ? "awaiting_approval" : job.stage } : undefined);
          const parts = job?.splitId ? (state.jobs ?? []).filter((entry) => entry.splitId === job.splitId && busyJob(entry)).length : 0;
          const phrase = parts > 1 ? `${parts} 份同时在做` : job ? `后台任务：${job.title}` : taskPhrase(task);
          const approvalLine = approvalLines.get(bot.id)?.line;
          const work = props.work?.get(str(bot.id));
          const ownerJobs = !railCollapsed ? props.jobsByOwner?.get(str(bot.id)) : undefined;
          const waitingWork = work?.wait ? work : undefined;
          return <Fragment key={str(bot.id)}>
            <div className="assistant-contact-row">
              <button className={`contact-item ${selectedId === bot.id && page === "agent" ? "is-selected" : ""}`} data-agent={bot.id} data-unread={Number(bot.unread_count) > 0 || undefined} data-working={!!task || undefined} title={railCollapsed ? str(bot.name) : undefined} aria-label={railCollapsed ? str(bot.name) : undefined} aria-current={selectedId === bot.id && page === "agent" ? "page" : undefined} onClick={() => props.onSelect(str(bot.id))}>
                <Avatar appearance={appearances.get(bot.id)} size={railCollapsed ? 36 : 40} animate={!!task} state={companionState(task, pending.has(bot.id), props.connected)}/><span className="contact-item-copy"><span className="contact-item-heading"><strong>{bot.name}</strong><time>{time(bot.last_message_at)}</time></span><span className="contact-item-preview"><span className={approvalLine || waitingWork ? "is-waiting" : task ? "is-working" : ""}>{approvalLine ? approvalLine : waitingWork ? `等你定：${waitingWork.text}` : task ? <RollText text={phrase}/> : messagePreview(messagePreviewText(str(bot.last_message), str(bot.last_message_kind))) || str(bot.instructions) || "开始一段对话"}</span>{Number(bot.unread_count) > 0 && <b className="contact-unread">{Number(bot.unread_count) > 99 ? "99+" : bot.unread_count}</b>}</span></span>
              </button>
              {!railCollapsed && (bot.external_linked_device_id || bot.external_platform) && props.onExternalDevice ? <button type="button" className="contact-avatar-action" aria-label={`${str(bot.name)} ${bot.external_linked_device_id ? "设备操作" : "连接状态"}`} aria-haspopup="menu" title={bot.external_linked_device_id ? "唤醒或管理云电脑" : "查看连接状态"} onClick={(e) => props.onExternalDevice?.(str(bot.id), e.currentTarget)}/> : null}
              {!railCollapsed && bot.memory_epoch!=null && <AssistantActions botId={str(bot.id)} name={str(bot.name)} start={props.onAction}/>}
            </div>
            <ContactJobRows ownerName={str(bot.name)} jobs={ownerJobs} onOpenJob={props.onOpenCollaboration} onOpenOwner={() => props.onSelect(str(bot.id))} />
          </Fragment>;
        })}</section> : null)}
        {!contacts.length && !railCollapsed && <div className="sidebar-empty">你的助手会出现在这里{<button className="text-button" onClick={props.onCreate}>创建第一个助手</button>}</div>}</> }
      </div>
      </>}
      {railCollapsed ? <button type="button" className="icon-button dock-add" aria-label={create.label} title={create.label} onClick={create.run}><Plus size={18}/></button> : null}
      {accountNode}
      {props.bottomBar}
    </aside>
  </>;
});
