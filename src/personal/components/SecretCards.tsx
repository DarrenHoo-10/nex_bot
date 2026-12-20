import { useCallback, useEffect, useRef, useState } from "react";
import { Check, ChevronRight, Copy, Eye, EyeOff, KeyRound, X } from "lucide-react";
import type { SecretCardView, SecretField } from "../../../shared/secrets";

export const OPEN_SECRETS_VAULT_EVENT = "nex-open-secrets-vault";
import { SECRET_REVEAL_DISPLAY_MS } from "../../../shared/secrets";
import {
  copySensitive,
  dismissSecretRequest,
  revealSecretRequest,
  SecretApiError,
  setRevealProtection,
  submitSecretRequest,
} from "../secrets-client";

/** Serializes revealed secret fields into a pretty-printed key/value JSON string. */
export function formatSecretJson(fields: readonly SecretField[], values: Record<string, string>): string {
  const ordered: Record<string, string> = {};
  for (const field of fields) {
    ordered[field.key] = values[field.key] ?? "";
  }
  for (const [key, value] of Object.entries(values)) {
    if (!(key in ordered)) ordered[key] = value;
  }
  return JSON.stringify(ordered, null, 2);
}

const COPY_ALL_JSON_KEY = "__all_json__";

function formatShortClock(ts?: number | null): string {
  if (!ts) return "";
  const d = new Date(ts);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

function formatCountdown(seconds: number): string {
  const s = Math.max(0, Math.ceil(seconds));
  const m = Math.floor(s / 60);
  const r = s % 60;
  return `${m}:${String(r).padStart(2, "0")}`;
}

function initialFillValues(card: SecretCardView): Record<string, string> {
  const next: Record<string, string> = {};
  for (const field of card.form.fields) {
    next[field.key] = card.update ? "" : (field.default ?? "");
  }
  return next;
}

function validateClientFill(card: SecretCardView, values: Record<string, string>): Record<string, string> {
  const errors: Record<string, string> = {};
  for (const field of card.form.fields) {
    const raw = values[field.key] ?? "";
    const trimmed = raw.trim();
    if (!trimmed) {
      if (field.required && !card.update) errors[field.key] = `请填写「${field.label}」`;
      continue;
    }
    if (field.type === "email" && (!trimmed.includes("@") || /\s/.test(trimmed))) {
      errors[field.key] = `「${field.label}」不是有效的邮箱地址`;
    } else if (field.type === "url") {
      try {
        const parsed = new URL(trimmed);
        if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
          errors[field.key] = `「${field.label}」须为 http 或 https 地址`;
        }
      } catch {
        errors[field.key] = `「${field.label}」不是有效的网址`;
      }
    }
  }
  return errors;
}

export function SecretMaskedTextarea({
  id,
  name,
  value,
  placeholder,
  label,
  ariaLabel,
  disabled = false,
  shown,
  onToggleShown,
  onChange,
  className = "",
}: {
  id?: string;
  name?: string;
  value: string;
  placeholder?: string;
  label: string;
  ariaLabel?: string;
  disabled?: boolean;
  shown: boolean;
  onToggleShown: () => void;
  onChange: (value: string) => void;
  className?: string;
}) {
  return (
    <div className={`secret-multiline-wrap ${className}`.trim()}>
      <textarea
        id={id}
        name={name}
        rows={3}
        value={value}
        placeholder={placeholder}
        aria-label={ariaLabel}
        autoComplete="off"
        spellCheck={false}
        disabled={disabled}
        className={`secret-input secret-textarea ${shown ? "" : "is-masked"}`}
        onChange={(e) => onChange(e.target.value)}
      />
      <button
        type="button"
        className="secret-eye-btn"
        aria-label={shown ? `隐藏${label}` : `显示${label}`}
        onMouseDown={(e) => e.preventDefault()}
        onClick={onToggleShown}
      >
        {shown ? <EyeOff size={15} /> : <Eye size={15} />}
      </button>
    </div>
  );
}

export function SecretFillCard({
  card,
  onChanged,
  onOpenVault,
  compact = false,
}: {
  card: SecretCardView;
  onChanged?: () => void;
  onOpenVault?: (itemId?: string | null) => void;
  compact?: boolean;
}) {
  const [status, setStatus] = useState(card.status);
  const [savedItemId, setSavedItemId] = useState<string | null>(card.itemId ?? null);
  const [values, setValues] = useState<Record<string, string>>(() => initialFillValues(card));
  const [visible, setVisible] = useState<Record<string, boolean>>({});
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const [error, setError] = useState("");
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    setStatus(card.status);
    setSavedItemId(card.itemId ?? null);
    if (card.status !== "pending") {
      setValues({});
      setVisible({});
    }
  }, [card.requestId, card.status, card.itemId]);

  useEffect(() => {
    return () => {
      setValues({});
      setVisible({});
    };
  }, []);

  const collapsedStatusLabel = (state: SecretCardView["status"]): string | null => {
    if (state === "provided") return "已保存";
    if (state === "dismissed") return "已取消";
    if (state === "superseded") return "已替换";
    if (state === "expired") return "已过期";
    return null;
  };

  const handleOpenVault = () => {
    const targetId = savedItemId ?? card.itemId ?? null;
    if (onOpenVault) {
      onOpenVault(targetId);
    } else if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent(OPEN_SECRETS_VAULT_EVENT, { detail: { itemId: targetId } }));
    }
  };

  const doneLabel = collapsedStatusLabel(status);
  if (doneLabel) {
    if (status === "provided") {
      return (
        <button
          type="button"
          className={`secret-card secret-card-collapsed is-clickable ${compact ? "is-compact" : ""}`}
          data-secret-status={status}
          title="前往密码箱查看"
          onClick={handleOpenVault}
        >
          <KeyRound size={14} className="secret-card-icon" aria-hidden="true" />
          <span className="secret-card-scene">{card.scene}</span>
          <span className="secret-card-sep" aria-hidden="true">·</span>
          <span className="secret-card-status">{doneLabel}</span>
          <ChevronRight size={14} className="secret-card-chevron" aria-hidden="true" />
        </button>
      );
    }
    return (
      <div className={`secret-card secret-card-collapsed ${compact ? "is-compact" : ""}`} data-secret-status={status}>
        <KeyRound size={14} className="secret-card-icon" aria-hidden="true" />
        <span className="secret-card-scene">{card.scene}</span>
        <span className="secret-card-sep" aria-hidden="true">·</span>
        <span className="secret-card-status">{doneLabel}</span>
      </div>
    );
  }

  const handleSubmit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (submitting) return;
    setError("");
    const clientErrors = validateClientFill(card, values);
    setFieldErrors(clientErrors);
    if (Object.keys(clientErrors).length > 0) return;

    const payload: Record<string, string> = {};
    for (const field of card.form.fields) {
      const value = values[field.key] ?? "";
      if (card.update && !value) continue;
      payload[field.key] = value;
    }

    setSubmitting(true);
    try {
      const submitted = await submitSecretRequest(card.requestId, payload);
      setValues({});
      setVisible({});
      setFieldErrors({});
      setSavedItemId(submitted.itemId || card.itemId || null);
      setStatus("provided");
      onChanged?.();
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : "保存失败，请重试";
      setError(message);
      if (cause instanceof SecretApiError && cause.status === 409 && message.includes("过期")) {
        setStatus("expired");
        setValues({});
      }
    } finally {
      setSubmitting(false);
    }
  };

  const handleDismiss = async () => {
    if (submitting) return;
    setError("");
    setSubmitting(true);
    try {
      await dismissSecretRequest(card.requestId);
      setValues({});
      setVisible({});
      setStatus("dismissed");
      onChanged?.();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "取消失败，请重试");
      if (cause instanceof SecretApiError && cause.status === 409 && cause.message.includes("过期")) {
        setStatus("expired");
        setValues({});
      }
    } finally {
      setSubmitting(false);
    }
  };

  const renderField = (field: SecretField) => {
    const val = values[field.key] ?? "";
    const isShown = !!visible[field.key];
    const placeholder = card.update ? "不修改" : (field.placeholder ?? "");
    const fieldError = fieldErrors[field.key];
    const inputId = `secret-${card.requestId}-${field.key}`;

    return (
      <div className="secret-field" key={field.key}>
        <label htmlFor={inputId} className="secret-field-label">
          <span>{field.label}</span>
          {field.required && !card.update ? <span className="secret-required" aria-hidden="true">*</span> : null}
        </label>
        {field.type === "multiline" ? (
          <SecretMaskedTextarea
            id={inputId}
            name={field.key}
            value={val}
            placeholder={placeholder}
            label={field.label}
            disabled={submitting}
            shown={isShown}
            onToggleShown={() => setVisible((prev) => ({ ...prev, [field.key]: !prev[field.key] }))}
            onChange={(nextVal) => {
              setValues((prev) => ({ ...prev, [field.key]: nextVal }));
              if (fieldError) setFieldErrors((prev) => { const next = { ...prev }; delete next[field.key]; return next; });
            }}
          />
        ) : field.type === "password" ? (
          <div className="secret-password-wrap">
            <input
              id={inputId}
              name={field.key}
              type={isShown ? "text" : "password"}
              value={val}
              placeholder={placeholder}
              autoComplete="new-password"
              spellCheck={false}
              disabled={submitting}
              className="secret-input"
              onChange={(e) => {
                setValues((prev) => ({ ...prev, [field.key]: e.target.value }));
                if (fieldError) setFieldErrors((prev) => { const next = { ...prev }; delete next[field.key]; return next; });
              }}
            />
            <button
              type="button"
              className="secret-eye-btn"
              aria-label={isShown ? `隐藏${field.label}` : `显示${field.label}`}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => setVisible((prev) => ({ ...prev, [field.key]: !prev[field.key] }))}
            >
              {isShown ? <EyeOff size={15} /> : <Eye size={15} />}
            </button>
          </div>
        ) : (
          <input
            id={inputId}
            name={field.key}
            type={field.type === "email" ? "email" : field.type === "url" ? "url" : "text"}
            value={val}
            placeholder={placeholder}
            autoComplete="off"
            spellCheck={false}
            disabled={submitting}
            className="secret-input"
            onChange={(e) => {
              setValues((prev) => ({ ...prev, [field.key]: e.target.value }));
              if (fieldError) setFieldErrors((prev) => { const next = { ...prev }; delete next[field.key]; return next; });
            }}
          />
        )}
        {fieldError ? <div className="secret-field-error" role="alert">{fieldError}</div> : null}
      </div>
    );
  };

  return (
    <form className={`secret-card secret-fill-card ${compact ? "is-compact" : ""}`} onSubmit={(e) => void handleSubmit(e)} noValidate>
      <div className="secret-card-header">
        <KeyRound size={15} className="secret-card-icon" aria-hidden="true" />
        <strong className="secret-card-scene">{card.scene}</strong>
        {card.update ? <span className="secret-badge">更新</span> : null}
      </div>
      <div className="secret-fields">
        {card.form.fields.map(renderField)}
      </div>
      {error ? <div className="secret-card-error" role="alert">{error}</div> : null}
      <div className="secret-card-actions">
        <button type="submit" className="secret-btn secret-btn-primary" disabled={submitting}>
          {submitting ? "保存中…" : "保存"}
        </button>
        <button type="button" className="secret-btn" disabled={submitting} onClick={() => void handleDismiss()}>
          取消
        </button>
      </div>
    </form>
  );
}

interface RevealedPayload {
  values: Record<string, string>;
  expiresAt: number;
  revealedAt: number;
}

export function SecretRevealCard({
  card,
  autoReveal = false,
  onChanged,
  onBurned,
  compact = false,
  inModal = false,
}: {
  card: SecretCardView;
  autoReveal?: boolean;
  onChanged?: () => void;
  onBurned?: () => void;
  compact?: boolean;
  inModal?: boolean;
}) {
  const [status, setStatus] = useState(card.status);
  const [revealed, setRevealed] = useState<RevealedPayload | null>(null);
  const [remainingSec, setRemainingSec] = useState(Math.ceil(SECRET_REVEAL_DISPLAY_MS / 1000));
  const [burnedAt, setBurnedAt] = useState<number | null>(card.decidedAt ?? null);
  const [otherDeviceNotice, setOtherDeviceNotice] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const autoTriggered = useRef(false);
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const mountedRef = useRef(true);
  const revealEpochRef = useRef(0);

  const isForeground = () =>
    typeof document === "undefined" || (!document.hidden && document.visibilityState === "visible");

  const burn = useCallback(() => {
    revealEpochRef.current += 1;
    setRevealed((current) => {
      if (!current) return null;
      setBurnedAt(current.revealedAt);
      setStatus("revealed");
      return null;
    });
    setCopiedKey(null);
    onBurned?.();
  }, [onBurned]);

  useEffect(() => {
    if (!revealed && card.status !== "pending") {
      setStatus(card.status);
      if (card.decidedAt) setBurnedAt(card.decidedAt);
    }
  }, [card.requestId, card.status, card.decidedAt, revealed]);

  // Track foreground visibility from the moment a reveal request starts through the entire display window.
  useEffect(() => {
    if (!loading && !revealed) return;
    const onBackground = () => {
      if (typeof document !== "undefined" && (document.hidden || document.visibilityState !== "visible")) {
        revealEpochRef.current += 1;
        if (revealed) burn();
      }
    };
    const onPageHide = () => {
      revealEpochRef.current += 1;
      if (revealed) burn();
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onBackground);
    }
    if (typeof window !== "undefined") {
      window.addEventListener("pagehide", onPageHide);
    }
    return () => {
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onBackground);
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("pagehide", onPageHide);
      }
    };
  }, [loading, revealed, burn]);

  useEffect(() => {
    if (!revealed) return;
    setRevealProtection(true);
    const updateRemaining = () => {
      const leftMs = revealed.expiresAt - Date.now();
      if (leftMs <= 0) {
        burn();
      } else {
        setRemainingSec(Math.ceil(leftMs / 1000));
      }
    };
    updateRemaining();
    const timer = setInterval(updateRemaining, 250);
    return () => {
      clearInterval(timer);
      setRevealProtection(false);
    };
  }, [revealed, burn]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      revealEpochRef.current += 1;
      if (copiedTimer.current) clearTimeout(copiedTimer.current);
    };
  }, []);

  const handleReveal = useCallback(async () => {
    if (loading || revealed) return;
    if (!isForeground()) return;
    setError("");
    setLoading(true);
    const requestEpoch = ++revealEpochRef.current;
    try {
      const result = await revealSecretRequest(card.requestId);
      if (!mountedRef.current || revealEpochRef.current !== requestEpoch || !isForeground()) {
        if (mountedRef.current) {
          setBurnedAt(result.revealedAt);
          setStatus("revealed");
          setRevealed(null);
          setCopiedKey(null);
          onChanged?.();
          onBurned?.();
        }
        return;
      }
      const ttlMs = result.ttlMs > 0 ? result.ttlMs : SECRET_REVEAL_DISPLAY_MS;
      const expiresAt = Date.now() + ttlMs;
      setRemainingSec(Math.ceil(ttlMs / 1000));
      setRevealed({ values: result.values, expiresAt, revealedAt: result.revealedAt });
      onChanged?.();
    } catch (cause) {
      if (!mountedRef.current) return;
      if (cause instanceof SecretApiError && cause.status === 409) {
        if (cause.message.includes("过期")) {
          setStatus("expired");
        } else {
          setOtherDeviceNotice(cause.message);
          setStatus("revealed");
        }
        onChanged?.();
      } else {
        setError(cause instanceof Error ? cause.message : "查看失败，请重试");
      }
    } finally {
      if (mountedRef.current) setLoading(false);
    }
  }, [card.requestId, loading, revealed, onChanged, onBurned]);

  useEffect(() => {
    if (autoReveal && !autoTriggered.current && status === "pending" && !revealed) {
      autoTriggered.current = true;
      void handleReveal();
    }
  }, [autoReveal, status, revealed, handleReveal]);

  const handleCopy = async (key: string, value: string) => {
    try {
      await copySensitive(value);
      setCopiedKey(key);
      if (copiedTimer.current) clearTimeout(copiedTimer.current);
      copiedTimer.current = setTimeout(() => setCopiedKey(null), 1800);
    } catch {
      setError("复制失败");
    }
  };

  if (revealed) {
    const jsonPayload = formatSecretJson(card.form.fields, revealed.values);
    const copiedAll = copiedKey === COPY_ALL_JSON_KEY;
    return (
      <div className={`secret-card secret-reveal-card is-open ${compact ? "is-compact" : ""} ${inModal ? "is-modal" : ""}`} data-secret-status="open">
        <div className="secret-card-header">
          <span className="secret-card-icon-wrap" aria-hidden="true">
            <KeyRound size={15} className="secret-card-icon" />
          </span>
          <strong className="secret-card-scene">{card.scene}</strong>
          <span className="secret-countdown" role="timer" aria-live="off">
            {formatCountdown(remainingSec)}
          </span>
          {inModal ? (
            <button type="button" className="secret-icon-btn" aria-label="关闭" onClick={burn}>
              <X size={16} />
            </button>
          ) : (
            <button type="button" className="secret-btn secret-btn-ghost" onClick={burn}>
              隐藏
            </button>
          )}
        </div>
        <div className="secret-reveal-rows">
          {card.form.fields.map((field) => {
            const val = revealed.values[field.key] ?? "";
            const showKey = field.key && field.key !== field.label;
            return (
              <div className="secret-reveal-row" key={field.key}>
                <div className="secret-reveal-head">
                  <span className="secret-reveal-label">{field.label}</span>
                  {showKey ? <code className="secret-reveal-key">{field.key}</code> : null}
                </div>
                <code className="secret-reveal-value">{val || "（空）"}</code>
                {val ? (
                  <button
                    type="button"
                    className={`secret-copy-btn ${copiedKey === field.key ? "is-copied" : ""}`}
                    onClick={() => void handleCopy(field.key, val)}
                  >
                    {copiedKey === field.key ? <><Check size={13} />已复制</> : <><Copy size={13} />复制</>}
                  </button>
                ) : null}
              </div>
            );
          })}
        </div>
        {error ? <div className="secret-card-error" role="alert">{error}</div> : null}
        <div className="secret-reveal-footer">
          <button
            type="button"
            className={`secret-btn secret-btn-copy-json ${copiedAll ? "is-copied" : ""}`}
            onClick={() => void handleCopy(COPY_ALL_JSON_KEY, jsonPayload)}
          >
            {copiedAll ? <><Check size={14} />已复制 JSON</> : <><Copy size={14} />复制 JSON</>}
          </button>
          {inModal ? (
            <button type="button" className="secret-btn" onClick={burn}>
              关闭
            </button>
          ) : null}
        </div>
      </div>
    );
  }

  if (status === "revealed") {
    const label = otherDeviceNotice
      ? otherDeviceNotice
      : !burnedAt && card.decidedDevice
        ? `已在 ${card.decidedDevice} 查看`
        : `已查看${burnedAt ? ` ${formatShortClock(burnedAt)}` : ""} · 已焚毁`;
    return (
      <div className={`secret-card secret-card-collapsed ${compact ? "is-compact" : ""}`} data-secret-status="revealed">
        <KeyRound size={14} className="secret-card-icon" aria-hidden="true" />
        <span className="secret-card-scene">{card.scene}</span>
        <span className="secret-card-sep" aria-hidden="true">·</span>
        <span className="secret-card-status">{label}</span>
      </div>
    );
  }

  if (status !== "pending") {
    const label = status === "expired" ? "已过期" : status === "dismissed" ? "已取消" : "已替换";
    return (
      <div className={`secret-card secret-card-collapsed ${compact ? "is-compact" : ""}`} data-secret-status={status}>
        <KeyRound size={14} className="secret-card-icon" aria-hidden="true" />
        <span className="secret-card-scene">{card.scene}</span>
        <span className="secret-card-sep" aria-hidden="true">·</span>
        <span className="secret-card-status">{label}</span>
      </div>
    );
  }

  return (
    <div className={`secret-card secret-reveal-card ${compact ? "is-compact" : ""} ${inModal ? "is-modal" : ""}`} data-secret-status="pending">
      <div className="secret-card-header">
        <span className="secret-card-icon-wrap" aria-hidden="true">
          <KeyRound size={15} className="secret-card-icon" />
        </span>
        <strong className="secret-card-scene">{card.scene}</strong>
        {inModal ? (
          <button type="button" className="secret-icon-btn secret-modal-close" aria-label="关闭" onClick={burn}>
            <X size={16} />
          </button>
        ) : (
          <span className="secret-field-tags">
            {card.form.fields.map((f) => f.label).join(" · ")}
          </span>
        )}
      </div>
      {error ? <div className="secret-card-error" role="alert">{error}</div> : null}
      <div className="secret-card-actions">
        <button
          type="button"
          className="secret-btn secret-btn-primary"
          disabled={loading}
          onClick={() => void handleReveal()}
        >
          {loading ? "读取中…" : "查看"}
        </button>
        {inModal ? (
          <button type="button" className="secret-btn" onClick={burn}>
            关闭
          </button>
        ) : null}
      </div>
    </div>
  );
}

export function SecretCard({
  card,
  onChanged,
  onOpenVault,
  compact = false,
}: {
  card: SecretCardView;
  onChanged?: () => void;
  onOpenVault?: (itemId?: string | null) => void;
  compact?: boolean;
}) {
  if (card.kind === "reveal") {
    return <SecretRevealCard card={card} onChanged={onChanged} compact={compact} />;
  }
  return <SecretFillCard card={card} onChanged={onChanged} onOpenVault={onOpenVault} compact={compact} />;
}
