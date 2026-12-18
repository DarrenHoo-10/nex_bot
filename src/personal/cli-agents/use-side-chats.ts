import {useCallback,useEffect,useRef,useState} from "react";
import {isCliKey,type CliSessionKey,type CliSessionView} from "../../../shared/cli-agents";
import {useReview} from "./WorkbenchReview";
import {CliApiError,branchSession,deleteWorkbenchSession,sendMessage,startSession} from "./api";
import {transferGoal} from "./composer-additions";
import {discardComposerDraft} from "./Composer";
import {resolveFileRef,type FileRef} from "../../../shared/cli-files";
import {fileTabTitle,type FileTabTarget} from "./FileTab";
import {listTitle} from "./session-model";

export interface ExecutionTarget {
  key: CliSessionKey;
  turnId: string;
  epoch: number;
}

interface Draft {
  id:string; parent:CliSessionKey; source:CliSessionView; quote:string; message:string;
  model:string; effort:string; target?:CliSessionKey; sent?:boolean; busy?:boolean;
}

/** What a production side chat reads from Core's workbench rows. */
export interface SideChatHost {
  /** Core's rows by native key: kind, parent session and display title */
  meta:ReadonlyMap<CliSessionKey,{title:string;parent?:CliSessionKey|null;kind?:"fork"|"side"|"worker"}>;
  /** Optional display title resolver (e.g. including worker titles) for pinned tabs. */
  title?(key:CliSessionKey):string;
  /** a row or a session was created: read the tree and the session list again */
  refresh():void;
}

export interface SideChatOptions {
  /** Pinned tabs are desktop-only (>=1024px); when false they are neither shown nor pinned. */
  pinnedEnabled?: boolean;
  /** True once the session list has loaded, so persisted missing keys can be pruned safely. */
  sessionsLoaded?: boolean;
  /** Account/workspace identifier so switching accounts never shares or clears another account's pins. */
  storageScope?: string;
}

export interface SideTab {
  id: string;
  title: string;
  pinned?: CliSessionKey;
  file?: boolean;
  page?: boolean;
}

/** What a draft has already done in Core. A retry of a failed first send picks
 * up here instead of creating a second row or session. */
interface Attempt {
  branchRequestId:string; clientMessageId:string; requestId:string; body:string;
  row?:{id:string;version:number}; key?:CliSessionKey;
}

const MAX_FILE_TABS=3;
export const MAX_PINNED_TABS=3;
export const PINNED_SESSIONS_KEY="nexbot.cliPinned";
export const pinnedStorageKey=(scope?:string)=>scope ? `${PINNED_SESSIONS_KEY}:${scope}` : PINNED_SESSIONS_KEY;
const pinTabId=(key:CliSessionKey)=>"pin:"+key;
export const quotedText=(quote:string,text:string)=>"引用「"+quote+"」\n\n"+text;
const wait=(ms:number)=>new Promise(resolve=>setTimeout(resolve,ms));

function parsePinnedList(raw:string|null):CliSessionKey[] {
  if(!raw)return [];
  const parsed:unknown=JSON.parse(raw);
  if(!Array.isArray(parsed))return [];
  const seen=new Set<CliSessionKey>();
  const keys:CliSessionKey[]=[];
  for(const entry of parsed) {
    if(isCliKey(entry) && !seen.has(entry)){seen.add(entry);keys.push(entry);}
  }
  return keys;
}

function readStoredPinned(storageKey:string):CliSessionKey[] {
  try {
    return parsePinnedList(localStorage.getItem(storageKey)).slice(-MAX_PINNED_TABS);
  } catch { return []; }
}

function writePinned(storageKey:string,keys:readonly CliSessionKey[]):void {
  try {
    if(keys.length)localStorage.setItem(storageKey,JSON.stringify(keys));
    else localStorage.removeItem(storageKey);
  } catch { /* storage unavailable */ }
}

/** Claims only legacy global pins that exist in the current account's loaded sessions. */
function claimLegacyPinned(storageKey:string,present:ReadonlySet<CliSessionKey>):CliSessionKey[] {
  if(storageKey===PINNED_SESSIONS_KEY)return [];
  try {
    const raw=localStorage.getItem(PINNED_SESSIONS_KEY);
    if(!raw)return [];
    const legacy=parsePinnedList(raw);
    const claimed=legacy.filter(key=>present.has(key));
    if(!claimed.length)return [];
    const remaining=legacy.filter(key=>!present.has(key));
    writePinned(PINNED_SESSIONS_KEY,remaining);
    return claimed;
  } catch { return []; }
}

export function useSideChats(parent:CliSessionKey|null,sessions:CliSessionView[],host?:SideChatHost,options?:SideChatOptions) {
  const review=useReview();
  const pinnedEnabled=options?.pinnedEnabled ?? true;
  const sessionsLoaded=options?.sessionsLoaded ?? true;
  const storageKey=pinnedStorageKey(options?.storageScope);
  const storageKeyRef=useRef(storageKey);
  storageKeyRef.current=storageKey;
  const [drafts,setDrafts]=useState<Draft[]>([]);
  const [active,setActive]=useState<string|null>(null);
  const [closed,setClosed]=useState<string[]>([]);
  const [terminals,setTerminals]=useState<CliSessionKey[]>([]);
  // per-account pinned sessions, kept across main-session switches and persisted in localStorage
  const sessionKeys=sessions.map(s=>s.key);
  const sessionKeysId=JSON.stringify(sessionKeys);
  const [pinned,setPinned]=useState<CliSessionKey[]>(()=>readStoredPinned(storageKey));
  const [scopeState,setScopeState]=useState<{
    key:string;
    ready:boolean;
    sawUnloaded:boolean;
    switchKeys:string|null;
    lastKeys:readonly CliSessionKey[];
  }>(()=>({
    key:storageKey,
    ready:true,
    sawUnloaded:!sessionsLoaded,
    switchKeys:null,
    lastKeys:sessionKeys,
  }));
  if(scopeState.key!==storageKey) {
    const prevKeys=new Set(scopeState.lastKeys);
    const alreadyFresh=sessionsLoaded && sessionKeys.length>0 && sessionKeys.every(k=>!prevKeys.has(k));
    setScopeState({
      key:storageKey,
      ready:alreadyFresh,
      sawUnloaded:!sessionsLoaded,
      switchKeys:alreadyFresh ? null : sessionKeysId,
      lastKeys:sessionKeys,
    });
    setPinned(readStoredPinned(storageKey));
    if(active?.startsWith("pin:"))setActive(null);
  } else if(!scopeState.ready) {
    if(!sessionsLoaded && !scopeState.sawUnloaded) {
      setScopeState({...scopeState,sawUnloaded:true});
    } else if(sessionsLoaded && (scopeState.sawUnloaded || sessionKeysId!==scopeState.switchKeys)) {
      setScopeState({...scopeState,ready:true,switchKeys:null,lastKeys:sessionKeys});
    }
  } else if(scopeState.lastKeys.length!==sessionKeys.length || scopeState.lastKeys.some((k,i)=>k!==sessionKeys[i])) {
    setScopeState({...scopeState,lastKeys:sessionKeys});
  }
  const prunedScopesRef=useRef(new Set<string>());
  const rekeyedKeysRef=useRef(new Map<string,Set<CliSessionKey>>());
  // sessions promoted to a new key (e.g. stopped side chat resumed) stay visible until Core lists the new key
  const [promoted,setPromoted]=useState<Array<{key:CliSessionKey;parent:CliSessionKey;title:string;session:CliSessionView}>>([]);
  // file viewer tabs, kept per main session like side chats
  const [files,setFiles]=useState<(FileTabTarget&{parent:CliSessionKey;title?:string})[]>([]);
  const terminalId="terminal:"+parent;
  // One reusable execution tab per main workspace, never a chat or a draft.
  const executionId="execution:"+parent;
  const [executions,setExecutions]=useState<(ExecutionTarget & {parent:CliSessionKey;source?:string})[]>([]);
  const sending=useRef(new Set<string>());
  const attempts=useRef(new Map<string,Attempt>());
  const parentRef=useRef(parent);
  parentRef.current=parent;
  const pinnedEnabledRef=useRef(pinnedEnabled);
  pinnedEnabledRef.current=pinnedEnabled;
  const local=drafts.filter(d=>d.parent===parent);
  const byKey=new Map(sessions.map(s=>[s.key,s]));
  const byKeyRef=useRef(byKey);
  byKeyRef.current=byKey;
  useEffect(()=>{
    if(!sessionsLoaded || !scopeState.ready || scopeState.key!==storageKey)return;
    if(prunedScopesRef.current.has(storageKey))return;
    prunedScopesRef.current.add(storageKey);
    const present=new Set(byKeyRef.current.keys());
    const protectedKeys=rekeyedKeysRef.current.get(storageKey);
    const claimed=claimLegacyPinned(storageKey,present);
    setPinned(current=>{
      const kept=current.filter(key=>present.has(key) || protectedKeys?.has(key));
      const extras=claimed.filter(key=>!kept.includes(key));
      const next=[...extras,...kept].slice(-MAX_PINNED_TABS);
      if(next.length===current.length && next.every((key,index)=>key===current[index]))return current;
      writePinned(storageKey,next);
      return next;
    });
  },[sessionsLoaded,scopeState.ready,scopeState.key,storageKey]);
  // a side chat NexAgent started (a workbench row), or one the desktop app recorded (a /btw question, Core's `sideOf`)
  const nativeSide=(key:CliSessionKey):CliSessionKey|undefined=>{const s=byKey.get(key);return s?.sideOf?`${s.deviceId}:${s.engine}:${s.sideOf}` as CliSessionKey:undefined};
  const sideOf=(key:CliSessionKey)=>review ? (review.records[key]?.kind==="side" && !review.records[key].deleted ? review.records[key].parent : undefined)
    : (host?.meta.get(key)?.kind==="side" ? host.meta.get(key)?.parent ?? undefined : nativeSide(key));
  const remote=sessions.filter(s=>parent!==null && sideOf(s.key)===parent);
  const remoteKeys=new Set(remote.map(s=>s.key));
  const pendingPromoted=promoted.filter(p=>parent!==null && p.parent===parent && !remoteKeys.has(p.key));
  const remoteTitle=(key:CliSessionKey)=>(review?.records[key]?.title ?? host?.meta.get(key)?.title) || byKey.get(key)?.title || pendingPromoted.find(p=>p.key===key)?.title || "侧边聊天";
  const pinnedTitle=(key:CliSessionKey)=>{
    const custom=host?.title?.(key);
    if(custom)return custom;
    const entry=byKey.get(key);
    const rename=review?.records[key]?.title ?? host?.meta.get(key)?.title;
    return entry ? listTitle(entry,rename) : rename || "会话";
  };
  const pinnedTabs:SideTab[]=pinnedEnabled
    ? pinned.filter(key=>key!==parent && byKey.has(key)).map(key=>({id:pinTabId(key),title:pinnedTitle(key),pinned:key}))
    : [];
  const target=executions.find(entry=>entry.parent===parent && byKey.has(entry.key));
  const execution=active===executionId ? target : undefined;
  const tabs:SideTab[]=[
    ...pinnedTabs,
    ...remote.filter(s=>!closed.includes(s.key) && !local.some(d=>d.target===s.key)).map(s=>({id:s.key,title:remoteTitle(s.key)})),
    ...pendingPromoted.filter(p=>!closed.includes(p.key) && !local.some(d=>d.target===p.key)).map(p=>({id:p.key,title:p.title})),
    ...local.map(d=>({id:d.id,title:d.quote.slice(0,24)||d.message.slice(0,24)||"侧边聊天"})),
    ...files.filter(f=>f.parent===parent).map(f=>({id:f.id,title:f.title||fileTabTitle(f),file:true,page:/\.html?$/i.test(f.ref.path)})),
    ...(parent && terminals.includes(parent)?[{id:terminalId,title:"远程终端"}]:[]),
    ...(target?[{id:executionId,title:"执行详情"}]:[])
  ];
  const selected=tabs.find(t=>t.id===active);
  const file=files.find(f=>f.id===active && f.parent===parent);
  const isChatTab=(t:SideTab)=>t.id!==terminalId && t.id!==executionId && !t.file && !t.pinned;
  const draft=local.find(d=>d.id===active);
  const pinnedSession=selected?.pinned ? byKey.get(selected.pinned) : undefined;
  const draftSession=draft && draft.sent && draft.target
    ? (sessions.find(s=>s.key===draft.target) ?? {...draft.source,key:draft.target,title:draft.quote.slice(0,24)||"侧边聊天",state:"running" as const,updatedAt:Date.now()})
    : undefined;
  // Keep the source compact pane subscribed while its own detail tab is visible.
  const session=execution?.source ? byKey.get(execution.key) : pinnedSession ?? (draft ? draftSession : (remote.find(s=>s.key===active) ?? pendingPromoted.find(p=>p.key===active)?.session));
  const pin=useCallback((key:CliSessionKey)=>{
    if(!pinnedEnabledRef.current || !byKeyRef.current.has(key))return;
    setPinned(current=>{
      if(current.includes(key))return current;
      // At capacity, drop pins that are no longer listed before evicting a live one (pruning only runs on first load).
      const protectedKeys=rekeyedKeysRef.current.get(storageKeyRef.current);
      const base=current.length<MAX_PINNED_TABS ? current : current.filter(entry=>byKeyRef.current.has(entry) || protectedKeys?.has(entry));
      const next=[...base.slice(-(MAX_PINNED_TABS-1)),key];
      writePinned(storageKeyRef.current,next);
      return next;
    });
    setActive(pinTabId(key));
  },[]);
  const rekeyPinned=useCallback((previous:CliSessionKey,nextKey:CliSessionKey)=>{
    if(previous===nextKey)return;
    const scope=storageKeyRef.current;
    let protectedKeys=rekeyedKeysRef.current.get(scope);
    if(!protectedKeys){protectedKeys=new Set();rekeyedKeysRef.current.set(scope,protectedKeys);}
    protectedKeys.delete(previous);
    protectedKeys.add(nextKey);
    setPinned(current=>{
      if(!current.includes(previous))return current;
      const next=current.map(entry=>entry===previous?nextKey:entry).filter((entry,index,list)=>list.indexOf(entry)===index);
      writePinned(scope,next);
      return next;
    });
    setActive(current=>current===pinTabId(previous)?pinTabId(nextKey):current);
  },[]);
  function openExecution(next: ExecutionTarget) {
    if(!parent || (next.key!==parent && next.key!==session?.key))return;
    const source=next.key===parent ? undefined : active ?? undefined;
    setExecutions(current=>[...current.filter(entry=>entry.parent!==parent),{...next,parent,source}]);
    setActive(executionId);
  }
  function patch(id:string,delta:Partial<Draft>) {
    setDrafts(current=>current.map(d=>d.id===id?{...d,...delta}:d));
  }
  async function open(source:CliSessionView,quote="",message="",fresh=false) {
    if(!review && !host)return;
    const record=review?.records[source.key];
    const side=review ? record?.kind==="side" ? record.parent : undefined : sideOf(source.key);
    const owner=side ?? source.key;
    if(!fresh && !quote && !message && owner===parent) {
      if(selected && isChatTab(selected))return;
      const existing=tabs.filter(isChatTab).at(-1)?.id ?? remote[0]?.key;
      if(existing){setClosed(c=>c.filter(k=>k!==existing));setActive(existing);return}
    }
    const id=crypto.randomUUID();
    setDrafts(current=>[...current,{id,parent:owner,source,quote,message,// the review fixture names its own models; the CLI default stays unless the user picks one
      model:review?record?.model||review.models[source.engine]?.[0]||source.model?.trim()||"":"",effort:review?record?.effort||"标准":""}]);
    setActive(id);
  }
  function openTerminal() {
    if(!parent)return;
    setTerminals(current=>current.includes(parent)?current:[...current,parent]);
    setActive(terminalId);
  }
  /** Opens a file `key`'s session named, or shows its tab again at the new line. `base` is the
   * folder a relative link inside a viewed Markdown file is relative to. */
  const openFile = useCallback((key:CliSessionKey,ref:FileRef,base?:string) => {
    const currentParent = parentRef.current;
    if(!currentParent)return;
    // relative to the Markdown file that links it, else to the session's folder: one tab per file
    const resolved:FileRef={...ref,path:resolveFileRef(base ?? byKeyRef.current.get(key)?.cwd,ref.path)};
    const windows=/^[a-z]:[\\/]/i.test(resolved.path);
    const id="file:"+currentParent+"|"+key+"|"+(windows?resolved.path.replace(/\//g,"\\").toLowerCase():resolved.path);
    // at most MAX_FILE_TABS per session: the oldest file tab gives way, so tab titles stay readable
    setFiles(current=>{
      if(current.some(f=>f.id===id))return current.map(f=>f.id===id?{...f,ref:resolved,nonce:f.nonce+1}:f);
      const mine=current.filter(f=>f.parent===currentParent);
      const drop=new Set(mine.slice(0,Math.max(0,mine.length-MAX_FILE_TABS+1)).map(f=>f.id));
      return [...current.filter(f=>!drop.has(f.id)),{id,parent:currentParent,key,ref:resolved,nonce:0}];
    });
    setClosed(c=>c.filter(k=>k!==id));
    setActive(id);
  }, []);
  function close(id:string) {
    if(id===executionId) {
      setExecutions(current=>current.filter(entry=>entry.parent!==parent));
      if(active===id)setActive(target?.source ?? tabs.filter(tab=>tab.id!==id).at(-1)?.id ?? null);
      return;
    }
    if(target?.source===id) {
      setExecutions(current=>current.filter(entry=>entry.parent!==parent));
      if(active===executionId)setActive(null);
    }
    const pinnedKey=id.startsWith("pin:") ? id.slice(4) as CliSessionKey : undefined;
    if(pinnedKey && pinned.includes(pinnedKey)) {
      rekeyedKeysRef.current.get(storageKeyRef.current)?.delete(pinnedKey);
      setPinned(current=>{
        const next=current.filter(key=>key!==pinnedKey);
        writePinned(storageKeyRef.current,next);
        return next;
      });
      if(active===id)setActive(tabs.filter(tab=>tab.id!==id).at(-1)?.id??null);
      return;
    }
    if(files.some(f=>f.id===id)) {
      setFiles(current=>current.filter(f=>f.id!==id));
      if(active===id)setActive(tabs.filter(tab=>tab.id!==id).at(-1)?.id??null);
      return;
    }
    if(id===terminalId) {
      setTerminals(current=>current.filter(key=>key!==parent));
      if(active===id)setActive(tabs.filter(tab=>tab.id!==id).at(-1)?.id??null);
      return;
    }
    if(sending.current.has(id))return;
    const item=local.find(d=>d.id===id);
    if(item){
      setDrafts(current=>current.filter(d=>d.id!==id));discardComposerDraft(id);
      // a row made for a first send that never got a session would stay behind unseen
      const attempt=attempts.current.get(id);
      if(attempt?.row && !attempt.key)void deleteWorkbenchSession({id:attempt.row.id,expectedVersion:attempt.row.version}).catch(()=>undefined);
      attempts.current.delete(id);
    }
    const remoteKey=item?.target ?? id;
    setPromoted(current=>current.filter(p=>p.key!==remoteKey && p.key!==id));
    setClosed(current=>[...current,remoteKey]);
    if(id===active)setActive(tabs.filter(t=>t.id!==id).at(-1)?.id??null);
  }
  /** Production first send: the row, then the device session bound to it, then the quoted message. */
  async function sendThroughCore(d:Draft,text:string):Promise<CliSessionKey> {
    const body=d.quote?quotedText(d.quote,text):text;
    let attempt=attempts.current.get(d.id);
    if(!attempt){
      attempt={branchRequestId:crypto.randomUUID(),clientMessageId:crypto.randomUUID(),requestId:crypto.randomUUID(),body};
      attempts.current.set(d.id,attempt);
    }
    // other words are another message: the old ids would be refused as a changed request
    if(attempt.body!==body)Object.assign(attempt,{body,clientMessageId:crypto.randomUUID(),requestId:crypto.randomUUID()});
    if(!attempt.key){
      if(!attempt.row){
        const created=await branchSession(d.parent,d.quote.slice(0,24)||"侧边聊天",attempt.branchRequestId,"side");
        attempt.row={id:created.id,version:created.version};
      }
      const started=await startSession(d.source.deviceId,d.source.engine,d.source.cwd,{parentId:attempt.row.id,...(d.model?{model:d.model}:{}),...(d.effort?{effort:d.effort}:{})});
      attempt.key=started.key;
      patch(d.id,{target:started.key});
      host?.refresh();
    }
    for(let tries=0;;tries++) {
      try {
        await sendMessage(attempt.key,body,{delivery:"send",clientMessageId:attempt.clientMessageId,requestId:attempt.requestId});
        break;
      } catch(cause) {
        // the device may not have listed the new session yet
        if(tries<4 && cause instanceof CliApiError && cause.code==="not_found"){await wait(300);continue}
        throw cause;
      }
    }
    host?.refresh();
    return attempt.key;
  }
  async function send(d:Draft,text:string) {
    if((!review && !host) || sending.current.has(d.id))throw Error("消息正在发送");
    sending.current.add(d.id);patch(d.id,{busy:true});
    try {
      let key:CliSessionKey;
      if(!review)key=await sendThroughCore(d,text);
      else {
        let target=d.target;
        if(!target){
          target=await review.run("side",d.source.key,{title:d.quote.slice(0,24)||"侧边聊天",quote:d.quote,message:d.message});
          if(!target)throw Error("未能创建侧边会话");
          patch(d.id,{target});
        }
        const current=review.records[target];
        const model=current?.model || review.records[d.source.key]?.model || review.models[d.source.engine]?.[0]||"";
        if(d.model!==model || d.effort!==(current?.effort||"标准"))await review.run("settings",target,{model:d.model,effort:d.effort});
        if(d.quote)await review.run("quoted-send",target,{text});
        else await sendMessage(target,text);
        key=target;
      }
      transferGoal(d.id,key);
      patch(d.id,{sent:true});
    }finally{sending.current.delete(d.id);patch(d.id,{busy:false})}
  }
  function changeSession(key:CliSessionKey, previous?:CliSessionKey) {
    if(previous && previous!==key) {
      rekeyPinned(previous, key);
    }
    if(selected?.pinned) {
      const oldKey=selected.pinned;
      if(oldKey!==key) rekeyPinned(oldKey, key);
      setActive(pinTabId(key));
      return;
    }
    if(draft){
      patch(draft.id,{target:key});
      return;
    }
    const prevKey = active as CliSessionKey | null;
    const prevSession = session ?? (prevKey ? byKey.get(prevKey) : undefined);
    const owner = parentRef.current;
    if (owner && prevSession) {
      const title = prevKey ? remoteTitle(prevKey) : prevSession.title || "侧边聊天";
      setPromoted(current => [
        ...current.filter(p => p.key !== key && p.key !== prevKey),
        { key, parent: owner, title, session: { ...prevSession, key, state: "running", updatedAt: Date.now() } },
      ]);
      setClosed(current => current.filter(k => k !== key));
      host?.refresh();
    }
    setActive(key);
  }
  /** An HTML page names its tab with its own <title>. */
  function titleFile(id:string,title:string) {
    setFiles(current=>current.some(f=>f.id===id && f.title!==title)?current.map(f=>f.id===id?{...f,title}:f):current);
  }
  return {selected,tabs,draft,session,pinned,pinnedSession,pin,rekeyPinned,file,open,openFile,titleFile,openTerminal,terminalId,execution,executionId,openExecution,close,send,patch,select:setActive,changeSession};
}
