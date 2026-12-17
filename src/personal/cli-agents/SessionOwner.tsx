import { useRef, useState, type KeyboardEvent } from "react";
import { Bot, Ellipsis, Unlink, X } from "lucide-react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { AgentAvatar } from "../components/AgentAvatar";
import { useAnchoredPopover } from "../components/anchored-popover";
import type { CliAttentionView } from "./attention";
import type { CliBotChoice } from "./ForkDialog";

export interface OwnerActions {
  bots?: readonly CliBotChoice[];
  onChangeOwner?(key: CliSessionKey, bot?: CliBotChoice): void;
  onCancelDispatch?(key: CliSessionKey, title: string): void;
}

export function OwnerAvatar({ owner, bots }: Pick<OwnerActions, "bots"> & { owner: { botId: string; name: string } }) {
  const choice = bots?.find(bot => bot.id === owner.botId);
  const label = `${owner.name} 负责`;
  return <span className="na-owner-avatar" role="img" title={label} aria-label={label}>
    {choice ? <AgentAvatar bot={choice.bot} allBots={choice.allBots} size={16}/> : Array.from(owner.name)[0]}
  </span>;
}

export function ResultDot() {
  return <i className="na-dot" data-tone="done" role="img" aria-label="有新结果"/>;
}

export function AttentionStatus({ view, asked }: { view: CliAttentionView; asked: number }) {
  const chip = (tone: string, label: string) => <span className="cli-chip cli-waiting-tag" data-tone={tone}>{label}</span>;
  switch (view.phase) {
    case "error": return chip("failed", "出错");
    case "needs_you": return chip("waiting", asked > 1 ? `等你处理 ${asked}` : "等你处理");
    case "decide": return chip("waiting", "待你决定");
    case "asked": return chip("done", "在问你");
    case "dispatched": {
      const count = view.dispatch?.reworkCount ?? 0;
      return chip("bot", count > 0 ? `返工 ${count}/2` : "派活中");
    }
    case "reviewing": return chip("muted", "待验收");
    case "done": return <ResultDot/>;
    default: return null;
  }
}

export function focusMenuItem(event: KeyboardEvent<HTMLDivElement>) {
  if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
  const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
  if (!buttons.length) return;
  event.preventDefault();
  const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
  const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1
    : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
  buttons[next].focus();
}

/** Both menus use the current snapshot, including when the owner changes while open. */
export function OwnerMenuItems({ bots, view, sessionKey, onChangeOwner, onCancelDispatch, close, allowUnlink }: OwnerActions & {
  view?: CliAttentionView;
  sessionKey: CliSessionKey;
  close(): void;
  allowUnlink?: boolean;
}) {
  const [expanded, setExpanded] = useState(false);
  const current = view?.owner?.botId ?? view?.dispatch?.botId;
  const mainFirst = (bot: CliBotChoice) => Number(bot.bot?.is_main) === 1 ? 0 : 1;
  const choices = bots?.filter(bot => bot.id !== current).sort((a, b) => mainFirst(a) - mainFirst(b)) ?? [];
  const choose = (bot?: CliBotChoice) => {
    close();
    onChangeOwner?.(sessionKey, bot);
  };
  return <>
    {onChangeOwner && <>
      <button type="button" role="menuitem" disabled={!choices.length} aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
        <Bot size={14}/>{view?.owner || allowUnlink ? "改由…负责" : "设置负责 Bot…"}
      </button>
      {expanded && choices.map(bot => <button type="button" role="menuitem" className="na-owner-choice" key={bot.id}
        onClick={() => choose(bot)}><AgentAvatar bot={bot.bot} allBots={bot.allBots} size={16}/><span title={bot.name}>{bot.name}</span></button>)}
    </>}
    {view?.dispatch && onCancelDispatch &&
      <button type="button" role="menuitem" className="na-danger" onClick={() => { close(); onCancelDispatch(sessionKey, view.dispatch!.title); }}><X size={14}/>取消派活</button>}
    {allowUnlink && onChangeOwner && view?.owner && view.owner.origin !== "project" &&
      <button type="button" role="menuitem" onClick={() => choose()}><Unlink size={14}/>取消关联</button>}
  </>;
}

export function SessionOwner({ view, asked, bots, onChangeOwner, onCancelDispatch, onOpenBot }: OwnerActions & {
  view: CliAttentionView;
  asked: number;
  onOpenBot?(botId: string): void;
}) {
  const [expanded, setExpanded] = useState(false);
  const [menu, setMenu] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(menu, panel, () => trigger.current, () => [trigger.current], () => setMenu(false), 185, "end", true);
  const { dispatch } = view;
  const owner = view.owner ?? (dispatch && {
    botId: dispatch.botId,
    name: bots?.find(bot => bot.id === dispatch.botId)?.name ?? dispatch.botId,
  });
  if (!owner) return null;
  const label = `${owner.name} 负责`;
  const open = () => onOpenBot?.(owner.botId);
  const close = () => { setMenu(false); trigger.current?.focus(); };
  return <div className="na-owner">
    <div className="na-owner-bar">
      <OwnerAvatar owner={owner} bots={bots}/>
      {onOpenBot ? <button type="button" className="na-owner-name" title={label} onClick={open}>{label}</button>
        : <span className="na-owner-name" title={label}>{label}</span>}
      {dispatch && <>
        <span className="na-owner-task" title={dispatch.title}>· {dispatch.title}</span>
        <AttentionStatus view={view} asked={asked}/>
        {dispatch.doneWhen.length > 0 && <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>完成标准</button>}
      </>}
      {(onChangeOwner || (dispatch && onCancelDispatch)) && <button type="button" ref={trigger} className="na-owner-more" aria-label="会话操作"
        aria-haspopup="menu" aria-expanded={menu} onClick={() => setMenu(!menu)}><Ellipsis size={16}/></button>}
      {menu && <div ref={panel} className="na-menu na-owner-menu" popover="manual" role="menu" tabIndex={-1}
        aria-label="会话操作" onKeyDown={event => {
          if (event.key === "Escape") close();
          else focusMenuItem(event);
        }} onBlur={event => {
          if (event.relatedTarget && event.relatedTarget !== trigger.current && !event.currentTarget.contains(event.relatedTarget)) setMenu(false);
        }}>
        <OwnerMenuItems view={view} sessionKey={view.key} bots={bots} onChangeOwner={onChangeOwner} onCancelDispatch={onCancelDispatch} close={close} allowUnlink/>
      </div>}
    </div>
    {expanded && dispatch && <ul>{dispatch.doneWhen.map((item, i) => <li key={i}>{item}</li>)}</ul>}
    {view.phase === "decide" && dispatch && <div className="na-owner-question">
      <span title={dispatch.question}>{dispatch.question}</span>
      {onOpenBot && <button type="button" onClick={open}>去回复</button>}
    </div>}
  </div>;
}
