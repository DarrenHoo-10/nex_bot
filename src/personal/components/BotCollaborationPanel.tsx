// The live session of one member of a collaboration: right panel on desktop, bottom sheet on mobile.
// Writing here speaks to that session directly without closing the panel or losing other members' drafts.
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { createPortal } from "react-dom";
import { ArrowDown, ArrowUp, ArrowUpRight, ChevronDown, MoreHorizontal, X } from "lucide-react";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import type { CliErrorCode, CliItem, CliSessionKey } from "../../../shared/cli-agents";
import { formatTeamStopReason } from "../cli-agents/team";
import { userErrorText } from "../../lib/http-errors";
import { RichText } from "../AgentDesktop";
import { addBackStep } from "../android-back";
import { collaborationOpen, handoffStartingText, memberCanHandoff, memberLabel, memberState, panelEntries, useCollaborations, type PanelEntry } from "../bot-collaborations";
import { CliApiError, fetchItems, sendMessage } from "../cli-agents/api";
import { useSheetSwipeDown } from "../cli-agents/RequestCard";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import { usePhoneWidth } from "../cli-agents/use-phone-width";
import { useModalFocus } from "../ui/modal-layer";
import { approvalButton } from "../ui/overlay";
import { CollaborationRequest } from "./BotCollaborationCard";
import { ReviewIssues } from "./ReviewIssues";
import { WorkerHandoffDialog, type WorkerHandoffTarget } from "./WorkerHandoffDialog";

/** Refusals that only mean "not in the middle of this round". */
const QUEUE_INSTEAD: ReadonlySet<CliErrorCode> = new Set<CliErrorCode>(["busy", "turn_changed", "conflict"]);

function Steps({ entry }: { entry: Extract<PanelEntry, { kind: "steps" }> }) {
  const last = entry.steps.at(-1)!;
  const single = entry.steps.length === 1;
  const row = (step: typeof last) => (
    <span className="collab-step" key={step.id} data-failed={step.failed || undefined}>
      <strong>{step.name}</strong>
      <span title={step.input}>{step.input}</span>
    </span>
  );
  if (single) return <div className="collab-steps">{row(last)}</div>;
  return (
    <details className="collab-steps">
      <summary>
        {row(last)}
        <span>{entry.steps.length} 步</span>
        <ChevronDown size={13} aria-hidden="true" />
      </summary>
      {entry.steps.slice(0, -1).map(row)}
    </details>
  );
}

export function BotCollaborationPanel({
  item,
  member: selected,
  select,
  openSession,
  close,
  opener,
}: {
  item: BotCollaboration;
  member: string;
  select(name: string): void;
  openSession(key: CliSessionKey): void;
  close(): void;
  opener?: HTMLElement | null;
}) {
  const phone = usePhoneWidth();
  const store = useCollaborations();
  const member = item.members.find((entry) => entry.name === selected) ?? item.members[0];
  const key = member?.sessionKey ?? null;
  const live = collaborationOpen(item);
  const alone = item.members.length === 1;
  const draftSlot = member ? `${item.id}:${member.name}` : "";

  const [loaded, setLoaded] = useState<{ key: string; items: CliItem[] }>();
  const [error, setError] = useState("");
  const [nonce, setNonce] = useState(0);
  const [away, setAway] = useState(false);
  // One unsent draft per member: switching tabs must never lose typed words.
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [sent, setSent] = useState<Array<{ key: string; id: string; text: string; after: number; error?: string; queued?: boolean }>>([]);
  const [handoffTarget, setHandoffTarget] = useState<WorkerHandoffTarget | null>(null);
  const [pendingSelect, setPendingSelect] = useState<string | null>(null);
  const [moreOpen, setMoreOpen] = useState(false);
  const moreRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setMoreOpen(false);
  }, [member?.name, item.id]);

  useEffect(() => {
    if (!moreOpen) return;
    const onPointerDown = (event: MouseEvent) => {
      if (moreRef.current && !moreRef.current.contains(event.target as Node)) setMoreOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMoreOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [moreOpen]);

  useEffect(() => {
    if (!pendingSelect) return;
    if (item.members.some((entry) => entry.name === pendingSelect)) {
      select(pendingSelect);
      setPendingSelect(null);
    }
  }, [pendingSelect, item.members, select]);

  const body = useRef<HTMLDivElement>(null);
  const tabList = useRef<HTMLDivElement>(null);
  const selectedTab = useRef<HTMLButtonElement>(null);
  const sheetRef = useRef<HTMLElement>(null);
  const following = useRef(true);
  const imeEndedAt = useRef(0);
  const returnFocusRef = useRef<HTMLElement | null>(
    opener ?? (typeof document !== "undefined" && document.activeElement instanceof HTMLElement ? document.activeElement : null),
  );
  if (opener && opener !== returnFocusRef.current) {
    returnFocusRef.current = opener;
  }

  const swipe = useSheetSwipeDown(phone ? close : undefined);
  useModalFocus(phone, sheetRef);

  // Restore focus on close ONLY when focus is still inside this panel (or fell back to body).
  // Never steal focus if the user already clicked into the chat composer or switched Bots.
  useLayoutEffect(() => {
    return () => {
      const target = returnFocusRef.current;
      if (!target) return;
      const active = document.activeElement;
      const host = sheetRef.current ?? body.current?.closest(".collab-panel") ?? null;
      const stillInPanel = Boolean(host && active && host.contains(active));
      const fellToBody = !active || active === document.body || active === document.documentElement;
      if (!stillInPanel && !fellToBody) return;
      window.requestAnimationFrame(() => {
        const nowActive = document.activeElement;
        const canRestore = !nowActive || nowActive === document.body || nowActive === document.documentElement;
        if (canRestore && target.isConnected) target.focus({ preventScroll: true });
      });
    };
  }, []);

  // Android hardware back closes the mobile bottom sheet.
  useEffect(() => {
    if (!phone) return;
    return addBackStep(() => {
      close();
      return true;
    });
  }, [phone, close]);

  const draft = draftSlot ? drafts[draftSlot] ?? "" : "";
  const setDraft = (text: string) => {
    if (draftSlot) setDrafts((all) => ({ ...all, [draftSlot]: text }));
  };

  useEffect(() => {
    setError("");
    setAway(false);
    following.current = true;
  }, [key, draftSlot]);

  useEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing || event.defaultPrevented) return;
      const target = event.target as HTMLElement | null;
      // On desktop, Escape in the main chat composer belongs to it.
      if (!phone && target?.closest?.("input, textarea") && !target.closest(".collab-panel")) return;
      event.preventDefault();
      close();
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [close, phone]);

  useEffect(() => {
    if (!key) return;
    const controller = new AbortController();
    let timer: number | undefined;
    const load = async () => {
      try {
        const page = await fetchItems(key, undefined, controller.signal);
        if (controller.signal.aborted) return;
        setLoaded({ key, items: page.items });
        setError("");
      } catch (failure) {
        if (!controller.signal.aborted) setError(userErrorText(failure, "暂时读不到这个会话"));
      }
      if (!controller.signal.aborted && live) {
        timer = window.setTimeout(() => void load(), document.hidden ? 15_000 : 2000);
      }
    };
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [key, live, nonce]);

  useLayoutEffect(() => {
    if (alone) return;
    const list = tabList.current;
    const tab = selectedTab.current;
    if (!list || !tab) return;
    const visibleLeft = list.scrollLeft;
    const visibleRight = visibleLeft + list.clientWidth;
    const listRect = list.getBoundingClientRect();
    const tabRect = tab.getBoundingClientRect();
    const tabLeft = list.scrollLeft + tabRect.left - listRect.left;
    const tabRight = tabLeft + tabRect.width;
    const nextLeft = tabLeft < visibleLeft
      ? tabLeft
      : tabRight > visibleRight
        ? tabRight - list.clientWidth
        : visibleLeft;
    if (nextLeft === visibleLeft) return;
    const reducedMotion = typeof window.matchMedia === "function"
      && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (typeof list.scrollTo === "function") {
      list.scrollTo({ left: nextLeft, behavior: reducedMotion ? "auto" : "smooth" });
    } else {
      list.scrollLeft = nextLeft;
    }
  }, [alone, item.id, member?.name, phone]);

  const items = loaded?.key === key ? loaded?.items : undefined;
  const entries = useMemo(() => (items ? panelEntries(items) : undefined), [items]);
  const engineCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const entry of item.members) counts.set(entry.engine, (counts.get(entry.engine) ?? 0) + 1);
    return counts;
  }, [item.members]);
  // A message sent here shows at once and gives way to the session's own record of it.
  const echoes = sent.filter((entry) => entry.key === key && !items?.some((row) => row.kind === "user" && row.ts >= entry.after - 5000 && row.text.includes(entry.text)));
  const waiting = item.requests.filter((request) => request.key === key);
  const count = (entries?.length ?? 0) + echoes.length + waiting.length;

  useLayoutEffect(() => {
    if (!following.current || !body.current) return;
    body.current.scrollTop = body.current.scrollHeight;
    const frame = window.requestAnimationFrame(() => {
      if (following.current && body.current) body.current.scrollTop = body.current.scrollHeight;
    });
    return () => window.cancelAnimationFrame(frame);
  }, [key, count, items]);

  if (!member) return null;
  const state = memberState(member, waiting.length > 0, alone);

  const deliver = async (target: string, id: string, text: string) => {
    const status = item.members.find((entry) => entry.sessionKey === target)?.status;
    try {
      const attempt = async (delivery: "send" | "steer" | "queue") => {
        try {
          const outcome = await sendMessage(target as CliSessionKey, text, {
            delivery,
            clientMessageId: crypto.randomUUID(),
            requestId: crypto.randomUUID(),
          });
          return outcome.errorCode ?? (outcome.status === "failed" ? "unknown" : undefined);
        } catch (failure) {
          if (failure instanceof CliApiError && failure.code && QUEUE_INSTEAD.has(failure.code)) return failure.code;
          throw failure;
        }
      };
      let refused = await attempt(status === "running" || status === "waiting" ? "steer" : "send");
      let queued = false;
      if (refused && QUEUE_INSTEAD.has(refused)) {
        refused = await attempt("queue");
        queued = !refused;
      }
      if (refused) throw new Error("没有发出去");
      if (queued) setSent((all) => all.map((entry) => (entry.id === id ? { ...entry, queued } : entry)));
      setNonce((n) => n + 1);
    } catch (failure) {
      const problem = userErrorText(failure, "没有发出去");
      setSent((all) => all.map((entry) => (entry.id === id ? { ...entry, error: problem } : entry)));
    }
  };

  const send = (event?: FormEvent) => {
    event?.preventDefault();
    const text = draft.trim();
    if (!text || !key) return;
    const id = crypto.randomUUID();
    setSent((all) => [...all, { key, id, text, after: Date.now() }]);
    setDraft("");
    following.current = true;
    void deliver(key, id, text);
  };

  const again = (id: string) => {
    const entry = sent.find((row) => row.id === id);
    if (!entry) return;
    setSent((all) => all.map((row) => (row.id === id ? { ...row, error: undefined } : row)));
    void deliver(entry.key, id, entry.text);
  };

  const latest = () => {
    following.current = true;
    body.current?.scrollTo({ top: body.current.scrollHeight, behavior: "smooth" });
  };

  const name = memberLabel(member.engine);
  const stopText = formatTeamStopReason(member.stop);
  const canHandOffNow = live && memberCanHandoff(member);
  const showPrimaryHandoff = canHandOffNow && Boolean(stopText || member.status === "failed" || member.status === "stopped");
  const showMoreHandoff = canHandOffNow && !showPrimaryHandoff;
  const openHandoff = () => {
    if (!member.runId) return;
    setMoreOpen(false);
    setHandoffTarget({
      runId: member.runId,
      workerName: member.name,
      engine: member.engine,
      title: member.role || member.name,
      stop: member.stop,
    });
  };
  const handedTargetExists = Boolean(member.handedTo && item.members.some((entry) => entry.name === member.handedTo));

  const tabsNode = (
    <div className="collab-panel-tabs">
      {alone ? (
        <span className="collab-panel-solo">
          <HarnessMark agentId={member.engine} size="sm" />
          <strong>{name}</strong>
        </span>
      ) : (
        <div
          role="tablist"
          aria-label="协作成员"
          ref={tabList}
          onKeyDown={(event) => {
            if (event.key !== "ArrowRight" && event.key !== "ArrowLeft") return;
            const at = item.members.indexOf(member);
            const next = item.members[(at + (event.key === "ArrowRight" ? 1 : item.members.length - 1)) % item.members.length];
            select(next.name);
            (event.currentTarget.querySelector(`[data-member="${CSS.escape(next.name)}"]`) as HTMLElement | null)?.focus();
          }}
        >
          {item.members.map((entry) => {
            const duplicate = (engineCounts.get(entry.engine) ?? 0) > 1;
            return (
              <button
                type="button"
                role="tab"
                key={entry.name}
                ref={entry === member ? selectedTab : undefined}
                data-member={entry.name}
                data-wait={item.requests.some((request) => request.key === entry.sessionKey) || undefined}
                data-stop={entry.stop && !entry.handedTo ? "1" : undefined}
                data-handed={entry.handedTo ? "1" : undefined}
                tabIndex={entry === member ? 0 : -1}
                aria-selected={entry === member}
                onClick={() => select(entry.name)}
              >
                <HarnessMark agentId={entry.engine} size="sm" />
                <span>{memberLabel(entry.engine)}</span>
                {duplicate ? <small className="collab-tab-id">{entry.name}</small> : null}
              </button>
            );
          })}
        </div>
      )}
      {showMoreHandoff ? (
        <div className="collab-more-wrap" ref={moreRef}>
          <button
            type="button"
            className="icon-button"
            aria-label="更多操作"
            title="更多操作"
            aria-haspopup="menu"
            aria-expanded={moreOpen}
            onClick={() => setMoreOpen((open) => !open)}
          >
            <MoreHorizontal size={16} />
          </button>
          {moreOpen ? (
            <div className="collab-row-menu" role="menu">
              <button type="button" role="menuitem" onClick={openHandoff}>
                换人接手
              </button>
            </div>
          ) : null}
        </div>
      ) : null}
      {key ? (
        <button type="button" className="icon-button" aria-label="在 Agent 区打开" title="在 Agent 区打开" onClick={() => openSession(key)}>
          <ArrowUpRight size={16} />
        </button>
      ) : null}
      <button type="button" className="icon-button" aria-label="关闭" title="关闭（Esc）" onClick={close}>
        <X size={17} />
      </button>
    </div>
  );

  const memberStatusStrip = stopText ? (
    <div className="collab-panel-notice" data-tone="fail" role="alert">
      <span className="collab-panel-notice-text">{stopText}</span>
      {showPrimaryHandoff ? (
        <button type="button" className="collab-handoff-btn" onClick={openHandoff}>
          换人接手
        </button>
      ) : null}
    </div>
  ) : member.handedTo ? (
    <div className="collab-panel-notice" data-tone="handed" role="status">
      <span className="collab-panel-notice-text">已交给 {member.handedTo}</span>
      {handedTargetExists ? (
        <button type="button" className="collab-panel-jump" onClick={() => select(member.handedTo!)}>
          查看 {member.handedTo}
        </button>
      ) : null}
    </div>
  ) : member.takenFrom ? (
    <div className="collab-panel-notice" data-tone="taken" role="status">
      <span className="collab-panel-notice-text">
        {member.status === "starting"
          ? handoffStartingText(member, item.members, item.title)
          : member.status === "running"
            ? `接手中 · 接手自 ${member.takenFrom}`
            : `接手自 ${member.takenFrom}`}
      </span>
    </div>
  ) : showPrimaryHandoff ? (
    <div className="collab-panel-notice" data-tone="fail" role="status">
      <span className="collab-panel-notice-text">{state.label}</span>
      <button type="button" className="collab-handoff-btn" onClick={openHandoff}>
        换人接手
      </button>
    </div>
  ) : null;

  const showStatusLine =
    (state.tone === "run" && (Boolean(entries) || Boolean(error)))
    || (state.tone === "wait" && waiting.length === 0)
    || state.tone === "fail"
    || member.status === "stopped";

  const liveStatusText = stopText
    ?? (member.handedTo ? `已交给 ${member.handedTo}` : null)
    ?? (state.tone === "run"
      ? (member.activity || state.label)
      : member.activity && member.activity !== state.label
        ? `${state.label} · ${member.activity}`
        : state.label);

  const panelBody = (
    <>
      {memberStatusStrip}
      <div className="collab-panel-stage">
        <div
          className="collab-panel-body"
          ref={body}
          tabIndex={0}
          aria-label={`${name} 的会话`}
          onScroll={(event) => {
            const el = event.currentTarget;
            const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
            following.current = distance < 40;
            setAway(distance > 160);
          }}
        >
          {!key ? (
            <p className="collab-quiet">还没开始</p>
          ) : !entries ? (
            error ? null : <p className="collab-quiet">正在载入…</p>
          ) : !entries.length && !echoes.length ? (
            <p className="collab-quiet">还没有内容</p>
          ) : (
            entries.map((entry) =>
              entry.kind === "steps" ? (
                <Steps key={entry.id} entry={entry} />
              ) : entry.kind === "said" ? (
                <div className="collab-said" key={entry.id}>
                  {entry.text.length > 800 ? `${entry.text.slice(0, 800)}…` : entry.text}
                </div>
              ) : entry.kind === "event" ? (
                <div className="collab-event" key={entry.id}>
                  <strong>{entry.title}</strong>
                  {entry.text ? <span>{entry.text}</span> : null}
                </div>
              ) : (
                <div className="collab-prose" key={entry.id}>
                  <RichText value={entry.text} />
                </div>
              ),
            )
          )}
          {echoes.map((entry) => (
            <div className="collab-said" key={entry.id} data-pending={!entry.error || undefined}>
              {entry.text}
              {entry.error ? (
                <small role="alert">
                  {entry.error}
                  <button type="button" onClick={() => again(entry.id)}>重试</button>
                </small>
              ) : entry.queued ? (
                <small className="is-queued">这一轮结束后送达</small>
              ) : null}
            </div>
          ))}
          <ReviewIssues member={member} />
          {waiting.map((request) => <CollaborationRequest key={request.id} request={request} />)}
          {showStatusLine ? (
            <div className="collab-live" data-tone={state.tone} role={state.tone === "fail" ? "alert" : "status"}>
              {state.tone === "run" ? <span className="processing-dots" aria-hidden="true"><span /><span /><span /></span> : null}
              <span>{liveStatusText}</span>
            </div>
          ) : null}
        </div>
        {away ? (
          <button type="button" className="collab-latest" aria-label="回到最新" onClick={latest}>
            <ArrowDown size={15} />
          </button>
        ) : null}
      </div>
      {error ? <p className="collab-panel-error" role="alert">{error}</p> : null}
      {key ? (
        <form className="collab-takeover" onSubmit={send}>
          <textarea
            rows={1}
            value={draft}
            aria-label={`直接跟 ${name} 说`}
            placeholder={`直接跟 ${name} 说…`}
            onChange={(event) => setDraft(event.target.value)}
            onCompositionEnd={() => { imeEndedAt.current = Date.now(); }}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150) {
                return;
              }
              event.preventDefault();
              send();
            }}
          />
          <button type="submit" className="send" aria-label="发送" {...approvalButton(!draft.trim())}>
            <ArrowUp size={17} />
          </button>
        </form>
      ) : null}
      {handoffTarget ? (
        <WorkerHandoffDialog
          target={handoffTarget}
          onClose={() => setHandoffTarget(null)}
          onSuccess={(result) => {
            store?.reload?.();
            setPendingSelect(result.worker);
          }}
        />
      ) : null}
    </>
  );

  if (phone && typeof document !== "undefined") {
    return createPortal(
      <div
        className="collab-sheet-overlay"
        onClick={(event) => {
          if (event.target === event.currentTarget) close();
        }}
      >
        <section
          ref={sheetRef}
          tabIndex={-1}
          role="dialog"
          aria-modal="true"
          aria-label={`协作：${item.title}`}
          className="collab-sheet"
          style={swipe.sheetStyle}
        >
          <div className="collab-sheet-drag" {...swipe.dragHandlers}>
            <span className="collab-sheet-grabber" aria-hidden="true" />
            {tabsNode}
          </div>
          {panelBody}
        </section>
      </div>,
      document.body,
    );
  }

  return (
    <>
      {tabsNode}
      {panelBody}
    </>
  );
}
