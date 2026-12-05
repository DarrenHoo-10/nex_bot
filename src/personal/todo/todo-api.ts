import { useEffect, useMemo, useSyncExternalStore } from "react";
import type { TodoItem } from "../../../shared/personal-todos";
import { userErrorText } from "../../lib/http-errors";
import { api } from "../api";

type TodoAction = "begin" | "start" | "stop" | "complete" | "reopen" | "delete";
export type TodoVersion = Pick<TodoItem, "id" | "version">;
export const editableDate = (item: TodoItem) => !(item.status === "running" && item.taskId);
export const dailyPanelAction = (action: "shown" | "enable" | "disable") =>
  api<{ ok: true }>("todos/daily-panel", { action });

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
  moveToToday = (items: TodoItem[], today: string) => this.perform(async () => {
    for (const item of items.filter(editableDate)) {
      if (!this.active) return;
      await api("todos/save", { ...item, date: today });
    }
  });
}

// A new workspace/epoch gets a new in-memory store, including while a previous GET is in flight.
export function useTodoCache(scope: string, active: boolean, revision: string) {
  const cache = useMemo(() => new TodoCache(), [scope]);
  useEffect(cache.mount, [cache]);
  useEffect(() => { if (active) void cache.refresh(revision); }, [cache, active, revision]);
  return cache;
}
export const useTodoSnapshot = (cache: TodoCache) => useSyncExternalStore(cache.subscribe, cache.snapshot);
