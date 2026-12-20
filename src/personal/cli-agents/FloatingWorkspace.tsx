import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { AppWindow, ChevronDown, ChevronLeft, ChevronRight, Maximize2, Minimize2, Minus, Pin, X } from "lucide-react";
import { isCliKey, type CliSessionKey } from "../../../shared/cli-agents";
import { BrandMark } from "../components/BrandMark";
import { answerRequest } from "./api";
import { isUnreadResult } from "./attention";
import { transferComposerDraft } from "./Composer";
import type { FloatBridge, FloatEvent, FloatRect } from "./float-bridge";
import { floatRows, reconcileSessionOrder, requestPreview, type FloatRow } from "./float-sessions";
import { SessionPane } from "./SessionPane";
import { ENGINE_LABEL } from "./session-model";
import { CliStream } from "./stream";
import { useFloatNotices } from "./use-float-notices";
import { useFloatWindow } from "./use-float-window";
import { useSeen, useWorkbench } from "./use-workbench";
import "./floating.css";

const rectStyle = ({ x, y, width, height }: FloatRect): CSSProperties => ({ left: x, top: y, width, height });
const count = (n: number) => n > 99 ? "99+" : String(n);
const MAX_FLOAT_LIST = 10;
function mainSelection() {
  try {
    const key = localStorage.getItem("nexbot.cliSelected");
    return isCliKey(key) ? key : undefined;
  } catch { return undefined; }
}

function SessionGroup({ id, title, rows, unread, select, collapsed, onToggle, scrollable = false }: {
  id: string; title: string; rows: FloatRow[]; unread: ReadonlyMap<CliSessionKey, { text: string }>; select: (key: CliSessionKey) => void;
  collapsed?: boolean; onToggle?(): void; scrollable?: boolean;
}) {
  if (!rows.length) return null;
  return <section className="float-group" data-group={id} data-scrollable={scrollable || undefined} data-collapsed={collapsed || undefined}>
    <h2>
      <span className="float-group-title">{title}<span>{rows.length}</span></span>
      {onToggle ? <button type="button" className="float-group-toggle" aria-label={`${collapsed ? "展开" : "收起"}${title}`} aria-expanded={!collapsed} onClick={onToggle}>
        <ChevronDown size={14} aria-hidden="true"/>
      </button> : null}
    </h2>
    {collapsed ? null : <div className="float-group-rows">{rows.map(row => <button type="button" className="float-row" key={row.key} data-tone={row.tone} onClick={() => select(row.key)}>
      <span className="float-dot" data-unread={isUnreadResult(row.attention?.phase) || unread.has(row.key) || undefined}/>
      <span className="float-row-text"><strong title={row.title}>{row.title}</strong>
        <small>{row.request ? requestPreview(row.request) : unread.get(row.key)?.text || `${ENGINE_LABEL[row.session.engine]} · ${row.label}`}</small>
      </span>
      <ChevronRight size={14}/>
    </button>)}</div>}
  </section>;
}

export function FloatingWorkspace({ bridge }: { bridge: FloatBridge }) {
  const [stream] = useState(() => new CliStream());
  const { sessions, tree, requests, devices, teams, loaded, status, error, reload, attention } = useWorkbench(stream, true);
  const childKeys = useMemo(() => new Set(teams.index.workerBySession.keys()), [teams.index.workerBySession]);
  const rows = useMemo(() => floatRows(sessions, tree, requests.store, requests.now, key => teams.index.workerBySession.get(key)?.worker.title, attention, childKeys),
    [sessions, tree, requests.store, requests.now, teams.index, attention, childKeys]);
  const [panel, setPanel] = useState<"compact" | "list" | "chat">("compact");
  const [selected, setSelected] = useState<CliSessionKey | undefined>(mainSelection);
  const [pinned, setPinned] = useState(false);
  const [keys, setKeys] = useState({ toggle: false, voice: false });
  const [voice, setVoice] = useState(false);
  const [collapsedGroups, setCollapsedGroups] = useState<ReadonlySet<string>>(() => new Set());
  const runningOrder = useRef<CliSessionKey[]>([]);
  const pin = useRef(pinned);
  pin.current = pinned;
  const selectedRow = rows.find(row => row.key === selected);
  const active = panel === "chat" ? selectedRow : undefined;
  useSeen(active?.attention ?? undefined);
  const device = active && devices.find(entry => entry.id === active.session.deviceId);
  const { unread, peek, dismiss } = useFloatNotices(rows, loaded && !error, active?.key);
  const notification = peek && rows.find(row => row.key === peek.key);
  const waiting = rows.filter(row => row.tone === "waiting");
  const running = useMemo(() => {
    const current = rows.filter(row => row.tone === "running");
    const order = reconcileSessionOrder(runningOrder.current, current.map(row => row.key));
    runningOrder.current = order;
    const byKey = new Map(current.map(row => [row.key, row]));
    return order.map(key => byKey.get(key)).filter((row): row is FloatRow => Boolean(row));
  }, [rows]);
  const isUnreadRow = (row: FloatRow) => attention ? isUnreadResult(row.attention?.phase) : unread.has(row.key);
  const unreadRows = rows.filter(row => row.tone !== "waiting" && row.tone !== "running" && isUnreadRow(row));
  const recent = rows.filter(row => row.tone !== "waiting" && row.tone !== "running" && !isUnreadRow(row));
  const listWaiting = waiting;
  const listRunning = running;
  const listUnread = unreadRows;
  const listRecent = recent.slice(0, MAX_FLOAT_LIST);
  const extra = unreadRows;
  const badge = waiting.length + extra.length;
  const disconnected = Boolean(error) || status === "reconnecting" || status === "closed";
  const barWidth = disconnected ? 178 : 164 + (waiting.length ? 84 : 0) + (extra.length ? 68 : 0);
  const toggleGroup = (id: string) => setCollapsedGroups(previous => {
    const next = new Set(previous);
    if (next.has(id)) next.delete(id); else next.add(id);
    return next;
  });

  function open(key?: CliSessionKey, dictate = false) {
    const target = key ?? notification?.key ?? waiting[0]?.key ?? extra[0]?.key ?? selectedRow?.key ?? running[0]?.key ?? rows[0]?.key;
    if (target) setSelected(target);
    setVoice(dictate && Boolean(target));
    setPanel(target ? "chat" : "list");
    dismiss();
  }
  function show(panel: "compact" | "list") {
    setVoice(false);
    setPanel(panel);
    dismiss();
  }
  function handleCommand(event: FloatEvent) {
    switch (event.type) {
      case "init":
        setKeys({ toggle: event.toggle, voice: event.voice });
        if (isCliKey(event.key)) open(event.key);
        break;
      case "open": open(isCliKey(event.key) ? event.key : undefined); break;
      case "list": show("list"); break;
      case "toggle": if (panel === "compact") open(); else show("compact"); break;
      case "voice": open(active?.key, true); break;
    }
  }
  const { mode, dark, wide, tucked, isDragging, layout, reveal, enlarge, dock, drag } = useFloatWindow(bridge, panel, Boolean(notification), barWidth, handleCommand, badge > 0);
  const compact = mode === "orb" || mode === "bar";
  const activeKey = active?.key;
  const currentKey = useRef(activeKey);
  currentKey.current = activeKey;
  useEffect(() => {
    if (!voice || !activeKey) return;
    // Use the same tap handler as the mic. The second shortcut commits to the draft.
    document.querySelector<HTMLButtonElement>(".float-panel .dictation-key")?.click();
    setVoice(false);
  }, [activeKey, voice]);
  useEffect(() => {
    const keyboard = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || compact || document.querySelector("dialog[open], .na-compose-pop, [aria-modal='true']")) return;
      if (event.key === "Escape") {
        event.preventDefault();
        if (panel === "list" && selectedRow) open(selectedRow.key);
        else show("compact");
      } else if (event.altKey && !event.ctrlKey && (event.key === "ArrowDown" || event.key === "ArrowUp") && rows.length) {
        event.preventDefault();
        const order = [...waiting, ...running, ...unreadRows, ...recent];
        const index = order.findIndex(row => row.key === selected);
        const next = (index + (event.key === "ArrowDown" ? 1 : -1) + order.length) % order.length;
        open(order[next]!.key);
      }
    };
    window.addEventListener("keydown", keyboard);
    return () => window.removeEventListener("keydown", keyboard);
  });

  const theme = dark ? "1" : "0";
  const summary = disconnected ? "正在重连" : !loaded ? "连接中…" : [waiting.length && `${waiting.length} 等你处理`, extra.length && `${extra.length} 未读`, `${running.length} 进行中`].filter(Boolean).join("，");
  const shortcut = keys.toggle ? " (Alt+Q)" : "";
  return <div className="workspace-stage na-stage float-stage" data-dark={theme} data-mode={mode} data-right={layout?.right ? "1" : "0"} data-tucked={tucked ? "1" : "0"} data-dragging={isDragging ? "1" : "0"} data-wide={wide ? "1" : "0"} {...drag}>
    {compact ? <button type="button" className="float-surface float-dock" data-float-drag="" {...dock}
      style={layout && rectStyle(layout.body)} aria-label={mode === "orb" ? `打开会话，${summary}` : `会话列表，${summary}`}
      title={mode === "orb" ? `打开会话${shortcut} · 右键设置` : "会话列表 · 右键设置"} onClick={() => {
        if (tucked) { reveal(); return; }
        if (mode === "bar") show("list");
        else open();
      }}>
      <span className="float-pill">
        <BrandMark size={mode === "orb" ? 38 : 27}/>
        {mode === "orb" ? badge > 0 ? <b className="float-badge">{count(badge)}</b> : disconnected ? <i className="float-offline"/> : null : <>
          <span className="float-stats">
            {disconnected || !loaded ? <span>{summary}</span> : <>
              {waiting.length > 0 && <span className="float-attention">{count(waiting.length)} 等你处理</span>}
              {extra.length > 0 && <span>{count(extra.length)} 未读</span>}
              <span>{count(running.length)} 进行中</span>
            </>}
          </span>
          {layout?.right ? <ChevronLeft size={15}/> : <ChevronRight size={15}/>}
        </>}
      </span>
    </button> : <section className="float-surface float-panel" aria-label="NexAgent 悬浮窗">
      <header className="float-header" data-float-drag="">
        <button type="button" className="float-title" data-float-drag="" onClick={() => active ? show("list") : selectedRow && open(selectedRow.key)}
          title={active ? active.title : selectedRow ? "返回会话" : "选择会话"}>
          <span className="float-mark"><BrandMark size={28}/>{badge > 0 && <i/>}</span>
          <span className="float-heading"><strong><span title={active?.title}>{active?.title ?? "选择会话"}</span>{(active || selectedRow) && <ChevronDown size={13} className={panel === "list" ? "is-open" : undefined}/>}</strong>
            <small data-tone={active?.tone}>{disconnected ? "正在重连" : active?.label ?? summary}</small></span>
        </button>
        <div className="float-tools" data-float-control="">
          {active && <>
            <button type="button" title={pinned ? "取消固定" : "固定窗口"} aria-label="固定窗口" aria-pressed={pinned} onClick={() => setPinned(value => !value)}><Pin size={16}/></button>
            <button type="button" title={wide ? "还原" : "放大"} aria-label={wide ? "还原" : "放大"} onClick={enlarge}>{wide ? <Minimize2 size={16}/> : <Maximize2 size={16}/>}</button>
          </>}
          <button type="button" title="返回主窗口" aria-label="返回主窗口" onClick={bridge.main}><AppWindow size={15}/></button>
          <button type="button" title={`收起${shortcut}`} aria-label="收起悬浮窗" onClick={() => show("compact")}><Minus size={17}/></button>
        </div>
      </header>
      {peek && notification && <button type="button" className="float-inline" onClick={() => open(peek.key)}><strong>{notification.title}</strong><span>{peek.text}</span><ChevronRight size={14}/></button>}
      {error && <div className="float-error" role="alert"><span>{error}</span><button type="button" onClick={() => void reload()}>重试</button></div>}
      {active ? <div className="app rk-workspace cli-app float-conversation" data-dark={theme} data-theme="studio" data-page="cli" data-mobile="pane">
        <SessionPane key={active.key} session={active.session} title={active.title} stream={stream} compact autoFocusComposer hideCompanions
          device={device} features={device?.cliAgents?.features} requests={requests.store.get(active.key)} now={requests.now}
          onAnswer={async (id, decision, answers, always) => {
            await answerRequest(id, decision, answers, always);
            requests.answered(active.key, id, decision, always);
          }}
          onDismissRequests={(ids) => requests.dismiss(active.key, ids)}
          onBack={() => show("list")}
          onKeyChange={next => {
            // Only the draft is local to this renderer. Settings are shared with the main window.
            transferComposerDraft(active.key, next, true);
            setSelected(value => value === active.key ? next : value);
          }}
          onFloatSent={() => {}}/>
      </div> : <div className="float-list">
        {!loaded && <div className="float-empty" role="status">正在读取会话…</div>}
        {loaded && !rows.length && !error && <div className="float-empty">暂无会话<button type="button" onClick={bridge.main}>打开 NexBot</button></div>}
        <SessionGroup id="waiting" title="等你处理" rows={listWaiting} unread={unread} select={open}/>
        <SessionGroup id="running" title="进行中" rows={listRunning} unread={unread} select={open}
          collapsed={collapsedGroups.has("running")} onToggle={() => toggleGroup("running")}/>
        <SessionGroup id="unread" title="未读" rows={listUnread} unread={unread} select={open}
          collapsed={collapsedGroups.has("unread")} onToggle={() => toggleGroup("unread")}/>
        <SessionGroup id="recent" title="最近" rows={listRecent} unread={unread} select={open} scrollable
          collapsed={collapsedGroups.has("recent")} onToggle={() => toggleGroup("recent")}/>
      </div>}
      {active && !wide && (["nw", "ne", "sw", "se"] as const).map(edge => <span key={edge} className="float-resize" data-float-drag={edge}/>)}
    </section>}
    {compact && peek && notification && layout?.preview && <aside className="float-preview" style={rectStyle(layout.preview)}>
      <div className="float-surface">
        <button type="button" className="float-preview-open" onClick={() => open(peek.key)}>
          <BrandMark size={26}/>
          <span className="float-preview-text"><strong>{notification.title}</strong><small>{peek.text}</small></span>
        </button>
        <button type="button" className="float-dismiss" aria-label="关闭消息预览" onClick={dismiss}><X size={14}/></button>
      </div>
    </aside>}
  </div>;
}
