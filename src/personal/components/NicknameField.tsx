import { Check, X } from "lucide-react";
import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent, type MouseEvent, type PointerEvent } from "react";
import {
  formatNicknameResetDate,
  NICKNAME_MAX_LENGTH,
  nicknameLimitErrorMessage,
  parseNicknameInput,
  type UserNicknameQuota,
  type UserProfile,
} from "../../../shared/user-profile";
import { userErrorText } from "../../lib/http-errors";

function nicknameSaveError(error: unknown): string {
  const rec = error && typeof error === "object"
    ? error as { code?: unknown; quota?: unknown; message?: unknown }
    : undefined;
  if (rec?.code === "nickname_rate_limited") {
    if (typeof rec.message === "string" && rec.message.trim()) return rec.message.trim();
    if (rec.quota && typeof rec.quota === "object") {
      return nicknameLimitErrorMessage(rec.quota as UserNicknameQuota);
    }
  }
  return userErrorText(error, "修改昵称失败，请重试");
}

export function formatNicknameQuotaHint(quota?: UserNicknameQuota): string {
  if (!quota) return "";
  if (quota.remaining > 0) return `本月还可修改 ${quota.remaining} 次`;
  const reset = formatNicknameResetDate(quota.resetAt);
  return reset ? `本月修改次数已用完（${reset} 后可再改）` : "本月修改次数已用完";
}

interface NicknameFieldProps {
  value: string;
  quota?: UserNicknameQuota;
  onSave?: (nickname: string) => Promise<UserProfile>;
  variant?: "inline" | "topbar" | "sidebar";
  trigger?: "click" | "dblclick";
  className?: string;
  textClassName?: string;
  editing?: boolean;
  onEditingChange?: (editing: boolean) => void;
  showQuotaInReadMode?: boolean;
}

const DOUBLE_TAP_WINDOW_MS = 320;

export function NicknameField({
  value,
  quota,
  onSave,
  variant = "inline",
  trigger = "dblclick",
  className = "",
  textClassName = "",
  editing: controlledEditing,
  onEditingChange,
  showQuotaInReadMode = false,
}: NicknameFieldProps) {
  const [internalEditing, setInternalEditing] = useState(false);
  const editing = controlledEditing ?? internalEditing;
  const setEditing = (next: boolean) => {
    if (controlledEditing === undefined) setInternalEditing(next);
    onEditingChange?.(next);
  };

  const [draft, setDraft] = useState(value);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const formRef = useRef<HTMLFormElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const lastTouchRef = useRef(0);

  const canEdit = Boolean(onSave);

  useEffect(() => {
    if (!editing) {
      setDraft(value);
      setError("");
      return;
    }
    setDraft(value);
    setError("");
    requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
  }, [editing, value]);

  useEffect(() => {
    if (!editing) return;
    const onPointerDown = (event: globalThis.PointerEvent) => {
      if (saving) return;
      if (!formRef.current?.contains(event.target as Node)) {
        setEditing(false);
      }
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    return () => document.removeEventListener("pointerdown", onPointerDown, true);
  }, [editing, saving]);

  const enterEdit = () => {
    if (!canEdit) return;
    setEditing(true);
  };

  const handleClick = (event: MouseEvent<HTMLElement>) => {
    if (!canEdit || trigger !== "click") return;
    event.preventDefault();
    event.stopPropagation();
    enterEdit();
  };

  const handleDoubleClick = (event: MouseEvent<HTMLElement>) => {
    if (!canEdit) return;
    event.preventDefault();
    event.stopPropagation();
    enterEdit();
  };

  const handlePointerUp = (event: PointerEvent<HTMLElement>) => {
    if (!canEdit || trigger === "click" || event.pointerType !== "touch") return;
    const at = Date.now();
    if (at - lastTouchRef.current <= DOUBLE_TAP_WINDOW_MS) {
      lastTouchRef.current = 0;
      event.preventDefault();
      event.stopPropagation();
      enterEdit();
    } else {
      lastTouchRef.current = at;
    }
  };

  const handleReadKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (!canEdit || trigger !== "click") return;
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      event.stopPropagation();
      enterEdit();
    }
  };

  const cancel = () => {
    if (saving) return;
    setError("");
    setDraft(value);
    setEditing(false);
  };

  const commit = async () => {
    if (!onSave || saving) return;
    let parsed: string;
    try {
      parsed = parseNicknameInput(draft);
    } catch (e) {
      setError(userErrorText(e, "请输入有效昵称"));
      return;
    }
    if (parsed === value.trim()) {
      setError("");
      setEditing(false);
      return;
    }
    setSaving(true);
    setError("");
    try {
      await onSave(parsed);
      setEditing(false);
    } catch (e) {
      setError(nicknameSaveError(e));
    } finally {
      setSaving(false);
    }
  };

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    event.stopPropagation();
    void commit();
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Escape" && !event.nativeEvent.isComposing) {
      event.preventDefault();
      event.stopPropagation();
      cancel();
    }
  };

  const quotaHint = formatNicknameQuotaHint(quota);

  if (editing) {
    const isFloatingFeedback = variant === "topbar" || variant === "sidebar";
    const feedback = error ? (
      <p className="nickname-feedback is-error" role="alert">{error}</p>
    ) : quotaHint ? (
      <p className="nickname-feedback" role="status">{quotaHint}</p>
    ) : null;

    return (
      <form
        ref={formRef}
        className={`nickname-editor is-${variant} ${className}`.trim()}
        onSubmit={handleSubmit}
        onClick={(event) => event.stopPropagation()}
        onDoubleClick={(event) => event.stopPropagation()}
      >
        <div className="nickname-editor-row">
          <input
            ref={inputRef}
            type="text"
            className="nickname-input"
            aria-label="修改昵称"
            value={draft}
            maxLength={NICKNAME_MAX_LENGTH}
            disabled={saving}
            onChange={(event) => {
              setDraft(event.target.value);
              if (error) setError("");
            }}
            onKeyDown={handleKeyDown}
          />
          <button
            type="submit"
            className="nickname-action is-save"
            aria-label="保存昵称"
            title="保存"
            disabled={saving}
          >
            <Check size={14} aria-hidden="true" />
          </button>
          <button
            type="button"
            className="nickname-action is-cancel"
            aria-label="取消修改昵称"
            title="取消"
            disabled={saving}
            onClick={cancel}
          >
            <X size={14} aria-hidden="true" />
          </button>
        </div>
        {feedback ? (
          isFloatingFeedback ? <div className="nickname-popover">{feedback}</div> : feedback
        ) : null}
      </form>
    );
  }

  const editPrompt = trigger === "click" ? "点击修改昵称" : "双击修改昵称";

  return (
    <span className={`nickname-display is-${variant} ${className}`.trim()}>
      <strong
        className={`nickname-value ${canEdit ? "is-editable" : ""} ${textClassName}`.trim()}
        role={canEdit && trigger === "click" ? "button" : undefined}
        tabIndex={canEdit && trigger === "click" ? 0 : undefined}
        title={canEdit ? (quotaHint ? `${editPrompt} · ${quotaHint}` : editPrompt) : undefined}
        onClick={handleClick}
        onDoubleClick={handleDoubleClick}
        onPointerUp={handlePointerUp}
        onKeyDown={handleReadKeyDown}
      >
        {value}
      </strong>
      {showQuotaInReadMode && quotaHint ? (
        <small className={`nickname-quota-line ${quota?.remaining === 0 ? "is-exhausted" : ""}`}>
          {quotaHint}
        </small>
      ) : null}
    </span>
  );
}
