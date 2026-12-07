import { useCallback, useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import type { TodoSummary } from "../../../shared/personal-todos";
import type { RecordRow } from "../api";
import { userErrorText } from "../../lib/http-errors";
import { dailyGroups, isOverdue, periodTitle } from "./calendar-model";
import { dailyPanelAction, editableDate, moveResultText, useTodoSnapshot } from "./todo-api";
import { DailyPanelToggle, TodoError, TodoLine, todoOwner, type TodoNavigation } from "./TodoSurfaces";

const sections = [["overdue", "已过期"], ["today", "今天"], ["review", "待验收"]] as const;
type Groups = Record<(typeof sections)[number][0], string[]>;

export function DailyTodoPanel({ revision, summary, bots, close, refresh, cache, openTodo }: TodoNavigation & {
  revision: string; summary: TodoSummary; bots: RecordRow[]; close(): void; refresh(): Promise<void>;
}) {
  const { items, loadedRevision, error, busy } = useTodoSnapshot(cache);
  const loaded = loadedRevision === revision;
  const box = useRef<HTMLDialogElement>(null);
  const acknowledged = useRef(false);
  const [moveReport, setMoveReport] = useState("");
  const [ackError, setAckError] = useState("");
  const acknowledge = useCallback(async () => {
    if (acknowledged.current) return;
    acknowledged.current = true;
    setAckError("");
    try { await dailyPanelAction("shown"); }
    catch (e) { acknowledged.current = false; setAckError(userErrorText(e)); }
  }, []);
  useEffect(() => {
    const dialog = box.current!;
    dialog.showModal();
    void acknowledge();
    return () => dialog.close();
  }, [acknowledge]);
  const [snapshot, setSnapshot] = useState<Groups>();
  useEffect(() => {
    if (loaded && !snapshot) {
      const { overdue, today, review } = dailyGroups(items, summary.date);
      setSnapshot({ overdue: overdue.map(t => t.id), today: today.map(t => t.id), review: review.map(t => t.id) });
    }
  }, [loaded, items, snapshot, summary.date]);
  const byId = new Map(items.map(item => [item.id, item]));
  const groups = sections.map(([key, label]) => {
    const rows = (snapshot?.[key] ?? []).flatMap(id => byId.get(id) ?? []);
    const remaining = rows.filter(item => key === "overdue" ? isOverdue(item, summary.date)
      : key === "review" ? item.status === "review" : item.status !== "done" && item.status !== "review" && item.date === summary.date);
    return { key, label, rows, remaining };
  });
  return <dialog ref={box} className="daily-todo-panel" aria-labelledby="daily-todo-title" onCancel={event => { event.preventDefault(); close(); }} onClick={event => { if (event.target === box.current) close(); }}>
    <div className="daily-todo-content">
      <header><div><small>今日待办</small><h2 id="daily-todo-title">{periodTitle(summary.date, "day")}</h2></div>
        <button className="icon-button" aria-label="关闭今日待办" onClick={close}><X size={18}/></button></header>
      {snapshot && <div className="daily-todo-counts">{groups.filter(g => g.rows.length || g.key === "today").map(g => <span key={g.key} data-group={g.key}>{g.label} {g.remaining.length}</span>)}</div>}
      <div className="daily-todo-body">
        {ackError && <p role="alert">{ackError} <button className="text-button" onClick={acknowledge}>重试</button></p>}
        <TodoError cache={cache} error={error}/>
        {moveReport && <p role="status">{moveReport}</p>}
        {!snapshot && !loaded && !error && <p role="status">正在读取待办…</p>}
        {snapshot && groups.every(g => !g.remaining.length) && <p role="status">今天的事都处理完了</p>}
        {groups.map(({ key, label, rows, remaining }) => rows.length > 0 && <section key={key} aria-label={label}>
          <div className="todo-surface-heading"><h3>{label} <small>{remaining.length}</small></h3>
            {key === "overdue" && remaining.some(editableDate) && <button className="text-button" disabled={busy} onClick={async () => {
              setMoveReport("");
              const result = await cache.moveToToday(remaining, summary.date);
              if (result) setMoveReport(moveResultText(result));
            }}>全部改到今天</button>}
          </div>
          {rows.map(item => <TodoLine key={item.id} item={item} owner={todoOwner(item, bots)} cache={cache} openTodo={openTodo}>
            {key === "overdue" && isOverdue(item, summary.date) && <button className="text-button" disabled={busy || !editableDate(item)} onClick={() => void cache.save({ ...item, date: summary.date })}>改到今天</button>}
            {key === "overdue" && item.date === summary.date && <small>已改到今天</small>}
            {item.status === "review" && <button className="text-button daily-accept" disabled={busy} onClick={() => void cache.action(item, "complete")}>验收</button>}
            {key === "review" && item.status === "done" && <small>已验收</small>}
          </TodoLine>)}
        </section>)}
      </div>
      <footer><DailyPanelToggle enabled={summary.dailyPanelEnabled} refresh={refresh}/>
        <button onClick={close}>关闭</button><button className="primary" onClick={() => openTodo()}>打开待办</button></footer>
    </div>
  </dialog>;
}
