import { useEffect, useMemo, useSyncExternalStore } from "react";
import type { TodoItem, TodoSaveInput } from "../../../shared/personal-todos";
import { userErrorText } from "../../lib/http-errors";
import { api, type State } from "../api";

export type { TodoSaveInput };

export type TodoAction = "begin" | "start" | "stop" | "complete" | "reopen" | "delete";
export type TodoVersion = Pick<TodoItem, "id" | "version">;
export const editableDate = (item: TodoItem) => !(item.status === "running" && item.taskId);
export const dailyPanelAction = (action: "shown" | "enable" | "disable") =>
  api<{ ok: true }>("todos/daily-panel", { action });

export function todoListRevision(state?: State) {
  const summary = state?.todoSummary;
  return JSON.stringify(typeof summary?.rev === "number"
    ? ["rev", summary.rev, summary.date]
    : ["cursor", state?.sync.cursor, summary?.date]);
}

interface MoveResult { moved: number; failed: number; unattempted: number }
export function moveResultText({ moved, failed, unattempted }: MoveResult) {
  let text = `已改到今天 ${moved} 项`;
  if (failed) text += `，${failed} 项未能修改`;
  if (unattempted) text += `，${unattempted} 项需重试`;
  return text;
}

export interface BatchResult { done: number; skipped: number; failed: number; unattempted: number }
export function batchResultText(verb: string, { done, skipped, failed, unattempted }: BatchResult) {
  let text = `${verb} ${done} 项`;
  if (skipped) text += `，${skipped} 项已跳过`;
  if (failed) text += `，${failed} 项未能修改`;
  if (unattempted) text += `，${unattempted} 项需重试`;
  return text;
}

export function newTodo(title: string, owner: string, date: string | null) {
  return { id: crypto.randomUUID(), version: 0, title, owner, date, priority: "普通", steps: [], description: "" };
}

export class TodoCache {
  private listeners = new Set<() => void>();
  private generation = 0;
  private active = true;
  private revision = "";
  private state = { items: [] as TodoItem[], loaded: false, loadedRevision: "", busy: false, error: "" };
  snapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  private publish(patch: Partial<typeof this.state>) {
    if (!this.active) return;
    this.state = { ...this.state, ...patch };
    this.listeners.forEach(listener => listener());
  }
  mount = () => {
    this.active = true;
    return () => { this.active = false; this.generation++; };
  };
  refresh(revision: string) {
    this.revision = revision;
    return this.load();
  }
  load = async () => {
    if (!this.active) return;
    const generation = ++this.generation;
    try {
      const { items } = await api<{ items: TodoItem[] }>("todos");
      if (generation === this.generation) this.publish({ items, loaded: true, loadedRevision: this.revision, error: "" });
    } catch (error) {
      if (generation === this.generation) this.publish({ error: userErrorText(error, "读取待办失败") });
    }
  };
  private async perform(operation: () => Promise<unknown>) {
    if (!this.active || this.state.busy) return false;
    this.generation++;
    this.publish({ busy: true, error: "" });
    try {
      await operation();
      await this.load();
      return true;
    } catch (error) {
      await this.load();
      this.publish({ error: userErrorText(error, "操作失败，请重试") });
      return false;
    } finally {
      this.publish({ busy: false });
    }
  }
  save = (fields: object) => this.perform(() => api("todos/save", fields));
  action = (item: TodoVersion, action: TodoAction, feedback?: string) =>
    this.perform(() => api("todos/action", { id: item.id, version: item.version, action, clientId: crypto.randomUUID(), ...(feedback ? { feedback } : {}) }));
  async moveToToday(items: TodoItem[], today: string): Promise<MoveResult | undefined> {
    const editable = items.filter(editableDate);
    const result = { moved: 0, failed: 0, unattempted: 0 };
    const finished = await this.perform(async () => {
      for (const item of editable) {
        if (!this.active) return;
        try {
          await api("todos/save", { ...item, date: today });
          result.moved++;
        } catch (error) {
          result.failed++;
          if (error instanceof Error && "status" in error && error.status === 409) {
            result.unattempted = editable.length - result.moved - result.failed;
            break;
          }
        }
      }
    });
    if (finished && this.active) return result;
  }
  async batchAction(items: TodoItem[], action: TodoAction): Promise<BatchResult | undefined> {
    const eligible = items.filter(item => {
      if (action === "complete") return editableDate(item) && item.status !== "done";
      if (action === "reopen") return editableDate(item) && item.status === "done";
      return true;
    });
    return this.runBatch(eligible, items.length - eligible.length, item =>
      api("todos/action", { id: item.id, version: item.version, action, clientId: crypto.randomUUID() }),
    );
  }
  async batchUpdate(items: TodoItem[], patch: { date?: string | null; priority?: string }): Promise<BatchResult | undefined> {
    const editable = items.filter(editableDate);
    return this.runBatch(editable, items.length - editable.length, item => api("todos/save", { ...item, ...patch }));
  }
  private async runBatch(targets: TodoItem[], skipped: number, work: (item: TodoItem) => Promise<unknown>): Promise<BatchResult | undefined> {
    const result: BatchResult = { done: 0, skipped, failed: 0, unattempted: 0 };
    if (!targets.length) return this.active ? result : undefined;
    const finished = await this.perform(async () => {
      for (const item of targets) {
        if (!this.active) return;
        try {
          await work(item);
          result.done++;
        } catch (error) {
          result.failed++;
          if (error instanceof Error && "status" in error && error.status === 409) {
            result.unattempted = targets.length - result.done - result.failed;
            break;
          }
        }
      }
    });
    if (finished && this.active) return result;
  }
}

// A new workspace/epoch gets a new in-memory store, including while a previous GET is in flight.
export function useTodoCache(scope: string, active: boolean, revision: string) {
  const cache = useMemo(() => new TodoCache(), [scope]);
  useEffect(cache.mount, [cache]);
  useEffect(() => { if (active) void cache.refresh(revision); }, [cache, active, revision]);
  return cache;
}
export const useTodoSnapshot = (cache: TodoCache) => useSyncExternalStore(cache.subscribe, cache.snapshot);
