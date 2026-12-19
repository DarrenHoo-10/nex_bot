import { useState, type KeyboardEvent } from "react";
import { X } from "lucide-react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { AgentAvatar } from "../components/AgentAvatar";
import type { CliAttentionView } from "./attention";
import type { CliBotChoice } from "./ForkDialog";

export interface DispatchActions {
  bots?: readonly CliBotChoice[];
  onCancelDispatch?(key: CliSessionKey, title: string): void;
}

/** The Bot that opened a dispatch, named from the user's assistants. */
export function dispatchBot(botId: string, bots?: readonly CliBotChoice[]): { botId: string; name: string } {
  return { botId, name: bots?.find(bot => bot.id === botId)?.name ?? botId };
}

export function BotAvatar({ bot, bots }: Pick<DispatchActions, "bots"> & { bot: { botId: string; name: string } }) {
  const choice = bots?.find(item => item.id === bot.botId);
  return <span className="na-owner-avatar" aria-hidden="true">
    {choice ? <AgentAvatar bot={choice.bot} allBots={choice.allBots} size={16}/> : Array.from(bot.name)[0]}
  </span>;
}

export function ResultDot() {
  return <i className="na-dot" data-tone="done" role="img" aria-label="有新结果"/>;
}

export function AttentionStatus({ view, asked }: { view: Pick<CliAttentionView, "phase"> & { dispatch?: { reworkCount?: number } }; asked: number }) {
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

/** The row menu's dispatch action, read from the current snapshot. */
export function DispatchMenuItems({ view, sessionKey, onCancelDispatch, close }: Pick<DispatchActions, "onCancelDispatch"> & {
  view?: CliAttentionView;
  sessionKey: CliSessionKey;
  close(): void;
}) {
  if (!view?.dispatch || !onCancelDispatch) return null;
  const { title } = view.dispatch;
  return <button type="button" role="menuitem" className="na-danger" onClick={() => { close(); onCancelDispatch(sessionKey, title); }}><X size={14}/>取消派活</button>;
}

/** The open dispatch on a session: who dispatched it, what, and when it is done. */
export function SessionDispatch({ view, asked, bots, onCancelDispatch, onOpenBot }: DispatchActions & {
  view: CliAttentionView;
  asked: number;
  onOpenBot?(botId: string): void;
}) {
  const [expanded, setExpanded] = useState(false);
  const { dispatch } = view;
  if (!dispatch) return null;
  const bot = dispatchBot(dispatch.botId, bots);
  const open = () => onOpenBot?.(bot.botId);
  return <div className="na-owner">
    <div className="na-owner-bar">
      <BotAvatar bot={bot} bots={bots}/>
      {onOpenBot ? <button type="button" className="na-owner-name" title={bot.name} onClick={open}>{bot.name}</button>
        : <span className="na-owner-name" title={bot.name}>{bot.name}</span>}
      <span className="na-owner-task" title={dispatch.title}>· {dispatch.title}</span>
      <AttentionStatus view={view} asked={asked}/>
      {dispatch.doneWhen.length > 0 && <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>完成标准</button>}
      {onCancelDispatch && <button type="button" className="na-owner-cancel" onClick={() => onCancelDispatch(view.key, dispatch.title)}>取消派活</button>}
    </div>
    {expanded && <ul>{dispatch.doneWhen.map((item, i) => <li key={i}>{item}</li>)}</ul>}
    {view.phase === "decide" && <div className="na-owner-question">
      <span title={dispatch.question}>{dispatch.question}</span>
      {onOpenBot && <button type="button" onClick={open}>去回复</button>}
    </div>}
  </div>;
}
