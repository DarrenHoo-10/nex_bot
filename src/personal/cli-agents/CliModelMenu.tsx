// The model and effort menu of an Agent session: the same menu as NexBot's chat
// composer, listing the rows the CLI's own `/model` picker shows on that computer.
import { useEffect, useMemo, useRef, useState, type RefObject } from "react";
import { Check, ChevronDown, ChevronRight, Search, Settings2 } from "lucide-react";
import {
  CLI_MODELS,
  CLI_REASONING_LEVELS,
  cliModelDisplayLabel,
  cliModelProviderGroups,
  cliReasoningChoice,
  resolveCliEffort,
  type CliAccountView,
  type CliEngine,
  type CliModelCatalog,
  type CliModelOption,
} from "../../../shared/cli-agents";
import { EffortChoices } from "../components/EffortChoices";
import { useAnchoredPopover } from "../components/anchored-popover";
import { useCompactComposer } from "../components/use-compact-composer";
import { cliErrorText, fetchModels } from "./api";
import { AccountWeeklyQuota, accountDefaultLabel, accountStatusMeta, engineAccounts, resolveAccount } from "./AccountWeeklyQuota";

/** The model and reasoning effort a session runs with; empty strings leave the CLI's own default. */
export interface LaunchChoice { model: string; effort: string }

export const EFFORT_LABEL: Record<string, string> = { "": "默认", minimal: "极低", low: "低", medium: "中", high: "高", xhigh: "很高", max: "最高", ultra: "超高" };
const effortLabel = (level: string) => EFFORT_LABEL[level] ?? level;

/** The built-in suggestions, for a computer whose executor cannot list its CLI's models. */
export function fallbackCatalog(engine: CliEngine): CliModelCatalog {
  return { models: CLI_MODELS[engine].map((row) => ({ ...row })) };
}

const MODEL_CATALOG_TTL_MS = 60_000;
const modelCatalogCache = new Map<string, { catalog: CliModelCatalog; fetchedAt: number }>();
const modelCatalogInflight = new Map<string, Promise<CliModelCatalog>>();

function loadModelCatalogCached(deviceId: string, engine: CliEngine, accountId?: string): Promise<CliModelCatalog> {
  const id = `${deviceId}\n${engine}\n${accountId ?? ""}`;
  const cached = modelCatalogCache.get(id);
  if (cached && Date.now() - cached.fetchedAt < MODEL_CATALOG_TTL_MS) {
    return Promise.resolve(cached.catalog);
  }
  const existing = modelCatalogInflight.get(id);
  if (existing) return existing;
  const promise = fetchModels(deviceId, engine, accountId)
    .then((catalog) => {
      if (catalog.models.length) modelCatalogCache.set(id, { catalog, fetchedAt: Date.now() });
      else modelCatalogCache.delete(id);
      return catalog;
    })
    .finally(() => {
      modelCatalogInflight.delete(id);
    });
  modelCatalogInflight.set(id, promise);
  return promise;
}

/** The catalog for a computer and CLI: read from the computer when it can list it, else the built-in one. */
export function useModelCatalog(deviceId: string, engine: CliEngine, live: boolean, active = true, accountId?: string, retryKey = 0): { catalog: CliModelCatalog; loading: boolean; error: string } {
  const id = `${deviceId}\n${engine}\n${accountId ?? ""}`;
  const [state, setState] = useState<{ id: string; catalog?: CliModelCatalog; error?: string }>(() => {
    const cached = live && deviceId ? modelCatalogCache.get(id) : undefined;
    return cached && Date.now() - cached.fetchedAt < MODEL_CATALOG_TTL_MS ? { id, catalog: cached.catalog } : { id: "" };
  });
  useEffect(() => {
    if (!live || !active || !deviceId) return;
    let current = true;
    setState((prev) => (prev.id === id && prev.error ? { id } : prev));
    loadModelCatalogCached(deviceId, engine, accountId)
      .then((catalog) => { if (current) setState({ id, catalog }); })
      .catch((cause: unknown) => { if (current) setState({ id, error: cliErrorText(cause, "获取模型失败") }); });
    return () => { current = false; };
  }, [deviceId, engine, live, active, id, accountId, retryKey]);
  const mine = state.id === id ? state : { id };
  const fallback = useMemo(() => fallbackCatalog(engine), [engine]);
  return {
    catalog: live && mine.catalog ? mine.catalog : fallback,
    loading: live && active && !mine.catalog && !mine.error,
    error: live ? mine.error ?? "" : "",
  };
}

export interface CliModelMenuProps {
  deviceId: string;
  engine: CliEngine;
  /** the computer lists its CLI's models (`models` feature); otherwise the built-in suggestions show */
  live: boolean;
  choice: LaunchChoice;
  onChange(next: LaunchChoice): void;
  /** the model the session runs with now, for the default row */
  running?: string;
  existingSession?: boolean;
  disabled?: boolean;
  /** a line under the list: when the choice takes effect, or why it cannot be made */
  note?: string;
  triggerClassName?: string;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  anchorRef?: RefObject<HTMLElement | null>;
  accountId?: string;
  accounts?: readonly CliAccountView[];
  onSwitchAccount?(accountId: string): void;
  onManageAccounts?(): void;
}

export function CliModelMenu({ deviceId, engine, live, choice, onChange, running, existingSession, disabled, note, triggerClassName = "na-model-button", open: controlledOpen, onOpenChange, anchorRef, accountId, accounts, onSwitchAccount, onManageAccounts }: CliModelMenuProps) {
  const compact = useCompactComposer();
  const [localOpen, setLocalOpen] = useState(false);
  const open = controlledOpen ?? localOpen;
  const setOpen = (value: boolean) => { setLocalOpen(value); onOpenChange?.(value); };
  const [query, setQuery] = useState("");
  const [pickedProvider, setPickedProvider] = useState("");
  const [pickingProvider, setPickingProvider] = useState(false);
  const [retryKey, setRetryKey] = useState(0);
  const wasOpen = useRef(false);
  const [pickingAccount, setPickingAccount] = useState(false);
  const root = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  const list = useMemo(() => engineAccounts(accounts, engine), [accounts, engine]);
  const activeAcc = useMemo(() => resolveAccount(accounts, engine, accountId), [accounts, engine, accountId]);
  const showAccountRow = list.length > 1 && Boolean(onSwitchAccount);
  // the trigger names the chosen model, so the list is read before the menu opens
  const { catalog, loading, error } = useModelCatalog(deviceId, engine, live, true, accountId, retryKey);
  const models = catalog.models;
  useEffect(() => {
    if (open && !wasOpen.current && live && !loading && (error || !models.length)) {
      setRetryKey((k) => k + 1);
    }
    wasOpen.current = open;
    if (!open) {
      setQuery("");
      setPickedProvider("");
      setPickingProvider(false);
      setPickingAccount(false);
    }
  }, [open, live, loading, error, models.length]);
  useEffect(() => {
    setPickedProvider("");
    setPickingProvider(false);
    setPickingAccount(false);
  }, [deviceId, engine, accountId]);
  const anchor = () => anchorRef?.current ?? trigger.current;
  useAnchoredPopover(open, panel, anchor, () => [root.current, anchorRef?.current], () => setOpen(false), 320, "start", compact);

  const label = (id: string) => cliModelDisplayLabel(models, id);
  const fallback = running?.trim() || catalog.current || "";
  const groups = useMemo(() => cliModelProviderGroups(models), [models]);
  const activeModelId = choice.model || fallback;
  const activeModelProvider = models.find((row) => row.id === activeModelId)?.provider?.trim() ?? "";
  const defaultProviderId = models.find((row) => row.id === fallback)?.provider?.trim() || groups[0]?.id || "";
  const selectedProviderId = (pickedProvider && groups.some((group) => group.id === pickedProvider) ? pickedProvider : activeModelProvider) || groups[0]?.id || "";
  const activeGroup = groups.find((group) => group.id === selectedProviderId) ?? groups[0];
  const planGroups = useMemo(() => groups.filter((group) => group.kind === "plan"), [groups]);
  const apiGroups = useMemo(() => groups.filter((group) => group.kind !== "plan"), [groups]);

  const shown = useMemo((): readonly CliModelOption[] => {
    if (!open) return [];
    const customRow: CliModelOption | null = choice.model && !models.some((row) => row.id === choice.model)
      ? { id: choice.model, label: cliModelDisplayLabel(models, choice.model) }
      : null;
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (terms.length) {
      const listed = customRow ? [...models, customRow] : models;
      return listed.filter((row) => {
        const search = `${row.id} ${row.label} ${row.description ?? ""} ${row.providerLabel ?? ""} ${row.providerBadge ?? ""}`.toLowerCase();
        return terms.every((term) => search.includes(term));
      });
    }
    if (activeGroup) {
      return customRow && activeGroup.id === defaultProviderId ? [...activeGroup.models, customRow] : activeGroup.models;
    }
    return customRow ? [...models, customRow] : models;
  }, [open, models, choice.model, query, activeGroup, defaultProviderId]);
  const dynamicCatalog = engine === "agy" || engine === "zcode";
  const levelsFor = (model: string) => models.find((row) => row.id === (model || fallback))?.efforts ?? [];
  const levels = dynamicCatalog ? levelsFor(choice.model) : CLI_REASONING_LEVELS;
  const preferredDynamicEffort = choice.effort || catalog.currentEffort;
  const selectedEffort = dynamicCatalog
    ? (preferredDynamicEffort || !existingSession ? resolveCliEffort(engine, levels, preferredDynamicEffort) ?? "" : "")
    : existingSession && !choice.effort ? "" : cliReasoningChoice(choice.effort);
  const commitLevel = (next: string) => {
    if (!disabled && next !== choice.effort) onChange({ ...choice, effort: next });
  };

  const pick = (model: string) => {
    if (disabled || model === choice.model) return;
    const pickedRow = models.find((row) => row.id === model);
    if (pickedRow?.provider?.trim()) setPickedProvider(pickedRow.provider.trim());
    else if (!model) setPickedProvider("");
    onChange({
      model,
      effort: dynamicCatalog
        ? (selectedEffort ? resolveCliEffort(engine, levelsFor(model), selectedEffort) ?? "" : "")
        : selectedEffort,
    });
  };

  const showDefaultRow = !query && !(dynamicCatalog && running) && (!activeGroup || activeGroup.id === defaultProviderId);
  const rowMeta = (row: CliModelOption): string | undefined => {
    if (query.trim() && row.providerLabel) {
      return row.providerBadge ? `${row.providerLabel} · ${row.providerBadge}` : row.providerLabel;
    }
    if (activeGroup && row.description && row.description === activeGroup.label) return undefined;
    return row.description;
  };
  const renderProviderOption = (group: (typeof groups)[number]) => (
    <button
      key={group.id}
      type="button"
      role="option"
      aria-selected={group.id === activeGroup?.id}
      className="model-menu-row na-model-row na-provider-row"
      onClick={() => {
        setPickedProvider(group.id);
        setPickingProvider(false);
        setQuery("");
      }}
    >
      <span className="na-provider-row-main">
        <span className="model-menu-name">{group.label}</span>
        {group.badge ? <span className="na-provider-badge" data-kind={group.kind}>{group.badge}</span> : null}
      </span>
      {group.id === activeGroup?.id ? <Check size={15} className="model-menu-check"/> : null}
    </button>
  );

  const title = choice.model ? label(choice.model) : fallback ? label(fallback) : "默认模型";
  return <div className="model-menu-root" ref={root}>
    {!anchorRef && <button ref={trigger} type="button" className={triggerClassName} aria-label="模型设置" aria-haspopup="dialog" aria-expanded={open} title={choice.model || fallback || undefined} onClick={() => setOpen(!open)}>
      <span>{title}</span>{selectedEffort && (!dynamicCatalog || levels.length > 0) && <span className="na-effort">{effortLabel(selectedEffort)}</span>}<ChevronDown size={13}/>
    </button>}
    {open && <div ref={panel} popover="manual" className="model-menu na-model-menu" role="dialog" aria-label="模型设置" tabIndex={-1} onKeyDown={(event) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (pickingAccount) {
          setPickingAccount(false);
          return;
        }
        if (pickingProvider) {
          setPickingProvider(false);
          return;
        }
        setOpen(false);
        anchor()?.focus();
      }
    }}>
      {showAccountRow ? (
        <button
          type="button"
          className="na-provider-trigger"
          aria-label="切换账号"
          aria-expanded={pickingAccount}
          onClick={() => {
            setPickingAccount((current) => !current);
            setPickingProvider(false);
          }}
        >
          <span className="na-provider-row-main">
            <span className="na-provider-name">{activeAcc?.name ?? "默认账号"}</span>
            <span className="na-provider-badge">账号</span>
          </span>
          <ChevronRight size={14} className="na-provider-arrow" data-open={pickingAccount || undefined}/>
        </button>
      ) : null}
      {pickingAccount && showAccountRow ? (
        <>
          <div className="model-menu-list na-provider-list" role="listbox" aria-label="选择账号">
            {list.map((acc) => {
              const selected = activeAcc?.id === acc.id;
              const defaultTag = accountDefaultLabel(acc);
              const st = accountStatusMeta(acc.status);
              return (
                <button
                  key={acc.id}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  className="model-menu-row na-model-row na-acc-row"
                  onClick={() => {
                    setPickingAccount(false);
                    setOpen(false);
                    onSwitchAccount?.(acc.id);
                  }}
                >
                  <span className="na-acc-row-main">
                    <span className="na-acc-row-head">
                      <span className="na-acc-row-name">{acc.name}</span>
                      {defaultTag ? <span className="na-acc-tag" data-tone="accent">{defaultTag}</span> : null}
                      {st ? <span className="na-acc-tag" data-tone={st.tone}>{st.label}</span> : null}
                    </span>
                    <AccountWeeklyQuota weekly={acc.weekly} compact/>
                  </span>
                  {selected ? <Check size={15} className="model-menu-check"/> : null}
                </button>
              );
            })}
          </div>
          {onManageAccounts ? (
            <button type="button" className="na-acc-manage-btn" onClick={() => { setOpen(false); onManageAccounts(); }}>
              <Settings2 size={13}/>
              <span>管理账号…</span>
            </button>
          ) : null}
        </>
      ) : <>
      {activeGroup ? (
        groups.length > 1 ? (
          <button
            type="button"
            className="na-provider-trigger"
            aria-label="套餐与供应商"
            aria-expanded={pickingProvider}
            onClick={() => { setPickingProvider((current) => !current); setPickingAccount(false); }}
          >
            <span className="na-provider-row-main">
              <span className="na-provider-name">{activeGroup.label}</span>
              {activeGroup.badge ? <span className="na-provider-badge" data-kind={activeGroup.kind}>{activeGroup.badge}</span> : null}
            </span>
            <ChevronRight size={14} className="na-provider-arrow" data-open={pickingProvider || undefined}/>
          </button>
        ) : (
          <div className="na-provider-static">
            <span className="na-provider-name">{activeGroup.label}</span>
            {activeGroup.badge ? <span className="na-provider-badge" data-kind={activeGroup.kind}>{activeGroup.badge}</span> : null}
          </div>
        )
      ) : (
        <div className="na-model-head"><span>模型</span></div>
      )}
      {pickingProvider && groups.length > 1 ? (
        <div className="model-menu-list na-provider-list" role="listbox" aria-label="套餐与供应商">
          {planGroups.map(renderProviderOption)}
          {planGroups.length > 0 && apiGroups.length > 0 ? <div className="na-model-divider" role="presentation"/> : null}
          {apiGroups.map(renderProviderOption)}
        </div>
      ) : <>
        {levels.length > 0 && <EffortChoices levels={levels} value={selectedEffort} label={effortLabel} onChange={commitLevel} disabled={disabled}/>}
        {models.length > 8 || query ? <label className="model-menu-search"><Search size={14}/><input aria-label="搜索模型" placeholder="搜索模型" value={query} onChange={(event) => setQuery(event.target.value)}/></label> : null}
        <div className="model-menu-list" role="listbox" aria-label="可用模型">
          {showDefaultRow ? <>
            <button type="button" role="option" aria-selected={!choice.model} className="model-menu-row na-model-row" disabled={disabled} onClick={() => pick("")} title={fallback || undefined}>
              <span className="na-model-text"><span className="model-menu-name">默认</span>{fallback ? <small>{label(fallback)}</small> : null}</span>
              {!choice.model ? <Check size={15} className="model-menu-check"/> : null}
            </button>
            {shown.length ? <div className="na-model-divider" role="presentation"/> : null}
          </> : null}
          {shown.map((row) => {
            const sub = rowMeta(row);
            return <button type="button" role="option" aria-selected={row.id === choice.model} key={row.id} className="model-menu-row na-model-row" disabled={disabled} onClick={() => pick(row.id)} title={row.id}>
              <span className="na-model-text"><span className="model-menu-name">{row.label}</span>{sub ? <small>{sub}</small> : null}</span>
              {row.id === choice.model ? <Check size={15} className="model-menu-check"/> : null}
            </button>;
          })}
          {loading ? <div className="model-menu-status" role="status">正在获取模型…</div> : null}
          {error ? <div className="model-menu-status" role="alert">{error}</div> : null}
          {!loading && !error && !shown.length && !query && dynamicCatalog ? <div className="model-menu-status">暂无可用模型</div> : null}
          {!shown.length && query ? <div className="model-menu-status">没有匹配的模型</div> : null}
        </div>
      </>}
      </>}
      {note ? <div className="na-model-note" role="status">{note}</div> : null}
    </div>}
  </div>;
}
