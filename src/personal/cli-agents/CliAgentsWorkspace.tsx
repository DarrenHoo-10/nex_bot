// "Agent 会话": the coding-agent sessions of the user's computers, with a live
// terminal and a conversation view. Full page like the todo workspace; the
// sidebar and overlay come from AgentDesktop.
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { PanelLeftOpen, MessageSquare, SquareTerminal, Plus, X, FileText, CodeXml } from "lucide-react";
import { WorkbenchProvider, useReview } from "./WorkbenchReview";
import { readNexAgentSkin, writeNexAgentSkin, type NexAgentSkinId } from "./skins";
import { readCompanionsEnabled, useWorkspaceTelemetry, writeCompanionsEnabled } from "./composer-telemetry";
import type { CliAnswerDecision, CliDeviceView, CliLaunchOptions, CliRequestView, CliSessionKey, CliSessionView } from "../../../shared/cli-agents";
import { desktop } from "../api";
import { closeTopLayer, type BackStep } from "../android-back";
import { BrandMark } from "../components/BrandMark";
import { CliApiError, answerRequest, cliErrorText, fetchSnapshot, hideSession, hideSessions } from "./api";
import { ForkDialog, type CliBotChoice } from "./ForkDialog";
import { NewSessionComposer } from "./NewSessionComposer";
import { apiDirectorySource } from "./directory-source";
import { isLaunchKey, launchRow, launchStatus, useLaunches } from "./use-launches";
import { newRequests, newlyWaiting, notifyRequest, notifyWaiting, sessionStates } from "./notifications";
import { cardState, pendingCounts, pendingViews } from "./requests";
import { forkParentKey, groupSessions, listTitle, projectOf, recentCwds, sessionTitle } from "./session-model";
import { useWorkbenchTree } from "./use-workbench";
import { useCliTeams } from "./use-teams";
import type { WorkbenchMeta } from "./SessionList";
import { archiveWorkbenchSession, branchSession, deleteWorkbenchSession, renameWorkbenchSession, startSession, type WorkbenchRef } from "./api";
import { useCliRequests } from "./use-requests";
import { TimelinePane } from "./timeline/TimelinePane";
import type { RowName } from "./timeline/timeline-model";
import { SessionList } from "./SessionList";
import { Composer, transferComposerDraft } from "./Composer";
import { useSideChats } from "./use-side-chats";
import { TerminalView } from "./TerminalView";
import { SessionPane } from "./SessionPane";
import { FileTab } from "./FileTab";
import { CliFileOpenContext, useLocalDeviceId, type CliOpenFile } from "./file-open";
import { resolveFileRef } from "../../../shared/cli-files";
import { CLOSE_UNAUTHORIZED, CliStream, type StreamStatus } from "./stream";

const SELECTED_KEY = "nexbot.cliSelected";
const SIDE_WIDTH_KEY = "nexagent.sideWidth";
/** The right panel and the conversation never get narrower than these while dragging. */
const SIDE_MIN = 320, CONVERSATION_MIN = 360;

type Selection = CliSessionKey | "timeline" | null;
function readSelected(): Selection {
  try {
    const fromQuery = new URLSearchParams(location.search).get("select") as CliSessionKey | null;
    if (fromQuery) return fromQuery;
    return (localStorage.getItem(SELECTED_KEY) as CliSessionKey | null) || null;
  } catch { return null; }
}

function writeSelected(key: Selection): void {
  try {
    if (key) localStorage.setItem(SELECTED_KEY, key);
    else localStorage.removeItem(SELECTED_KEY);
  } catch { /* storage unavailable */ }
}

/** The assistant the user last talked to, to start the pick from. */
function readLastBot(): string | undefined {
  try { return localStorage.getItem("nexbot.selectedAgent") || undefined; } catch { return undefined; }
}

/** The list over HTTP once, then kept current by the stream. */
function useCliList(stream: CliStream, onRequests: (views: readonly CliRequestView[]) => void) {
  const [devices, setDevices] = useState<CliDeviceView[]>([]);
  const [sessions, setSessions] = useState<CliSessionView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState<StreamStatus>(stream.status);
  const generation = useRef(0);

  const reload = useCallback(async () => {
    const mine = ++generation.current;
    setError("");
    try {
      const snapshot = await fetchSnapshot();
      if (generation.current !== mine) return;
      setDevices(snapshot.devices);
      setSessions(snapshot.sessions);
      onRequests(snapshot.requests ?? []);
      setLoaded(true);
    } catch (cause) {
      if (generation.current !== mine) return;
      setError(cliErrorText(cause, "读取失败"));
      setLoaded(true);
    }
  }, [onRequests]);

  useEffect(() => {
    void reload();
    const release = stream.subscribeList();
    const off = stream.on((event) => {
      if (event.type === "status") {
        setStatus(event.status);
        if (event.status === "closed" && event.code === CLOSE_UNAUTHORIZED) window.dispatchEvent(new Event("nex-session-expired"));
        return;
      }
      if (event.type !== "message") return;
      const message = event.message;
      if (message.type === "list") {
        // a push is newer than any HTTP answer still in flight
        generation.current++;
        setDevices(message.devices);
        setSessions(message.sessions);
        setLoaded(true);
        setError("");
      } else if (message.type === "list.delta") {
        const removed = new Set<string>(message.removes);
        setSessions((current) => {
          const next = new Map(current.filter((session) => !removed.has(session.key)).map((session) => [session.key, session]));
          for (const session of message.upserts) next.set(session.key, session);
          return [...next.values()];
        });
        if (message.devices) setDevices(message.devices);
      }
    });
    return () => {
      generation.current++;
      off();
      release();
    };
  }, [stream, reload]);

  return { devices, sessions, setSessions, loaded, error, setError, status, reload };
}

/** What the NexAgent sidebar shows in place of the contacts. */
export interface CliSidebarSlot { list: ReactNode; onCreate(): void; }

export interface CliAgentsWorkspaceProps {
  /** a renderer puts the session list into the app sidebar; a plain node keeps the list in its own column */
  sidebar: ReactNode | ((slot: CliSidebarSlot) => ReactNode);
  /** false on narrow screens: the list keeps its own full-width view and the sidebar drawer leaves it out */
  sidebarList?: boolean;
  directoryFooter?: ReactNode;
  overlay?: ReactNode;
  dark: boolean;
  collapsed: boolean;
  /** the NexAgent brand above the phone list: straight back to NexBot */
  onSwitchMode(): void;
  onModelSettings?(): void;
  /** Opens usage statistics focused on a specific calendar date (YYYY-MM-DD). */
  onOpenStatsDate?(date: string): void;
  /** the user's assistants, for "交给助手" */
  bots?: readonly CliBotChoice[];
  /** after a fork: open the assistant's new topic */
  onOpenTopic?(botId: string, conversationId: string): void;
  /** Timeline view is temporarily visible only to admin accounts. */
  canViewTimeline?: boolean;
  /** Settings content shown in the main pane while keeping the NexAgent sidebar mounted. */
  settingsView?: ReactNode;
  /** Leaves Settings when the user picks a NexAgent destination from the sidebar. */
  onExitSettings?(): void;
  /** tests pass their own stream */
  stream?: CliStream;
}

export function CliAgentsWorkspace(props:CliAgentsWorkspaceProps) {
  return <WorkbenchProvider><Workspace {...props}/></WorkbenchProvider>;
}
function Workspace({ sidebar, sidebarList = true, directoryFooter, overlay, dark, collapsed, canViewTimeline = false, onSwitchMode, onModelSettings, onOpenStatsDate, bots, onOpenTopic, settingsView, onExitSettings, stream: provided }: CliAgentsWorkspaceProps) {
  const review=useReview();
  const [railWidth,setRailWidth]=useState(()=>{try{return Number(localStorage.getItem("nexagent.railWidth"))||272}catch{return 272}});
  const [skin, setSkin] = useState<NexAgentSkinId>(readNexAgentSkin);
  const handleSkinChange = useCallback((next: NexAgentSkinId) => {
    setSkin(next);
    writeNexAgentSkin(next);
  }, []);
  const [companionsEnabled, setCompanionsEnabled] = useState<boolean>(readCompanionsEnabled);
  const handleCompanionsChange = useCallback((next: boolean) => {
    setCompanionsEnabled(next);
    writeCompanionsEnabled(next);
  }, []);
  const workspaceTelemetry = useWorkspaceTelemetry(!review);
  const didSelect=useRef(false);
  const stream = useMemo(() => provided ?? new CliStream(), [provided]);
  useEffect(() => {
    stream.start();
    const wake = () => stream.checkAlive();
    const visible = () => { if (document.visibilityState === "visible") stream.checkAlive(); };
    window.addEventListener("online", wake);
    window.addEventListener("focus", wake);
    document.addEventListener("visibilitychange", visible);
    return () => {
      window.removeEventListener("online", wake);
      window.removeEventListener("focus", wake);
      document.removeEventListener("visibilitychange", visible);
      stream.stop();
    };
  }, [stream]);

  const requests = useCliRequests(stream);
  const { devices, sessions, setSessions, loaded, error, setError, status, reload } = useCliList(stream, requests.merge);
  const [reloadToken, setReloadToken] = useState(0);
  const tree = useWorkbenchTree(stream, loaded, reloadToken);
  const teams = useCliTeams(stream, loaded, reloadToken);
  /** What SessionList reads: display title, tree parent and the mutation handles. */
  const listMeta = useMemo(() => {
    const byId = new Map(tree.map((row) => [row.id, row]));
    const map = new Map<CliSessionKey, WorkbenchMeta>();
    for (const row of tree) {
      if (!row.sessionKey) continue;
      const parent = row.parentId ? byId.get(row.parentId) : undefined;
      map.set(row.sessionKey, {
        title: row.title,
        parent: parent?.sessionKey ?? null,
        kind: row.kind === "side" ? "side" : row.kind === "fork" ? "fork" : row.kind === "worker" ? "worker" : undefined,
        archived: row.archived,
        id: row.id,
        version: row.version,
      });
    }
    return map;
  }, [tree]);
  /** The session list's names and nesting for the timeline, as one map that stays the same while they do. */
  const timelineNameList = useMemo(() => JSON.stringify(sessions.map((s): [CliSessionKey, RowName] => {
    const own = listMeta.get(s.key), binding = teams.index.workerBySession.get(s.key);
    return [s.key, { title: listTitle(s, own?.title, binding?.worker.title), parent: own?.parent || binding?.run.leadKey || forkParentKey(s) || null }];
  })), [sessions, listMeta, teams.index]);
  const timelineNames = useMemo(() => new Map<CliSessionKey, RowName>(JSON.parse(timelineNameList) as [CliSessionKey, RowName][]), [timelineNameList]);
  const runWorkbenchAction = useCallback(async (action: "fork" | "rename" | "archive" | "restore" | "delete", session: Pick<CliSessionView, "key" | "deviceId" | "engine" | "cwd">, value?: { title?: string; row?: { id?: string; version?: number }; launch?: CliLaunchOptions }): Promise<{ key?: CliSessionKey }> => {
    if (isLaunchKey(session.key)) throw new Error("会话还在启动");
    if (action === "fork") {
      // the branch row exists first; the device session binds to it on start
      const created = await branchSession(session.key, value?.title ?? "", crypto.randomUUID());
      // forkFrom: the child carries the parent's conversation instead of starting blank
      let started: { key: CliSessionKey };
      try {
        started = await startSession(session.deviceId, session.engine, session.cwd, { parentId: created.id, forkFrom: session.key, ...value?.launch });
      } catch (cause) {
        // a row that never got its session would sit in Core unseen: settle it,
        // and let the list show why (an old executor or a harness without fork)
        await deleteWorkbenchSession({ id: created.id, expectedVersion: created.version }).catch(() => undefined);
        setReloadToken(token => token + 1);
        throw new Error(cliErrorText(cause, "分支会话启动失败"));
      }
      setReloadToken(token => token + 1);
      void reload();
      return { key: started.key };
    }
    // a session the workbench never touched has no logical row: its key is
    // enough, Core creates the row with this first change
    const id = value?.row?.id, version = value?.row?.version;
    const ref: WorkbenchRef = id && version !== undefined ? { id, expectedVersion: version } : { key: session.key };
    if (action === "rename") await renameWorkbenchSession(ref, value?.title ?? "");
    else if (action === "archive") await archiveWorkbenchSession(ref, true);
    else if (action === "restore") await archiveWorkbenchSession(ref, false);
    else if (action === "delete") await deleteWorkbenchSession(ref);
    setReloadToken(token => token + 1);
    return {};
  }, [reload]);
  const [selection, setSelectedKey] = useState<Selection>(() => {
    const initial = readSelected();
    return initial === "timeline" && !canViewTimeline ? null : initial;
  });
  useEffect(() => {
    if (!canViewTimeline && selection === "timeline") setSelectedKey(null);
  }, [canViewTimeline, selection]);
  const selectedKey = selection === "timeline" ? null : selection;
  const requestsRef = useRef(requests);
  requestsRef.current = requests;
  const launcher = useLaunches(
    sessions,
    () => { setReloadToken(token => token + 1); void reload(); },
    (key) => requestsRef.current.store.get(key)?.some((record) => cardState(record, requestsRef.current.now) === "pending") ?? false,
  );
  const [mobileView, setMobileView] = useState<"list" | "pane">("list");
  const [creating, setCreating] = useState<{ deviceId?: string; cwd?: string } | null>(null);
  const [autoFocusKey, setAutoFocusKey] = useState<CliSessionKey | null>(null);
  const [forking, setForking] = useState<{ session: CliSessionView; itemId?: string } | null>(null);

  const select = useCallback((key: CliSessionKey | null, keepComposerFocus = false) => {
    didSelect.current=true;
    setCreating(null);
    setAutoFocusKey(keepComposerFocus ? key : null);
    setSelectedKey(key);
    if (key) setMobileView("pane");
    onExitSettings?.();
  }, [onExitSettings]);

  const canForkCliSession = useCallback((target: CliSessionView, dev: CliDeviceView | undefined) => {
    if (isLaunchKey(target.key)) return false;
    if (teams.index.workerBySession.has(target.key)) return false;
    const parent = listMeta.get(target.key)?.parent;
    if (parent && listMeta.get(parent)?.parent) return false;
    return !!dev?.online && dev.cliAgents?.terminal?.ready !== false && !!dev.cliAgents?.forkEngines?.includes(target.engine);
  }, [teams.index.workerBySession, listMeta]);

  const forkCliSession = useCallback(async (target: CliSessionView) => {
    const res = await runWorkbenchAction("fork", target);
    if (!res.key) throw new Error("分支会话启动失败");
    select(res.key);
  }, [runWorkbenchAction, select]);

  useEffect(() => {
    if (!isLaunchKey(selection)) writeSelected(selection);
  }, [selection]);

  // Stable React pane key across `launch:... -> target` and `continueSession` key promotions
  // so neither SessionPane, TranscriptView, nor Composer unmounts mid-flight.
  const paneKeyAliases = useRef(new Map<CliSessionKey, string>());
  const logicalPaneKey = (key: CliSessionKey) => paneKeyAliases.current.get(key) ?? key;

  const replaceSelection = useCallback((previous: CliSessionKey, next: CliSessionKey) => {
    if (previous !== next) {
      paneKeyAliases.current.set(next, paneKeyAliases.current.get(previous) ?? previous);
    }
    setSelectedKey((current) => current === previous ? next : current);
  }, []);

  // archived (and the older "hidden") sessions stay in the groups: the list shows them in its archive view
  // sessions still starting show first; a started one keeps its placeholder until its first message is out
  const listed = useMemo(() => {
    const starting = new Set(launcher.launches.map((launch) => launch.target).filter(Boolean));
    return [...launcher.launches.map(launchRow), ...sessions.filter((session) => !starting.has(session.key))];
  }, [launcher.launches, sessions]);
  const groups = useMemo(() => groupSessions(devices, listed, true), [devices, listed]);
  const launching = launcher.launches.find((launch) => launch.key === selectedKey) ?? null;
  const devicesRef = useRef(devices);
  devicesRef.current = devices;
  const dirSource = useCallback((deviceId: string) => apiDirectorySource(deviceId, () => devicesRef.current.find((device) => device.id === deviceId)?.cliAgents?.features), []);
  const recentFor = useCallback((deviceId: string) => recentCwds(sessions, deviceId), [sessions]);
  const create = useCallback((next: { deviceId?: string; cwd?: string }) => { setCreating(next); setMobileView("pane"); onExitSettings?.(); }, [onExitSettings]);
  // A background launch can replace the placeholder without taking the user out of the directory.
  useEffect(() => {
    const moved = launcher.done.find((launch) => launch.key === selectedKey);
    if (!moved?.target) return;
    if (document.activeElement?.matches("textarea") || autoFocusKey === moved.key) {
      setAutoFocusKey(moved.target);
    }
    transferComposerDraft(moved.key, moved.target);
    replaceSelection(moved.key, moved.target);
  }, [launcher.done, selectedKey, autoFocusKey, replaceSelection]);
  const selected = sessions.find(s => s.key===selectedKey && !review?.records[s.key]?.deleted && !review?.records[s.key]?.archived && review?.records[s.key]?.kind!=="side" && (review || (listMeta.get(s.key)?.kind!=="side" && !s.sideOf))) ?? null;
  // a session being started opens as itself; the computer starts it in the background
  const paneSession = launching ? launchRow(launching) : selected;
  const openComposer = () => {
    if (!sidebarList && creating) { setMobileView("pane"); onExitSettings?.(); }
    else create({ deviceId: selected?.deviceId, cwd: selected ? projectOf(selected, review?.checkouts?.[selected.cwd]?.project).root || undefined : undefined });
  };
  const sideHost = useMemo(() => review ? undefined : { meta: listMeta, refresh: () => { setReloadToken(token => token + 1); void reload(); } }, [review, listMeta, reload]);
  const sideChats=useSideChats(selectedKey,sessions,sideHost);
  /** Side chats start a new session on the session's computer, so it must run there (the preview fixture only has Claude). */
  const canSide = (entry: CliSessionView) => review ? entry.engine==="claude"
    : (entry.engine==="claude" || entry.engine==="codex" || entry.engine==="zcode" || entry.engine==="agy") && entry.online && !!devices.find(d => d.id===entry.deviceId)?.cliAgents?.engines.includes(entry.engine);
  const {draft:sideDraft,session:side,file:sideFile}=sideChats;
  const localDeviceId=useLocalDeviceId();
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const localDeviceIdRef = useRef(localDeviceId);
  localDeviceIdRef.current = localDeviceId;
  const openFileTab=sideChats.openFile;
  const openFile=useCallback<CliOpenFile>((key,ref,external)=>{
    const owner=sessionsRef.current.find(s=>s.key===key);
    // Ctrl/⌘ on the session's own computer: straight to the file's default app
    if(external && owner && owner.deviceId===localDeviceIdRef.current && desktop?.openPath){
      void desktop.openPath(resolveFileRef(owner.cwd,ref.path)).then(result=>{if(!result.ok)openFileTab(key,ref)},()=>openFileTab(key,ref));
      return;
    }
    openFileTab(key,ref);
  },[openFileTab]);
  // the right panel's width, dragged on its left edge; remembered, double-click restores the default
  const bodyRef=useRef<HTMLDivElement>(null);
  const [sideWidth,setSideWidth]=useState<number|null>(()=>{try{const value=Number(localStorage.getItem(SIDE_WIDTH_KEY));return value>=SIDE_MIN?value:null}catch{return null}});
  const [resizing,setResizing]=useState(false);
  const resizeSide=useCallback((clientX:number)=>{
    const box=bodyRef.current?.getBoundingClientRect();
    if(!box)return;
    setSideWidth(Math.round(Math.max(SIDE_MIN,Math.min(box.right-clientX,box.width-CONVERSATION_MIN))));
  },[]);
  const saveSideWidth=useCallback(()=>{setSideWidth(width=>{try{if(width)localStorage.setItem(SIDE_WIDTH_KEY,String(width))}catch{}return width})},[]);
  const terminalActive=sideChats.selected?.id===sideChats.terminalId;
  const terminalMounted=sideChats.tabs.some(t=>t.id===sideChats.terminalId);
  useEffect(()=>{
    if (!review||!loaded||didSelect.current)return;
    const target=selected || sessions.find(s=>s.key===review.initial);
    if(target){didSelect.current=true;select(target.key)}
  },[review,loaded,selected,sessions,select]);
  function resize(value:number){
    const width=Math.round(Math.max(220,Math.min(value,Math.min(520,innerWidth*.47))));
    setRailWidth(width);try{localStorage.setItem("nexagent.railWidth",String(width))}catch{}
  }

  const pending = useMemo(() => {
    const counts = pendingCounts(requests.store, requests.now);
    for (const launch of launcher.launches) {
      const count = launch.target ? counts.get(launch.target) : undefined;
      if (count) counts.set(launch.key, count);
    }
    return counts;
  }, [requests.store, requests.now, launcher.launches]);

  // one notification per new request, and per session that starts waiting, while the page is hidden
  const previous = useRef<Map<string, CliSessionView["state"]> | null>(null);
  const previousRequests = useRef<Set<string> | null>(null);
  useEffect(() => {
    if (!loaded) return;
    const open = pendingViews(requests.store, requests.now);
    const told = new Set<string>();
    for (const request of newRequests(previousRequests.current, open)) {
      if (notifyRequest(request, sessions.find((session) => session.key === request.key), select)) told.add(request.key);
    }
    for (const session of newlyWaiting(previous.current, sessions)) if (!told.has(session.key)) notifyWaiting(session, select);
    previous.current = sessionStates(sessions);
    previousRequests.current = new Set(open.map((request) => request.id));
  }, [loaded, sessions, requests.store, requests.now, select]);

  const answer = useCallback(async (key: CliSessionKey, id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean) => {
    await answerRequest(id, decision, answers, always);
    requests.answered(key, id, decision, always);
  }, [requests.answered]);

  const hide = async (session: CliSessionView, hidden: boolean) => {
    setSessions((current) => current.map((entry) => (entry.key === session.key ? { ...entry, hidden } : entry)));
    try {
      await hideSession(session.key, hidden);
    } catch (cause) {
      setSessions((current) => current.map((entry) => (entry.key === session.key ? { ...entry, hidden: session.hidden } : entry)));
      setError(cliErrorText(cause));
    }
  };

  const hideMany = async (projectSessions: readonly CliSessionView[], hidden: boolean) => {
    if (!projectSessions.length) return;
    const before = new Map(projectSessions.map((session) => [session.key, session.hidden]));
    const keys = [...before.keys()];
    // Flip every session in one state update so selected projects disappear or appear together.
    setSessions((current) => current.map((entry) => (before.has(entry.key) ? { ...entry, hidden } : entry)));
    try {
      await hideSessions(keys, hidden);
    } catch (cause) {
      // Older Core only accepts a single `key`: keep the single optimistic flip and send in parallel.
      if (keys.length > 1 && cause instanceof CliApiError && (cause.code === "invalid" || cause.status === 400)) {
        const results = await Promise.allSettled(keys.map((key) => hideSession(key, hidden)));
        const failed = new Set<CliSessionKey>();
        let firstError: unknown;
        results.forEach((result, index) => {
          if (result.status === "rejected") {
            failed.add(keys[index]);
            firstError ??= result.reason;
          }
        });
        if (failed.size) {
          setSessions((current) => current.map((entry) => (failed.has(entry.key) ? { ...entry, hidden: before.get(entry.key)! } : entry)));
          setError(cliErrorText(firstError));
          throw firstError;
        }
        return;
      }
      setSessions((current) => current.map((entry) => (before.has(entry.key) ? { ...entry, hidden: before.get(entry.key)! } : entry)));
      setError(cliErrorText(cause));
      throw cause;
    }
  };

  // Android's back gesture goes up one level inside NexAgent and never switches to NexBot: what sits on top closes
  // first (the app-wide handler does that), then the side panel, the page's own panel, the open page back to the
  // list, the list's search or archive, and last the app goes to the background.
  const listBack = useRef<(() => boolean) | null>(null) as BackStep, paneBack = useRef<(() => boolean) | null>(null) as BackStep;
  const showingSettings = Boolean(settingsView);
  useEffect(() => {
    if (desktop?.platform !== "android") return;
    // the app-wide handler stands aside while NexAgent is shown, so this one alone answers the gesture;
    // while Settings is open on top of NexAgent, AgentDesktop owns back navigation through Settings.
    const back = () => {
      if (showingSettings) return;
      if (closeTopLayer()) return;
      if (forking) { setForking(null); return; }
      if (sideChats.selected) { sideChats.select(null); return; }
      if (paneBack.current?.()) return;
      if (!sidebarList && mobileView === "pane") { setMobileView("list"); return; }
      if (listBack.current?.()) return;
      void desktop?.minimize?.();
    };
    window.addEventListener("nex-android-back", back);
    return () => window.removeEventListener("nex-android-back", back);
  }, [showingSettings, forking, sideChats, sidebarList, mobileView]);

  const list = (
    <>
      {!loaded ? <div className="cli-empty" role="status">正在读取…</div> : null}
      {loaded && !groups.length ? <div className="cli-empty">还没有电脑接入</div> : null}
      <SessionList
        back={listBack}
        groups={groups}
        selectedKey={showingSettings ? null : selectedKey}
        timeline={review || !canViewTimeline ? undefined : { open: () => { didSelect.current = true; setCreating(null); setSelectedKey("timeline"); setMobileView("pane"); onExitSettings?.(); },
          waiting: sessions.filter(s => s.online && !s.hidden && s.state === "waiting").length, selected: !showingSettings && selection === "timeline" && !creating }}
        pending={pending}
        workbench={review ? undefined : listMeta}
        teams={teams.index}
        onWorkbenchAction={review ? undefined : {
          fork: (session, title) => runWorkbenchAction("fork", session, { title }),
          rename: async (session, row, title) => { await runWorkbenchAction("rename", session, { title, row: { id: row?.id, version: row?.version } }); },
          archive: async (session, row, archived) => {
            if (archived || session.archived || row?.archived) {
              await runWorkbenchAction(archived ? "archive" : "restore", session, { row: { id: row?.id, version: row?.version } });
              if (!archived && session.hidden) await hide(session, false).catch(() => undefined);
            } else if (!archived && session.hidden) {
              await hide(session, false);
            }
            const workers = teams.index.workerKeysByLead.get(session.key) ?? [];
            for (const workerKey of workers) {
              const workerSession = sessions.find((entry) => entry.key === workerKey);
              if (!workerSession) continue;
              const workerRow = listMeta.get(workerKey);
              await runWorkbenchAction(archived ? "archive" : "restore", workerSession, { row: { id: workerRow?.id, version: workerRow?.version } }).catch(() => undefined);
            }
          },
          remove: async (session, row) => {
            await runWorkbenchAction("delete", session, { row: { id: row?.id, version: row?.version } });
            if (selectedKey === session.key) setSelectedKey(null);
          },
        }}
        onSelect={select}
        reloadSessions={reload}
        onNew={(deviceId, cwd) => create({ deviceId, cwd })}
        onHideProjectSessions={async (_device, projectSessions, hidden) => { await hideMany(projectSessions, hidden); }}
        onCreate={openComposer}
        skin={skin}
        onSkinChange={handleSkinChange}
        companionsEnabled={companionsEnabled}
        onCompanionsChange={handleCompanionsChange}
      />
    </>
  );
  // the list is rendered in exactly one place: the app sidebar on wide screens, its own column otherwise
  const slotted = typeof sidebar === "function" && sidebarList;
  const sidebarNode = typeof sidebar === "function" ? sidebar({ list: slotted ? list : null, onCreate: openComposer }) : sidebar;
  const linkText = status === "closed" ? "连接已断开" : status === "connecting" && !loaded ? "正在连接" : "";
  const showDirectoryHeader = !showingSettings && !sidebarList && mobileView === "list";
  return (
    <div className="workspace-stage na-stage" data-na-skin={skin} data-shell={desktop?.mode === "client" ? "1" : "0"} data-dark={dark ? "1" : "0"}>
      <div className="app rk-workspace cli-app" data-dark={dark ? "1" : "0"} data-theme="studio" data-left={collapsed ? "closed" : "open"} data-right="closed" data-page={showingSettings ? "settings" : "cli"} data-mobile={mobileView} style={{"--na-width":railWidth+"px"} as import("react").CSSProperties} data-list={slotted ? "sidebar" : undefined}>
        {sidebarNode}
        {!collapsed&&slotted?<div className="na-resize" role="separator" aria-label="调整会话栏宽度" aria-orientation="vertical" aria-valuenow={railWidth} tabIndex={0} onPointerDown={e=>{e.currentTarget.setPointerCapture(e.pointerId);e.preventDefault()}} onPointerMove={e=>{if(e.currentTarget.hasPointerCapture(e.pointerId))resize(e.clientX)}} onKeyDown={e=>{if(e.key==="ArrowRight"||e.key==="ArrowLeft"){e.preventDefault();resize(railWidth+(e.key==="ArrowRight"?12:-12))}}}/>:null}
        <main className="cli-main">
          {showingSettings ? settingsView : <>
          {(showDirectoryHeader || linkText) && <header className="na-workspace-status">
            {showDirectoryHeader && <button type="button" className="na-directory-brand" aria-label="切换到 NexBot" title="切换到 NexBot" onClick={onSwitchMode}><BrandMark agent size={23}/><strong>NexAgent</strong></button>}
            {linkText && <span className="cli-link-state" role="status">{linkText}</span>}
          </header>}
          {error ? (
            <div role="alert" className="cli-banner">
              {error}
              <button type="button" className="text-button" onClick={() => { setError(""); void reload(); }}>重新加载</button>
            </div>
          ) : null}
          <CliFileOpenContext.Provider value={openFile}>
          <div className="cli-body" ref={bodyRef} data-side={sideChats.selected?(sideFile?"file":"open"):undefined}
            data-side-sized={sideChats.selected && sideWidth ? "1" : undefined} data-resizing={resizing || undefined}
            style={sideWidth ? {"--na-side-w":sideWidth+"px"} as import("react").CSSProperties : undefined}>
            {slotted ? null : <aside className="cli-side glass" aria-label="会话目录" aria-busy={!loaded}>{list}</aside>}
            <div className="cli-content glass">
              {creating ? (
                <NewSessionComposer
                  key={`${creating.deviceId ?? ""}\n${creating.cwd ?? ""}`}
                  devices={devices}
                  initialDeviceId={creating.deviceId}
                  initialCwd={creating.cwd}
                  recents={recentFor}
                  source={dirSource}
                  calendarDays={workspaceTelemetry.overview?.calendar}
                  streakDays={workspaceTelemetry.overview?.summary?.currentStreakDays}
                  onOpenStatsDate={onOpenStatsDate}
                  onShowDirectory={() => setMobileView("list")}
                  onLaunch={(request) => {
                    const keepFocus = Boolean(document.activeElement?.matches("textarea"));
                    select(launcher.launch(request).key, keepFocus);
                  }}
                />
              ) : canViewTimeline && selection === "timeline" ? (
                <TimelinePane stream={stream} names={timelineNames} onModelSettings={onModelSettings} onSelect={select} onBack={() => setMobileView("list")} />
              ) : paneSession ? (() => {
                const selectedWorker = teams.index.workerBySession.get(paneSession.key);
                const selectedLead = selectedWorker ? sessions.find((entry) => entry.key === selectedWorker.run.leadKey) : undefined;
                const leadTitle = selectedLead ? (listMeta.get(selectedLead.key)?.title || sessionTitle(selectedLead)) : selectedWorker?.run.title;
                const selectedTeamRuns = teams.index.runsByLead.get(paneSession.key);
                const selectedDevice = devices.find((d) => d.id === paneSession.deviceId);
                const canForkTakeover = canForkCliSession(paneSession, selectedDevice);
                return (
                <SessionPane
                  key={logicalPaneKey(paneSession.key)}
                  session={paneSession}
                  device={selectedDevice}
                  title={listMeta.get(paneSession.key)?.title || selectedWorker?.worker.title || (paneSession.title.trim() ? undefined : launcher.echo(paneSession.key)?.text.split("\n")[0])}
                  onTerminalOpen={sideChats.openTerminal}
                  onSideOpen={canSide(paneSession)?(q,m)=>sideChats.open(paneSession,q,m):undefined}
                  sideCount={sideChats.selected?0:sideChats.tabs.filter(t=>t.id!==sideChats.terminalId).length}
                  stream={stream}
                  onKeyChange={(next) => replaceSelection(paneSession.key, next)}
                  onBack={() => setMobileView("list")}
                  back={paneBack}
                  requests={requests.store.get(launching?.target ?? paneSession.key)}
                  now={requests.now}
                  onAnswer={(id, decision, answers, always) => answer(launching?.target ?? paneSession.key, id, decision, answers, always)}
                  onFork={bots?.length && onOpenTopic ? () => setForking({ session: paneSession }) : undefined}
                  onForkTakeover={canForkTakeover ? async (launch) => {
                    const res = await runWorkbenchAction("fork", paneSession, launch ? { launch } : undefined);
                    if (!res.key) throw new Error("分支会话启动失败");
                    return res.key;
                  } : undefined}
                  onBranchReply={canForkTakeover ? () => forkCliSession(paneSession) : undefined}
                  features={selectedDevice?.cliAgents?.features}
                  echo={launcher.echo(paneSession.key)}
                  onEchoSettled={launcher.clearEcho}
                  status={launching ? launchStatus(launching) : undefined}
                  startFailure={launching?.phase === "failed" ? {
                    error: launching.error ?? "没能启动",
                    onRetry: () => launcher.retry(launching.id),
                    onDismiss: () => { launcher.dismiss(launching.id); select(launching.target ?? null); },
                  } : undefined}
                  teamRuns={selectedTeamRuns}
                  workerBinding={selectedWorker}
                  leadTitle={leadTitle}
                  onSelectSession={select}
                  onTeamPause={teams.pause}
                  onTeamResume={teams.resume}
                  onTeamCancel={teams.cancel}
                  onTeamStopWorker={teams.stopWorker}
                  workspaceTelemetry={workspaceTelemetry}
                  companionsEnabled={companionsEnabled}
                  autoFocusComposer={paneSession.key === autoFocusKey}
                />
                );
              })() : (
                <div className="cli-placeholder">选择一个会话</div>
              )}
            </div>
            {sideChats.selected && selected && !creating && <aside className="na-side" aria-label="右侧工作区">
              <div className="na-side-resize" role="separator" aria-orientation="vertical" aria-label="调整右侧栏宽度" title="拖动调整宽度，双击恢复" tabIndex={0}
                onPointerDown={e=>{if(e.button!==0)return;e.currentTarget.setPointerCapture(e.pointerId);e.preventDefault();setResizing(true)}}
                onPointerMove={e=>{if(e.currentTarget.hasPointerCapture(e.pointerId))resizeSide(e.clientX)}}
                onPointerUp={e=>{e.currentTarget.releasePointerCapture?.(e.pointerId);setResizing(false);saveSideWidth()}}
                onPointerCancel={()=>{setResizing(false);saveSideWidth()}}
                onDoubleClick={()=>{setSideWidth(null);try{localStorage.removeItem(SIDE_WIDTH_KEY)}catch{}}}
                onKeyDown={e=>{
                  if(e.key!=="ArrowLeft"&&e.key!=="ArrowRight")return;
                  e.preventDefault();
                  const box=bodyRef.current?.getBoundingClientRect(),side=e.currentTarget.parentElement?.getBoundingClientRect();
                  if(!box||!side)return;
                  resizeSide(box.right-(side.width+(e.key==="ArrowLeft"?24:-24)));saveSideWidth();
                }}/>
              <header className="na-side-tabs"><div className="na-tab-strip" role="tablist" aria-label="右侧工作区" onKeyDown={e=>{
                if(!(e.target instanceof HTMLButtonElement) || e.target.getAttribute("role")!=="tab")return;
                if(!["ArrowLeft","ArrowRight","Home","End"].includes(e.key))return;
                const tabs=Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]'));
                const index=tabs.indexOf(e.target);
                const next=e.key==="Home"?0:e.key==="End"?tabs.length-1:(index+(e.key==="ArrowRight"?1:-1)+tabs.length)%tabs.length;
                e.preventDefault();tabs[next].click();tabs[next].focus();
              }}>
                {sideChats.tabs.map(t=><div key={t.id} className="na-chat-tab" data-active={t.id===sideChats.selected?.id}>
                  <button role="tab" tabIndex={t.id===sideChats.selected?.id?0:-1} aria-selected={t.id===sideChats.selected?.id} onClick={()=>sideChats.select(t.id)} title={t.title}>{t.id===sideChats.terminalId?<SquareTerminal size={14}/>:"page" in t&&t.page?<CodeXml size={13}/>:"file" in t?<FileText size={13}/>:<MessageSquare size={13}/>}<span>{t.title}</span></button>
                  <button aria-label={t.id===sideChats.terminalId?"关闭远程终端":"关闭标签："+t.title} disabled={t.id===sideDraft?.id && sideDraft.busy} onClick={()=>sideChats.close(t.id)}><X size={12}/></button>
                </div>)}
              </div>{canSide(selected) && <button aria-label="新建侧边聊天" title="新建侧边聊天" onClick={()=>void sideChats.open(selected,"","",true)}><Plus size={15}/></button>}
              <button className="na-side-hide" aria-label={terminalActive?"收起侧边栏":"关闭侧边会话"} title="收起侧边栏" onClick={()=>sideChats.select(null)}><PanelLeftOpen size={15}/></button></header>
              {terminalMounted ? <TerminalView key={selected.key} sessionKey={selected.key} stream={stream} connected={status==="open"} dark={dark} hidden={!terminalActive}/> : null}
              {!terminalActive && (sideFile ? <FileTab key={sideFile.id} target={sideFile} session={sessions.find(s=>s.key===sideFile.key)}
                  deviceName={devices.find(d=>d.id===sessions.find(s=>s.key===sideFile.key)?.deviceId)?.name}
                  local={!!localDeviceId && sessions.find(s=>s.key===sideFile.key)?.deviceId===localDeviceId}
                  onOpenFile={(key,ref,external,base)=>external?openFile(key,base?{...ref,path:resolveFileRef(base,ref.path)}:ref,true):sideChats.openFile(key,ref,base)}
                  onTitle={title=>sideChats.titleFile(sideFile.id,title)}/>
                : side ? <SessionPane key={side.key} session={side} stream={stream} compact onBranchReply={canForkCliSession(side, devices.find(d => d.id===side.deviceId)) ? () => forkCliSession(side) : undefined} features={devices.find(d => d.id===side.deviceId)?.cliAgents?.features} onSideOpen={canSide(side)?(q,m)=>sideChats.open(side,q,m):undefined} onBack={()=>sideChats.select(null)} onKeyChange={sideChats.changeSession} requests={requests.store.get(side.key)} now={requests.now} onAnswer={(id,d,a,al)=>answer(side.key,id,d,a,al)}/>
                : sideDraft && <section className="na-side-blank"><Composer key={sideDraft.id} session={sideDraft.source} features={devices.find(d => d.id===sideDraft.source.deviceId)?.cliAgents?.features}
                  draft={{...sideDraft,busy:sideDraft.busy||sideDraft.sent,configure:(model,effort)=>sideChats.patch(sideDraft.id,{model,effort})}}
                  onSend={text=>sideChats.send(sideDraft,text)} onInterrupt={async()=>{}}/></section>)}
            </aside>}
          </div>
          </CliFileOpenContext.Provider>
          {showDirectoryHeader && directoryFooter && <div className="na-directory-footer">{directoryFooter}</div>}
          </>}
        </main>
      </div>
      {!showingSettings && forking && bots && onOpenTopic ? (
        <ForkDialog
          session={forking.session}
          itemId={forking.itemId}
          bots={bots}
          initialBotId={readLastBot()}
          onClose={() => setForking(null)}
          onForked={(botId, conversationId) => { setForking(null); onOpenTopic(botId, conversationId); }}
        />
      ) : null}
      {overlay}
    </div>
  );
}
