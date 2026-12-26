import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Ellipsis, FolderInput, GitMerge, Pencil, Plus, Shield, Split, Trash2, Undo2 } from "lucide-react";
import type { MemoryDetail, MemoryEntry, MemoryFeed, MemoryProject } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { useAnchoredPopover } from "./components/anchored-popover";
import { FeltLibraryMark } from "./components/FeltLibraryMark";
import { Button } from "./ui/Button";
import { ConfirmDialog, Dialog } from "./ui/Dialog";
import { Select } from "./ui/Select";
import { LibraryShare } from "./LibraryShare";
import { postLibrary } from "./library-ui";

const DAILY_PROJECT: MemoryProject = { key: "日常", kind: "daily", name: "日常", cover: "notes", count: 0 };
const withDaily = (projects: MemoryProject[]) => projects.some(p => p.kind === "daily") ? projects : [...projects, DAILY_PROJECT];
const isDetail = (item: MemoryEntry | MemoryDetail): item is MemoryDetail => "sections" in item;
const needsEditableText = (item: MemoryEntry | MemoryDetail) => !isDetail(item) && (
  item.id.startsWith("note:") ||
  item.id.startsWith("memory:") ||
  item.id.startsWith("core:") ||
  item.id.startsWith("document:")
);

type ActionDialog =
  | { kind: "add"; project?: MemoryProject }
  | { kind: "fix"; item: MemoryEntry | MemoryDetail }
  | { kind: "move"; item: MemoryEntry }
  | { kind: "rename" | "delete"; project: MemoryProject }
  | { kind: "merge"; project: MemoryProject; into: MemoryProject }
  | { kind: "share"; documentId: string };
type MenuTarget = { item: MemoryEntry | MemoryDetail; page?: MemoryDetail["page"] } | { project: MemoryProject };
type Menu = { anchor: HTMLButtonElement; target: MenuTarget; sub?: "pick" | "unmerge" };
type Notice = { text: string; undo?(): void };
type Options = {
  feed?: MemoryFeed;
  refresh(): void;
  replaced(id: string, next?: string): void;
  checkAccess(error: unknown): boolean;
};
export type MemoryActions = ReturnType<typeof useMemoryActions>;

export function useMemoryActions({ feed, refresh, replaced, checkAccess }: Options) {
  const [menu, setMenu] = useState<Menu>();
  const [dialog, setDialog] = useState<ActionDialog>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, notify] = useState<Notice>();
  const [undoId, setUndoId] = useState<string>();
  const [hidden, setHidden] = useState<string[]>([]);
  const trigger = useRef<HTMLElement>(null);
  const pending = useRef<{ id: string; timer: ReturnType<typeof setTimeout> }>(undefined);
  const lifetime = useRef(new AbortController());
  const projects = feed?.projects ?? [];

  const reset = useCallback(() => {
    lifetime.current.abort();
    lifetime.current = new AbortController();
    setBusy(false);
    setMenu(undefined);
    setDialog(undefined);
    setError("");
    notify(undefined);
  }, []);
  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => notify(undefined), 5000);
    return () => clearTimeout(timer);
  }, [notice]);

  // Only the last deletion is undoable. Keep in-flight ids out of all three lists
  // even if a background refresh returns a snapshot from before the write.
  const restore = (id: string) => setHidden(ids => ids.filter(value => value !== id));
  const cancelPending = useCallback(() => {
    const deletion = pending.current;
    if (deletion) {
      clearTimeout(deletion.timer);
      pending.current = undefined;
    }
    setUndoId(undefined);
    setHidden([]);
  }, []);
  const flush = useCallback(() => {
    const deletion = pending.current;
    if (!deletion) return Promise.resolve();
    clearTimeout(deletion.timer);
    pending.current = undefined;
    const { id } = deletion;
    setUndoId(undefined);
    // Deliberately independent of the view lifetime. postLibrary uses fetch keepalive here.
    return postLibrary("memory-delete", { id }).then(refresh).catch((failure: unknown) => {
      restore(id);
      if (!checkAccess(failure)) notify({ text: userErrorText(failure, "删除失败") });
    });
  }, [checkAccess, refresh]);
  useLayoutEffect(() => {
    lifetime.current = new AbortController();
    const background = () => { if (document.hidden) void flush(); };
    const onPageHide = () => { void flush(); };
    window.addEventListener("pagehide", onPageHide);
    document.addEventListener("visibilitychange", background);
    return () => {
      window.removeEventListener("pagehide", onPageHide);
      document.removeEventListener("visibilitychange", background);
      lifetime.current.abort();
      void flush();
    };
  }, [flush]);
  useEffect(() => {
    if (feed && hidden.length) {
      const remaining = hidden.filter(id => feed.items.some(item => item.id === id));
      if (remaining.length !== hidden.length) setHidden(remaining);
    }
  }, [feed, hidden]);

  function remove(id: string) {
    void flush();
    setHidden(ids => [...ids, id]);
    replaced(id);
    pending.current = { id, timer: setTimeout(() => { void flush(); }, 5000) };
    notify(undefined);
    setUndoId(id);
  }
  function undoDelete() {
    if (!pending.current) return;
    const { id, timer } = pending.current;
    clearTimeout(timer);
    pending.current = undefined;
    setUndoId(undefined);
    restore(id);
  }

  async function run(write: (signal: AbortSignal) => Promise<Notice | void>, inDialog = false) {
    if (busy) return;
    const { signal } = lifetime.current;
    setBusy(true);
    setError("");
    try {
      const result = await write(signal);
      if (signal.aborted) return;
      setDialog(undefined);
      notify(result || undefined);
      refresh();
    } catch (failure) {
      if (signal.aborted || checkAccess(failure)) return;
      const text = userErrorText(failure, "保存失败");
      if (inDialog) setError(text);
      else notify({ text });
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  function move(item: MemoryEntry, to: { project: string } | { name: string }) {
    const available = withDaily(projects);
    const previousName = available.find(p => p.key === item.project)?.name;
    return run(async signal => {
      const { project } = await postLibrary("memory-move", { id: item.id, ...to }, signal);
      const name = "name" in to ? to.name : available.find(p => p.key === project)?.name;
      return { text: name ? `已移到「${name}」` : "已移动", undo() {
        void run(async next => {
          await postLibrary("memory-move", { id: item.id, project: item.project, ...(previousName ? { name: previousName } : {}) }, next);
        });
      } };
    }, "name" in to);
  }
  function unmerge(source: { key: string; name: string }) {
    return run(async signal => {
      await flush();
      if (signal.aborted) return;
      await postLibrary("project-unmerge", { key: source.key }, signal);
      return { text: `已拆出「${source.name}」` };
    });
  }
  function save(action: ActionDialog, text: string, project?: string, replace?: boolean) {
    if (action.kind === "move") return move(action.item, { name: text });
    return run(async signal => {
      switch (action.kind) {
        case "add":
          await postLibrary("memory-add", { text, project }, signal);
          return { text: "已记下" };
        case "fix": {
          const { id } = await postLibrary("memory-fix", { id: action.item.id, text, ...(replace ? { replace: true } : {}) }, signal);
          if (!signal.aborted) replaced(action.item.id, id);
          return { text: "已改正" };
        }
        case "rename":
          await postLibrary("project-update", { key: action.project.key, name: text }, signal);
          break;
        case "merge":
          await flush();
          if (signal.aborted) return;
          await postLibrary("project-merge", { key: action.project.key, into: action.into.key }, signal);
          return {
            text: `已并入「${action.into.name}」`,
            undo() {
              void run(async next => {
                await postLibrary("project-unmerge", { key: action.project.key }, next);
              });
            },
          };
        case "delete":
          await flush();
          if (signal.aborted) return;
          await postLibrary("project-delete", { key: action.project.key }, signal);
          notify(undefined);
          break;
      }
    }, true);
  }

  function closeMenu() {
    menu?.anchor.focus({ preventScroll: true });
    setMenu(undefined);
  }
  function back() {
    if (menu?.sub) setMenu({ ...menu, sub: undefined });
    else if (menu) closeMenu();
    else if (dialog) { if (!busy) setDialog(undefined); }
    else return false;
    return true;
  }
  function more(target: MenuTarget) {
    const label = "item" in target ? "更多" : "项目操作";
    if ("item" in target && !target.item.can.length && !target.page) return null;
    if ("project" in target && target.project.kind !== "project" && !target.project.merged?.length) return null;
    const expanded = menu && ("item" in target
      ? "item" in menu.target && menu.target.item.id === target.item.id
      : "project" in menu.target && menu.target.project.key === target.project.key);
    return <button type="button" className="lib-icon lib-action-trigger" aria-label={label} title={label} aria-haspopup="menu"
      aria-expanded={!!expanded} disabled={busy} onClick={event => {
        if (expanded) closeMenu();
        else setMenu({ target, anchor: event.currentTarget });
      }}><Ellipsis size={18}/></button>;
  }
  function show(action: ActionDialog) {
    setError("");
    trigger.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setDialog(action);
  }
  const close = () => setDialog(undefined);
  useLayoutEffect(() => {
    if (menu && !menu.anchor.isConnected) setMenu(undefined);
  });
  useEffect(() => {
    if (!dialog) return;
    const opener = trigger.current;
    return () => { if (opener?.isConnected) opener.focus({ preventScroll: true }); };
  }, [dialog]);
  const layers = <>
    {menu && <ActionMenu menu={menu} projects={projects} close={closeMenu} back={back}
      openSub={sub => setMenu({ ...menu, sub })} remove={remove} move={move} unmerge={unmerge} show={show}/>}
    {dialog && (dialog.kind === "share" ? <LibraryShare documentId={dialog.documentId} close={close} checkAccess={checkAccess}/>
      : <ActionForm key={dialog.kind + ("item" in dialog ? ":" + dialog.item.id : "project" in dialog && dialog.project ? ":" + dialog.project.key : "")}
          action={dialog} projects={projects} busy={busy} error={error} close={close} save={save} checkAccess={checkAccess}/>)}
    {(notice || undoId) && <div className="lib-notices" role="status">
      {notice && <div className="lib-notice"><span>{notice.text}</span>
        {notice.undo && <button type="button" disabled={busy} onClick={() => { notify(undefined); notice.undo?.(); }}>撤销</button>}
      </div>}
      {undoId && <div className="lib-notice"><span>已删除，助手不再使用</span>
        <button type="button" onClick={undoDelete}>撤销</button>
      </div>}
    </div>}
  </>;
  return { layers, hidden, reset, flush, cancelPending, more, back, run, busy, notify, add: (project?: MemoryProject) => show({ kind: "add", project }) };
}

function ActionMenu({ menu, projects, close, back, openSub, remove, move, unmerge, show }: {
  menu: Menu; projects: MemoryProject[]; close(): void; back(): void; openSub(sub: "pick" | "unmerge"): void; remove(id: string): void;
  move(item: MemoryEntry, to: { project: string }): void; unmerge(source: { key: string; name: string }): void; show(dialog: ActionDialog): void;
}) {
  const { target, anchor, sub } = menu;
  const panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(true, panel, () => anchor, () => [anchor], close, 196, "end");
  useLayoutEffect(() => {
    panel.current?.querySelector("button")?.focus({ preventScroll: true });
  }, [sub]);
  const entries: { label: string; icon: ReactNode; action(): void; danger?: boolean; submenu?: boolean }[] = [];
  const item = "item" in target ? target.item : undefined;
  const project = "project" in target ? target.project : undefined;
  const destinations = withDaily(projects).filter(p => p.kind !== "me" && p.key !== (item?.project ?? project?.key));
  if (sub === "pick") {
    for (const into of destinations) entries.push({ label: into.name, icon: <FeltLibraryMark cover={into.cover} size={22}/>, action() {
      if (item) move(item, { project: into.key });
      if (project) show({ kind: "merge", project, into });
    } });
    if (item) entries.push({ label: "新项目", icon: <Plus size={17}/>, action: () => show({ kind: "move", item }) });
  } else if (sub === "unmerge") {
    for (const source of project?.merged ?? []) {
      entries.push({ label: source.name, icon: <Undo2 size={17}/>, action: () => unmerge(source) });
    }
  } else if (item) {
    if (item.can.includes("fix")) entries.push({ label: "改正", icon: <Pencil size={17}/>, action: () => show({ kind: "fix", item }) });
    if (item.can.includes("move")) entries.push({ label: "换项目", icon: <FolderInput size={17}/>, action: () => openSub("pick"), submenu: true });
    const page = "page" in target && target.page;
    if (page) entries.push({ label: "可用范围", icon: <Shield size={17}/>, action: () => show({ kind: "share", documentId: page.documentId }) });
    if (item.can.includes("delete")) entries.push({ label: "删除", icon: <Trash2 size={17}/>, action: () => remove(item.id), danger: true });
  } else if (project) {
    if (project.kind === "project") {
      entries.push({ label: "改名", icon: <Pencil size={17}/>, action: () => show({ kind: "rename", project }) });
      if (destinations.length) entries.push({ label: "并入其他项目", icon: <GitMerge size={17}/>, action: () => openSub("pick"), submenu: true });
    }
    if (project.merged?.length) entries.push({ label: "拆开已合并项目", icon: <Split size={17}/>, action: () => openSub("unmerge"), submenu: true });
    if (project.kind === "project") {
      entries.push({ label: "删除", icon: <Trash2 size={17}/>, action: () => show({ kind: "delete", project }), danger: true });
    }
  }
  const menuLabel = sub === "pick" ? "选择项目" : sub === "unmerge" ? "拆开已合并项目" : "更多";
  return <div ref={panel} popover="manual" className="lib-action-menu" role="menu" aria-label={menuLabel}
    onKeyDown={event => {
      const buttons = Array.from(event.currentTarget.querySelectorAll("button"));
      const i = buttons.indexOf(event.target as HTMLButtonElement);
      if (event.key === "Tab") { close(); return; }
      if (event.key === "Escape" || (sub && event.key === "ArrowLeft")) back();
      else if (event.key === "ArrowRight" && entries[i]?.submenu) entries[i].action();
      else if (event.key === "Home") buttons[0]?.focus();
      else if (event.key === "End") buttons.at(-1)?.focus();
      else if (event.key === "ArrowDown" || event.key === "ArrowUp") buttons[(i + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length]?.focus();
      else return;
      event.preventDefault();
      event.stopPropagation();
    }}>
    {entries.map(({ label, icon, danger, submenu, action }, i) => <button key={i} type="button" tabIndex={-1} role="menuitem"
      title={label} data-danger={danger} onClick={() => { if (!submenu) close(); action(); }}>{icon}<span>{label}</span></button>)}
  </div>;
}

function ActionForm({ action, projects, close, save, busy, error, checkAccess }: {
  action: Exclude<ActionDialog, { kind: "share" }>; projects: MemoryProject[]; close(): void; busy: boolean; error: string;
  save(action: ActionDialog, text: string, project?: string, replace?: boolean): Promise<void>; checkAccess(error: unknown): boolean;
}) {
  const choices = withDaily(projects);
  const needsFullText = action.kind === "fix" && needsEditableText(action.item);
  const fixId = action.kind === "fix" ? action.item.id : "";
  const [hasEditableText, setHasEditableText] = useState(
    () => action.kind === "fix" && !needsFullText && isDetail(action.item) && action.item.editableText !== undefined,
  );
  const [text, setText] = useState(() => {
    if (action.kind === "fix") {
      if (needsFullText) return "";
      return (isDetail(action.item) ? action.item.editableText : undefined) ?? (action.item.conclusion || action.item.title);
    }
    return action.kind === "rename" ? action.project.name : "";
  });
  const [loading, setLoading] = useState(needsFullText);
  const [loadError, setLoadError] = useState("");
  const [attempt, retryLoad] = useState(0);
  const [project, select] = useState(action.kind === "add" ? action.project?.key ?? choices.find(p => p.kind === "me")?.key ?? DAILY_PROJECT.key : undefined);
  const form = useRef<HTMLFormElement>(null);
  useEffect(() => {
    if (!needsFullText || !fixId) return;
    const controller = new AbortController();
    const { signal } = controller;
    setLoading(true);
    setLoadError("");
    void api<MemoryDetail>(`memory/library/memory?id=${encodeURIComponent(fixId)}`, undefined, signal)
      .then(detail => {
        if (signal.aborted) return;
        setHasEditableText(detail.editableText !== undefined);
        setText(detail.editableText ?? (detail.conclusion || detail.title));
        setLoading(false);
      })
      .catch((failure: unknown) => {
        if (signal.aborted || checkAccess(failure)) return;
        setLoadError(userErrorText(failure, "记忆读取失败"));
        setLoading(false);
      });
    return () => controller.abort();
  }, [needsFullText, fixId, attempt, checkAccess]);
  useEffect(() => {
    if (!loading && !loadError) form.current?.querySelector<HTMLElement>("textarea, input")?.focus();
  }, [loading, loadError]);
  if (action.kind === "delete" || action.kind === "merge") {
    const merge = action.kind === "merge";
    return <ConfirmDialog open title={merge ? "并入其他项目？" : "删除项目？"}
      description={merge ? `将「${action.project.name}」并入「${action.into.name}」。` : `将删除「${action.project.name}」和其中的 ${action.project.count} 条记忆，以后也不再收集。`}
      confirmLabel={merge ? "并入" : "删除"} tone={merge ? "primary" : "danger"} onConfirm={() => save(action, "")}
      onClose={close} busy={busy} error={error}/>;
  }
  const title = { add: "记一条", fix: "改正", move: "新项目", rename: "改名" }[action.kind];
  const rows = action.kind === "fix" ? Math.min(10, Math.max(4, text.split("\n").length + 1)) : 4;
  const shouldReplace = action.kind === "fix" && action.item.id.startsWith("document:") && hasEditableText;
  return <Dialog open title={title} className="lib-action-form" busy={busy} onClose={close}>
    <form ref={form} onSubmit={event => { event.preventDefault(); if (!loading && !loadError && text.trim()) void save(action, text.trim(), project, shouldReplace); }}>
      {action.kind === "move" || action.kind === "rename"
        ? <input autoFocus aria-label="项目名" placeholder="项目名" maxLength={24} value={text} disabled={busy} onChange={e => setText(e.target.value)}/>
        : <textarea autoFocus rows={rows} aria-label={title} placeholder={loading ? "正在读取完整内容…" : "写一句话"} value={text} disabled={busy || loading || !!loadError} onChange={e => setText(e.target.value)}/>}
      {(loadError || error) && <p role="alert" className="lib-editor-error">
        {loadError || error}
        {loadError && <> <button type="button" className="lib-link" disabled={loading} onClick={() => retryLoad(n => n + 1)}>重试</button></>}
      </p>}
      <footer>
        {action.kind === "add" && <div className="lib-project-picker">
          <FeltLibraryMark size={22} cover={choices.find(p => p.key === project)?.cover}/>
          <Select aria-label="项目" value={project} onChange={select} disabled={busy}
            options={choices.map(p => ({ label: p.name, value: p.key }))}/>
        </div>}
        <Button variant="ghost" disabled={busy} onClick={close}>取消</Button>
        <Button type="submit" variant="primary" disabled={busy || loading || !!loadError || !text.trim()}>保存</Button>
      </footer>
    </form>
  </Dialog>;
}
