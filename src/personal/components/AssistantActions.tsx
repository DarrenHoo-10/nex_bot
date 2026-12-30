import { userErrorText } from "../../lib/http-errors";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Ellipsis } from "lucide-react";
import { api } from "../api";
import { assistantLabels } from "./assistant-action-i18n";

type Action = "reset_memory" | "delete";
interface Preview { previewId:string; name:string; blocked:boolean; blockers?:string[]; stoppable?:boolean }
interface Operation { operationId:string; status:string }

export function AssistantActions({ botId, name, start }: {botId:string;name:string;start:(botId:string,action:Action)=>void}) {
  const labels = assistantLabels();
  const button=useRef<HTMLButtonElement>(null), menu=useRef<HTMLDivElement>(null);
  const [position,setPosition]=useState<{right:number;top:number}|null>(null);
  useEffect(()=>{
    if(!position)return;
    menu.current?.querySelector("button")?.focus();
    function outside(e:Event){if(!menu.current?.contains(e.target as Node)&&!button.current?.contains(e.target as Node))setPosition(null);}
    document.addEventListener("pointerdown",outside);
    const close=()=>setPosition(null);
    window.addEventListener("resize",close);window.addEventListener("scroll",close,true);
    return ()=>{document.removeEventListener("pointerdown",outside);window.removeEventListener("resize",close);window.removeEventListener("scroll",close,true);};
  },[position]);
  function choose(action:Action){setPosition(null);button.current?.focus();start(botId,action);}
  return <><button type="button" className="assistant-more" aria-label={labels.actions(name)} aria-expanded={!!position} aria-haspopup="menu" ref={button} onClick={()=>{
    const r=button.current!.getBoundingClientRect();setPosition(position?null:{right:Math.max(4,innerWidth-r.right),top:r.bottom+96<innerHeight?r.bottom:Math.max(4,r.top-90)});
  }}><Ellipsis size={17}/></button>{position&&createPortal(<div ref={menu} role="menu" aria-label={labels.actions(name)} className="assistant-actions-menu" style={position} onBlur={e=>{if(!e.currentTarget.contains(e.relatedTarget))setPosition(null);}} onKeyDown={e=>{
    if(e.key==="Escape"){setPosition(null);button.current?.focus();}
    if(e.key==="ArrowDown"||e.key==="ArrowUp"){e.preventDefault();const items=e.currentTarget.querySelectorAll("button");items[document.activeElement===items[0]?1:0]?.focus();}
  }}><button role="menuitem" onClick={()=>choose("reset_memory")}>{labels.reset}</button><button role="menuitem" className="danger-link" onClick={()=>choose("delete")}>{labels.remove}</button></div>,document.body)}</>;
}

function loadPreview(botId: string, action: Action, locale: string, signal?: AbortSignal) {
  return api<Preview>("bots/lifecycle/preview", {botId, action, includeCounts: false, locale}, signal);
}

export function AssistantActionDialog({botId,action,close,updated}:{botId:string;action:Action;close:()=>void;updated:()=>Promise<void>}) {
  const labels = assistantLabels();
  const locked=useRef(false), request=useRef(crypto.randomUUID());
  const [preview,setPreview]=useState<Preview>(),[error,setError]=useState(""),[busy,setBusy]=useState(false),[stopping,setStopping]=useState(false);
  useEffect(() => {
    const controller = new AbortController();
    setPreview(undefined);
    setError("");
    loadPreview(botId, action, labels.locale, controller.signal).then(ticket => {
      if (controller.signal.aborted) return;
      request.current = crypto.randomUUID();
      setPreview(ticket);
    }).catch(e => {
      if (!controller.signal.aborted) setError(userErrorText(e, labels.failed));
    });
    return () => controller.abort();
  }, [botId, action, labels]);
  const reset = action === "reset_memory", label = reset ? labels.reset : labels.remove;
  async function stopAndRecheck(){
    if(busy||stopping)return;
    setStopping(true);setError("");
    try{
      await api("agents/stop-all",{botId});
      let latest:Preview|undefined;
      for(let attempt=0;attempt<8;attempt++){
        latest=await loadPreview(botId, action, labels.locale);
        if(!latest.blocked)break;
        if(attempt<7)await new Promise(resolve=>setTimeout(resolve,250));
      }
      if(latest){request.current=crypto.randomUUID();setPreview(latest);}
      await updated();
    }catch(e){setError(userErrorText(e, labels.stopFailed));}finally{setStopping(false);}
  }
  async function submit(){
    if(!preview||preview.blocked||locked.current||stopping)return;
    locked.current=true;setBusy(true);setError("");
    try{await api<Operation>("bots/lifecycle/execute",{previewId:preview.previewId,requestId:request.current});
      await updated();close();
    } catch (e) {
      // A task or upload can start while the confirmation is open.
      if (e instanceof Error && "status" in e && e.status === 409) {
        const latest = await loadPreview(botId, action, labels.locale).catch(() => undefined);
        if (latest) {
          request.current = crypto.randomUUID();
          setPreview(latest);
          if (latest.blocked) return;
        }
      }
      setError(userErrorText(e, labels.failed));
    } finally {
      locked.current = false;
      setBusy(false);
    }
  }
  const details = preview?.blockers?.filter(Boolean).join(labels.separator);
  return <>
    <h2>{preview ? (reset ? labels.resetTitle(preview.name) : labels.removeTitle(preview.name)) : label}</h2>
    {preview && <p>{reset ? labels.resetMessage : labels.removeMessage}</p>}
    {preview?.blocked && <p role="alert">{details || labels.blocked}</p>}
    {error && <p role="alert">{error}</p>}
    <div className="actions">
      <button autoFocus disabled={busy || stopping} onClick={close}>{preview ? labels.cancel : labels.close}</button>
      {preview?.blocked && preview.stoppable &&
        <button type="button" className="primary" disabled={busy || stopping} onClick={() => void stopAndRecheck()}>
          {stopping ? labels.stopping : labels.stop}
        </button>}
      {preview && !preview.blocked &&
        <button className="danger" disabled={busy || stopping} onClick={() => void submit()}>{label}</button>}
    </div>
  </>;
}
