import { useEffect, useRef, useState } from "react";
import { BellOff, Check, ChevronDown, ChevronRight, CircleAlert, Clock, Ellipsis, Link2, RefreshCw, Settings, X } from "lucide-react";
import type { ReminderInsight, ReminderKind, ReminderOptions, ReminderUpdate, ReminderView } from "../../shared/knowledge-reminders";
import { userErrorText } from "../lib/http-errors";
import { useAnchoredPopover } from "./components/anchored-popover";
import { Fold } from "./ui/fold";
import { Select } from "./ui/Select";
import { Switch } from "./ui/Switch";
import { Dialog } from "./ui/Dialog";
import { api } from "./api";
import { statusOf } from "./library-ui";

const endpoint = "memory/library/reminders";
const localZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
const DEFAULT_VISIBLE_ITEMS = 3;
const labels: Record<ReminderKind, string> = {
  todo: "待办", review: "待验收结果", chapter: "收藏更新", connection: "相关资料", audit: "知识复核",
};

function formatHourStart(hour: number): string {
  return `${String(hour).padStart(2, "0")}:00`;
}

function formatHourWindow(hour: number): string {
  return `${formatHourStart(hour)}–${formatHourStart(hour + 1)}`;
}

function formatSourceDate(updatedAt: number, timeZone?: string): string {
  if (!Number.isFinite(updatedAt) || updatedAt <= 0) return "";
  const date = new Date(updatedAt);
  if (Number.isNaN(date.getTime())) return "";
  const formatWith = (tz?: string) => {
    const parts = new Intl.DateTimeFormat("en-CA", {
      ...(tz ? { timeZone: tz } : {}),
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
    }).formatToParts(date);
    const year = parts.find(p => p.type === "year")?.value;
    const month = parts.find(p => p.type === "month")?.value;
    const day = parts.find(p => p.type === "day")?.value;
    return year && month && day ? `${year}-${month}-${day}` : "";
  };
  try {
    return formatWith(timeZone);
  } catch {
    return formatWith();
  }
}

function isAuditInsight(insight?: ReminderInsight): boolean {
  return insight?.kind === "stale" || insight?.kind === "conflict";
}

function InsightKindBadge({ kind }: { kind: ReminderInsight["kind"] }) {
  if (kind === "connection") {
    return (
      <span className="kr-kind kr-kind-connection">
        <Link2 size={11} aria-hidden="true" />
        相关资料
      </span>
    );
  }
  if (kind === "stale") {
    return (
      <span className="kr-kind kr-kind-stale">
        <Clock size={11} aria-hidden="true" />
        长期未更新
      </span>
    );
  }
  if (kind === "conflict") {
    return (
      <span className="kr-kind kr-kind-conflict">
        <CircleAlert size={11} aria-hidden="true" />
        信息不一致
      </span>
    );
  }
  return null;
}

function useReminders(inDialog: boolean) {
  const [view, setView] = useState<ReminderView>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const request = useRef<AbortController | undefined>(undefined);

  async function refresh(body?: ReminderUpdate) {
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    setBusy(true);
    setError("");
    try {
      const next = await api<ReminderView>(endpoint, body, controller.signal);
      if (!controller.signal.aborted) setView(next);
    } catch (e) {
      if (controller.signal.aborted) return;
      if (statusOf(e) === 401 || statusOf(e) === 403 || statusOf(e) === 404 || statusOf(e) === 405 || statusOf(e) === 501) {
        setView(undefined);
        if (inDialog) setError("当前无法查看主动提醒。请检查权限或更新 Core。");
        return;
      }
      setError(statusOf(e) === 409 ? "提醒已变化，请刷新后重试" : userErrorText(e, "暂时无法更新主动提醒"));
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  useEffect(() => {
    void refresh();
    return () => request.current?.abort();
  }, []);

  return { view, busy, error, refresh };
}

function ReminderError({ error, busy, refresh }: ReturnType<typeof useReminders>) {
  if (!error) return null;
  return <div role="alert" className="kr-alert">
    <span>{error}</span>
    <button type="button" className="kr-btn kr-btn-link" disabled={busy} onClick={() => void refresh()}>重试</button>
  </div>;
}

export function KnowledgeReminders() {
  const request = useReminders(false);
  const { view, busy, refresh } = request;
  if (!view) return <ReminderError {...request}/>;
  const { enabled, botId, bots, hour, days, timeZone, version, mutedKinds = [] } = view;
  const valid = bots.some(bot => bot.id === botId);
  const change = (patch: Partial<ReminderOptions>) => void refresh({ enabled, botId, hour, days, timeZone, version, ...patch });
  const botRow = <div className="ms-row">
    <span className="ms-row-title">提醒助手</span>
    <Select aria-label="提醒助手" value={botId} disabled={busy} placeholder="请选择提醒助手"
      options={bots.map(bot => ({ value: bot.id, label: bot.name }))} onChange={value => change({ botId: value })}/>
  </div>;
  function keywords(field: "muted" | "focus") {
    const terms = view?.[field]?.split("，").filter(Boolean) ?? [];
    return terms.map(term => <button type="button" key={term} disabled={busy || !valid}
      onClick={() => change({ [field]: terms.filter(value => value !== term).join("，") })}>{term}<X size={12}/></button>);
  }
  const muted = keywords("muted"), focus = keywords("focus");
  return <div className="ms-group">
    <div className="ms-card">
      <div className="ms-row">
        <div className="ms-row-title-wrap">
          <span className="ms-row-title">主动提醒</span>
          <span className="ms-row-sub">重要待办、待验收结果和收藏更新</span>
          {!valid && <span className="ms-row-sub is-error">{!bots.length
            ? enabled ? "当前无可用助手，请先创建助手或关闭提醒。" : "当前无可用助手，创建助手后即可开启提醒。"
            : enabled ? "原助手不可用，请重新选择或关闭提醒" : "原助手不可用，重新选择后才可开启"}</span>}
        </div>
        <Switch aria-label="主动提醒" checked={enabled} disabled={busy || (!enabled && !valid)}
          onChange={event => change(event.target.checked
            ? { enabled: true, timeZone: timeZone.trim() || localZone || "Asia/Shanghai", discover: true, audit: true }
            : { enabled: false })}/>
      </div>
      {!valid && bots.length > 0 && botRow}
      <Fold open={enabled}>
        {valid && botRow}
        <div className="ms-row">
          <span className="ms-row-title">提醒时间</span>
          <Select aria-label="提醒时间" value={String(hour)} disabled={busy || !valid} onChange={value => change({ hour: Number(value) })}
            options={Array.from({ length: 13 }, (_, i) => ({ value: String(i + 8), label: formatHourWindow(i + 8) }))}/>
        </div>
        {(mutedKinds.length > 0 || muted.length > 0) && <div className="ms-row">
          <span className="ms-row-title">不提醒</span>
          <div className="library-tags">
            {mutedKinds.map(kind => <button key={kind} type="button" disabled={busy || !valid}
              onClick={() => change({ mutedKinds: mutedKinds.filter(value => value !== kind) })}>{labels[kind]}<X size={12}/></button>)}
            {muted}
          </div>
        </div>}
        {!!focus.length && <div className="ms-row">
          <span className="ms-row-title">重点</span>
          <div className="library-tags">{focus}</div>
        </div>}
      </Fold>
    </div>
    <ReminderError {...request}/>
  </div>;
}

function ReminderMenu({ busy, canMute, act }: {
  busy: boolean; canMute: boolean; act(action: "dismiss" | "mute-kind"): void;
}) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(open, panel, () => trigger.current, () => [trigger.current], () => setOpen(false), 148, "end", true);
  useEffect(() => {
    if (!open) return;
    const doc = panel.current?.ownerDocument ?? document;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
      trigger.current?.focus();
    };
    doc.addEventListener("keydown", onKeyDown, true);
    return () => doc.removeEventListener("keydown", onKeyDown, true);
  }, [open]);
  const choose = (action: "dismiss" | "mute-kind") => { setOpen(false); act(action); };
  return <>
    <button type="button" className="kr-btn kr-btn-ghost" aria-label="更多操作" aria-expanded={open}
      disabled={busy} ref={trigger} onClick={() => setOpen(!open)}><Ellipsis size={17}/></button>
    {open && <div className="kr-menu" tabIndex={-1} ref={panel} popover="manual">
      <button type="button" className="kr-btn kr-btn-ghost" disabled={busy} onClick={() => choose("dismiss")}>忽略</button>
      {canMute && <button type="button" className="kr-btn kr-btn-ghost" disabled={busy} onClick={() => choose("mute-kind")}>不再提醒这类</button>}
    </div>}
  </>;
}

function ReminderList({ view, busy, error, refresh }: ReturnType<typeof useReminders>) {
  const [showAllItems, setShowAllItems] = useState(false);
  if (!view) return busy ? <span role="status" className="kr-status">正在读取主动提醒…</span> : null;
  const { items, version, timeZone } = view;
  const interests = typeof view.focus === "string";
  const hasMoreItems = items.length > DEFAULT_VISIBLE_ITEMS;
  const visibleItems = showAllItems ? items : items.slice(0, DEFAULT_VISIBLE_ITEMS);
  return (
    <div className="kr-group">
      <div className="kr-group-head">
        <span className="kr-group-title">
          待回顾
          <span className="kr-group-count">{items.length}</span>
        </span>
        {!error && (
          <button
            type="button"
            className="kr-btn kr-btn-ghost kr-refresh"
            disabled={busy}
            onClick={() => void refresh()}
          >
            <RefreshCw size={12} aria-hidden="true" className={busy ? "kr-spin" : undefined} />
            刷新
          </button>
        )}
      </div>

      <div>
        {!items.length ? (
          <div className="kr-empty">暂无待回顾内容</div>
        ) : (
          <>
            {visibleItems.map(item => {
              const muted = Boolean(item.muted);
              const notified = Boolean(item.notified);
              const insight = item.insight;
              const auditItem = item.kind === "audit" || isAuditInsight(insight);
              const canPush = !auditItem && !muted && !notified && (!interests || Boolean(item.high));
              const reviewOnly = !muted && (auditItem || (Boolean(interests) && !item.high));
              const advice = insight?.advice.trim() ?? "";
              const sources = Array.isArray(insight?.sources) ? insight.sources : [];
              return (
                <div
                  className="kr-item"
                  key={item.key}
                  data-muted={muted || undefined}
                  data-has-insight={insight ? "true" : undefined}
                >
                  <div className="kr-item-main">
                    <div className="kr-item-head">
                      <strong className="kr-item-title">{item.title}</strong>
                      <span className="kr-badges">
                        {insight && <InsightKindBadge kind={insight.kind} />}
                        {muted && (
                          <span className="kr-badge kr-badge-muted">
                            <BellOff size={11} aria-hidden="true" />
                            已静音
                          </span>
                        )}
                        {canPush && <span className="kr-badge kr-badge-eligible">可提醒</span>}
                        {reviewOnly && <span className="kr-badge kr-badge-review">仅回顾</span>}
                        {notified && (
                          <span className="kr-badge kr-badge-notified">
                            <Check size={11} aria-hidden="true" />
                            已提醒
                          </span>
                        )}
                      </span>
                    </div>
                    <span className="kr-item-reason">{item.reason}</span>
                    {advice && <p className="kr-insight-advice">{advice}</p>}
                  </div>

                  {sources.length > 0 && (
                    <details className="kr-evidence">
                      <summary className="kr-evidence-toggle">
                        <ChevronRight size={13} aria-hidden="true" className="kr-evidence-chevron" />
                        <span>查看证据</span>
                        <span className="kr-evidence-count">{sources.length}</span>
                      </summary>
                      <div className="kr-evidence-list">
                        {sources.map((source, index) => {
                          const dateText = formatSourceDate(source.updatedAt, timeZone);
                          const label = source.label.trim();
                          const title = source.title.trim();
                          const excerpt = source.excerpt.trim();
                          return (
                            <div className="kr-source" key={`${index}-${source.updatedAt}-${label}-${title}`}>
                              {(label || title || dateText) && (
                                <div className="kr-source-head">
                                  {label && <span className="kr-source-label">{label}</span>}
                                  {title && <span className="kr-source-title">{title}</span>}
                                  {dateText && (
                                    <time className="kr-source-date" dateTime={dateText}>
                                      {dateText}
                                    </time>
                                  )}
                                </div>
                              )}
                              {excerpt && <p className="kr-source-excerpt">{excerpt}</p>}
                            </div>
                          );
                        })}
                      </div>
                    </details>
                  )}

                  <div className="kr-item-actions">
                    {(auditItem || !muted) && <button type="button" className="kr-btn kr-btn-secondary" disabled={busy}
                      onClick={() => void refresh({ version, key: item.key, action: auditItem ? "reviewed" : "later" })}>
                      {auditItem ? "已复核" : "3 天后提醒"}
                    </button>}
                    <ReminderMenu busy={busy} canMute={!!item.kind}
                      act={action => void refresh({ version, key: item.key, action })}/>
                  </div>
                </div>
              );
            })}

            {hasMoreItems && (
              <button
                type="button"
                className="kr-list-toggle"
                aria-expanded={showAllItems}
                onClick={() => setShowAllItems(v => !v)}
              >
                <span>{showAllItems ? "收起" : `查看全部（${items.length}）`}</span>
                <ChevronDown
                  size={14}
                  aria-hidden="true"
                  className={showAllItems ? "kr-list-toggle-icon is-open" : "kr-list-toggle-icon"}
                />
              </button>
            )}
          </>
        )}
      </div>
    </div>
  );
}

export function ReminderDialog({ onClose, onSettings }: { onClose(): void; onSettings(): void }) {
  const request = useReminders(true);
  const go = () => { onClose(); onSettings(); };
  return <Dialog open variant="sheet" onClose={onClose} title="回顾与提醒"
    headerStart={request.view?.enabled && <button type="button" className="icon-button" aria-label="知识库设置" onClick={go}><Settings size={17}/></button>}
    className="kr-sheet" bodyClassName="reminder-dialog">
    <div className="knowledge-reminders">
      <ReminderError {...request}/>
      {request.view?.enabled === false
        ? <div className="kr-empty">主动提醒已关闭 <button type="button" className="kr-btn kr-btn-link" onClick={go}>去开启</button></div>
        : <ReminderList {...request}/>}
    </div>
  </Dialog>;
}

/** Always re-read the current list when opening a reminder from a message. */
export function ReminderReview({ onSettings }: { onSettings(): void }) {
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" className="reminder-review" onClick={() => setOpen(true)}>查看当前提醒</button>
    {open && <ReminderDialog onSettings={onSettings} onClose={() => setOpen(false)}/>}
  </>;
}
