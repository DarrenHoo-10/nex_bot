import { messagePreviewText } from "../../../shared/public-errors";
import { GroupContacts } from "../groups";
import { AssistantActions } from "./AssistantActions";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { BookOpen, ChevronRight, ListTodo, PanelLeftClose, PanelLeftOpen, Plus, Search, X } from "lucide-react";
import { usePhoneWidth } from "../cli-agents/use-phone-width";
import { BrandMark } from "./BrandMark";
import { companionState } from "../avatars/appearance";
import { AgentAvatar as Avatar } from "./AgentAvatar";
import { agentModeAvailable, busyJob, desktop, str, taskPhrase, type State } from "../api";
import { messagePreview } from "../message-media";

import { ConversationSearch, SEARCH_LIST_ID, type ConversationMatch, type SearchKeys } from "./ConversationSearch";
import { RollText, useHoverLens } from "../ui/motion";

interface Props {
  onAction:(id:string,action:"delete"|"reset_memory")=>void;
  state: State; selectedId: string; page: string; search: string; pinned: string[];
  bottomBar?: ReactNode; userName: string; connected: boolean; open: boolean; collapsed: boolean;
  /** Desktop main navigation: Bot | Agent at the top and the account row at the bottom. */
  modeSwitch?(compact: boolean): ReactNode; accountBar?: ReactNode;
  /** Dot indicator on the collapsed expand button when hidden items need attention. */
  railBadge?: boolean; railBadgeTone?: "bot" | "agent";
  onSearch(value: string): void; onSelect(id: string): void; onPage(page: string): void;
  onSearchResult(match: ConversationMatch): void;
  groupId?: string; onGroup?(id: string, seq?: number): void; onCreateMenu?(): void;
  onCreate(): void; onClose(): void; onToggle(): void;
  /** NexAgent mode: the session list and "new session" take the place of the contacts */
  agent?: AgentSidebarSlot;
}
export interface AgentSidebarSlot { list: ReactNode; onCreate(): void; }
const modes = agentModeAvailable;
const ended = new Set(["succeeded", "failed", "cancelled", "rejected"]);
function time(value: string | number | null | undefined) {
  if (!value) return "";
  const date = new Date(Number(value));
  return date.toDateString() === new Date().toDateString() ? date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" }) : date.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
}
export function ContactSidebar(props: Props) {
  const { state, selectedId, page, pinned, search, collapsed } = props;
  const narrow = usePhoneWidth();
  const phoneToolbar = narrow && !collapsed && !props.modeSwitch;
  const [mobileSearchOpen, setMobileSearchOpen] = useState(false);
  const searchInput = useRef<HTMLInputElement>(null), focusSearch = useRef(false);
  const searchKeys = useRef<SearchKeys>(null), [activeResult, setActiveResult] = useState<string>();
  const aside = useRef<HTMLElement>(null), lens = useRef<HTMLSpanElement>(null);
  useHoverLens(aside, lens, ".contact-item, .cli-row, .conversation-search-result");
  useEffect(() => { if (!collapsed && focusSearch.current) { focusSearch.current = false; searchInput.current?.focus(); } }, [collapsed]);
  useEffect(() => { if (phoneToolbar && mobileSearchOpen) searchInput.current?.focus(); }, [phoneToolbar, mobileSearchOpen]);
  const closeMobileSearch = () => { setMobileSearchOpen(false); props.onSearch(""); };
  const contacts = state.bots;
  const summary = state.todoSummary;
  const agentMode = modes && (page === "cli" || Boolean(props.agent));
  const create = agentMode && props.agent ? { label: "新建会话", run: props.agent.onCreate } : { label: props.onCreateMenu ? "新建" : "添加 Agent", run: props.onCreateMenu ?? props.onCreate };
  const groups = [{ title: "置顶", items: contacts.filter((bot) => pinned.includes(str(bot.id))) }, { title: "我的 Agent", items: contacts.filter((bot) => !pinned.includes(str(bot.id))) }];
  return <>
    {props.open && <button className="sidebar-scrim" aria-label="关闭联系人列表" onClick={props.onClose}/>}
    <aside ref={aside} className={`contact-sidebar glass ${props.open ? "is-open" : ""}`} data-collapsed={collapsed || undefined} aria-label="联系人与导航" aria-hidden={collapsed || undefined} inert={collapsed}>
      <span ref={lens} className="hover-lens" aria-hidden="true"/>
      {props.modeSwitch ? <div className="workspace-brand side-switch">
        {props.modeSwitch(false)}
        <button type="button" className="icon-button rail-toggle" aria-label={collapsed ? "展开左栏" : "收起左栏"} title={collapsed ? "展开左栏" : "收起左栏"} aria-expanded={!collapsed} onClick={props.onToggle}>{collapsed ? <PanelLeftOpen size={17}/> : <PanelLeftClose size={17}/>}</button>
      </div> : <div className="workspace-brand">{collapsed ? null : <>{agentMode ? <div className="workspace-brand-title"><BrandMark size={26} agent/><strong>NexAgent</strong></div> : desktop ? <div className="workspace-brand-title"><BrandMark size={26}/><strong>NexBot</strong></div> : <a className="workspace-home-link" href="#home" aria-label="NexBot 首页" title="返回首页"><BrandMark size={26}/><strong>NexBot</strong></a>}<button className="icon-button sidebar-dismiss" aria-label="收起联系人列表" onClick={props.onClose}><PanelLeftClose size={17}/></button>{/* NexAgent's list has its own 新建会话 button */}{agentMode && props.agent?.list ? null : <button className="icon-button" aria-label={create.label} title={create.label} onClick={create.run}><Plus size={19}/></button>}</>}<button type="button" className="icon-button rail-toggle" aria-label={collapsed ? "展开左栏" : "收起左栏"} title={collapsed ? "展开左栏" : "收起左栏"} aria-expanded={!collapsed} onClick={props.onToggle}>{collapsed ? <PanelLeftOpen size={17}/> : <PanelLeftClose size={17}/>}</button></div>}
      {agentMode ? <>
      {collapsed ? null : <div className="contact-groups agent-session-groups">{props.agent?.list}</div>}
      </> : <>
      {phoneToolbar ? (
        <div className="phone-dir-toolbar">
          {mobileSearchOpen || Boolean(search) ? <>
            <label className="phone-inline-search">
              <Search size={15}/>
              <input ref={searchInput} aria-label="搜索会话记录" placeholder="搜索会话记录" maxLength={200} value={search} onChange={(event) => props.onSearch(event.target.value)}
                role="combobox" aria-autocomplete="list" aria-expanded={Boolean(search.trim())} aria-controls={search.trim() ? SEARCH_LIST_ID : undefined} aria-activedescendant={search.trim() ? activeResult : undefined}
                onKeyDown={(event) => {
                  if (event.nativeEvent.isComposing || event.keyCode === 229) return;
                  if (event.key === "Escape") { event.preventDefault(); closeMobileSearch(); return; }
                  if (searchKeys.current?.(event.key)) event.preventDefault();
                }}/>
              {search && <button type="button" className="phone-inline-search-clear" aria-label="清空搜索" onClick={() => { props.onSearch(""); searchInput.current?.focus(); }}><X size={13}/></button>}
            </label>
            <button type="button" className="phone-inline-search-cancel" onClick={closeMobileSearch}>取消</button>
          </> : <>
            <button type="button" className={`phone-dir-pill ${page === "todo" ? "is-selected" : ""}`} aria-label={summary?.total ? `待办，${summary.total} 项` : "待办"} aria-current={page === "todo" ? "page" : undefined} onClick={() => props.onPage("todo")}>
              <ListTodo size={16}/><span>待办</span>
              {summary && summary.total > 0 && <span className={summary.attention ? "contact-unread todo-count" : "todo-count"}>{summary.total > 99 ? "99+" : summary.total}</span>}
              <ChevronRight size={14} className="phone-dir-chev" aria-hidden="true"/>
            </button>
            <button type="button" className="phone-dir-pill" aria-label="知识库" onClick={() => props.onPage("library")}>
              <BookOpen size={16}/><span>知识库</span>
              <ChevronRight size={14} className="phone-dir-chev" aria-hidden="true"/>
            </button>
            <span className="phone-dir-spacer"/>
            <button type="button" className="phone-dir-search-btn" aria-label="搜索会话记录" title="搜索会话记录" onClick={() => setMobileSearchOpen(true)}><Search size={19}/></button>
          </>}
        </div>
      ) : <>
      {collapsed ? <button type="button" className="sidebar-search dock-search" aria-label="搜索会话记录" title="搜索会话记录" onClick={() => { focusSearch.current = true; props.onToggle(); }}><Search size={16}/></button>
        : <div className="sidebar-search-row"><label className="sidebar-search"><Search size={15}/><input ref={searchInput} aria-label="搜索会话记录" placeholder="搜索会话记录" maxLength={200} value={search} onChange={(event) => props.onSearch(event.target.value)}
            role="combobox" aria-autocomplete="list" aria-expanded={Boolean(search.trim())} aria-controls={search.trim() ? SEARCH_LIST_ID : undefined} aria-activedescendant={search.trim() ? activeResult : undefined}
            onKeyDown={(event) => {
              // An IME's Enter picks a candidate; it is not ours.
              if (event.nativeEvent.isComposing || event.keyCode === 229) return;
              if (event.key === "Escape" && search) { event.preventDefault(); props.onSearch(""); return; }
              if (searchKeys.current?.(event.key)) event.preventDefault();
            }}/>{search && <button className="icon-button" aria-label="清空搜索" onClick={() => props.onSearch("")}><X size={13}/></button>}</label>
          {/* With the brand row gone, 新建 sits beside the search field */}
          {props.modeSwitch ? <button type="button" className="icon-button sidebar-create" aria-label={create.label} title={create.label} onClick={create.run}><Plus size={18}/></button> : null}</div>}
      <div className="directory-links">
        <button type="button" className={`contact-item todo-entry ${page === "todo" ? "is-selected" : ""}`} aria-label={summary?.total ? `待办，${summary.total} 项` : "待办"} aria-current={page === "todo" ? "page" : undefined} onClick={() => props.onPage("todo")}>
          <ListTodo size={19}/>{!collapsed && <strong>待办</strong>}
          {summary && summary.total > 0 && (!collapsed || summary.attention) && <span className={summary.attention ? "contact-unread todo-count" : "todo-count"}>{summary.total > 99 ? "99+" : summary.total}</span>}
        </button>
        <button type="button" className="contact-item todo-entry library-entry" aria-label="知识库" title={collapsed ? "知识库" : undefined} onClick={() => props.onPage("library")}><BookOpen size={19}/>{!collapsed && <strong>知识库</strong>}</button>
      </div>
      </>}
      {collapsed ? null : <div className="contact-list-label"><span>Bot</span><span>{state.bots.length}</span></div>}<div className="contact-groups">
        {props.onGroup && <GroupContacts key={`${state.sync.coreId}:${state.sync.privacyEpoch}`} state={state} initial={props.userName} selected={page === "groups" ? props.groupId : undefined} query={search} collapsed={collapsed} open={props.onGroup}/>}
        {!collapsed && search.trim() ? <ConversationSearch key={JSON.stringify([search.trim(),state.sync.coreId,state.sync.bootId,state.sync.privacyEpoch])} query={search.trim()} sync={state.sync} onSelect={props.onSearchResult} keys={searchKeys} onActive={setActiveResult}/> : <>{groups.map((group) => group.items.length ? <section key={group.title}>{collapsed ? null : <div className={`sidebar-section-title ${group.title === "我的 Agent" ? "is-default-group" : ""}`}><span>{group.title}</span></div>}{group.items.map((bot) => {
          // Working: the main chat has an unfinished task, or a background job is running or queued.
          const chat = state.tasks.find((item) => item.bot_id === bot.id && item.origin === "owner" && !ended.has(str(item.status)));
          const job = chat ? undefined : state.jobs?.find((item) => item.botId === bot.id && busyJob(item));
          const task = chat ?? (job ? { id: job.taskId ?? job.id, bot_id: bot.id, status: job.stage === "approval" ? "awaiting_approval" : job.stage } : undefined);
          const phrase = job ? `后台任务：${job.title}` : taskPhrase(task);
          return <div className="assistant-contact-row" key={str(bot.id)}><button className={`contact-item ${selectedId === bot.id && page === "agent" ? "is-selected" : ""}`} key={str(bot.id)} data-agent={bot.id} data-unread={Number(bot.unread_count) > 0 || undefined} data-working={!!task || undefined} title={collapsed ? str(bot.name) : undefined} aria-label={collapsed ? str(bot.name) : undefined} aria-current={selectedId === bot.id && page === "agent" ? "page" : undefined} onClick={() => props.onSelect(str(bot.id))}>
            <Avatar bot={bot} allBots={state.bots} size={40} animate={!!task} state={companionState(task, state.approvals.some((a) => a.bot_id === bot.id), props.connected)}/><span className="contact-item-copy"><span className="contact-item-heading"><strong>{bot.name}</strong><time>{time(bot.last_message_at)}</time></span><span className="contact-item-preview"><span className={task ? "is-working" : ""}>{task ? <RollText text={phrase}/> : messagePreview(messagePreviewText(str(bot.last_message), str(bot.last_message_kind))) || str(bot.instructions) || "开始一段对话"}</span>{Number(bot.unread_count) > 0 && <b className="contact-unread">{Number(bot.unread_count) > 99 ? "99+" : bot.unread_count}</b>}</span></span>
          </button>{!collapsed && bot.memory_epoch!=null && <AssistantActions botId={str(bot.id)} name={str(bot.name)} start={props.onAction}/>}</div>;
        })}</section> : null)}
        {!contacts.length && <div className="sidebar-empty">你的 Agent 会出现在这里{<button className="text-button" onClick={props.onCreate}>创建第一个 Agent</button>}</div>}</> }
      </div>
      </>}
      {collapsed ? <button type="button" className="icon-button dock-add" aria-label={create.label} title={create.label} onClick={create.run}><Plus size={19}/></button> : null}
      {props.accountBar}
      {props.bottomBar}
    </aside>
    {collapsed ? (
      <button
        type="button"
        className="icon-button rail-toggle rail-expand"
        aria-label="展开左栏"
        title="展开左栏 (Ctrl+B)"
        aria-expanded={false}
        data-badge-tone={props.railBadge ? (props.railBadgeTone ?? "bot") : undefined}
        onClick={props.onToggle}
      >
        <PanelLeftOpen size={17}/>
        {props.railBadge ? <i className="rail-expand-dot" aria-hidden="true"/> : null}
      </button>
    ) : null}
  </>;
}
