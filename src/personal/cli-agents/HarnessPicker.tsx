// Which CLI and account a new session runs. Tool selection and account selection are decoupled:
// picking a tool applies it immediately with its default/saved account, while the adjacent account
// trigger opens a single-purpose account switcher with aligned weekly quota bars.
import { useRef, useState, type RefObject } from "react";
import { Check, Settings2 } from "lucide-react";
import type { CliAccountView, CliEngine } from "../../../shared/cli-agents";
import { useAnchoredPopover } from "../components/anchored-popover";
import { HarnessMark } from "./tokendance/HarnessMark";
import { AGENT_LABEL } from "./session-model";
import { AccountWeeklyQuota, accountDefaultLabel, accountStatusMeta, engineAccounts, resolveAccount } from "./AccountWeeklyQuota";

/** The CLIs a new session can start in. */
export const STARTABLE: readonly CliEngine[] = ["claude", "codex", "zcode", "agy", "pi"];

export function HarnessPicker({
  engines,
  value,
  onChange,
  accounts,
  accountId,
  accountIdForEngine,
  onManageAccounts,
  disabled,
  agyNeedsUpdate,
  missingPickable,
  appearance = "cap",
  open: controlledOpen,
  onOpenChange,
  extraInsideRef,
}: {
  engines: readonly CliEngine[];
  value: CliEngine;
  onChange(next: CliEngine): void;
  accounts?: readonly CliAccountView[];
  accountId?: string;
  accountIdForEngine?(engine: CliEngine): string | undefined;
  onManageAccounts?(): void;
  disabled?: boolean;
  agyNeedsUpdate?: boolean;
  missingPickable?: boolean;
  appearance?: "cap" | "card";
  open?: boolean;
  onOpenChange?(next: boolean): void;
  extraInsideRef?: RefObject<HTMLElement | null>;
}) {
  const [internalOpen, setInternalOpen] = useState(false);
  const open = controlledOpen ?? internalOpen;
  const setOpen = (next: boolean) => {
    if (onOpenChange) onOpenChange(next);
    else setInternalOpen(next);
  };
  const root = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(open, panel, () => trigger.current, () => [root.current, extraInsideRef?.current], () => setOpen(false), 296, "start", false, "anchored");

  const preferredFor = (engine: CliEngine) => (engine === value ? accountId : accountIdForEngine?.(engine));

  return <div className="model-menu-root na-tool-slot" ref={root}>
    <button
      ref={trigger}
      type="button"
      className={appearance === "card" ? "na-ctx-hit na-ctx-tool-btn" : "na-ctx-hit na-cap-tool-btn"}
      aria-label="运行工具"
      aria-haspopup="dialog"
      aria-expanded={open}
      disabled={disabled}
      onClick={() => setOpen(!open)}
    >
      {appearance === "cap" ? <HarnessMark agentId={value} size="sm"/> : null}
      <span className="na-ctx-tool-name">{AGENT_LABEL[value]}</span>
    </button>
    {open && <div ref={panel} popover="manual" className="model-menu na-model-menu" role="dialog" aria-label="运行工具"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          setOpen(false);
          trigger.current?.focus();
        }
      }}>
      <div className="na-model-head"><span>运行工具</span></div>
      <div className="model-menu-list" role="listbox" aria-label="运行工具">
        {STARTABLE.map((engine) => {
          const installed = engines.includes(engine);
          const list = installed ? engineAccounts(accounts, engine) : [];
          const resolved = list.length ? resolveAccount(accounts, engine, preferredFor(engine)) : undefined;
          const st = resolved ? accountStatusMeta(resolved.status) : null;
          const unavailableReason = !installed
            ? (engine === "agy" && agyNeedsUpdate ? "需要更新" : missingPickable ? "未安装" : "不可用")
            : null;
          const subtitle = unavailableReason
            ? { text: unavailableReason, tone: undefined as "warn" | "danger" | undefined }
            : st
              ? { text: list.length > 1 && resolved ? `${resolved.name} · ${st.label}` : st.label, tone: st.tone === "danger" ? "danger" as const : "warn" as const }
              : list.length > 1 && resolved
                ? { text: `${resolved.isDefault ? "默认账号" : "当前账号"}：${resolved.name}`, tone: undefined as "warn" | "danger" | undefined }
                : null;
          return (
            <button
              key={engine}
              type="button"
              role="option"
              aria-selected={engine === value}
              className="model-menu-row na-model-row"
              disabled={!installed && !missingPickable}
              onClick={() => {
                onChange(engine);
                setOpen(false);
                trigger.current?.focus();
              }}
            >
              <HarnessMark agentId={engine} size="sm"/>
              <span className="na-model-text">
                <span className="model-menu-name">{AGENT_LABEL[engine]}</span>
                {subtitle ? <small className={subtitle.tone ? "na-acc-sub-status" : undefined} data-tone={subtitle.tone}>{subtitle.text}</small> : null}
              </span>
              {engine === value ? <Check size={15} className="model-menu-check"/> : null}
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
    </div>}
  </div>;
}

export function AccountPicker({
  engine,
  accounts,
  activeAccount,
  onSelect,
  onManageAccounts,
  disabled,
  appearance = "cap",
}: {
  engine: CliEngine;
  accounts: readonly CliAccountView[];
  activeAccount: CliAccountView;
  onSelect(accountId: string): void;
  onManageAccounts?(): void;
  disabled?: boolean;
  appearance?: "cap" | "card";
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(open, panel, () => trigger.current, () => [root.current], () => setOpen(false), 308, "start", false, "anchored");

  const st = accountStatusMeta(activeAccount.status);
  const tone = st ? (st.tone === "danger" ? "danger" : "warn") : undefined;

  return <div className="model-menu-root na-acc-slot" ref={root}>
    <button
      ref={trigger}
      type="button"
      className={appearance === "card" ? "na-ctx-hit na-ctx-acc-btn" : "na-ctx-hit na-cap-acc-btn"}
      data-tone={tone}
      aria-label="账号"
      aria-haspopup="dialog"
      aria-expanded={open}
      title={`账号 · ${activeAccount.name}`}
      disabled={disabled}
      onClick={() => setOpen(!open)}
    >
      <span className="na-ctx-acc-name">· {activeAccount.name}</span>
    </button>
    {open && <div ref={panel} popover="manual" className="model-menu na-model-menu" role="dialog" aria-label={`${AGENT_LABEL[engine]} 账号`}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          setOpen(false);
          trigger.current?.focus();
        }
      }}>
      <div className="na-acc-head">
        <span className="na-acc-head-title">
          <HarnessMark agentId={engine} size="sm"/>
          <span>{AGENT_LABEL[engine]} 账号</span>
        </span>
        <span className="na-acc-back-count">{accounts.length} 个账号</span>
      </div>
      <div className="model-menu-list" role="listbox" aria-label="选择账号">
        {accounts.map((acc) => {
          const selected = activeAccount.id === acc.id;
          const defaultTag = accountDefaultLabel(acc);
          const accSt = accountStatusMeta(acc.status);
          return (
            <button
              key={acc.id}
              type="button"
              role="option"
              aria-selected={selected}
              className="model-menu-row na-model-row na-acc-row"
              onClick={() => {
                onSelect(acc.id);
                setOpen(false);
                trigger.current?.focus();
              }}
            >
              <span className="na-acc-row-main">
                <span className="na-acc-row-head">
                  <span className="na-acc-row-name">{acc.name}</span>
                  {defaultTag ? <span className="na-acc-tag" data-tone="accent">{defaultTag}</span> : null}
                  {accSt ? <span className="na-acc-tag" data-tone={accSt.tone}>{accSt.label}</span> : null}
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
    </div>}
  </div>;
}
