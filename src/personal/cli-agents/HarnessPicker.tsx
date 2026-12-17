// Which CLI a new session runs. When an engine has multiple configured accounts,
// step 1 lists engines and step 2 lists that engine's accounts with weekly quota.
import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, ChevronLeft, ChevronRight, Settings2 } from "lucide-react";
import type { CliAccountView, CliEngine } from "../../../shared/cli-agents";
import { useAnchoredPopover } from "../components/anchored-popover";
import { HarnessMark } from "./tokendance/HarnessMark";
import { AGENT_LABEL } from "./session-model";
import { AccountWeeklyQuota, accountStatusMeta, engineAccounts, resolveAccount } from "./AccountWeeklyQuota";

/** The CLIs a new session can start in. */
export const STARTABLE: readonly CliEngine[] = ["claude", "codex", "zcode", "agy"];

export function HarnessPicker({
  engines,
  value,
  onChange,
  accounts,
  accountId,
  onAccountChange,
  onManageAccounts,
  disabled,
  agyNeedsUpdate,
  missingPickable,
}: {
  engines: readonly CliEngine[];
  value: CliEngine;
  onChange(next: CliEngine): void;
  accounts?: readonly CliAccountView[];
  accountId?: string;
  onAccountChange?(engine: CliEngine, nextAccountId: string): void;
  onManageAccounts?(): void;
  disabled?: boolean;
  agyNeedsUpdate?: boolean;
  missingPickable?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [stepEngine, setStepEngine] = useState<CliEngine | null>(null);
  const root = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(open, panel, () => trigger.current, () => [root.current], () => setOpen(false), 280);
  useEffect(() => {
    if (!open) setStepEngine(null);
  }, [open]);

  const currentList = engineAccounts(accounts, value);
  const activeAccount = currentList.length > 1 ? resolveAccount(accounts, value, accountId) : undefined;
  const stepList = stepEngine ? engineAccounts(accounts, stepEngine) : [];
  const stepActive = stepEngine ? resolveAccount(accounts, stepEngine, stepEngine === value ? accountId : undefined) : undefined;

  return <div className="model-menu-root" ref={root}>
    <button ref={trigger} type="button" className="na-pick-chip" aria-label="运行工具" aria-haspopup="dialog" aria-expanded={open} disabled={disabled}
      onClick={() => setOpen(!open)}>
      <HarnessMark agentId={value} size="sm"/>
      <span>{AGENT_LABEL[value]}</span>
      {activeAccount ? <em>{activeAccount.name}</em> : null}
      <ChevronDown size={13}/>
    </button>
    {open && <div ref={panel} popover="manual" className="model-menu na-model-menu" role="dialog" aria-label={stepEngine ? `${AGENT_LABEL[stepEngine]} 账号` : "运行工具"}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          if (stepEngine) { setStepEngine(null); return; }
          setOpen(false);
          trigger.current?.focus();
        }
      }}>
      {stepEngine ? (
        <>
          <div className="na-acc-back-head">
            <button type="button" className="na-acc-back-btn" onClick={() => setStepEngine(null)}>
              <ChevronLeft size={14}/>
              <HarnessMark agentId={stepEngine} size="sm"/>
              <span>{AGENT_LABEL[stepEngine]}</span>
            </button>
          </div>
          <div className="model-menu-list" role="listbox" aria-label="选择账号">
            {stepList.map((acc) => {
              const selected = stepEngine === value && stepActive?.id === acc.id;
              const st = accountStatusMeta(acc.status);
              return (
                <button
                  key={acc.id}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  className="model-menu-row na-model-row na-acc-row"
                  onClick={() => {
                    onChange(stepEngine);
                    onAccountChange?.(stepEngine, acc.id);
                    setOpen(false);
                    trigger.current?.focus();
                  }}
                >
                  <span className="na-acc-row-main">
                    <span className="na-acc-row-head">
                      <span className="na-acc-row-name">{acc.name}</span>
                      {acc.isDefault ? <span className="na-acc-tag">默认</span> : null}
                      {st ? <span className="na-acc-tag" data-tone={st.tone}>{st.label}</span> : null}
                    </span>
                    <AccountWeeklyQuota weekly={acc.weekly} compact/>
                  </span>
                  {selected ? <Check size={15} className="model-menu-check"/> : null}
                </button>
              );
            })}
          </div>
        </>
      ) : (
        <>
          <div className="na-model-head"><span>运行工具</span></div>
          <div className="model-menu-list" role="listbox" aria-label="运行工具">
            {STARTABLE.map((engine) => {
              const installed = engines.includes(engine);
              const list = engineAccounts(accounts, engine);
              const multi = list.length > 1;
              const resolved = multi ? resolveAccount(accounts, engine, engine === value ? accountId : undefined) : undefined;
              return <button key={engine} type="button" role="option" aria-selected={engine === value} className="model-menu-row na-model-row" disabled={!installed && !missingPickable}
                onClick={() => {
                  if (multi) {
                    setStepEngine(engine);
                    return;
                  }
                  onChange(engine);
                  setOpen(false);
                  trigger.current?.focus();
                }}>
                <HarnessMark agentId={engine} size="sm"/>
                <span className="na-model-text">
                  <span className="model-menu-name">{AGENT_LABEL[engine]}</span>
                  {!installed
                    ? <small>{engine === "agy" && agyNeedsUpdate ? "需要更新" : missingPickable ? "未安装" : "不可用"}</small>
                    : resolved
                      ? <small>{resolved.name}</small>
                      : null}
                </span>
                {multi ? <ChevronRight size={14} className="na-provider-arrow"/> : engine === value ? <Check size={15} className="model-menu-check"/> : null}
              </button>;
            })}
          </div>
        </>
      )}
      {onManageAccounts ? (
        <button type="button" className="na-acc-manage-btn" onClick={() => { setOpen(false); onManageAccounts(); }}>
          <Settings2 size={13}/>
          <span>管理账号…</span>
        </button>
      ) : null}
    </div>}
  </div>;
}
