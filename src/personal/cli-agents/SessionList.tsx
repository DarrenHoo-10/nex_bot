import { userErrorText } from "../../lib/http-errors";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Archive, ArchiveRestore, AlignJustify, GitFork, GripVertical, LoaderCircle, Pencil, Pin, Trash2, Fingerprint, ChevronDown, ChevronRight, Clock3, Ellipsis, Eye, EyeOff, Monitor, Plus, Search, X, ChartGantt, ListChecks } from "lucide-react";
import { CompanionsMenu } from "./CompanionsMenu";
import type { CliSessionKey, CliSessionView } from "../../../shared/cli-agents";
import { AGENT_LABEL, RECENT_MS, askedSession, forkParentKey, foldHistory, hiddenProjectsOf, listTitle, matchesTerms, moveProject, orderProjects, projectGroups, projectOf, readHiddenProjects, rememberProjects, sessionStatusLabel, sessionTone, setHiddenProjects, treeParents, writeHiddenProjects, type DeviceGroup, type HiddenProjects } from "./session-model";
import { activeWorkingWorkers, isRunLive, isWorkerVisible, TEAM_RUN_STATUS_LABEL, TEAM_WORKER_STATUS_LABEL, type CliTeamRunView, type TeamIndex, type TeamWorkerBinding } from "./team";
import { searchSessions } from "./api";
import { copyText } from "../../lib/copy-text";
import {HarnessMark} from "./tokendance/HarnessMark";
import { useReview } from "./WorkbenchReview";
import type { BackStep } from "../android-back";
import { isUnreadResult, type AttentionSnapshot, type CliAttentionPhase } from "./attention";
import { AttentionStatus, focusMenuItem, OwnerAvatar, OwnerMenuItems, ResultDot, type OwnerActions } from "./SessionOwner";
import { isLaunchKey } from "./launch-key";

/** One logical-session row as the list sees it, from the review fixture or from Core. */
export interface WorkbenchMeta {
  title: string;
  parent?: CliSessionKey | null;
  kind?: "fork" | "side" | "worker";
  archived?: boolean;
  /** Core never lists a deleted row; only the review fixture carries this */
  deleted?: boolean;
  /** logical id and version, for the Core mutation routes */
  id?: string;
  version?: number;
}

/** What the list runs when no review fixture serves it: the real Core contracts. */
export interface WorkbenchActions {
  fork(parent: CliSessionView, title: string): Promise<{ key?: CliSessionKey }>;
  /** `row` is absent for a session the workbench has not touched yet */
  rename(session: CliSessionView, row: WorkbenchMeta | undefined, title: string): Promise<void>;
  archive(session: CliSessionView, row: WorkbenchMeta | undefined, archived: boolean): Promise<void>;
  remove(session: CliSessionView, row: WorkbenchMeta | undefined): Promise<void>;
}

export interface SessionListProps extends OwnerActions {
  groups: readonly DeviceGroup[];
  attention?: AttentionSnapshot;
  onReadAll?(): void;
  onVisibleOrder?(keys: CliSessionKey[]): void;
  /** Directory feedback belongs below the navigation and search controls. */
  emptyMessage?: string;
  selectedKey: CliSessionKey | null;
  /** pending requests per session */
  pending?: ReadonlyMap<string, number>;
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
  companionsEnabled?: boolean;
  onCompanionsChange?(enabled: boolean): void;
  reloadSessions(): Promise<void>;
  /** Android's back gesture: the open search closes first, then the archive returns to the list */
  back?: BackStep;
}


const HARNESS_SAMPLES = {
  "claude-code":"Claude Code",codex:"Codex",agy:"Antigravity CLI",cursor:"Cursor","grok-build":"Grok Build",
  "deepseek-harness":"DeepSeek Harness",opencode:"OpenCode",pi:"Pi",workbuddy:"WorkBuddy",
  "doubao-work":"Doubao Work",droid:"Droid",qoder:"Qoder",zcode:"Zcode"
};
/** A running session is listed twice (进行中 and its project); only the copy acted on turns into the name field. */
type RowSlot = "active"|"tree";
type Selection = {row:CliSessionView;x:number;y:number;slot:RowSlot};
const actionIcons={id:Fingerprint,rename:Pencil,fork:GitFork,archive:Archive,delete:Trash2};
interface PendingFork {
  parent: CliSessionView;
  title: string;
  known: Set<CliSessionKey>;
  key?: CliSessionKey;
}
type Action = "id"|"rename"|"fork"|"archive"|"delete";
type AttentionFilter = "error" | "needs_you" | "decide" | "done" | "dispatched";
const ATTENTION_FILTERS: readonly { id: AttentionFilter; label: string; matches: (phase: CliAttentionPhase | undefined) => boolean }[] = [
  { id: "error", label: "出错", matches: (p) => p === "error" },
  { id: "needs_you", label: "等你处理", matches: (p) => p === "needs_you" },
  { id: "decide", label: "待你决定", matches: (p) => p === "decide" },
  { id: "done", label: "新结果", matches: isUnreadResult },
  { id: "dispatched", label: "派活中", matches: (p) => p === "dispatched" || p === "reviewing" },
];

const ORDER_KEY="nexagent.projectOrder", TIME_KEY="nexagent.timeSort", ACTIVE_KEY="nexagent.activeFolded";
type ProjectOrder = Record<string, string[]>;
function readOrder():ProjectOrder{
  try{const value=JSON.parse(localStorage.getItem(ORDER_KEY)||"{}");return value&&typeof value==="object"&&!Array.isArray(value)?value as ProjectOrder:{}}catch{return {}}
}
function writeOrder(order:ProjectOrder){try{localStorage.setItem(ORDER_KEY,JSON.stringify(order))}catch{/* the order lasts for the page */}}
function readTimeSort(){try{return localStorage.getItem(TIME_KEY)==="1"}catch{return false}}
const sameList=(a:readonly string[],b:readonly string[])=>a.length===b.length&&a.every((entry,i)=>entry===b[i]);
export function SessionList({groups,emptyMessage,selectedKey,pending,timeline,tasks,workbench,teams,onWorkbenchAction,onSelect,onPeek,onPin,canSpacePeek,onNew,onHideProjectSessions,onCreate,companionsEnabled,onCompanionsChange,reloadSessions,back,attention,bots,onChangeOwner,onCancelDispatch,onReadAll,onVisibleOrder}:SessionListProps) {
  const review=useReview();
  const wbActions = review ? undefined : onWorkbenchAction;
  const [closed,setClosed]=useState<Set<string>>(()=>new Set());
  /** projects whose earlier history is expanded; collapsed by default */
  const [earlier,setEarlier]=useState<Set<string>>(()=>new Set());
  /** lead sessions whose historical collaboration workers are expanded */
  const [teamHistoryOpen,setTeamHistoryOpen]=useState<Set<CliSessionKey>>(()=>new Set());
  const [filter,setFilter]=useState(""),[archived,setArchived]=useState(false);
  const [searchOpen,setSearchOpen]=useState(false);
  /** sessions whose conversation matches the search, with the matching line */
  const [contentHits,setContentHits]=useState<ReadonlyMap<CliSessionKey,string>>(()=>new Map());
  /** sessions by time alone: no computers, projects or branches */
  const [byTime,setByTime]=useState(readTimeSort);
  /** the pinned 进行中 section, folded to its heading */
  const [activeFolded,setActiveFolded]=useState(()=>{try{return localStorage.getItem(ACTIVE_KEY)==="1"}catch{return false}});
  const [statusFilter,setStatusFilter]=useState<AttentionFilter|null>(null);
  function toggleActive(){const next=!activeFolded;setActiveFolded(next);if(next)setStatusFilter(null);try{localStorage.setItem(ACTIVE_KEY,next?"1":"0")}catch{/* lasts for the page */}}
  const [order,setOrder]=useState<ProjectOrder>(readOrder);
  const [drag,setDrag]=useState<{device:string;key:string}|null>(null);
  const [drop,setDrop]=useState<{key:string;after:boolean}|null>(null);
  /** projects hidden from the list per computer; the manager and archive still show them */
  const [hiddenProjects,setHiddenProjectsState]=useState<HiddenProjects>(readHiddenProjects);
  /** the device whose projects the manager dialog is open for */
  const [managing,setManaging]=useState<string|null>(null);
  const listRef=useRef<HTMLElement>(null);
  const searchRef=useRef<HTMLInputElement>(null);
  const [menu,setMenu]=useState<Selection|null>(null),[dialog,setDialog]=useState<{row:CliSessionView;action:Exclude<Action,"fork"|"rename">}|null>(null);
  /** the project row whose ⋮ menu is open, with its anchor position */
  const [projectMenu,setProjectMenu]=useState<{device:string;key:string;label:string;x:number;y:number}|null>(null);
  const [editing,setEditing]=useState<{key:CliSessionKey; title:string; slot:RowSlot}|null>(null);
  const [forking,setForking]=useState<PendingFork|null>(null);
  const forkPending=useRef(false);
  const saving=useRef(false);
  const [error,setError]=useState("");
  const menuRef=useRef<HTMLDivElement>(null);
  const trigger=useRef<HTMLElement|null>(null);
  function dismissDialog(){setDialog(null);trigger.current?.focus()}
  useEffect(()=>{if(menu)menuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus()},[menu]);
  useEffect(()=>{if(projectMenu)menuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus()},[projectMenu]);
  useEffect(()=>{
    const outside=(e:PointerEvent)=>{if(!menuRef.current?.contains(e.target as Node) && !trigger.current?.contains(e.target as Node)){setMenu(null);setProjectMenu(null)}};
    const escape=(e:KeyboardEvent)=>{
      if(e.key!=="Escape")return;
      if(menu||projectMenu||dialog){setMenu(null);setProjectMenu(null);dismissDialog();return}
      const target = e.target as Node | null;
      const insideList = Boolean(listRef.current && ((target && listRef.current.contains(target)) || (document.activeElement && listRef.current.contains(document.activeElement))));
      const inEditable = target instanceof HTMLElement && Boolean(target.closest('input, textarea, select, [contenteditable]'));
      if(statusFilter && insideList && !inEditable && !e.defaultPrevented && !document.querySelector('[role="dialog"], dialog[open]'))setStatusFilter(null);
    };
    document.addEventListener("pointerdown",outside);document.addEventListener("keydown",escape);
    return ()=>{document.removeEventListener("pointerdown",outside);document.removeEventListener("keydown",escape)};
  },[menu,projectMenu,dialog,statusFilter]);
  useEffect(() => {
    const list = listRef.current;
    if (!list) return;
    const doc = list.ownerDocument;
    const clearOutsideSelection = (event: PointerEvent) => {
      if (event.button !== 0) return;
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
  const meta=(key:CliSessionKey)=>review?.records[key] ?? workbench?.get(key);
  const workerBinding=(key:CliSessionKey):TeamWorkerBinding|undefined=>teams?.workerBySession.get(key);
  const isWorker=(s:CliSessionView)=>meta(s.key)?.kind==="worker" || !!workerBinding(s.key);
  const label=(s:CliSessionView)=>{
    const own=meta(s.key);
    return listTitle(s,own&&"title" in own?own.title:undefined,workerBinding(s.key)?.worker.title);
  };
  const deviceOf=(deviceId:string)=>groups.find(group=>group.device.id===deviceId)?.device;
  // Native archive state from `sessionManage`-capable devices is authoritative; legacy hidden/workbench flags remain as fallback.
  const isArchived=(s:CliSessionView)=>{
    if(review)return Boolean(meta(s.key)?.archived);
    if(s.archived===true||s.hidden)return true;
    if(deviceOf(s.deviceId)?.cliAgents?.features?.includes("sessionManage"))return false;
    return Boolean(meta(s.key)?.archived);
  };
  const ownRow=(key:CliSessionKey)=>{const own=meta(key);return own&&"id" in own&&own.id?own as WorkbenchMeta:undefined};
  function toggle(id:string){setClosed(previous=>{const next=new Set(previous);if(next.has(id))next.delete(id);else next.add(id);return next})}
  function toggleEarlier(id:string){setEarlier(previous=>{const next=new Set(previous);if(next.has(id))next.delete(id);else next.add(id);return next})}
  function toggleTeamHistory(leadKey:CliSessionKey){setTeamHistoryOpen(previous=>{const next=new Set(previous);if(next.has(leadKey))next.delete(leadKey);else next.add(leadKey);return next})}
  const query=filter.trim();
  useEffect(()=>{
    setContentHits(new Map());
    if(!query || review)return;
    const abort=new AbortController();
    const timer=setTimeout(()=>{
      searchSessions(query,abort.signal).then(hits=>setContentHits(new Map(hits.map(hit=>[hit.key,hit.snippet])))).catch(()=>{/* titles still match */});
    },300);
    return ()=>{clearTimeout(timer);abort.abort()};
  },[query,review]);
  function toggleTime(){const next=!byTime;setByTime(next);try{localStorage.setItem(TIME_KEY,next?"1":"0")}catch{/* lasts for the page */}}
  function closeSearch(){setSearchOpen(false);setFilter("")}
  useEffect(()=>{
    if(!back)return;
    back.current=()=>{if(statusFilter){setStatusFilter(null);return true}if(searchOpen){closeSearch();return true}if(archived){setArchived(false);return true}return false};
    return ()=>{back.current=null};
  });
  function saveOrder(device:string,next:string[]){setOrder(current=>{const all={...current,[device]:next};writeOrder(all);return all})}
  function saveHiddenProjects(next:HiddenProjects){setHiddenProjectsState(next);writeHiddenProjects(next)}
  function twist(id:string,name:string){const open=!!filter||!closed.has(id);return <button className="na-twist" disabled={!!filter} title={filter?"搜索时自动展开":undefined} aria-expanded={open} aria-label={(open?"收起":"展开")+name} onClick={()=>toggle(id)}>{open?<ChevronDown size={13}/>:<ChevronRight size={13}/>}</button>}
  const forkKey=forking?.key;
  const forkReady=!!forkKey && meta(forkKey)?.parent===forking.parent.key &&
    groups.some(group=>group.agents.some(agent=>agent.sessions.some(session=>session.key===forkKey)));
  useEffect(()=>{
    if(!forkReady || !forkKey || !forking)return;
    forkPending.current=false;
    setForking(null);
    if(selectedKey===forking.parent.key)onSelect(forkKey);
  },[forkReady,forkKey,forking,selectedKey,onSelect]);

  async function choose(row:CliSessionView,action:Action,slot:RowSlot) {
    setMenu(null);
    setError("");
    // Touch screens have no double-click, so renaming is also offered here.
    if(action==="rename"){edit(row,slot);return}
    if(action!=="fork"){setDialog({row,action});return}
    if(forkPending.current)return;
    if(!review && !wbActions)return;
    forkPending.current=true;
    const title=label(row)+"（fork）";
    const known=new Set(groups.flatMap(group=>group.agents.flatMap(agent=>agent.sessions.map(session=>session.key))));
    setForking({parent:row,title,known});
    setClosed(current=>{const next=new Set(current);next.delete(row.key);return next});
    onSelect(row.key);
    try {
      const key=review ? await review.run("fork",row.key,{title}) : (await wbActions!.fork(row,title)).key;
      if(!key)throw Error("没有收到新分支会话");
      setForking({parent:row,title,known,key});
      void reloadSessions();
    } catch(cause){
      setError(userErrorText(cause));
      forkPending.current=false;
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
    if(!dialog || dialog.action==="id" || (!review && !wbActions))return;
    const {row,action}=dialog;
    setError("");
    dismissDialog();
    const operation = review ? review.run(action,row.key)
      : action==="archive" ? wbActions!.archive(row,ownRow(row.key),true) : wbActions!.remove(row,ownRow(row.key));
    void operation.catch(cause=>setError(userErrorText(cause)));
  }
  /** A row's tree parent: the workbench parent, else collaboration lead, else fork source (`forkOf`). */
  const parentOf=(s:CliSessionView)=>meta(s.key)?.parent||workerBinding(s.key)?.run.leadKey||forkParentKey(s);
  const workerLiveNow=(s:CliSessionView,binding:TeamWorkerBinding|undefined)=>{
    const asked=pending?.get(s.key)||0;
    const shown=askedSession(s,asked);
    return asked>0 || (shown.online && (shown.state==="running"||shown.state==="waiting")) || binding?.worker.status==="waiting";
  };
  function sessions(rows:CliSessionView[],parents:ReadonlyMap<CliSessionKey,CliSessionKey|null>,parent:CliSessionKey|null,depth:number,ancestors:Set<string>):ReactNode {
    const keys=new Set(rows.map(s=>s.key));
    // a parent outside `rows` leaves the row at the top level
    const actualParent=(s:CliSessionView)=>{const p=parents.get(s.key);return p&&keys.has(p)?p:null};
    const siblings=rows.filter(s=>actualParent(s)===parent&&!ancestors.has(s.key));
    const primary:CliSessionView[]=[];
    const historical:Array<{session:CliSessionView;binding:TeamWorkerBinding}>=[];
    for(const entry of siblings){
      const binding=workerBinding(entry.key);
      if(parent && binding && !binding.inPrimaryGroup && !filter && !archived && entry.key!==selectedKey && !workerLiveNow(entry,binding)){
        historical.push({session:entry,binding});
      } else {
        primary.push(entry);
      }
    }
    primary.sort((a,b)=>b.lastActivityAt-a.lastActivityAt);
    const renderNode=(s:CliSessionView,historyStyle=false)=>{
      const creatingChild=forking?.parent.key===s.key && !forkReady;
      const has=creatingChild || rows.some(c=>actualParent(c)===s.key);
      return <div key={s.key} className="na-node">
        {row(s,has,undefined,{historyStyle})}
        {has&&(filter||!closed.has(s.key))&&depth<24?<div className="na-branch">
          {creatingChild && <div className="na-node"><div className="cli-row" role="status" aria-label="正在创建分支"><span className="na-twist"/>
            <div className="cli-row-main"><LoaderCircle className="na-busy-icon" size={14}/><span className="cli-row-title">{forking.title}</span></div>
          </div></div>}
          {sessions(rows,parents,s.key,depth+1,new Set([...ancestors,s.key]))}
        </div>:null}
      </div>;
    };
    const historyExpanded=!!parent && teamHistoryOpen.has(parent);
    const historyByRun:Array<{run:CliTeamRunView;items:CliSessionView[]}>=[];
    if(historical.length && historyExpanded){
      const map=new Map<string,{run:CliTeamRunView;items:CliSessionView[]}>();
      for(const {session:item,binding} of historical){
        let bucket=map.get(binding.run.id);
        if(!bucket){bucket={run:binding.run,items:[]};map.set(binding.run.id,bucket);historyByRun.push(bucket)}
        bucket.items.push(item);
      }
      historyByRun.sort((a,b)=>(b.run.finishedAt??b.run.updatedAt)-(a.run.finishedAt??a.run.updatedAt));
      for(const bucket of historyByRun)bucket.items.sort((a,b)=>b.lastActivityAt-a.lastActivityAt);
    }
    return <>
      {primary.map(s=>renderNode(s,!!parent && !!workerBinding(s.key) && !workerBinding(s.key)!.isActiveRun))}
      {historical.length && parent ? <>
        <button type="button" className="na-older na-team-history-toggle" aria-expanded={historyExpanded} onClick={()=>toggleTeamHistory(parent)}>
          {historyExpanded?<ChevronDown size={13}/>:<ChevronRight size={13}/>}
          <span>历史协作 {historical.length}</span>
        </button>
        {historyExpanded ? historyByRun.map(({run,items})=><div key={`team-history:${run.id}`}>
          <div className="na-team-history-head">
            <span title={run.title}>{run.title}</span>
            <small>{TEAM_RUN_STATUS_LABEL[run.status]}</small>
          </div>
          {items.map(item=>renderNode(item,true))}
        </div>) : null}
      </> : null}
    </>;
  }
  // row() is called in display order, after every filter and disclosure. Only
  // publish committed renders, with a pinned session taking its first position.
  const visibleKeys = new Set<CliSessionKey>();
  const previousOrder = useRef<CliSessionKey[] | null>(null);
  useLayoutEffect(() => {
    if (!onVisibleOrder) return;
    const order = [...visibleKeys];
    if (previousOrder.current && sameList(previousOrder.current, order)) return;
    previousOrder.current = order;
    onVisibleOrder(order);
  });
  const spacePeek = canSpacePeek ?? (typeof window === "undefined" ? true : window.innerWidth > 720);
  /** One session row, and under it the conversation line a content search matched. */
  function row(s:CliSessionView,has:boolean,context?:string,options?:{historyStyle?:boolean;activeSection?:boolean;teamSummary?:{working:number;paused:boolean}}):ReactNode {
      visibleKeys.add(s.key);
      const view=attention?.byKey.get(s.key);
      const asked=pending?.get(s.key)||0;
      const binding=workerBinding(s.key);
      const shown=askedSession(s,asked);
      const baseTone=sessionTone(shown);
      const workerState=binding?.worker.status;
      const waiting=asked>0 || baseTone==="waiting" || workerState==="waiting";
      const tone=waiting ? "waiting"
        : baseTone==="running" || (binding && workerState==="starting" && shown.online) ? "running"
        : binding && workerState==="failed" ? "failed"
        : binding && workerState==="reported" ? "reported"
        : baseTone;
      const status=binding
        ? (tone==="running"||tone==="waiting"||tone==="reported"||tone==="failed" ? TEAM_WORKER_STATUS_LABEL[tone==="running"?"running":tone==="waiting"?"waiting":tone==="reported"?"reported":"failed"] : baseTone==="offline"?"电脑离线":"")
        : (["waiting","running","offline"].includes(baseTone)?sessionStatusLabel(shown):"");
      const snippet=query?contentHits.get(s.key):undefined;
      const slot:RowSlot=options?.activeSection?"active":"tree";
      const rowClass="cli-row "+(s.key===selectedKey?"is-selected":"")+(binding?" is-worker":"")+(options?.historyStyle?" is-team-history":"");
      const rowLabel=context ? `${label(s)} · ${context}` : undefined;
      return <>
        <div className={rowClass} onContextMenu={e=>{e.preventDefault();trigger.current=e.currentTarget.querySelector(".na-more");setMenu({row:s,x:e.clientX,y:e.clientY,slot})}}>
          {has?twist(s.key,label(s)):<span className="na-twist"/>}
          {editing?.key===s.key && editing.slot===slot ? <div className="cli-row-main na-editing-name">
            <HarnessMark agentId={s.engine} size="sm"/>
            <input autoFocus aria-label="会话名称" maxLength={200} value={editing.title}
              onFocus={e=>e.target.select()} onChange={e=>{setEditing({key:s.key,title:e.target.value,slot});setError("")}}
              onBlur={()=>{if(!saving.current){setEditing(null);setError("")}}}
              onKeyDown={e=>{
                if(e.nativeEvent.isComposing || e.keyCode===229)return;
                if(e.key==="Enter"){e.preventDefault();void saveName(s)}
                if(e.key==="Escape" && !saving.current){setEditing(null);setError("")}
              }}/>
          </div> : <button type="button" className="cli-row-main" title={label(s)} aria-label={rowLabel}
            onDoubleClick={()=>edit(s,slot)}
            onKeyDown={e=>{
              if(e.key==="F2"){e.preventDefault();edit(s,slot);return}
              if(e.key===" " && onPeek && spacePeek && !isLaunchKey(s.key) && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey && !e.repeat){
                e.preventDefault();
                onPeek(s.key, e.currentTarget);
              }
            }}
            onKeyUp={e=>{
              if(e.key===" " && onPeek && spacePeek && !isLaunchKey(s.key)){
                e.preventDefault();
              }
            }}
            aria-current={selectedKey===s.key?"true":undefined} onClick={()=>onSelect(s.key)}>
            {/* the dot on the CLI's mark is the state: green breathing while it runs, amber while it waits for you */}
            <span className={"na-engine "+s.engine} data-tone={tone} title={AGENT_LABEL[s.engine]+(status?" · "+status:"")}><HarnessMark agentId={s.engine} size="sm"/></span>
            <span className="cli-row-title">{label(s)}</span>
            {view?.owner && <OwnerAvatar owner={view.owner} bots={bots}/>}
            {binding?.worker.role && !options?.activeSection && !waiting && tone!=="failed" ? <span className="na-worker-role">{binding.worker.role}</span> : null}
            {status&&tone!=="waiting"&&!(binding&&(tone==="reported"||tone==="failed"))?<span className="na-sr cli-chip" data-tone={tone}>{status}</span>:null}
            {context?<small className="na-row-context">{context}</small>:null}
            {options?.teamSummary?.working ? <span className="cli-chip cli-waiting-tag" data-tone="team">{options.teamSummary.working} 个工人工作中</span>
              : options?.teamSummary?.paused ? <span className="cli-chip cli-waiting-tag" data-tone="paused">协作已暂停</span>
              : view && view.phase !== "idle" ? <AttentionStatus view={view} asked={asked}/>
              : waiting ? <span className="cli-chip cli-waiting-tag" data-tone="waiting">{asked>1?`等你处理 ${asked}`:"等你处理"}</span>
              : binding && tone==="failed" ? <span className="cli-chip cli-waiting-tag" data-tone="failed">失败</span>
              : null}
          </button>}
          <button type="button" className="icon-button na-more" title="会话操作" aria-haspopup="menu" aria-expanded={menu?.row.key===s.key} aria-label={label(s)+"的操作"} onClick={e=>{if(menu?.row.key===s.key){setMenu(null);return}trigger.current=e.currentTarget;const b=e.currentTarget.getBoundingClientRect();setMenu({row:s,x:b.right,y:b.bottom,slot})}}><Ellipsis size={15}/></button>
        </div>
        {snippet?<p className="na-snippet" title={snippet}>{snippet}</p>:null}
      </>;
  }
  const checkout = (s:CliSessionView) => review?.checkouts?.[s.cwd] ?? {
    project:s.cwd, worktree:s.cwd, branch:s.gitBranch?.trim() || "未记录分支"
  };
  /** Worth showing without opening history: live, recent, or the open session. */
  const current=(s:CliSessionView,now:number)=>{
    const shown=askedSession(s,pending?.get(s.key)||0);
    return s.key===selectedKey || (shown.online && (shown.state==="running"||shown.state==="waiting")) || now-s.lastActivityAt<=RECENT_MS;
  };
  const actions:Record<Action,string>={rename:"重命名",fork:"创建分支",archive:"归档会话",delete:"删除会话",id:"查看会话 ID"};
  /** What a search looks at without asking the computers: names, folders, harness, role and branch. */
  const haystack=(s:CliSessionView,project:{label:string;root:string})=>{
    const binding=workerBinding(s.key);
    return [label(s),project.label,project.root,s.cwd,AGENT_LABEL[s.engine],checkout(s).worktree,checkout(s).branch,binding?.worker.role,binding?.worker.name,binding?.run.title].filter(Boolean).join(" ");
  };
  const found=(s:CliSessionView,project:{label:string;root:string})=>!query||matchesTerms(haystack(s,project),query)||contentHits.has(s.key);
  // The device may publish an unlabelled new session before the fork response identifies it.
  const visibleDuringFork=(s:CliSessionView)=>!forking || forking.known.has(s.key) ||
    s.deviceId!==forking.parent.deviceId || s.engine!==forking.parent.engine || s.cwd!==forking.parent.cwd ||
    (forking.key ? s.key!==forking.key || forkReady : !!meta(s.key)?.parent && meta(s.key)?.parent!==forking.parent.key);
  const isFailedWorker=(s:CliSessionView)=>{const binding=workerBinding(s.key);return !!binding && !isWorkerVisible(binding.worker);};
  const needsAttention = (s: CliSessionView) => (attention?.byKey.get(s.key)?.phase ?? "idle") !== "idle";
  // Failed collaborators stay out of the project tree. A non-idle snapshot
  // can still surface one in the attention section until the user sees it.
  const eligible=(agents:DeviceGroup["agents"],includeAttention=false)=>agents.flatMap(a=>a.sessions).filter(visibleDuringFork)
    .filter(s=>!meta(s.key)?.deleted && meta(s.key)?.kind!=="side" && !s.sideOf &&
      (!isFailedWorker(s) || (includeAttention && needsAttention(s))));
  const listed=(agents:DeviceGroup["agents"],includeAttention=false)=>eligible(agents,includeAttention).filter(s=>isArchived(s)===archived);
  /** Group sessions into projects with the same merge rules (same-name folders merge) everywhere. */
  const groupProjects=(rows:readonly CliSessionView[])=>{
    const byKey=new Map(rows.map(s=>[s.key,s]));
    return projectGroups(
      rows,
      s=>review?.checkouts?.[s.cwd]?.project,
      s=>{
        if(!isWorker(s))return undefined;
        const leadKey=parentOf(s);
        const lead=leadKey?byKey.get(leadKey):undefined;
        return lead?projectOf(lead,review?.checkouts?.[lead.cwd]?.project):undefined;
      },
    );
  };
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
  const showActive = !byTime && !archived;
  const allListedSessions=groups.flatMap(({agents})=>listed(agents,showActive));
  const sessionsByKey=new Map(allListedSessions.map(s=>[s.key,s]));
  const projectInfo=(s:CliSessionView):{label:string;root:string}=>{
    if(isWorker(s)){
      const leadKey=parentOf(s);
      const lead=leadKey?sessionsByKey.get(leadKey):undefined;
      if(lead)return projectOf(lead,review?.checkouts?.[lead.cwd]?.project);
    }
    return projectOf(s,review?.checkouts?.[s.cwd]?.project);
  };
  /** new projects to remember in front, per computer, once this render is on screen */
  const remembered:ProjectOrder={};
  useEffect(()=>{
    const changed=Object.entries(remembered).filter(([device,next])=>!sameList(next,order[device]??[]));
    if(changed.length)setOrder(current=>{const all={...current,...Object.fromEntries(changed)};writeOrder(all);return all});
  });
  const flat=byTime?allListedSessions.filter(s=>found(s,{label:"",root:""})).sort((a,b)=>b.lastActivityAt-a.lastActivityAt):[];
  const pinned = useRef<{ key: CliSessionKey; index: number; filter: AttentionFilter | null; filterIndex: number } | null>(null);
  const anchor = pinned.current && pinned.current.key === selectedKey ? pinned.current : null;
  /** running or waiting sessions on every computer, pinned above the projects.
   * Normally working collaboration workers fold into their lead row; waiting workers stay pinned. */
  const active=!showActive?[]:allListedSessions.filter(s=>{
    if(query && !found(s,projectInfo(s)))return false;
    if(needsAttention(s))return true;
    const asked=pending?.get(s.key)||0;
    const shown=askedSession(s,asked);
    const binding=workerBinding(s.key);
    if(binding){
      return asked>0 || (shown.online && shown.state==="waiting") || binding.worker.status==="waiting";
    }
    if(shown.online&&(shown.state==="running"||shown.state==="waiting"))return true;
    const activeRun=teams?.activeRunByLead.get(s.key);
    if(!activeRun || !isRunLive(activeRun.status))return false;
    const counts=activeWorkingWorkers(activeRun,sessionsByKey,pending);
    return counts.working>0 || activeRun.status==="paused";
  }).sort((a,b)=>{
    if(!attention)return b.lastActivityAt-a.lastActivityAt;
    const left=attention.byKey.get(a.key),right=attention.byKey.get(b.key);
    return (left?.rank ?? 30)-(right?.rank ?? 30) || (right?.since ?? b.lastActivityAt)-(left?.since ?? a.lastActivityAt);
  });
  // Keep the selected session anchored in place in 「需要关注」 even after useSeen turns its phase idle,
  // until the user switches selection (so ⌥⌘↓ / Ctrl+Alt+↓ also continues from this position).
  if (attention && anchor && showActive) {
    const existingIndex = active.findIndex(s => s.key === anchor.key);
    if (existingIndex >= 0) {
      if (anchor.index !== existingIndex) {
        const [current] = active.splice(existingIndex, 1);
        active.splice(Math.min(anchor.index, active.length), 0, current);
      }
    } else {
      const held = sessionsByKey.get(anchor.key);
      if (held && (!query || found(held, projectInfo(held)))) {
        active.splice(Math.min(anchor.index, active.length), 0, held);
      }
    }
  }
  const heldForFilter = Boolean(attention && anchor && statusFilter && anchor.filter === statusFilter && active.some(s => s.key === anchor.key));
  const filterPills = attention
    ? ATTENTION_FILTERS
      .map(item => ({ ...item, count: active.filter(s => item.matches(attention.byKey.get(s.key)?.phase)).length }))
      .filter(item => item.count > 0 || (heldForFilter && item.id === statusFilter))
    : [];
  const activeFilter = !activeFolded && statusFilter
    ? filterPills.find(item => item.id === statusFilter) ?? null
    : null;
  const activeFilterPresent = Boolean(statusFilter && filterPills.some(item => item.id === statusFilter));
  useEffect(() => {
    if (statusFilter && !activeFilterPresent) setStatusFilter(null);
  }, [statusFilter, activeFilterPresent]);
  const displayedActive = (() => {
    if (!activeFilter) return active;
    const filtered = active.filter(s => activeFilter.matches(attention?.byKey.get(s.key)?.phase));
    if (heldForFilter && anchor) {
      const idx = filtered.findIndex(s => s.key === anchor.key);
      if (idx >= 0) {
        if (idx !== anchor.filterIndex) {
          const [current] = filtered.splice(idx, 1);
          filtered.splice(Math.min(anchor.filterIndex, filtered.length), 0, current);
        }
      } else {
        const held = active.find(s => s.key === anchor.key);
        if (held) filtered.splice(Math.min(anchor.filterIndex, filtered.length), 0, held);
      }
    }
    return filtered;
  })();
  const collapseProjects = Boolean(activeFilter);
  const selectedIndex = attention && selectedKey ? active.findIndex(s => s.key === selectedKey) : -1;
  const displayedSelectedIndex = attention && selectedKey ? displayedActive.findIndex(s => s.key === selectedKey) : -1;
  useLayoutEffect(() => {
    if (!attention || !selectedKey) { pinned.current = null; return; }
    if (pinned.current?.key !== selectedKey) {
      // A row is held only in the filter it was shown in: switching to a filter it doesn't match must not pull it in.
      pinned.current = selectedIndex >= 0
        ? { key: selectedKey, index: selectedIndex, filter: displayedSelectedIndex >= 0 ? (activeFilter?.id ?? null) : null, filterIndex: displayedSelectedIndex >= 0 ? displayedSelectedIndex : selectedIndex }
        : null;
      return;
    }
    if (pinned.current.filter !== (activeFilter?.id ?? null)) {
      pinned.current = {
        ...pinned.current,
        filter: displayedSelectedIndex >= 0 ? (activeFilter?.id ?? null) : null,
        filterIndex: displayedSelectedIndex >= 0 ? displayedSelectedIndex : pinned.current.index,
      };
    }
  }, [attention, selectedKey, selectedIndex, activeFilter?.id, displayedSelectedIndex]);
  const sectionTitle = attention ? "需要关注" : "进行中";
  const waitingDot = activeFolded && active.some(s => attention ? attention.byKey.get(s.key)?.counted
    : askedSession(s,pending?.get(s.key)||0).state==="waiting" || workerBinding(s.key)?.worker.status==="waiting");
  const doneDot = activeFolded && attention && active.some(s => isUnreadResult(attention.byKey.get(s.key)?.phase));
  const heading = <button type="button" className="na-section-head" aria-expanded={!activeFolded} onClick={toggleActive}
    title={(activeFolded ? "展开" : "收起") + sectionTitle}>
    {activeFolded?<ChevronRight size={13}/>:<ChevronDown size={13}/>}<span>{sectionTitle}</span>
    {waitingDot ? <i className="na-dot" data-tone="waiting" aria-label="有会话等你处理"/> : doneDot ? <ResultDot/> : null}
    <small>{activeFolded && attention?.needsYou ? attention.needsYou : active.length}</small>
  </button>;
  // one computer that is online needs no computer row: its projects are the list
  const single=groups.length===1&&groups[0].device.online;
  const menuTop = menu ? Math.max(5, Math.min(menu.y, innerHeight - (onPeek || onPin ? 320 : 265))) : 0;
  return <nav ref={listRef} className="cli-list" aria-label="Agent 会话">
    {!archived&&onCreate?<button type="button" className="na-new-session" onClick={onCreate}><Plus size={15}/><span>新建会话</span></button>:null}
    {timeline && <button type="button" className="na-timeline-entry" aria-pressed={timeline.selected} onClick={timeline.open}>
      <ChartGantt size={15} aria-hidden/><span>时间线</span>{timeline.waiting > 0 && <small className="timeline-count" aria-label={timeline.waiting+" 个等你处理"}>{timeline.waiting}</small>}
    </button>}
    {tasks && <button type="button" className="na-tasks-entry" aria-pressed={tasks.selected} onClick={tasks.open}>
      <ListChecks size={15} aria-hidden/><span>任务</span>{tasks.count > 0 && <small className="na-tasks-count" aria-label={tasks.count+" 项进行中"}>{tasks.count}</small>}
    </button>}
    <div className="na-nav-tools"><strong>{archived?"已归档":byTime?"按时间":"会话目录"}</strong>
      <span className="na-nav-icons">
        {onCompanionsChange?<CompanionsMenu companionsEnabled={companionsEnabled} onCompanionsChange={onCompanionsChange}/>:null}
        {/* single device: the list has no device header, so the manager lives in the toolbar */}
        {single?<button type="button" className="icon-button na-nav-icon" aria-label="管理项目" title="管理项目" aria-haspopup="dialog" onClick={()=>setManaging(groups[0].device.id)}><AlignJustify size={16}/></button>:null}
        <button type="button" className="icon-button na-nav-icon" aria-pressed={byTime} aria-label="按时间排序" title={byTime?"恢复项目目录":"按时间排序"} onClick={toggleTime}><Clock3 size={16}/></button>
        <button type="button" className="icon-button na-nav-icon" aria-pressed={searchOpen} aria-label="搜索会话" title="搜索会话" onClick={()=>{if(searchOpen)closeSearch();else{setSearchOpen(true);setTimeout(()=>searchRef.current?.focus())}}}><Search size={16}/></button>
      </span>
    </div>
    {searchOpen&&<label className="na-search"><Search size={15}/><input ref={searchRef} aria-label="搜索会话" value={filter} placeholder="搜索会话标题或内容" onChange={e=>setFilter(e.target.value)} onKeyDown={e=>{if(e.key==="Escape"){e.stopPropagation();closeSearch()}}}/>{filter?<button type="button" className="na-search-clear" aria-label="清除搜索" onClick={()=>{setFilter("");searchRef.current?.focus()}}><X size={13}/></button>:null}</label>}
    {active.length?<section className="na-active" aria-label={sectionTitle}>
      {attention && attention.unread > 0 && onReadAll ? <div className="na-attention-heading">
        {heading}<button type="button" className="text-button na-read-all" onClick={onReadAll}>全部已读</button>
      </div> : heading}
      {!activeFolded && filterPills.length > 0 ? <div className="na-attention-filters" role="group" aria-label="按状态筛选">
        {filterPills.map(item => {
          const pressed = activeFilter?.id === item.id;
          return <button key={item.id} type="button" className="na-attention-filter" data-filter={item.id} aria-pressed={pressed}
            onClick={() => setStatusFilter(current => current === item.id ? null : item.id)}>
            <span>{item.label}</span><small>{item.count}</small>
          </button>;
        })}
      </div> : null}
      {activeFolded?null:displayedActive.map(s=>{
        const binding=workerBinding(s.key);
        const leadSession=binding?sessionsByKey.get(binding.run.leadKey):undefined;
        const activeRun=teams?.activeRunByLead.get(s.key);
        const counts=activeRun?activeWorkingWorkers(activeRun,sessionsByKey,pending):{working:0,waiting:0};
        const teamSummary=activeRun&&isRunLive(activeRun.status)&&(counts.working>0||activeRun.status==="paused")
          ? {working:counts.working,paused:activeRun.status==="paused"} : undefined;
        const workerSub=binding ? `协作 · 来自 ${leadSession?label(leadSession):binding.run.title}` : undefined;
        const ctx=binding || teamSummary ? undefined : projectOf(s,review?.checkouts?.[s.cwd]?.project).label;
        return <div key={"active:"+s.key} className="na-node">
          {row(s,false,ctx,{activeSection:true,teamSummary})}
          {workerSub ? <small className="na-row-sub" title={workerSub}>{workerSub}</small> : null}
        </div>;
      })}
    </section>:null}
    {emptyMessage ? <div className="cli-empty" role="status">{emptyMessage}</div> : collapseProjects ? null : byTime?<div className="na-flat">{flat.map(s=>{
      const binding=workerBinding(s.key);
      const ctx=binding?(binding.worker.role?`协作 · ${binding.worker.role}`:"协作"):undefined;
      return <div key={s.key} className="na-node">{row(s,false,ctx)}</div>;
    })}
      {!flat.length&&!archived?<p className="cli-empty">{query?"没有匹配的会话":<>{groups.length===1?"这台电脑上还没有会话":"电脑上还没有会话"}{onCreate?<button type="button" className="text-button cli-empty-action" onClick={onCreate}>新建会话</button>:null}</>}</p>:null}
    </div>:groups.map(({device,agents})=>{
      const all=listed(agents);
      const grouped=groupProjects(all);
      const saved=order[device.id]??[];
      if(!archived)remembered[device.id]=rememberProjects(grouped,saved);
      const projects=orderProjects(grouped,saved);
      const now=Date.now();
      return <section className="cli-device" key={device.id} data-single={single||undefined}>{single?null:<header>{twist(device.id,device.name)}<Monitor size={15}/><strong>{device.name}</strong><small className={device.online?"na-online":undefined}>{device.online?"在线":"离线"}</small><button className="icon-button" aria-label={"管理 "+device.name+" 的项目"} title="管理项目" aria-haspopup="dialog" onClick={()=>setManaging(device.id)}><AlignJustify size={15}/></button></header>}
      {!projects.length&&!archived&&!filter&&(single||!closed.has(device.id))?<p className="cli-empty">这台电脑上还没有会话{device.online?<button type="button" className="text-button cli-empty-action" onClick={()=>onNew(device.id)}>新建会话</button>:null}</p>:null}
      {(single||filter||!closed.has(device.id))&&projects.map(project=>{
        const entries=project.rows;
        const id=JSON.stringify([device.id,project.key]);
        const parents=treeParents(entries,parentOf);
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
            {!project.scratch&&project.root?<button type="button" className="icon-button na-folder-new" aria-label={"在 "+project.label+" 中新建会话"} title="新建会话" onClick={()=>onNew(device.id,project.root)}><Plus size={14}/></button>:null}
            <button type="button" className="icon-button na-project-more" aria-label={project.label+" 的项目操作"} title="项目操作" aria-haspopup="menu" aria-expanded={projectMenu?.device===device.id&&projectMenu.key===project.key} onClick={e=>{e.stopPropagation();const b=e.currentTarget.getBoundingClientRect();setProjectMenu({device:device.id,key:project.key,label:project.label,x:b.right,y:b.bottom})}}><Ellipsis size={15}/></button></div>{filter||!closed.has(id)?<div className="na-branch">{sessions(shown,parents,null,0,new Set())}
          {olderCount>0?<button type="button" className="na-older" aria-expanded={open} onClick={()=>toggleEarlier(id)}>{open?<ChevronDown size={13}/>:<ChevronRight size={13}/>}<span>更早 {olderCount}</span></button>:null}
        </div>:null}</div>
      })}</section>
    })}
    {archived && !emptyMessage && !groups.some(({agents})=>agents.some(a=>a.sessions.some(s=>isArchived(s)&&!meta(s.key)?.deleted&&meta(s.key)?.kind!=="side"&&!s.sideOf))) ? <p className="cli-empty">没有已归档的会话</p> : null}
    {review && !archived && !filter && <details className="na-harness-samples" open>
      <summary><ChevronRight size={13}/>Harness 图标示例<small>{Object.keys(HARNESS_SAMPLES).length}</small></summary>
      <ul>{Object.entries(HARNESS_SAMPLES).map(([id,label])=><li key={id}><HarnessMark agentId={id} size="sm"/><span>{label}</span></li>)}</ul>
    </details>}
    {review||wbActions?<button className="text-button na-archive-toggle" onClick={()=>setArchived(!archived)}><Archive size={14}/>{archived?"返回会话目录":"已归档"}</button>:null}
    {menu&&createPortal(<div className="na-menu" ref={menuRef} role="menu" aria-label="会话操作" onKeyDown={focusMenuItem}
      onBlur={e=>{if(e.relatedTarget && !e.currentTarget.contains(e.relatedTarget))setMenu(null)}}
      style={{left:Math.max(5,Math.min(menu.x-140,innerWidth-198)),top:menuTop,
        maxHeight:(attention || onPeek || onPin) ? Math.max(0, innerHeight-menuTop-5) : undefined, overflowY:(attention || onPeek || onPin) ? "auto" : undefined}}>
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
      {attention && (onChangeOwner || onCancelDispatch) && !archived && !isLaunchKey(menu.row.key) && <OwnerMenuItems key={menu.row.key}
        view={attention.byKey.get(menu.row.key)} sessionKey={menu.row.key} bots={bots} onChangeOwner={onChangeOwner} onCancelDispatch={onCancelDispatch}
        close={() => { setMenu(null); trigger.current?.focus(); }}/>}
      {(review||wbActions)&&archived?(()=>{
        const dev=deviceOf(menu.row.deviceId);
        const legacyHiddenOnly=menu.row.hidden&&!menu.row.archived&&!ownRow(menu.row.key)?.archived;
        const manageBlocked=!review&&!legacyHiddenOnly&&!!dev&&(!dev.online||!dev.cliAgents?.features?.includes("sessionManage"));
        const manageHint=!dev?.online?"电脑离线":"电脑端版本过旧，升级后可用";
        return <button role="menuitem" disabled={manageBlocked} title={manageBlocked?manageHint:undefined} onClick={()=>{const run=review?review.run("restore",menu.row.key):wbActions!.archive(menu.row,ownRow(menu.row.key),false);void run.then(()=>setArchived(false)).catch(e=>setError(e.message));setMenu(null)}}><ArchiveRestore size={14}/>恢复会话</button>;
      })():null}
      {(["id",...((review||wbActions)?(archived?["delete"]:isWorker(menu.row)?["rename","archive","delete"]:["rename","fork","archive","delete"]):[])] as Action[]).map(action=>{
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
    {projectMenu&&createPortal(<div className="na-menu" ref={menuRef} role="menu" aria-label="项目操作" onKeyDown={e=>{
      if(!["ArrowDown","ArrowUp","Home","End"].includes(e.key))return;
      e.preventDefault();
      const buttons=Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
      const index=buttons.indexOf(document.activeElement as HTMLButtonElement);
      const next=e.key==="Home"?0:e.key==="End"?buttons.length-1:(index+(e.key==="ArrowDown"?1:-1)+buttons.length)%buttons.length;buttons[next]?.focus();
    }} onBlur={e=>{if(e.relatedTarget && !e.currentTarget.contains(e.relatedTarget))setProjectMenu(null)}} style={{left:Math.max(5,Math.min(projectMenu.x-140,innerWidth-198)),top:Math.max(5,Math.min(projectMenu.y,innerHeight-120))}}>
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
    {dialog&&createPortal(<div className="modal-backdrop"><form className="modal na-dialog" role="dialog" aria-modal="true" onKeyDown={e=>{
      if(e.key!=="Tab")return;
      const controls=Array.from(e.currentTarget.querySelectorAll<HTMLElement>("button:not(:disabled),input:not(:disabled)"));
      const first=controls[0],last=controls.at(-1);if(!first||!last)return;
      if(e.shiftKey && document.activeElement===first){e.preventDefault();last.focus()}else if(!e.shiftKey && document.activeElement===last){e.preventDefault();first.focus()}
    }} aria-label={actions[dialog.action]} onSubmit={e=>{e.preventDefault();void submit()}}>
      <h3>{actions[dialog.action]}</h3><p>{AGENT_LABEL[dialog.row.engine]} · {label(dialog.row)}</p>
      {dialog.action==="id"?<code>{dialog.row.nativeId}</code>:null}
      {dialog.action==="delete"||dialog.action==="archive"?<small>{review?"本次操作作用于隔离评审会话。子会话单独保留。":dialog.action==="archive"?(teams?.workerKeysByLead.get(dialog.row.key)?.length?"归档后会同步归档其协作工人会话，可在「已归档」中一起恢复。":"归档后会同步隐藏电脑上的原生会话，可在「已归档」中恢复。"):"将永久删除电脑上的原生会话记录，无法恢复；子会话移到上一级。"}</small>:null}
      {error?<p role="alert">{error}</p>:null}
      <footer><button type="button" autoFocus onClick={dismissDialog}>关闭</button>{dialog.action==="id"?<button type="button" onClick={()=>void copyText(dialog.row.nativeId).then(result=>result==="copied"?dismissDialog():setError("请选中 ID 复制"))}>复制 ID</button>:<button className={dialog.action==="delete"?"na-confirm-delete":"primary"}>{actions[dialog.action]}</button>}</footer>
    </form></div>,document.body)}
    {!dialog&&error?<small role="alert">{error}</small>:null}
  </nav>;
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
