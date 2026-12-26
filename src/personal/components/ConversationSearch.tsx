import { userErrorText } from "../../lib/http-errors";
import { Fragment, useEffect, useRef, useState, type RefObject } from 'react';
import { SearchX } from 'lucide-react';
import { api, type State } from '../api';
import { LENS_PLACE } from '../ui/motion';
export type ConversationMatch = { id:string; botId:string; botName:string; createdAt:number; snippet:string };
type Results = { results:ConversationMatch[]; nextBefore:number|null; sync:State['sync'] };
/** ↑↓ / Enter typed in the search field; returns whether the list used the key. */
export type SearchKeys = (key:string) => boolean;
export const SEARCH_LIST_ID = 'conversation-search-list';
export const searchOptionId = (index:number) => `conversation-search-${index}`;
const NONE:ConversationMatch[] = [];

/** Message text is Markdown; the snippet shows it as reading text. Emphasis markers go unless the
 * query itself contains them, so a search for `**` still finds and marks its hit. */
function plain(snippet:string, query:string) {
  return /[*_`~#>]/.test(query) ? snippet : snippet.replace(/\*\*|__|~~|`/g, '').replace(/(^|\n)\s{0,3}(?:#{1,6}|>)\s+/g, '$1');
}

/** The snippet with every occurrence of the query marked (case-insensitive, as the server matches). */
function marked(source:string, query:string) {
  const snippet = plain(source, query), needle = query.toLowerCase(), hay = snippet.toLowerCase(), parts:Array<string|{hit:string}> = [];
  let from = 0;
  for (let at = needle ? hay.indexOf(needle) : -1; at >= 0; at = hay.indexOf(needle, from)) {
    if (at > from) parts.push(snippet.slice(from, at));
    parts.push({ hit: snippet.slice(at, at + needle.length) });
    from = at + needle.length;
  }
  if (from < snippet.length) parts.push(snippet.slice(from));
  return parts.map((part, index) => typeof part === 'string' ? <Fragment key={index}>{part}</Fragment> : <mark key={index}>{part.hit}</mark>);
}

export function ConversationSearch({query,sync,onSelect,keys,onActive}:{query:string;sync:Pick<State['sync'],'coreId'|'bootId'|'privacyEpoch'>;onSelect:(match:ConversationMatch)=>void;keys?:RefObject<SearchKeys|null>;onActive?:(id:string|undefined)=>void}) {
  const [result,setResult]=useState<Results>(),[busy,setBusy]=useState(true),[error,setError]=useState('');
  // `keyed`: moved by ↑↓, so the row is scrolled into view; a hovered row is already in view.
  const [{index:active,keyed},setActive]=useState({index:-1,keyed:false});
  const alive=useRef(true),pending=useRef(false),list=useRef<HTMLDivElement>(null);
  const latest=useRef(sync),searched=useRef(false);latest.current=sync;
  async function load(before?:number,quiet=false):Promise<void>{
    if(pending.current)return;pending.current=true;if(!quiet)setBusy(true);setError('');
    let again=false;
    try{
      const next=await api<Results>(`agents/search?q=${encodeURIComponent(query)}${before?`&before=${before}`:''}`);
      if(!alive.current)return;
      if(next.sync.coreId!==sync.coreId){setResult(undefined);setActive({index:-1,keyed:false});setError('会话记录已变化，请重新搜索');return;}
      // Withdrawn messages leave the list on a quiet reload; pages from different states are never joined.
      const known=before?result?.sync??latest.current:latest.current;
      again=next.sync.privacyEpoch<latest.current.privacyEpoch||!!before&&(next.sync.privacyEpoch!==known.privacyEpoch||next.sync.bootId!==known.bootId);
      if(again)return;
      searched.current=true;
      setResult(previous=>({...next,results:before&&previous?[...previous.results,...next.results]:next.results}));
    }catch(failure){if(alive.current)setError(userErrorText(failure, '搜索失败'));}
    finally{pending.current=false;if(alive.current){setBusy(false);if(again)void load(undefined,quiet);}}
  }
  useEffect(()=>{
    alive.current=true;const timer=setTimeout(()=>void load(),250);
    return()=>{alive.current=false;clearTimeout(timer);};
  // The parent remounts on query/account changes.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  },[]);
  useEffect(()=>{
    if(searched.current)void load(undefined,true);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  },[sync.privacyEpoch,sync.bootId]);
  const items=result?.results??NONE;
  // The field keeps focus: ↑↓ move through the results and Enter opens the active one (the first if none).
  useEffect(()=>{
    if(!keys)return;
    keys.current=(key)=>{
      if(!items.length)return false;
      if(key==='ArrowDown'||key==='ArrowUp'){setActive(({index})=>({index:key==='ArrowDown'?Math.min(items.length-1,index+1):Math.max(0,index-1),keyed:true}));return true;}
      if(key==='Enter'){onSelect(items[Math.max(0,active)]!);return true;}
      return false;
    };
    return()=>{keys.current=null;};
  },[keys,items,active,onSelect]);
  useEffect(()=>{
    onActive?.(active>=0&&items[active]?searchOptionId(active):undefined);
    const row=keyed&&active>=0?list.current?.children[active]:undefined;
    if(!row)return;
    // Scroll first: the sidebar hides its lens on scroll, so it is placed on the next frame.
    row.scrollIntoView({block:'nearest'});
    const frame=requestAnimationFrame(()=>row.dispatchEvent(new Event(LENS_PLACE,{bubbles:true})));
    return()=>cancelAnimationFrame(frame);
  },[active,keyed,items,onActive]);
  useEffect(()=>()=>onActive?.(undefined),[onActive]);
  return <section className="conversation-search-results" aria-label="会话搜索结果">
    {items.length>0&&<div ref={list} id={SEARCH_LIST_ID} role="listbox" aria-label="会话记录">
      {items.map((item,index)=><button type="button" role="option" tabIndex={-1} id={searchOptionId(index)} aria-selected={index===active} className="conversation-search-result" key={item.id} onPointerMove={(event)=>{if(event.pointerType==='mouse'&&index!==active)setActive({index,keyed:false});}} onClick={()=>onSelect(item)}><span><strong>{item.botName}</strong><time>{new Date(item.createdAt).toLocaleString('zh-CN',{month:'numeric',day:'numeric',hour:'2-digit',minute:'2-digit'})}</time></span><p>{marked(item.snippet,query)}</p></button>)}
    </div>}
    {busy&&<p className="sidebar-empty" role="status">正在搜索…</p>}
    {!busy&&!error&&result?.results.length===0&&<div className="search-empty" role="status"><span aria-hidden="true"><SearchX size={15}/></span><strong>没有找到会话记录</strong><small>换个关键词试试</small></div>}
    {error&&<div className="sidebar-empty" role="alert">{error}<button type="button" onClick={()=>void load(result?.nextBefore??undefined)}>重试</button></div>}
    {!error&&result?.nextBefore&&<button type="button" className="text-button" disabled={busy} onClick={()=>void load(result.nextBefore!)}>加载更多结果</button>}
  </section>;
}
