import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Check, ChevronRight, Copy, Eye, KeyRound, Pencil, Plus, RotateCcw, Search, Trash2, X } from "lucide-react";
import { Select } from "./ui";
import {
  SECRET_MAX_FIELDS,
  type SecretCardView,
  type SecretEventView,
  type SecretField,
  type SecretFieldType,
  type SecretItemSummary,
} from "../../shared/secrets";
import {
  copySensitive,
  createRevealTicket,
  deleteSecret,
  getSecret,
  listSecrets,
  patchSecret,
  restoreSecret,
  revealSecretRequest,
} from "./secrets-client";
import { formatSecretJson, SecretMaskedTextarea, SecretRevealCard } from "./components/SecretCards";

const FIELD_TYPES: Array<{ value: SecretFieldType; label: string }> = [
  { value: "password", label: "密钥/密码" },
  { value: "text", label: "文本" },
  { value: "url", label: "网址" },
  { value: "email", label: "邮箱" },
  { value: "multiline", label: "多行文本" },
];

const ACTION_LABELS: Record<string, string> = {
  create: "创建",
  update: "更新",
  rename: "改名",
  use: "使用",
  reveal: "查看",
  delete: "删除",
  restore: "恢复",
  purge: "彻底清理",
};

function formatRelative(ts: number | null | undefined): string {
  if (!ts) return "尚未使用";
  const diff = Date.now() - ts;
  if (diff < 60_000) return "刚刚";
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`;
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`;
  const days = Math.floor(diff / 86_400_000);
  if (days < 30) return `${days} 天前`;
  return new Date(ts).toLocaleDateString("zh-CN");
}

function formatEventTime(ts: number): string {
  return new Date(ts).toLocaleString("zh-CN", {
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function formatActor(actor: string): string {
  if (actor.startsWith("user:")) return "本人";
  if (actor.startsWith("bot:")) return `Agent ${actor.slice(4, 10)}`;
  if (actor.startsWith("cli-session:")) return "NexAgent";
  return actor;
}

interface EditDraft {
  item: SecretItemSummary;
  scene: string;
  fields: SecretField[];
  values: Record<string, string>;
  visible: Record<string, boolean>;
}

export function SecretsSettings({
  active,
  focusItemId,
  focusNonce = 0,
  setDialog,
  closeDialog,
}: {
  active: boolean;
  focusItemId?: string | null;
  focusNonce?: number;
  setDialog?: (node: ReactNode) => void;
  closeDialog?: () => void;
}) {
  const [query, setQuery] = useState("");
  const [items, setItems] = useState<SecretItemSummary[]>([]);
  const [deleted, setDeleted] = useState<SecretItemSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [showDeleted, setShowDeleted] = useState(false);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const handledFocusNonce = useRef(0);
  const rootRef = useRef<HTMLDivElement>(null);
  const [eventsById, setEventsById] = useState<Record<string, SecretEventView[]>>({});
  const [revealModal, setRevealModal] = useState<{ item: SecretItemSummary; card: SecretCardView } | null>(null);
  const [revealingId, setRevealingId] = useState<string | null>(null);
  const [copyingId, setCopyingId] = useState<string | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const [editing, setEditing] = useState<EditDraft | null>(null);
  const [saving, setSaving] = useState(false);
  const [editError, setEditError] = useState("");

  const load = useCallback(async (search: string) => {
    setLoading(true);
    setError("");
    try {
      const data = await listSecrets(search);
      setItems(data.items);
      setDeleted(data.deleted);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "加载密钥列表失败");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!active) {
      setRevealModal(null);
      setFocusedId(null);
      return;
    }
    const timer = setTimeout(() => { void load(query); }, query ? 150 : 0);
    return () => clearTimeout(timer);
  }, [active, query, load]);

  useEffect(() => {
    if (!active || !focusNonce || !focusItemId) return;
    if (handledFocusNonce.current === focusNonce) return;
    if (query) setQuery("");
  }, [active, focusNonce, focusItemId, query]);

  useEffect(() => {
    if (!active || !focusNonce || !focusItemId) return;
    if (handledFocusNonce.current === focusNonce) return;
    if (!items.some((item) => item.id === focusItemId)) return;
    handledFocusNonce.current = focusNonce;
    setExpandedId(focusItemId);
    setFocusedId(focusItemId);
    void getSecret(focusItemId)
      .then((detail) => setEventsById((prev) => ({ ...prev, [focusItemId]: detail.events })))
      .catch(() => {});
    const raf = requestAnimationFrame(() => {
      const el = rootRef.current?.querySelector<HTMLElement>(`[data-secret-id="${CSS.escape(focusItemId)}"]`);
      el?.scrollIntoView({ block: "nearest", behavior: "smooth" });
    });
    const clear = setTimeout(() => setFocusedId((current) => (current === focusItemId ? null : current)), 2400);
    return () => {
      cancelAnimationFrame(raf);
      clearTimeout(clear);
    };
  }, [active, focusNonce, focusItemId, items]);

  useEffect(() => () => {
    if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
  }, []);

  useEffect(() => {
    if (!revealModal) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        setRevealModal(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [revealModal]);

  const handleReveal = async (item: SecretItemSummary) => {
    if (revealingId) return;
    setError("");
    setRevealingId(item.id);
    try {
      const ticket = await createRevealTicket(item.id);
      setRevealModal({ item, card: ticket.card });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "无法查看密钥");
    } finally {
      setRevealingId(null);
    }
  };

  const handleCopyJson = async (item: SecretItemSummary) => {
    if (copyingId) return;
    setError("");
    setCopyingId(item.id);
    try {
      const ticket = await createRevealTicket(item.id);
      const revealed = await revealSecretRequest(ticket.requestId);
      const payload = formatSecretJson(revealed.form.fields, revealed.values);
      await copySensitive(payload);
      setCopiedId(item.id);
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = setTimeout(() => setCopiedId((prev) => (prev === item.id ? null : prev)), 1800);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "复制密钥失败");
    } finally {
      setCopyingId(null);
    }
  };

  const toggleDetail = async (item: SecretItemSummary) => {
    if (expandedId === item.id) {
      setExpandedId(null);
      return;
    }
    setExpandedId(item.id);
    try {
      const detail = await getSecret(item.id);
      setEventsById((prev) => ({ ...prev, [item.id]: detail.events }));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "加载使用记录失败");
    }
  };

  const startEdit = (item: SecretItemSummary) => {
    setEditError("");
    setEditing({
      item,
      scene: item.scene,
      fields: item.form.fields.map((f) => ({ ...f })),
      values: {},
      visible: {},
    });
  };

  const handleSaveEdit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!editing || saving) return;
    setEditError("");
    const cleanedValues: Record<string, string> = {};
    for (const field of editing.fields) {
      const val = editing.values[field.key];
      if (val !== undefined && val !== "") cleanedValues[field.key] = val;
    }
    setSaving(true);
    try {
      await patchSecret(editing.item.id, {
        expectedVersion: editing.item.version,
        scene: editing.scene.trim(),
        form: { fields: editing.fields },
        ...(Object.keys(cleanedValues).length ? { values: cleanedValues } : {}),
      });
      setEditing(null);
      await load(query);
    } catch (cause) {
      setEditError(cause instanceof Error ? cause.message : "保存失败");
    } finally {
      setSaving(false);
    }
  };

  const performDelete = async (item: SecretItemSummary) => {
    setError("");
    try {
      await deleteSecret(item.id, item.version);
      setRevealModal((prev) => (prev?.item.id === item.id ? null : prev));
      if (expandedId === item.id) setExpandedId(null);
      await load(query);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "删除失败");
    }
  };

  const requestDelete = (item: SecretItemSummary) => {
    if (setDialog && closeDialog) {
      setDialog(
        <>
          <h2>删除密钥？</h2>
          <p>「{item.scene}」将移入最近删除，30 天内可恢复。</p>
          <div className="actions">
            <button
              type="button"
              className="danger"
              onClick={() => {
                closeDialog();
                void performDelete(item);
              }}
            >
              删除
            </button>
            <button type="button" autoFocus onClick={closeDialog}>
              取消
            </button>
          </div>
        </>,
      );
      return;
    }
    void performDelete(item);
  };

  const handleRestore = async (item: SecretItemSummary) => {
    setError("");
    try {
      await restoreSecret(item.id, item.version);
      await load(query);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "恢复失败");
    }
  };

  const addEditField = () => {
    if (!editing || editing.fields.length >= SECRET_MAX_FIELDS) return;
    let index = editing.fields.length + 1;
    while (editing.fields.some((f) => f.key === `field_${index}`)) index++;
    setEditing({
      ...editing,
      fields: [...editing.fields, { key: `field_${index}`, label: `字段 ${index}`, type: "password", required: false }],
    });
  };

  return (
    <div ref={rootRef} className="secrets-settings">
      <div className="secrets-toolbar">
        <div className="secrets-search-wrap">
          <Search size={15} className="secrets-search-icon" aria-hidden="true" />
          <input
            type="search"
            value={query}
            placeholder="搜索场景或字段"
            aria-label="搜索密钥"
            className="secrets-search-input"
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        <span className="preferences-status">{items.length} 条</span>
      </div>

      {error ? <p className="preferences-notice" role="alert">{error}</p> : null}

      {editing ? (
        <form className="secrets-editor" onSubmit={(e) => void handleSaveEdit(e)}>
          <div className="secrets-editor-heading">
            <h3>编辑密钥</h3>
            <button type="button" className="secret-icon-btn" aria-label="关闭编辑" onClick={() => setEditing(null)}>
              <X size={16} />
            </button>
          </div>
          <label className="field">
            <span>场景</span>
            <input
              type="text"
              value={editing.scene}
              required
              disabled={saving}
              onChange={(e) => setEditing({ ...editing, scene: e.target.value })}
            />
          </label>
          <div className="secrets-edit-fields">
            <div className="secrets-edit-fields-head">
              <span>字段</span>
              <button type="button" className="secret-btn" disabled={saving || editing.fields.length >= SECRET_MAX_FIELDS} onClick={addEditField}>
                <Plus size={13} />添加字段
              </button>
            </div>
            {editing.fields.map((field, idx) => (
              <div className="secrets-edit-row" key={`${field.key}-${idx}`}>
                <input
                  type="text"
                  value={field.key}
                  aria-label="字段标识"
                  placeholder="key"
                  disabled={saving}
                  className="secret-input secrets-edit-key"
                  onChange={(e) => {
                    const nextKey = e.target.value;
                    const oldKey = field.key;
                    const fields = editing.fields.map((f, i) => i === idx ? { ...f, key: nextKey } : f);
                    const values = { ...editing.values };
                    if (oldKey in values) {
                      values[nextKey] = values[oldKey];
                      delete values[oldKey];
                    }
                    setEditing({ ...editing, fields, values });
                  }}
                />
                <input
                  type="text"
                  value={field.label}
                  aria-label="字段名"
                  placeholder="字段名"
                  disabled={saving}
                  className="secret-input secrets-edit-label"
                  onChange={(e) => {
                    const fields = editing.fields.map((f, i) => i === idx ? { ...f, label: e.target.value } : f);
                    setEditing({ ...editing, fields });
                  }}
                />
                <Select
                  value={field.type}
                  aria-label="字段类型"
                  disabled={saving}
                  className="secret-input secrets-edit-type"
                  options={FIELD_TYPES}
                  onChange={(value) => {
                    const fields = editing.fields.map((f, i) => i === idx ? { ...f, type: value as SecretFieldType } : f);
                    setEditing({ ...editing, fields });
                  }}
                />
                {field.type === "multiline" ? (
                  <SecretMaskedTextarea
                    name={field.key}
                    value={editing.values[field.key] ?? ""}
                    placeholder="不修改"
                    label={field.label}
                    ariaLabel={`${field.label} 新值`}
                    disabled={saving}
                    shown={!!editing.visible[field.key]}
                    className="secrets-edit-val"
                    onToggleShown={() =>
                      setEditing({
                        ...editing,
                        visible: { ...editing.visible, [field.key]: !editing.visible[field.key] },
                      })
                    }
                    onChange={(nextVal) =>
                      setEditing({ ...editing, values: { ...editing.values, [field.key]: nextVal } })
                    }
                  />
                ) : (
                  <input
                    type={field.type === "password" ? "password" : "text"}
                    value={editing.values[field.key] ?? ""}
                    aria-label={`${field.label} 新值`}
                    placeholder="不修改"
                    autoComplete="new-password"
                    disabled={saving}
                    className="secret-input secrets-edit-val"
                    onChange={(e) => setEditing({ ...editing, values: { ...editing.values, [field.key]: e.target.value } })}
                  />
                )}
                {editing.fields.length > 1 ? (
                  <button
                    type="button"
                    className="secret-icon-btn"
                    aria-label={`移除${field.label}`}
                    disabled={saving}
                    onClick={() => {
                      const fields = editing.fields.filter((_, i) => i !== idx);
                      const values = { ...editing.values };
                      delete values[field.key];
                      setEditing({ ...editing, fields, values });
                    }}
                  >
                    <X size={14} />
                  </button>
                ) : null}
              </div>
            ))}
          </div>
          {editError ? <div className="secret-card-error" role="alert">{editError}</div> : null}
          <div className="preferences-actions">
            <button type="submit" className="primary" disabled={saving}>{saving ? "保存中…" : "保存"}</button>
            <button type="button" disabled={saving} onClick={() => setEditing(null)}>取消</button>
          </div>
        </form>
      ) : null}

      {loading && !items.length ? (
        <p className="preferences-description" role="status">正在加载…</p>
      ) : !items.length ? (
        <p className="preferences-description">{query.trim() ? "没有匹配的密钥。" : "暂无保存的密钥。"}</p>
      ) : (
        <div className="secrets-list">
          {items.map((item) => {
            const isExpanded = expandedId === item.id;
            const events = eventsById[item.id];
            const timeLabel = item.lastUsedAt ? `最近使用 ${formatRelative(item.lastUsedAt)}` : `更新于 ${formatRelative(item.updatedAt)}`;
            const isCopied = copiedId === item.id;
            return (
              <div className={`secrets-item ${focusedId === item.id ? "is-focused" : ""}`} key={item.id} data-secret-id={item.id} data-open={isExpanded ? "1" : undefined}>
                <div className="secrets-item-main">
                  <button
                    type="button"
                    className="secrets-item-toggle"
                    aria-expanded={isExpanded}
                    onClick={() => void toggleDetail(item)}
                  >
                    <span className="secrets-item-icon" aria-hidden="true">
                      <KeyRound size={16} />
                    </span>
                    <div className="secrets-item-meta">
                      <strong title={item.scene}>{item.scene}</strong>
                      <small className="secrets-item-time">{timeLabel}</small>
                    </div>
                    <ChevronRight size={15} className="secrets-item-chevron" aria-hidden="true" />
                  </button>
                  <div className="secrets-item-actions">
                    <button type="button" className="secret-btn secret-btn-view" disabled={revealingId === item.id} onClick={() => void handleReveal(item)}>
                      <Eye size={13} />{revealingId === item.id ? "读取中…" : "查看"}
                    </button>
                    <button type="button" className={`secret-btn ${isCopied ? "is-copied" : ""}`} disabled={copyingId === item.id} onClick={() => void handleCopyJson(item)}>
                      {isCopied ? <><Check size={13} />已复制</> : <><Copy size={13} />{copyingId === item.id ? "复制中…" : "复制"}</>}
                    </button>
                    <button type="button" className="secret-btn" onClick={() => startEdit(item)}>
                      <Pencil size={13} />编辑
                    </button>
                    <button type="button" className="secret-btn secret-btn-danger" onClick={() => requestDelete(item)}>
                      <Trash2 size={13} />删除
                    </button>
                  </div>
                </div>

                {isExpanded ? (
                  <div className="secrets-item-events">
                    <div className="secrets-item-id"><code>{item.id}</code></div>
                    {!events ? (
                      <small className="muted">加载记录…</small>
                    ) : !events.length ? (
                      <small className="muted">暂无使用记录</small>
                    ) : (
                      <ul className="secrets-event-list">
                        {events.map((ev) => (
                          <li key={ev.id}>
                            <span>{ACTION_LABELS[ev.action] ?? ev.action}</span>
                            <span>{formatActor(ev.actor)}</span>
                            {ev.sink ? <span>{ev.sink}</span> : null}
                            {ev.channel && ev.channel !== "app" ? <span>{ev.channel}</span> : null}
                            <time>{formatEventTime(ev.createdAt)}</time>
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                ) : null}
              </div>
            );
          })}
        </div>
      )}

      {deleted.length > 0 ? (
        <section className="secrets-deleted-section">
          <button
            type="button"
            className="secrets-deleted-toggle"
            aria-expanded={showDeleted}
            onClick={() => setShowDeleted((v) => !v)}
          >
            <ChevronRight size={14} className="secrets-item-chevron" aria-hidden="true" />
            <span>最近删除（{deleted.length}）</span>
          </button>
          {showDeleted ? (
            <div className="secrets-list secrets-deleted-list">
              {deleted.map((item) => (
                <div className="secrets-item is-deleted" key={item.id}>
                  <div className="secrets-item-main">
                    <div className="secrets-item-meta">
                      <strong>{item.scene}</strong>
                      <small>{item.form.fields.map((f) => f.label).join(" · ")}</small>
                    </div>
                    <div className="secrets-item-actions">
                      <button type="button" className="secret-btn" onClick={() => void handleRestore(item)}>
                        <RotateCcw size={13} />恢复
                      </button>
                    </div>
                  </div>
                </div>
              ))}
            </div>
          ) : null}
        </section>
      ) : null}
      {revealModal ? (
        <div
          className="modal-backdrop secret-reveal-backdrop"
          onClick={(event) => {
            if (event.target === event.currentTarget) setRevealModal(null);
          }}
        >
          <div
            className="modal secret-reveal-modal"
            role="dialog"
            aria-modal="true"
            aria-label={revealModal.item.scene}
          >
            <SecretRevealCard
              key={revealModal.card.requestId}
              card={revealModal.card}
              autoReveal
              compact
              inModal
              onBurned={() => setRevealModal(null)}
            />
          </div>
        </div>
      ) : null}
    </div>
  );
}
