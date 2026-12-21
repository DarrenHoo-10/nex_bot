import { useState, type ReactNode } from "react";
import { Check, Circle, Plus } from "lucide-react";
import type { TodoItem, TodoStatus } from "../../../shared/personal-todos";
import type { RecordRow } from "../api";
import { dailyPanelAction, newTodo, useTodoSnapshot, type TodoCache } from "./todo-api";
import { userErrorText } from "../../lib/http-errors";

export const todoStatusLabels: Record<TodoStatus, string> = { todo: "未开始", running: "进行中", review: "待验收", done: "已完成" };
export interface TodoLink { id: string; action: "save" | "delete" }
export interface TodoNavigation {
  cache: TodoCache;
  openTodo(item?: TodoItem): void;
}
export function TodoError({ cache, error }: { cache: TodoCache; error: string }) {
  return error ? <div className="todo-error" role="alert">{error} <button type="button" className="text-button" onClick={cache.load}>重新加载</button></div> : null;
}
export function TodoLine({ item, owner, cache, openTodo, children }: TodoNavigation & { item: TodoItem; owner?: string; children?: ReactNode }) {
  const { busy } = useTodoSnapshot(cache);
  const done = item.status === "done";
  return <div className="todo-line" data-status={item.status}>
    <button type="button" className="icon-button" aria-label={`${done ? "重新打开" : "完成"}：${item.title}`} disabled={busy || (item.status === "running" && !!item.taskId)} onClick={() => void cache.action(item, done ? "reopen" : "complete")}>{done ? <Check size={17}/> : <Circle size={17}/>}</button>
    <button type="button" className="todo-line-title" onClick={() => openTodo(item)}>
      <strong>{item.title}</strong><small>{[owner, item.date || "无日期", todoStatusLabels[item.status]].filter(Boolean).join(" · ")}</small>
    </button>
    {children}
  </div>;
}
export function todoOwner(item: TodoItem, bots: RecordRow[]) {
  return item.owner === "me" ? "我" : String(bots.find(bot => bot.id === item.owner)?.name ?? "已归档 Agent");
}
export function TodoCard({ link, bots, ...nav }: TodoNavigation & { link: TodoLink; bots: RecordRow[] }) {
  const { items, busy, loaded, error } = useTodoSnapshot(nav.cache);
  const item = items.find(todo => todo.id === link.id);
  return <section className="todo-chat-card" aria-label="待办卡片">
    {item ? <TodoLine {...nav} item={item} owner={todoOwner(item, bots)}>
      {item.status === "review" && <button className="text-button" disabled={busy} onClick={() => void nav.cache.action(item, "complete")}>验收</button>}
    </TodoLine> : <small>{loaded ? "这条待办已删除" : !error && "正在读取待办…"}</small>}
    <TodoError cache={nav.cache} error={error}/>
  </section>;
}
export function InspectorTodos({ owner, today, revise, ...nav }: TodoNavigation & { owner: string; today: string; revise(item: TodoItem): void }) {
  const { items, busy, error } = useTodoSnapshot(nav.cache);
  const [adding, setAdding] = useState(false);
  const [title, setTitle] = useState("");
  const mine = items.filter(item => item.owner === owner && item.status !== "done");
  // Nothing open for this assistant (or still loading): no card at all (user, 12-17).
  if (!mine.length && !error) return null;
  return <section className="inspector-todos" aria-label="助手待办">
    <div className="todo-surface-heading"><h2>待办 <small>{mine.length}</small></h2>
      <button type="button" className="icon-button" aria-label="给助手添加待办" aria-expanded={adding} onClick={() => setAdding(!adding)}><Plus size={15}/></button>
    </div>
    {adding && <form className="inspector-todo-add" onSubmit={async event => {
      event.preventDefault();
      if (title.trim() && await nav.cache.save(newTodo(title.trim(), owner, today))) { setAdding(false); setTitle(""); }
    }}>
      <input autoFocus aria-label="待办标题" maxLength={120} value={title} onChange={event => setTitle(event.target.value)}/>
      <button disabled={busy || !title.trim()}>添加</button>
    </form>}
    <TodoError cache={nav.cache} error={error}/>
    {mine.map(item => <TodoLine key={item.id} item={item} {...nav}>
      {item.status === "review" ? <>
        <button className="text-button" disabled={busy} onClick={() => revise(item)}>修改</button>
        <button className="text-button" disabled={busy} onClick={() => void nav.cache.action(item, "complete")}>验收</button>
      </> : item.status === "running"
        ? <button className="text-button" disabled={busy} onClick={() => void nav.cache.action(item, "stop")}>停止</button>
        : <button className="text-button" disabled={busy} onClick={() => void nav.cache.action(item, "start")}>交给 AI</button>}
    </TodoLine>)}
  </section>;
}
export function DailyPanelToggle({ enabled, refresh, asSwitch = false }: { enabled: boolean; refresh(): Promise<void>; asSwitch?: boolean }) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  return <div className="todo-preference"><label><input type="checkbox" role={asSwitch ? "switch" : undefined} aria-checked={asSwitch ? enabled : undefined} checked={enabled} disabled={pending} onChange={async event => {
    setPending(true);
    setError("");
    try {
      await dailyPanelAction(event.target.checked ? "enable" : "disable");
      await refresh();
    } catch (e) { setError(userErrorText(e)); } finally { setPending(false); }
  }}/>每天首次打开时显示</label>{error && <span role="alert">{error}</span>}</div>;
}
