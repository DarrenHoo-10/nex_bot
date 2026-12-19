import {useContext,useEffect,useMemo,useRef,useState} from "react";
import {Activity,CheckCircle2,ChevronDown,Circle,FileDiff,GitBranch,KeyRound,Layers,ListChecks,Monitor,Network,RefreshCw,SquareTerminal} from "lucide-react";
import type {CliAccountView,CliDeviceView,CliItem,CliSessionView} from "../../../shared/cli-agents";
import {AGENT_LABEL,folderLabel,samePath,worktreeName} from "./session-model";
import { terminalLabels } from "./terminal-i18n";
import { sessionActivity, type ActivityEntry } from "../../../shared/cli-session-activity";
import {useReview} from "./WorkbenchReview";
import type { SavedSessionSummary } from "../../../shared/cli-timeline";
import { SummaryText } from "./SessionSummary";
import type { CliStream } from "./stream";
import { CliApiError, fetchSessionActivity, fetchSummarySettings, fetchSessionSummary, fetchGit, type CliGitInfo } from "./api";
import { parseFileRef, resolveFileRef } from "../../../shared/cli-files";
import { CliFileOpenContext } from "./file-open";
import { engineAccounts, resolveAccount } from "./AccountWeeklyQuota";

const GIT_REFRESH_MS = 10_000;

function BranchName({name}: {name: string}) {
  const [expanded, setExpanded] = useState(false);
  const chars = Array.from(name);
  const split = Math.max(Math.ceil(chars.length / 2), chars.length - 8);
  return <button type="button" className="na-info-branch" title={name} aria-label={name} aria-expanded={expanded}
    onClick={() => setExpanded(value => !value)}>
    {expanded ? name : <><span>{chars.slice(0, split).join("")}</span><span>{chars.slice(split).join("")}</span></>}
  </button>;
}

function ActivityGroup({title,entries,icon:Icon,compact}:{title:string;entries:ActivityEntry[];icon:typeof Activity;compact?:boolean}) {
  if (!entries.length) return null;
  return <details className="na-activity-group" data-compact={compact || undefined} open={title==="待办" || undefined}>
    <summary><Icon size={15}/><b>{title}</b><small>{title==="待办" && entries.length?entries.filter(x=>x.state==="已完成").length+"/":""}{entries.length}</small><ChevronDown size={13}/></summary>
    <ul>{entries.map((entry,index)=><li key={index} data-state={entry.state}>
      {entry.state==="已完成"?<CheckCircle2 size={13}/>:<Circle size={12}/>}<span title={compact ? entry.title : undefined}>{entry.title}</span><small>{entry.state}</small></li>)}</ul>
  </details>;
}
export function SessionInfoCard({session,device,items,open,onTerminalOpen,stream,accounts,activeAccountId,onOpenAccountSwitch}:{stream:CliStream;session:CliSessionView;device?:CliDeviceView;items:CliItem[];open:boolean;onTerminalOpen?:()=>void;accounts?:readonly CliAccountView[];activeAccountId?:string;onOpenAccountSwitch?:()=>void}){
  const review=useReview(), checkout=review?.checkouts?.[session.cwd], openFile=useContext(CliFileOpenContext);
  const deviceOnline = device?.online ?? session.online;
  const [git,setGit]=useState<CliGitInfo|null>(null),[error,setError]=useState(""),[refresh,setRefresh]=useState(0);
  const [saved,setSaved] = useState<{key:string; summary?:SavedSessionSummary}>();
  const [settingsRevision,setSettingsRevision] = useState(0);
  useEffect(() => {
    if (!open) return;
    const refreshSettings = () => setSettingsRevision(value => value+1);
    const off = stream.on(event => {
      if (event.type !== "message") return;
      const message = event.message;
      if (message.type === "list") refreshSettings();
      if (message.type === "list.delta") {
        // Earlier summary-capable Cores used an empty delta for configuration changes.
        const changed = message.summarySettingsChanged ?? (!message.devices && !message.upserts.length && !message.removes.length);
        if (changed) refreshSettings();
      }
    });
    window.addEventListener("nex-summary-settings",refreshSettings);
    return () => { off(); window.removeEventListener("nex-summary-settings",refreshSettings); };
  },[open,stream]);
  useEffect(() => {
    if (!open) { setSaved(undefined); return; }
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let enabled = false;
    const load = async () => {
      try {
        if (!enabled) {
          enabled = (await fetchSummarySettings(controller.signal)).available;
          if (controller.signal.aborted) return;
          if (!enabled) { setSaved(undefined); return; }
        }
        const {summary} = await fetchSessionSummary(session.key,controller.signal);
        if (!controller.signal.aborted) setSaved({key:session.key,summary});
      } catch (failure) {
        if (!controller.signal.aborted) setSaved(undefined);
        if (failure instanceof CliApiError && failure.status === 404) return;
      }
      if (!controller.signal.aborted) timer = setTimeout(load,30_000);
    };
    void load();
    return () => { controller.abort(); clearTimeout(timer); };
  },[open,session.key,settingsRevision]);
  const summary = open && saved?.key === session.key && saved.summary;
  const [reading,setReading]=useState(false);
  const compact = !!items[0]?.turnId;
  const activityVersion = useRef("");
  const [remote, setRemote] = useState<{ key: string; activity: Awaited<ReturnType<typeof fetchSessionActivity>> }>();
  useEffect(() => {
    if (!open || !compact) return;
    const id = items.at(-1)?.turnId;
    const head = items.find(item => item.turnId === id);
    activityVersion.current = `${id}:${head?.turnInfo?.revision}:${session.state}`;
  }, [open, compact, items, session.state]);
  useEffect(() => {
    if (!open || !compact || !session.online || session.state === "stopped") { setRemote(undefined); return; }
    const controller = new AbortController();
    let last: string | undefined, timer: ReturnType<typeof setTimeout>;
    const refreshActivity = async () => {
      if (last !== activityVersion.current) {
        last = activityVersion.current;
        try {
          const result = await fetchSessionActivity(session.key, controller.signal);
          if (!controller.signal.aborted) setRemote({ key: session.key, activity: result });
        } catch { /* A disconnected inspector keeps its last snapshot until the next update. */ }
      }
      if (!controller.signal.aborted) timer = setTimeout(refreshActivity, 1200);
    };
    void refreshActivity();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [open, compact, session.key, session.online, session.state, refresh]);
  const activity = useMemo(() => {
    if (open && !compact) return sessionActivity(items, session.state, session.online);
    if (open && session.online && remote?.key === session.key) return remote.activity;
    return { todos: [], agents: [], jobs: [] };
  }, [open, compact, remote, items, session.key, session.state, session.online]);
  const previewGit = !!(review?.gitInspector && checkout);
  useEffect(() => {
    if (!open || !deviceOnline) {
      setGit(null);
      setError("");
      setReading(false);
      return;
    }
    let timer: ReturnType<typeof setTimeout>;
    let current: AbortController | undefined;
    const stop = () => {
      clearTimeout(timer);
      current?.abort();
    };
    const load = async () => {
      stop();
      if (document.visibilityState === "hidden") return;
      current = new AbortController();
      const { signal } = current;
      setReading(true);
      try {
        let result: CliGitInfo;
        if (previewGit) {
          const response = await fetch("/__review/git?key=" + encodeURIComponent(session.key), { signal });
          if (!response.ok) throw new Error("Git 状态读取失败");
          result = await response.json();
        } else {
          result = await fetchGit(session.key, signal);
        }
        if (signal.aborted) return;
        setGit(result.source === "none" || result.source === "failed" ? null : result);
        setError(result.source === "none" ? "当前目录没有 Git 信息" : result.source === "failed" ? result.error || "Git 状态读取失败" : "");
      } catch {
        if (signal.aborted) return;
        setGit(null);
        setError("Git 状态读取失败");
      } finally {
        if (!signal.aborted) {
          setReading(false);
          timer = setTimeout(load, GIT_REFRESH_MS);
        }
      }
    };
    void load();
    document.addEventListener("visibilitychange", load);
    return () => {
      document.removeEventListener("visibilitychange", load);
      stop();
    };
  }, [open, deviceOnline, refresh, previewGit, session.key, session.cwd, checkout?.worktree]);
  const branch=git?.branch || checkout?.branch || session.gitBranch?.trim();
  // the device's own answer first; otherwise what the path and the reported branch tell
  const linked=worktreeName(session.cwd);
  // older executors returned `--show-toplevel` as `git.project`, hiding linked worktrees as "主工作树"
  const mainRoot=git?.project && (!session.repoRoot || !samePath(git.project, git.worktree ?? ""))
    ? git.project
    : session.repoRoot?.trim() || git?.project;
  const worktree=git?.worktreeName
    ? git.worktreeName
    : git?.worktree
    ? (mainRoot && samePath(mainRoot,git.worktree) ? "主工作树" : folderLabel(git.worktree))
    : checkout ? (checkout.worktree===checkout.project?"主工作树":folderLabel(checkout.worktree))
    : linked ?? (branch ? "主工作树" : "");
  const deviceName = device?.name?.trim() || session.deviceId;
  const labels = terminalLabels();
  return <aside className="na-info" aria-label="工作区信息">
    {summary && <section className="na-info-card"><header><strong>会话摘要</strong></header><SummaryText summary={summary}/></section>}
    <section className="na-info-card" aria-label="会话概览">
      <header><GitBranch size={15}/><strong>Git 工作区</strong><small>{AGENT_LABEL[session.engine]}</small>
        {open && <button disabled={reading || !deviceOnline} aria-busy={reading} aria-label="刷新 Git 状态" title={reading?"正在读取…":"刷新 Git 状态"} onClick={()=>setRefresh(v=>v+1)}><RefreshCw className={reading?"na-busy-icon":undefined} size={14}/></button>}</header>
      <div className="na-info-row">
        <Monitor size={15}/>
        <span>设备</span>
        <div className="na-info-device" title={deviceName || undefined}>
          <i className="na-info-dot" data-online={deviceOnline ? "true" : "false"} aria-hidden="true"/>
          <b>{deviceName || "—"}</b>
        </div>
        {!deviceOnline ? <small>离线</small> : null}
      </div>
      {(() => {
        const list = engineAccounts(accounts ?? device?.accounts, session.engine);
        if (list.length <= 1) return null;
        const current = resolveAccount(list, session.engine, activeAccountId ?? session.accountId);
        return (
          <div className="na-info-row">
            <KeyRound size={15}/>
            <span>账号</span>
            <b title={current?.name}>{current?.name ?? "默认"}</b>
            {onOpenAccountSwitch ? (
              <button type="button" className="na-info-row-btn" onClick={onOpenAccountSwitch}>切换</button>
            ) : null}
          </div>
        );
      })()}
      <div className="na-info-row">
        <GitBranch size={15}/><span>分支</span>
        {branch && open ? <BranchName key={branch} name={branch}/> : <b>—</b>}
        {git?.head && <code>{git.head}</code>}
      </div>
      <div className="na-info-row"><Layers size={15}/><span>工作树</span><b title={git?.worktree || linked || undefined}>{worktree || "—"}</b></div>
      {git?.files ? <details className="na-diff"><summary><FileDiff size={15}/><span>更改</span><b>{git.files.length} 个文件</b>{git.added != null && <em>+{git.added}</em>}{git.removed != null && <em>−{git.removed}</em>}</summary>
        {git.files.length?<ul>{git.files.map(file=>{
          // porcelain names are relative to the worktree; a rename shows its new name
          const ref=openFile?parseFileRef(file.split(" -> ").pop()!.replace(/^"|"$/g,""),{loose:true}):undefined;
          return <li key={file}>{ref&&openFile?<button type="button" className="file-ref" title={"打开 "+ref.path} onClick={e=>openFile(session.key,{...ref,path:resolveFileRef(git.worktree||session.cwd,ref.path)},e.ctrlKey||e.metaKey)}>{file}</button>:file}</li>;
        })}</ul>:<p>工作树干净</p>}</details> :
        <div className="na-info-row"><FileDiff size={15}/><span>更改</span><small>{reading ? "正在读取…" : error || "—"}</small></div>}
      {(activity.todos.length + activity.agents.length + activity.jobs.length > 0) && <div className="na-info-activity"><ActivityGroup title="待办" entries={activity.todos} icon={ListChecks}/>
        <ActivityGroup title="子代理" entries={activity.agents} icon={Network}/><ActivityGroup title="后台任务" entries={activity.jobs} icon={Activity} compact/></div>}
      {onTerminalOpen && <footer>
        <button type="button" title={labels.open} onClick={onTerminalOpen}><SquareTerminal size={15}/>{labels.open}</button>
      </footer>}
    </section>
  </aside>;
}
