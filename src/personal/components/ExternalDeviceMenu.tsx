import { useEffect, useRef, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { Image as ImageIcon, Loader2, Monitor, Moon, Power, RefreshCw } from "lucide-react";
import { useAnchoredPopover } from "./anchored-popover";

export interface ExternalDeviceMenuProps {
  anchor: HTMLElement | null;
  botName: string;
  /** When set, shows cloud-computer wake/sleep controls; otherwise shows external bot connection status. */
  hasLinkedDevice: boolean;
  deviceName?: string;
  online?: boolean;
  busy?: boolean;
  connected: boolean;
  wakeFailed?: boolean;
  signalLive?: boolean;
  checkinEveryMinutes?: number | null;
  errorMessage?: string;
  allowAvatarEdit?: boolean;
  onWake?(): void;
  onSleep?(): void;
  onOpenDevices?(): void;
  onRebind?(): void;
  onEditAvatar?(): void;
  onClose(): void;
}

/**
 * Lightweight anchored popover menu for an external bot's avatar.
 * Reuses the `.na-menu` visual grammar from the Agent session list — no modal
 * backdrop or heavy card header.
 */
export function ExternalDeviceMenu({
  anchor,
  botName,
  hasLinkedDevice,
  deviceName = "Grok 云电脑",
  online = false,
  busy = false,
  connected,
  wakeFailed = false,
  signalLive = false,
  checkinEveryMinutes = null,
  errorMessage,
  allowAvatarEdit,
  onWake,
  onSleep,
  onOpenDevices,
  onRebind,
  onEditAvatar,
  onClose,
}: ExternalDeviceMenuProps) {
  const panel = useRef<HTMLDivElement>(null);
  const open = Boolean(anchor);

  useAnchoredPopover(
    open,
    panel,
    () => anchor,
    () => [anchor],
    onClose,
    196,
    "start",
    true,
    "anchored",
  );

  useEffect(() => {
    if (!open) return;
    if (anchor && !anchor.isConnected) {
      onClose();
      return;
    }
    const onScroll = (event: Event) => {
      if (panel.current?.contains(event.target as Node)) return;
      onClose();
    };
    window.addEventListener("scroll", onScroll, true);
    return () => window.removeEventListener("scroll", onScroll, true);
  }, [open, anchor, onClose]);

  if (!open) return null;

  const headSubject = hasLinkedDevice ? deviceName : botName;
  const statusLabel = hasLinkedDevice
    ? (busy
        ? (online ? "正在休眠…" : "唤醒中…")
        : online
          ? "在线"
          : wakeFailed
            ? "唤醒失效"
            : "休眠")
    : (signalLive
        ? "实时监听"
        : checkinEveryMinutes
          ? `每 ${checkinEveryMinutes} 分钟巡检`
          : "未在监听");
  const dotTone = hasLinkedDevice
    ? (busy
        ? "is-waiting"
        : online
          ? "is-online"
          : wakeFailed
            ? "is-error"
            : "is-sleep")
    : (signalLive
        ? "is-online"
        : checkinEveryMinutes
          ? "is-online"
          : "is-sleep");

  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      anchor?.focus();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const buttons = Array.from(
      event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"),
    );
    if (!buttons.length) return;
    const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home"
      ? 0
      : event.key === "End"
        ? buttons.length - 1
        : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next]?.focus();
  };

  return (
    <div
      ref={panel}
      popover="manual"
      className="na-menu ext-device-menu"
      role="menu"
      aria-label={hasLinkedDevice ? `${botName} 设备操作` : `${botName} 连接状态`}
      tabIndex={-1}
      onKeyDown={onKeyDown}
    >
      <small className="ext-device-menu-head" title={`${headSubject} · ${statusLabel}`}>
        <span className={`ext-device-menu-dot ${dotTone}`} aria-hidden="true" />
        <span className="ext-device-menu-head-text">{`${headSubject} · ${statusLabel}`}</span>
      </small>
      {hasLinkedDevice ? (
        <>
          {online ? (
            <button
              type="button"
              role="menuitem"
              disabled={busy || !connected}
              onClick={onSleep}
            >
              {busy
                ? <Loader2 size={14} className="ext-device-menu-spin" aria-hidden="true" />
                : <Moon size={14} aria-hidden="true" />}
              <span>{busy ? "正在休眠…" : "休眠设备"}</span>
            </button>
          ) : (
            <button
              type="button"
              role="menuitem"
              disabled={busy || !connected}
              onClick={onWake}
            >
              {busy
                ? <Loader2 size={14} className="ext-device-menu-spin" aria-hidden="true" />
                : <Power size={14} aria-hidden="true" />}
              <span>{busy ? "唤醒中…" : wakeFailed ? "重新唤醒" : "唤醒设备"}</span>
            </button>
          )}
          {onOpenDevices ? (
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                onClose();
                onOpenDevices();
              }}
            >
              <Monitor size={14} aria-hidden="true" />
              <span>查看设备</span>
            </button>
          ) : null}
        </>
      ) : onRebind ? (
        <button
          type="button"
          role="menuitem"
          onClick={() => {
            onClose();
            onRebind();
          }}
        >
          <RefreshCw size={14} aria-hidden="true" />
          <span>重新配对</span>
        </button>
      ) : null}
      {allowAvatarEdit && onEditAvatar ? (
        <>
          <div className="ext-device-menu-sep" role="separator" />
          <button
            type="button"
            role="menuitem"
            disabled={busy}
            onClick={() => {
              onClose();
              onEditAvatar();
            }}
          >
            <ImageIcon size={14} aria-hidden="true" />
            <span>更换头像</span>
          </button>
        </>
      ) : null}
      {errorMessage ? (
        <>
          <div className="ext-device-menu-sep" role="separator" />
          <div className="ext-device-menu-error" role="alert">
            {errorMessage}
          </div>
        </>
      ) : null}
    </div>
  );
}
