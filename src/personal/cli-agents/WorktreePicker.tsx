// Searchable branch picker & named-worktree selector for NexAgent's new-session options panel.
// Separates daily selection (user-named aliases, zero raw paths) from one-time worktree binding.
import { useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  GitBranch,
  Pencil,
  Plus,
  Search,
  X,
} from "lucide-react";
import {
  CLI_WORKTREE_NAME_MAX,
  classifyWorktreePath,
  normalizeWorktreePathKey,
  suggestWorktreeAlias,
  type CliGitWorktree,
  type CliNamedWorktree,
} from "../../../shared/cli-agents";
import { cliErrorText, deleteNamedWorktree, renameNamedWorktree, saveNamedWorktree } from "./api";
import { branchProblem } from "./use-launches";

export interface BranchOption {
  value: string;
  label: string;
  isCurrent: boolean;
}

export function orderedBranches(branches: readonly string[], currentBranch: string | undefined, emptyLabel: string): BranchOption[] {
  const options: BranchOption[] = [];
  const hasCurrent = !!currentBranch && branches.includes(currentBranch);
  if (!hasCurrent) options.push({ value: "", label: emptyLabel, isCurrent: false });
  const seen = new Set<string>();
  const add = (name: string) => {
    if (!name || seen.has(name) || !branches.includes(name)) return;
    seen.add(name);
    options.push({ value: name, label: name, isCurrent: name === currentBranch });
  };
  if (currentBranch) add(currentBranch);
  add("main");
  add("master");
  for (const name of branches) add(name);
  return options;
}

/** Returns a concise label when `branch` is checked out in a DIFFERENT worktree (never exposes raw paths). */
export function occupiedBranchLabel(
  branch: string,
  activePath: string | undefined,
  worktrees: readonly CliGitWorktree[] | undefined,
  repoRoot: string | undefined,
  namedWorktrees: readonly CliNamedWorktree[],
): string | null {
  if (!branch || !activePath || !worktrees?.length) return null;
  const activeKey = normalizeWorktreePathKey(activePath);
  const holder = worktrees.find((entry) => entry.branch === branch && normalizeWorktreePathKey(entry.path) !== activeKey);
  if (!holder) return null;
  const holderKey = normalizeWorktreePathKey(holder.path);
  const mainKey = repoRoot ? normalizeWorktreePathKey(repoRoot) : normalizeWorktreePathKey(worktrees[0].path);
  if (holderKey === mainKey) return "主工作树占用";
  const alias = namedWorktrees.find((entry) => normalizeWorktreePathKey(entry.path) === holderKey);
  if (alias) return `${alias.name}占用`;
  return "其他工作树占用";
}

export function BranchPickerField({
  label,
  value,
  branches,
  currentBranch,
  onChange,
  expanded,
  onExpanded,
  compact,
  emptyLabel = "默认（main）",
  allowCreate = false,
  isCreated = false,
  occupiedBy,
}: {
  label: string;
  value: string;
  branches: readonly string[];
  currentBranch?: string;
  onChange(next: string, options?: { create?: boolean }): void;
  expanded: boolean;
  onExpanded(next: boolean): void;
  compact: boolean;
  emptyLabel?: string;
  allowCreate?: boolean;
  isCreated?: boolean;
  occupiedBy?: (branch: string) => string | null;
}) {
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(-1);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const options = useMemo(() => orderedBranches(branches, currentBranch, emptyLabel), [branches, currentBranch, emptyLabel]);
  const trimmed = query.trim();
  const filtered = useMemo(() => {
    const text = trimmed.toLocaleLowerCase();
    if (!text) return options;
    return options.filter((entry) => entry.label.toLocaleLowerCase().includes(text));
  }, [options, trimmed]);

  const canCreate = allowCreate && !!trimmed && !branchProblem(trimmed) && !branches.includes(trimmed);

  useEffect(() => {
    if (!expanded) { setQuery(""); setActiveIndex(-1); return; }
    if (!compact) requestAnimationFrame(() => searchRef.current?.focus());
  }, [expanded, compact]);

  useEffect(() => { setActiveIndex(-1); }, [query]);

  const select = (next: string, create = false) => {
    onChange(next, create ? { create: true } : undefined);
    onExpanded(false);
    if (!compact) triggerRef.current?.focus();
  };

  const displayLabel = value || emptyLabel;
  const displayIsCurrent = !isCreated && !!value && value === currentBranch;

  return <div className="na-branch-picker" data-open={expanded || undefined}>
    <button ref={triggerRef} type="button" className="na-branch-trigger" aria-label={label}
      aria-haspopup="listbox" aria-expanded={expanded} data-value={value}
      onClick={() => onExpanded(!expanded)}>
      <GitBranch size={14} aria-hidden="true"/>
      <span className="na-branch-value" title={displayLabel}>{displayLabel}</span>
      {isCreated && value ? <em className="na-branch-tag">新建</em> : displayIsCurrent ? <em className="na-branch-tag">当前</em> : null}
      <ChevronDown size={13} className="na-branch-chevron" aria-hidden="true"/>
    </button>
    {expanded ? <div className="na-branch-panel">
      <div className="model-menu-search na-branch-search">
        <Search size={14} aria-hidden="true"/>
        <input ref={searchRef} type="text" value={query}
          placeholder={allowCreate ? "搜索分支或输入新分支名…" : "搜索分支…"}
          aria-label={`搜索${label}`} spellCheck={false} autoComplete="off"
          onChange={(event) => setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault(); event.stopPropagation();
              onExpanded(false);
              triggerRef.current?.focus();
            } else if (event.key === "ArrowDown") {
              event.preventDefault();
              if (filtered.length) setActiveIndex((current) => (current + 1) % filtered.length);
            } else if (event.key === "ArrowUp") {
              event.preventDefault();
              if (filtered.length) setActiveIndex((current) => (current <= 0 ? filtered.length - 1 : current - 1));
            } else if (event.key === "Enter") {
              event.preventDefault();
              const target = filtered[activeIndex >= 0 ? activeIndex : 0];
              if (target && !(target.value && occupiedBy?.(target.value))) {
                select(target.value);
              } else if (canCreate) {
                select(trimmed, true);
              }
            }
          }}/>
        {query ? <button type="button" className="na-branch-clear" aria-label="清空分支搜索" onClick={() => { setQuery(""); searchRef.current?.focus(); }}><X size={13}/></button> : null}
      </div>
      <div className="na-branch-list" role="listbox" aria-label={label}>
        {filtered.map((entry, index) => {
          const busy = entry.value ? occupiedBy?.(entry.value) ?? null : null;
          const selected = !isCreated && entry.value === value;
          return <button key={entry.value || "__head__"} type="button" role="option" aria-selected={selected}
            disabled={!!busy} title={busy ?? undefined}
            className="na-branch-option" data-active={index === activeIndex || undefined} data-value={entry.value}
            onMouseEnter={() => setActiveIndex(index)}
            onClick={() => select(entry.value)}>
            <span className="na-branch-option-name" title={entry.label}>{entry.label}</span>
            {entry.isCurrent ? <em className="na-branch-tag">当前</em> : null}
            {busy ? <em className="na-branch-tag is-busy">{busy}</em> : null}
            {selected ? <Check size={14} className="na-branch-check" aria-hidden="true"/> : null}
          </button>;
        })}
        {!filtered.length && !canCreate ? <div className="na-branch-empty">没有匹配的分支</div> : null}
        {canCreate ? <button type="button" className="na-branch-option na-branch-create"
          data-value={trimmed} onClick={() => select(trimmed, true)}>
          <Plus size={14} aria-hidden="true"/>
          <span className="na-branch-option-name">新建并切换：{trimmed}</span>
        </button> : null}
      </div>
    </div> : null}
  </div>;
}

export type WorktreeSubview = "main" | "bind" | "naming";

export interface NamedWorktreeSectionProps {
  deviceId: string;
  repoRoot: string;
  rawWorktrees: readonly CliGitWorktree[];
  namedWorktrees: readonly CliNamedWorktree[];
  onNamedWorktreesChange(next: CliNamedWorktree[]): void;
  selectedId: string;
  onSelect(item: CliNamedWorktree | null): void;
  /** Live branches & dirty state of the selected worktree */
  worktreeBranches: readonly string[];
  worktreeCurrentBranch?: string;
  worktreeDirty?: boolean;
  worktreeBranch: string;
  worktreeCreateBranch: boolean;
  onWorktreeBranch(next: string, options?: { create?: boolean }): void;
  worktreeDirtyAction?: "discard" | "keep";
  onWorktreeDirtyAction(next: "discard" | "keep" | undefined): void;
  branchPickerOpen: boolean;
  onBranchPickerOpen(next: boolean): void;
  subview: WorktreeSubview;
  onSubview(next: WorktreeSubview): void;
  compact: boolean;
}

export function NamedWorktreePanel({
  deviceId,
  repoRoot,
  rawWorktrees,
  namedWorktrees,
  onNamedWorktreesChange,
  selectedId,
  onSelect,
  worktreeBranches,
  worktreeCurrentBranch,
  worktreeDirty,
  worktreeBranch,
  worktreeCreateBranch,
  onWorktreeBranch,
  worktreeDirtyAction,
  onWorktreeDirtyAction,
  branchPickerOpen,
  onBranchPickerOpen,
  subview,
  onSubview,
  compact,
}: NamedWorktreeSectionProps) {
  const [namedQuery, setNamedQuery] = useState("");
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editingName, setEditingName] = useState("");
  const [showStale, setShowStale] = useState(false);

  const [bindQuery, setBindQuery] = useState("");
  const [showTools, setShowTools] = useState(false);
  const [namingTarget, setNamingTarget] = useState<CliGitWorktree | null>(null);
  const [namingInput, setNamingInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState("");

  const renameInputRef = useRef<HTMLInputElement>(null);
  const namingInputRef = useRef<HTMLInputElement>(null);

  const activeNamed = useMemo(() => namedWorktrees.filter((entry) => !entry.stale), [namedWorktrees]);
  const staleNamed = useMemo(() => namedWorktrees.filter((entry) => entry.stale), [namedWorktrees]);
  const selected = useMemo(() => activeNamed.find((entry) => entry.id === selectedId) ?? null, [activeNamed, selectedId]);

  useEffect(() => {
    if (editingId) {
      requestAnimationFrame(() => {
        renameInputRef.current?.focus();
        renameInputRef.current?.select();
      });
    }
  }, [editingId]);

  useEffect(() => {
    if (subview === "naming") {
      requestAnimationFrame(() => {
        namingInputRef.current?.focus();
        namingInputRef.current?.select();
      });
    }
  }, [subview]);

  const handleSaveRename = async (item: CliNamedWorktree) => {
    const trimmed = editingName.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    setActionError("");
    try {
      const updated = await renameNamedWorktree(item.id, trimmed);
      onNamedWorktreesChange(
        namedWorktrees.map((entry) => entry.id === item.id ? { ...entry, ...updated, branch: entry.branch, stale: entry.stale } : entry),
      );
      setEditingId(null);
    } catch (cause) {
      setActionError(cliErrorText(cause, "重命名失败"));
    } finally {
      setBusy(false);
    }
  };

  const handleRemove = async (item: CliNamedWorktree) => {
    if (busy) return;
    setBusy(true);
    setActionError("");
    try {
      await deleteNamedWorktree(item.id);
      const next = namedWorktrees.filter((entry) => entry.id !== item.id);
      onNamedWorktreesChange(next);
      if (selectedId === item.id) {
        const fallback = next.find((entry) => !entry.stale) ?? null;
        onSelect(fallback);
      }
      if (editingId === item.id) setEditingId(null);
    } catch (cause) {
      setActionError(cliErrorText(cause, "移除失败"));
    } finally {
      setBusy(false);
    }
  };

  const handleSaveBind = async () => {
    if (!namingTarget || busy) return;
    const trimmed = namingInput.trim();
    if (!trimmed) {
      setActionError("请输入显示名称");
      return;
    }
    setBusy(true);
    setActionError("");
    try {
      const saved = await saveNamedWorktree({
        deviceId,
        repoRoot,
        path: namingTarget.path,
        name: trimmed,
      });
      const merged: CliNamedWorktree = {
        ...saved,
        ...(namingTarget.branch ? { branch: namingTarget.branch } : {}),
      };
      const next = [merged, ...namedWorktrees.filter((entry) => entry.id !== merged.id && normalizeWorktreePathKey(entry.path) !== normalizeWorktreePathKey(merged.path))];
      onNamedWorktreesChange(next);
      onSelect(merged);
      setNamingTarget(null);
      setNamingInput("");
      onSubview("main");
    } catch (cause) {
      setActionError(cliErrorText(cause, "保存失败"));
    } finally {
      setBusy(false);
    }
  };

  if (subview === "bind") {
    const mainKey = normalizeWorktreePathKey(repoRoot || rawWorktrees[0]?.path || "");
    const boundKeys = new Set(namedWorktrees.map((entry) => normalizeWorktreePathKey(entry.path)));
    const candidates = rawWorktrees.filter((entry) => {
      const key = normalizeWorktreePathKey(entry.path);
      return key !== mainKey && !boundKeys.has(key);
    });
    const q = bindQuery.trim().toLocaleLowerCase();
    const annotated = candidates.map((entry) => ({
      entry,
      info: classifyWorktreePath(entry.path),
    }));
    const matches = (item: { entry: CliGitWorktree; info: ReturnType<typeof classifyWorktreePath> }) =>
      !q
      || (item.entry.branch ?? "").toLocaleLowerCase().includes(q)
      || item.info.folder.toLocaleLowerCase().includes(q)
      || (item.info.tool ?? "").toLocaleLowerCase().includes(q);
    const locals = annotated.filter((item) => item.info.kind === "local" && matches(item));
    const tools = annotated.filter((item) => item.info.kind === "tool" && matches(item));
    const toolsExpanded = showTools || !!q;

    return <div className="na-wt-subview">
      <div className="na-subhead">
        <button type="button" className="na-back-btn" onClick={() => { setActionError(""); onSubview("main"); }}>
          <ChevronLeft size={14} aria-hidden="true"/><span>返回</span>
        </button>
        <strong>添加常用工作树</strong>
      </div>
      <div className="model-menu-search na-branch-search">
        <Search size={14} aria-hidden="true"/>
        <input type="text" value={bindQuery} placeholder="搜索分支或目录名…" aria-label="搜索工作树"
          spellCheck={false} autoComplete="off" onChange={(event) => setBindQuery(event.target.value)}/>
        {bindQuery ? <button type="button" className="na-branch-clear" aria-label="清空搜索" onClick={() => setBindQuery("")}><X size={13}/></button> : null}
      </div>
      <div className="na-bind-list">
        {locals.length ? <div className="na-bind-sec">本地工作树 ({locals.length})</div> : null}
        {locals.map(({ entry, info }) => <button key={entry.path} type="button" className="na-bind-item"
          title={entry.path} onClick={() => {
            setActionError("");
            setNamingTarget(entry);
            setNamingInput(suggestWorktreeAlias(entry));
            onSubview("naming");
          }}>
          <div className="na-bind-top">
            <span className="na-bind-branch">{entry.branch || "分离 HEAD"}</span>
          </div>
          <span className="na-bind-folder">{info.folder}</span>
        </button>)}
        {tools.length ? <>
          <button type="button" className="na-collapse-toggle" onClick={() => setShowTools((current) => !current)}>
            <span>{toolsExpanded ? <ChevronDown size={13}/> : <ChevronRight size={13}/>}其他工具工作树 ({tools.length})</span>
            <small>{toolsExpanded ? "收起" : "展开"}</small>
          </button>
          {toolsExpanded ? tools.map(({ entry, info }) => <button key={entry.path} type="button" className="na-bind-item"
            title={entry.path} onClick={() => {
              setActionError("");
              setNamingTarget(entry);
              setNamingInput(suggestWorktreeAlias(entry));
              onSubview("naming");
            }}>
            <div className="na-bind-top">
              <span className="na-bind-branch">{entry.branch || "分离 HEAD"}</span>
              {info.tool ? <span className="na-tool-tag">{info.tool}</span> : null}
            </div>
            <span className="na-bind-folder">{info.folder}</span>
          </button>) : null}
        </> : null}
        {!locals.length && !tools.length ? <div className="na-branch-empty">
          {candidates.length === 0 ? "所有工作树都已添加" : "没有匹配的工作树"}
        </div> : null}
      </div>
    </div>;
  }

  if (subview === "naming" && namingTarget) {
    const info = classifyWorktreePath(namingTarget.path);
    return <div className="na-wt-subview">
      <div className="na-subhead">
        <button type="button" className="na-back-btn" onClick={() => { setActionError(""); onSubview("bind"); }}>
          <ChevronLeft size={14} aria-hidden="true"/><span>返回</span>
        </button>
        <strong>命名常用工作树</strong>
      </div>
      <div className="na-name-card">
        <div className="na-name-target" title={namingTarget.path}>
          <code>{namingTarget.branch || "分离 HEAD"}</code>
          <small>{info.folder}</small>
        </div>
        <label className="na-option-field">
          <span>显示名称</span>
          <input ref={namingInputRef} type="text" className="na-wt-name-input" value={namingInput}
            placeholder="例如：长期优化工作树" maxLength={CLI_WORKTREE_NAME_MAX} aria-label="工作树显示名称"
            onChange={(event) => setNamingInput(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") { event.preventDefault(); void handleSaveBind(); }
              else if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); onSubview("bind"); }
            }}/>
        </label>
        {actionError ? <div className="na-option-alert" role="alert"><span>{actionError}</span></div> : null}
        <div className="na-name-actions">
          <button type="button" className="na-mini-btn ghost" disabled={busy} onClick={() => onSubview("bind")}>取消</button>
          <button type="button" className="na-mini-btn" disabled={busy || !namingInput.trim()} onClick={() => void handleSaveBind()}>保存并选中</button>
        </div>
      </div>
    </div>;
  }

  const q = namedQuery.trim().toLocaleLowerCase();
  const visibleNamed = activeNamed.filter((entry) => !q
    || entry.name.toLocaleLowerCase().includes(q)
    || (entry.branch ?? "").toLocaleLowerCase().includes(q));
  const showSearch = activeNamed.length >= 4;

  const chosenBranch = worktreeBranch || worktreeCurrentBranch || "";
  const switchingInWorktree = !!selected && !!chosenBranch && (worktreeCreateBranch || chosenBranch !== worktreeCurrentBranch);
  const dirtyBlocked = switchingInWorktree && !!worktreeDirty && !worktreeDirtyAction;

  return <>
    <div className="na-option-field">
      {showSearch ? <div className="model-menu-search na-branch-search">
        <Search size={14} aria-hidden="true"/>
        <input type="text" value={namedQuery} placeholder="搜索常用工作树…" aria-label="搜索常用工作树"
          spellCheck={false} autoComplete="off" onChange={(event) => setNamedQuery(event.target.value)}/>
        {namedQuery ? <button type="button" className="na-branch-clear" aria-label="清空搜索" onClick={() => setNamedQuery("")}><X size={13}/></button> : null}
      </div> : null}

      {activeNamed.length === 0 ? <div className="na-wt-empty">
        <p>还没有常用工作树</p>
        <button type="button" className="na-wt-add-btn" onClick={() => { setBindQuery(""); setShowTools(false); setActionError(""); onSubview("bind"); }}>
          <Plus size={14} aria-hidden="true"/><span>添加常用工作树</span>
        </button>
      </div> : <>
        <div className="na-wt-list" role="listbox" aria-label="常用工作树">
          {visibleNamed.map((item) => {
            const isSelected = item.id === selected?.id;
            const isEditing = editingId === item.id;
            if (isEditing) {
              return <div key={item.id} className="na-wt-row" data-selected={isSelected || undefined}>
                <div className="na-wt-rename">
                  <input ref={renameInputRef} type="text" value={editingName} maxLength={CLI_WORKTREE_NAME_MAX}
                    aria-label="重命名工作树" onChange={(event) => setEditingName(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter") { event.preventDefault(); void handleSaveRename(item); }
                      else if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); setEditingId(null); }
                    }}/>
                  <button type="button" className="na-mini-btn" disabled={busy || !editingName.trim()} onClick={() => void handleSaveRename(item)}>保存</button>
                  <button type="button" className="na-mini-btn ghost" disabled={busy} onClick={() => setEditingId(null)}>取消</button>
                </div>
              </div>;
            }
            const liveBranch = isSelected ? (worktreeCurrentBranch ?? item.branch) : item.branch;
            return <div key={item.id} className="na-wt-row" data-selected={isSelected || undefined}>
              <button type="button" role="option" aria-selected={isSelected} className="na-wt-main"
                title={item.path} onClick={() => { setActionError(""); onSelect(item); }}>
                {isSelected ? <Check size={14} className="na-wt-check" aria-hidden="true"/> : null}
                <span className="na-wt-name">{item.name}</span>
                {isSelected && worktreeDirty ? <span className="na-wt-dirty-dot" title="有未提交改动" aria-label="有未提交改动"/> : null}
                <span className="na-wt-branch">{liveBranch || "分离 HEAD"}</span>
              </button>
              <div className="na-wt-actions">
                <button type="button" className="na-wt-icon-btn" aria-label={`重命名 ${item.name}`} title="重命名"
                  disabled={busy} onClick={() => { setActionError(""); setEditingId(item.id); setEditingName(item.name); }}>
                  <Pencil size={12}/>
                </button>
                <button type="button" className="na-wt-icon-btn" aria-label={`移除 ${item.name}`} title="移除映射（不删目录）"
                  disabled={busy} onClick={() => void handleRemove(item)}>
                  <X size={13}/>
                </button>
              </div>
            </div>;
          })}
          {!visibleNamed.length ? <div className="na-branch-empty">没有匹配的常用工作树</div> : null}
        </div>
        <button type="button" className="na-wt-add-btn" onClick={() => { setBindQuery(""); setShowTools(false); setActionError(""); onSubview("bind"); }}>
          <Plus size={14} aria-hidden="true"/><span>添加常用工作树</span>
        </button>
      </>}

      {staleNamed.length > 0 ? <div className="na-wt-stale">
        <button type="button" className="na-collapse-toggle" onClick={() => setShowStale((current) => !current)}>
          <span>{showStale ? <ChevronDown size={13}/> : <ChevronRight size={13}/>}已失效映射 ({staleNamed.length})</span>
        </button>
        {showStale ? staleNamed.map((item) => <div key={item.id} className="na-wt-row is-stale">
          <span className="na-wt-stale-name" title={item.path}>{item.name}</span>
          <button type="button" className="na-wt-icon-btn" aria-label={`移除失效映射 ${item.name}`} title="移除"
            disabled={busy} onClick={() => void handleRemove(item)}><X size={13}/></button>
        </div>) : null}
      </div> : null}

      {actionError ? <div className="na-option-alert" role="alert"><span>{actionError}</span></div> : null}
    </div>

    {selected && worktreeBranches.length > 0 ? <div className="na-option-field">
      <span className="na-option-label">
        <span>工作树内分支</span>
        {worktreeDirty ? <em className="na-option-badge is-warn">有未提交改动</em> : null}
      </span>
      <BranchPickerField
        label="工作树内分支"
        value={chosenBranch}
        branches={worktreeBranches}
        currentBranch={worktreeCurrentBranch}
        onChange={onWorktreeBranch}
        expanded={branchPickerOpen}
        onExpanded={onBranchPickerOpen}
        compact={compact}
        emptyLabel="保持当前分支"
        allowCreate
        isCreated={worktreeCreateBranch}
        occupiedBy={(b) => occupiedBranchLabel(b, selected.path, rawWorktrees, repoRoot, namedWorktrees)}
      />
    </div> : null}

    {dirtyBlocked ? <div className="na-option-alert" role="alert">
      <span>该工作树有未提交改动</span>
      <button type="button" className="na-option-alert-action na-option-alert-danger" onClick={() => onWorktreeDirtyAction("discard")}>丢弃变更切换</button>
      <button type="button" className="na-option-alert-action" onClick={() => onWorktreeDirtyAction("keep")}>带着变更切换</button>
    </div> : null}
  </>;
}
