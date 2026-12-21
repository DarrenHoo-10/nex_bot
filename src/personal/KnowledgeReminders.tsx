import { useEffect, useRef, useState } from "react";
import { BellOff, Check, ChevronDown, ChevronRight, CircleAlert, Clock, Link2, RefreshCw } from "lucide-react";
import type { ReminderInsight, ReminderInterests, ReminderOptions, ReminderUpdate, ReminderView } from "../../shared/knowledge-reminders";
import { userErrorText } from "../lib/http-errors";
import { AgentAvatar } from "./components/AgentAvatar";
import { Dialog } from "./ui/Dialog";
import { api } from "./api";
import { statusOf } from "./library-ui";

const endpoint = "memory/library/reminders";
const localZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
const DAY_OPTIONS = [3, 7, 14] as const;
const HOUR_OPTIONS = Array.from({ length: 13 }, (_, i) => i + 8);
const MAX_KEYWORDS = 12;
const DEFAULT_VISIBLE_ITEMS = 3;

function countKeywords(value: string): number {
  const unique = new Set<string>();
  for (const part of value.normalize("NFKC").split(/[,，、;；\r\n]+/)) {
    const normalized = part.trim().toLowerCase().replace(/\s+/g, " ");
    if (normalized) unique.add(normalized);
  }
  return unique.size;
}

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

function InterestEditor({ saved, disabled, onSave }: {
  saved: ReminderInterests;
  disabled: boolean;
  onSave: (draft: Partial<ReminderInterests>) => void;
}) {
  const [draft, setDraft] = useState(saved);
  const dirty = draft.focus !== saved.focus || draft.muted !== saved.muted;
  const focusCount = countKeywords(draft.focus);
  const mutedCount = countKeywords(draft.muted);

  return (
    <div className="kr-interests">
      <label className="kr-row kr-row-toggle">
        <span className="kr-copy">
          <strong>参考知识库常驻主题</strong>
          <small>仅参考当前助手可读的非敏感主题，按标题匹配。</small>
        </span>
        <input
          className="kr-switch"
          type="checkbox"
          role="switch"
          disabled={disabled}
          checked={saved.useTopics}
          onChange={e => onSave({ useTopics: e.target.checked })}
        />
      </label>

      <div className="kr-kw-section">
        <div className="kr-kw-grid">
          <label className="kr-field">
            <span className="kr-field-head">
              <span className="kr-field-label">重点关键词</span>
              <span className="kr-count" data-over={focusCount > MAX_KEYWORDS || undefined}>
                {focusCount}/{MAX_KEYWORDS}
              </span>
            </span>
            <textarea
              className="kr-textarea"
              rows={2}
              disabled={disabled}
              value={draft.focus}
              placeholder="例如：发版、合同"
              onChange={e => setDraft({ ...draft, focus: e.target.value })}
            />
          </label>

          <label className="kr-field">
            <span className="kr-field-head">
              <span className="kr-field-label">
                静音关键词
                <span className="kr-pill">优先</span>
              </span>
              <span className="kr-count" data-over={mutedCount > MAX_KEYWORDS || undefined}>
                {mutedCount}/{MAX_KEYWORDS}
              </span>
            </span>
            <textarea
              className="kr-textarea"
              rows={2}
              disabled={disabled}
              value={draft.muted}
              placeholder="命中即静音，高优先级也不推送"
              onChange={e => setDraft({ ...draft, muted: e.target.value })}
            />
          </label>
        </div>

        <div className="kr-kw-footer">
          <span className="kr-hint">逗号或换行分隔，每组 ≤12 词（2–40 字）</span>
          <div className="kr-kw-actions">
            {dirty && (
              <button
                type="button"
                className="kr-btn kr-btn-ghost"
                disabled={disabled}
                onClick={() => setDraft(saved)}
              >
                取消
              </button>
            )}
            <button
              type="button"
              className="kr-btn kr-btn-primary"
              disabled={disabled || !dirty}
              onClick={() => onSave({ focus: draft.focus, muted: draft.muted })}
            >
              保存关键词
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

export interface ReminderPanelProps {
  view?: ReminderView;
  busy?: boolean;
  error?: string;
  refresh: (body?: ReminderUpdate) => void | Promise<void>;
  localTimeZone?: string;
}

export function ReminderPanel({
  view,
  busy = false,
  error = "",
  refresh,
  localTimeZone = localZone,
}: ReminderPanelProps) {
  const [showAllItems, setShowAllItems] = useState(false);
  const itemCount = view?.items.length ?? 0;
  const viewEnabled = Boolean(view?.enabled);

  useEffect(() => {
    if (!viewEnabled || itemCount <= DEFAULT_VISIBLE_ITEMS) setShowAllItems(false);
  }, [viewEnabled, itemCount]);

  const triggerRefresh = (body?: ReminderUpdate) => {
    void refresh(body);
  };

  const alertBanner = error && (
    <div role="alert" className="kr-alert">
      <span>{error}</span>
      <button type="button" className="kr-btn kr-btn-link" disabled={busy} onClick={() => triggerRefresh()}>
        重试
      </button>
    </div>
  );

  if (!view) {
    if (alertBanner) return <div className="knowledge-reminders">{alertBanner}</div>;
    return busy ? <div className="knowledge-reminders"><span role="status" className="kr-status">正在读取主动提醒…</span></div> : null;
  }

  const { enabled, botId, bots, hour, days, timeZone, version, items } = view;
  const discover = typeof view.discover === "boolean" ? view.discover : undefined;
  const audit = typeof view.audit === "boolean" ? view.audit : undefined;
  const interests = typeof view.focus === "string" && typeof view.muted === "string" && typeof view.useTopics === "boolean"
    ? { focus: view.focus, muted: view.muted, useTopics: view.useTopics }
    : undefined;
  const activeBot = bots.find(b => b.id === botId);
  const valid = Boolean(activeBot);
  const showBotOutside = bots.length > 0 && (!valid || (!enabled && bots.length > 1));
  const showBotInside = bots.length > 0 && !showBotOutside;
  const change = (patch: Partial<ReminderOptions>) => triggerRefresh({ enabled, botId, hour, days, timeZone, version, ...patch });

  const mainSummary = enabled
    ? [
      activeBot ? activeBot.name : bots.length ? "需重选助手" : "无可用助手",
      `每天 ${formatHourStart(hour)} 检查`,
      interests ? "只提醒重点" : "每天最多 1 条",
    ].join(" · ")
    : interests
      ? "只提醒重要待办、待验收结果和收藏更新。"
      : "汇总待办、待验收与收藏更新，每天最多 1 条";

  const rulesSummary = interests
    ? "仅推送高优先级或匹配偏好的重点，每次最多 2 项。至少间隔 72 小时，上次未读间隔 7 天。手机推送需开启该助手通知。"
    : "每天最多 1 条，汇总待办、待验收与收藏更新。手机推送需开启该助手通知。";

  const renderBotRow = (outside: boolean) => (
    <label className={outside && !valid ? "kr-row kr-row-warn" : "kr-row"}>
      <span className="kr-copy">
        <strong className={outside && !valid ? "kr-title-warn" : undefined}>
          {outside && !valid && <CircleAlert size={14} aria-hidden="true" />}
          提醒助手
        </strong>
        <small className={!valid ? "kr-text-warn" : undefined}>
          {!valid
            ? (enabled ? "原助手不可用，请重新选择或关闭提醒" : "原助手不可用，重新选择后才可开启")
            : outside
              ? "开启后将发到此助手"
              : "手机推送需开启该助手通知"}
        </small>
      </span>
      <select
        className="kr-select"
        aria-label="提醒助手"
        value={botId}
        disabled={busy}
        onChange={e => change({ botId: e.target.value })}
      >
        {!valid && <option value={botId} disabled>请选择提醒助手</option>}
        {bots.map(b => <option key={b.id} value={b.id}>{b.name}</option>)}
      </select>
    </label>
  );

  const effectiveZone = timeZone || "Asia/Shanghai";
  const canUseLocalZone = Boolean(localTimeZone) && timeZone !== localTimeZone;
  const hasMoreItems = items.length > DEFAULT_VISIBLE_ITEMS;
  const visibleItems = showAllItems ? items : items.slice(0, DEFAULT_VISIBLE_ITEMS);
  const hasAuditItems = visibleItems.some(item => isAuditInsight(item.insight));
  const hasLaterItems = Boolean(interests) && visibleItems.some(item => !isAuditInsight(item.insight) && !item.muted);
  const listFootnote = hasLaterItems && hasAuditItems
    ? "点「3 天后提醒」可单独预约该条，静音规则始终生效。「已复核」仅标记本版已查看，不认定内容正确。"
    : hasAuditItems
      ? "「已复核」仅标记本版已查看，不认定内容正确。"
      : hasLaterItems
        ? "点「3 天后提醒」可单独预约该条，静音规则始终生效。"
        : "";

  return (
    <div className="knowledge-reminders" aria-busy={busy}>
      <div className="kr-card">
        <label className="kr-row kr-row-toggle kr-row-main">
          <span className="kr-copy">
            <strong>主动提醒</strong>
            <small>{mainSummary}</small>
          </span>
          <input
            className="kr-switch"
            type="checkbox"
            role="switch"
            checked={enabled}
            disabled={busy || (!enabled && !valid)}
            onChange={e => change({ enabled: e.target.checked })}
          />
        </label>

        {!bots.length && (
          <div role="status" className="kr-row kr-row-warn kr-row-note">
            <CircleAlert size={15} aria-hidden="true" className="kr-warn-icon" />
            <span className="kr-warn-note">
              {enabled ? "当前无可用助手，请先创建助手或关闭提醒。" : "当前无可用助手，创建助手后即可开启提醒。"}
            </span>
          </div>
        )}

        {showBotOutside && renderBotRow(true)}

        <details className="kr-more">
          <summary className="kr-more-toggle">
            <span>更多设置</span>
            <ChevronRight size={15} aria-hidden="true" className="kr-more-chevron" />
          </summary>

          <div className="kr-more-body">
            <div className="kr-rules">{rulesSummary}</div>

            {showBotInside && renderBotRow(false)}

            <div className="kr-row">
              <span className="kr-copy">
                <strong>待办未更新</strong>
                <small>未到期暂不提醒</small>
              </span>
              <div className="kr-seg" role="group" aria-label="待办未更新">
                {DAY_OPTIONS.map(n => (
                  <button
                    key={n}
                    type="button"
                    aria-pressed={days === n}
                    disabled={busy || !valid}
                    onClick={() => { if (days !== n) change({ days: n }); }}
                  >
                    {n} 天
                  </button>
                ))}
              </div>
            </div>

            <div className="kr-row">
              <span className="kr-copy">
                <strong>每日检查时段</strong>
                <small className="kr-tz-line">
                  <span>{effectiveZone}</span>
                  {canUseLocalZone && (
                    <button
                      type="button"
                      className="kr-btn kr-btn-link"
                      disabled={busy || !valid}
                      onClick={() => change({ timeZone: localTimeZone })}
                    >
                      改用本机时区
                    </button>
                  )}
                </small>
              </span>
              <select
                className="kr-select"
                aria-label="每日检查时段"
                value={hour}
                disabled={busy || !valid}
                onChange={e => change({ hour: Number(e.target.value) })}
              >
                {HOUR_OPTIONS.map(h => (
                  <option key={h} value={h}>{formatHourWindow(h)}</option>
                ))}
              </select>
            </div>

            {discover !== undefined && (
              <label className="kr-row kr-row-toggle">
                <span className="kr-copy">
                  <strong>发现相关资料</strong>
                  <small>从近期未读资料中发现和常驻主题或收藏相关的内容。只推送强关联。</small>
                </span>
                <input
                  className="kr-switch"
                  type="checkbox"
                  role="switch"
                  checked={discover}
                  disabled={busy || !valid}
                  onChange={e => change({ discover: e.target.checked })}
                />
              </label>
            )}

            {audit !== undefined && (
              <label className="kr-row kr-row-toggle">
                <span className="kr-copy">
                  <strong>知识复核</strong>
                  <small>检查 90 天未更新的收藏和同一本书中的信息差异。仅供回顾。</small>
                </span>
                <input
                  className="kr-switch"
                  type="checkbox"
                  role="switch"
                  checked={audit}
                  disabled={busy || !valid}
                  onChange={e => change({ audit: e.target.checked })}
                />
              </label>
            )}

            {interests && (
              <InterestEditor
                key={JSON.stringify([interests.focus, interests.muted])}
                saved={interests}
                disabled={busy || !valid}
                onSave={change}
              />
            )}
          </div>
        </details>
      </div>

      {alertBanner}

      {enabled && (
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
                onClick={() => triggerRefresh()}
              >
                <RefreshCw size={12} aria-hidden="true" className={busy ? "kr-spin" : undefined} />
                刷新
              </button>
            )}
          </div>

          <div className="kr-card kr-list">
            {!items.length ? (
              <div className="kr-empty">暂无待回顾内容</div>
            ) : (
              <>
                {visibleItems.map(item => {
                  const muted = Boolean(item.muted);
                  const notified = Boolean(item.notified);
                  const insight = item.insight;
                  const auditItem = isAuditInsight(insight);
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
                              const dateText = formatSourceDate(source.updatedAt, effectiveZone);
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
                        {auditItem ? (
                          <button
                            type="button"
                            className="kr-btn kr-btn-secondary"
                            title="仅标记本版已查看，不认定内容正确"
                            disabled={busy}
                            onClick={() => triggerRefresh({ version, key: item.key, action: "reviewed" })}
                          >
                            已复核
                          </button>
                        ) : (
                          !muted && (
                            <button
                              type="button"
                              className="kr-btn kr-btn-secondary"
                              disabled={busy}
                              onClick={() => triggerRefresh({ version, key: item.key, action: "later" })}
                            >
                              3 天后提醒
                            </button>
                          )
                        )}
                        <button
                          type="button"
                          className="kr-btn kr-btn-ghost"
                          disabled={busy}
                          onClick={() => triggerRefresh({ version, key: item.key, action: "dismiss" })}
                        >
                          忽略此版本
                        </button>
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

          {listFootnote && <p className="kr-footnote">{listFootnote}</p>}
        </div>
      )}
    </div>
  );
}

export function KnowledgeReminders({ inDialog = false }: { inDialog?: boolean } = {}) {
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

  return <ReminderPanel view={view} busy={busy} error={error} refresh={refresh} />;
}

export function ReminderDialog({ onClose }: { onClose: () => void }) {
  return <Dialog open variant="sheet" onClose={onClose} title="回顾与提醒"
    headerStart={<AgentAvatar appearance={{ kind: "plush", id: "apricot" }} size={30} showBadge={false}/>}
    className="kr-sheet" bodyClassName="reminder-dialog">
    <KnowledgeReminders inDialog/>
  </Dialog>;
}

/** A message opens the current list, not a snapshot of private titles from the day it was sent. */
export function ReminderReview() {
  const [open, setOpen] = useState(false);
  return <>
    <button type="button" className="reminder-review" onClick={() => setOpen(true)}>查看当前提醒</button>
    {open && <ReminderDialog onClose={() => setOpen(false)}/>}
  </>;
}
