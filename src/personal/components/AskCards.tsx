import { useState, type CSSProperties } from "react";
import { Check, ChevronRight, Plug, Sparkles } from "lucide-react";
import { CARD_GUIDANCE, choiceAnswer, type CardAction, type TaskAsk } from "../../../shared/task-asks";

export interface AskActions { answer(text: string, card?: { askId: string; askAction: CardAction }): void; connect(tool: string): void }

/** Cards under a reply that ask the owner something (docs/plans/2026-12-16-tone-ui-redesign.md §11.11–11.12).
 * `answer` is the owner's next message after the reply (null while there is none): once it exists the cards
 * are settled, and a pick made on the card is shown as chosen. Several connection requests stack. */
export function AskCards({ asks, answer, actions, busy }: { asks: readonly TaskAsk[]; answer: string | null; actions: AskActions; busy: boolean }) {
  const choices = asks.filter((ask) => ask.kind === "choice"), connects = asks.filter((ask) => ask.kind === "connect");
  return <div className="ask-cards">
    {choices.map((ask) => <ChoiceCard key={ask.id} ask={ask} answer={answer} actions={actions} busy={busy}/>)}
    {connects.length ? <ConnectStack asks={connects} answer={answer} actions={actions} busy={busy}/> : null}
  </div>;
}

function ChoiceCard({ ask, answer, actions, busy }: { ask: Extract<TaskAsk, { kind: "choice" }>; answer: string | null; actions: AskActions; busy: boolean }) {
  const [picked, setPicked] = useState<string>();
  const chosen = picked ?? ask.options.find((option) => answer?.trim() === choiceAnswer(option.label))?.label;
  const settled = answer !== null || picked !== undefined;
  const [best, ...others] = ask.options;
  const pick = (label: string) => { if (settled || busy) return; setPicked(label); actions.answer(choiceAnswer(label)); };
  const exit = (askAction: CardAction) => {
    if (!settled && !busy) actions.answer(CARD_GUIDANCE[askAction], { askId: ask.id, askAction });
  };
  return <section className="ask-card ask-choice" data-settled={settled || undefined} aria-label={`推荐：${ask.title}`}>
    <header><Sparkles size={14} aria-hidden="true"/><strong>{ask.title}</strong></header>
    <button type="button" className="ask-option is-best" data-chosen={chosen === best!.label || undefined} disabled={settled || busy} onClick={() => pick(best!.label)}>
      <span className="ask-option-copy"><span className="ask-best-tag">推荐</span><strong>{best!.label}</strong>{best!.detail ? <small>{best!.detail}</small> : null}</span>
      {chosen === best!.label ? <Check size={16} aria-label="已选"/> : settled ? null : <span className="ask-option-go">选这个</span>}
    </button>
    {ask.note ? <p className="ask-note">{ask.note}</p> : null}
    {others.length ? <div className="ask-others" role="group" aria-label="其他方案">
      {others.map((option) => <button key={option.label} type="button" className="ask-option" data-chosen={chosen === option.label || undefined} disabled={settled || busy} onClick={() => pick(option.label)}>
        <span className="ask-option-copy"><strong>{option.label}</strong>{option.detail ? <small>{option.detail}</small> : null}</span>
        {chosen === option.label ? <Check size={15} aria-label="已选"/> : settled ? null : <ChevronRight size={15} aria-hidden="true"/>}
      </button>)}
    </div> : null}
    {!settled && <footer>
      <button type="button" className="ask-quiet" disabled={busy} onClick={() => exit("discuss")}>先聊两句</button>
      <button type="button" className="ask-quiet" title="跳过，按你的判断继续" disabled={busy} onClick={() => exit("skip")}>跳过</button>
    </footer>}
  </section>;
}

function ConnectStack({ asks, answer, actions, busy }: { asks: Extract<TaskAsk, { kind: "connect" }>[]; answer: string | null; actions: AskActions; busy: boolean }) {
  const [open, setOpen] = useState(false);
  const shown = open || asks.length === 1 ? asks : asks.slice(0, 1);
  return <div className="ask-stack">
    <div className="ask-stack-cards" data-stacked={!open && asks.length > 1 || undefined} style={{ "--ask-behind": Math.min(asks.length - 1, 2) } as CSSProperties}>
      {shown.map((ask) => <ConnectCard key={ask.id} ask={ask} answer={answer} actions={actions} busy={busy}/>)}
    </div>
    {!open && asks.length > 1 ? <button type="button" className="ask-stack-more" onClick={() => setOpen(true)}>还有 {asks.length - 1} 个连接请求</button> : null}
  </div>;
}

function ConnectCard({ ask, answer, actions, busy }: { ask: Extract<TaskAsk, { kind: "connect" }>; answer: string | null; actions: AskActions; busy: boolean }) {
  const [visited, setVisited] = useState(false), [replied, setReplied] = useState(false);
  const settled = answer !== null || replied;
  const reply = (text: string) => { if (settled || busy) return; setReplied(true); actions.answer(text); };
  return <section className="ask-card ask-connect" data-settled={settled || undefined} aria-label={`需要连接 ${ask.tool}`}>
    <header><span className="ask-connect-mark" aria-hidden="true"><Plug size={14}/></span><strong>需要连接 {ask.tool}</strong></header>
    <p className="ask-note">{ask.note}</p>
    {ask.sources.length ? <ul className="ask-sources" aria-label="依据">{ask.sources.map((source, index) => <li key={index}>{source}</li>)}</ul> : null}
    {settled ? null : <footer>
      <button type="button" className="ask-quiet" disabled={busy} onClick={() => reply(`先不连接${ask.tool}，换个办法。`)}>不用了</button>
      {visited
        ? <button type="button" className="primary" disabled={busy} onClick={() => reply(`${ask.tool}已经连好了，继续吧。`)}>连好了，继续</button>
        : <button type="button" className="primary" disabled={busy} onClick={() => { setVisited(true); actions.connect(ask.tool); }}>去连接</button>}
    </footer>}
  </section>;
}
