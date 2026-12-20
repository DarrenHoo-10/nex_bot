// The account row at the bottom of the desktop sidebar, replacing the 我的 tab: the gear opens
// Settings, the name opens the account menu with appearance and sign-out (plan §5).
import { useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { UserNicknameQuota, UserProfile } from "../../../shared/user-profile";
import { formatNicknameQuotaHint, NicknameField } from "./NicknameField";
import { UserAvatar, useEditUserAvatar } from "./UserAvatar";
import { LogOut, Moon, Settings } from "lucide-react";
import { eventOrigin, SegmentedControl } from "../ui/motion";

export type ThemePreference = "system" | "light" | "dark";
const THEME_OPTIONS = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
] as const;

interface WorkspaceAccountProps {
  userName: string;
  nicknameQuota?: UserNicknameQuota;
  onUpdateNickname?(nickname: string): Promise<UserProfile>;
  connected: boolean;
  theme: ThemePreference;
  compact?: boolean;
  settingsSelected: boolean;
  onSettings(): void;
  onTheme(next: ThemePreference, origin?: { x: number; y: number }): void;
  onLogout(): void;
}

export function WorkspaceAccount(props: WorkspaceAccountProps) {
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const [menuEditing, setMenuEditing] = useState(false);
  const [place, setPlace] = useState<{ left: number; bottom: number }>();
  const root = useRef<HTMLElement>(null), trigger = useRef<HTMLButtonElement>(null), menu = useRef<HTMLDivElement>(null);
  const menuId = useId();
  const editAvatar = useEditUserAvatar();
  const portrait = editAvatar ? <UserAvatar/> : Array.from(props.userName.trim())[0] || "?";
  const quotaHint = formatNicknameQuotaHint(props.nicknameQuota);
  const close = (focus = true) => { setOpen(false); setMenuEditing(false); if (focus) trigger.current?.focus(); };
  const toggle = () => {
    if (open) { close(false); return; }
    const rect = trigger.current!.getBoundingClientRect();
    // Above the row; beside it when the sidebar is collapsed to a dock.
    setPlace(props.compact
      ? { left: rect.right + 8, bottom: window.innerHeight - rect.bottom }
      : { left: Math.max(8, rect.left - 4), bottom: window.innerHeight - rect.top + 8 });
    setOpen(true);
  };
  useEffect(() => {
    if (!open) return;
    menu.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    const outside = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!root.current?.contains(target) && !menu.current?.contains(target)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing || menuEditing) return;
      event.preventDefault();
      event.stopPropagation();
      close();
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape, true);
    return () => { document.removeEventListener("pointerdown", outside); document.removeEventListener("keydown", escape, true); };
  }, [open, menuEditing]);
  useEffect(() => {
    if (props.compact && editing) setEditing(false);
  }, [props.compact, editing]);
  const act = (action: () => void) => { close(false); action(); };
  // The palette variables live on the workspace stage, not on the document root.
  const host = trigger.current?.closest(".workspace-stage") ?? document.body;
  const panel = open && place ? createPortal(
    <div ref={menu} className="acct-menu" id={menuId} role="menu" aria-label="账号菜单" style={{ left: place.left, bottom: place.bottom }}
      onKeyDown={event => {
        if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        const items = [...event.currentTarget.querySelectorAll<HTMLElement>('[role="menuitem"]')];
        const index = items.indexOf(document.activeElement as HTMLElement);
        const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : (index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
        items[next]?.focus();
      }}>
      <div className="acct-head">
        {editAvatar ? (
          <button type="button" className="account-avatar acct-avatar-btn" aria-label="更换头像" title="更换头像" aria-haspopup="dialog" onClick={() => act(editAvatar)}>{portrait}</button>
        ) : (
          <span className="account-avatar" aria-hidden="true">{portrait}</span>
        )}
        <div className="acct-head-copy">
          <NicknameField
            value={props.userName}
            quota={props.nicknameQuota}
            onSave={props.onUpdateNickname}
            variant="inline"
            editing={menuEditing}
            onEditingChange={setMenuEditing}
          />
          <span>{props.connected ? "在线" : "正在重新连接…"}</span>
        </div>
      </div>
      <hr/>
      <button type="button" role="menuitem" onClick={() => act(props.onSettings)}><Settings size={16} aria-hidden="true"/><span>设置</span></button>
      <div className="acct-mode">
        <Moon size={16} aria-hidden="true"/>
        <span className="grow">外观</span>
        <SegmentedControl label="外观" options={THEME_OPTIONS} value={props.theme} onChange={(value, event) => props.onTheme(value, eventOrigin(event))}/>
      </div>
      <hr/>
      <button type="button" role="menuitem" className="is-danger" onClick={() => act(props.onLogout)}><LogOut size={16} aria-hidden="true"/><span>退出登录</span></button>
    </div>, host) : null;
  return (
    <footer className="workspace-account" ref={root} data-compact={props.compact || undefined}>
      {editing && !props.compact && props.onUpdateNickname ? (
        <div className="workspace-account-name is-editing">
          <span className="account-avatar" aria-hidden="true">{portrait}<i className={props.connected ? "online" : "offline"}/></span>
          <NicknameField
            value={props.userName}
            quota={props.nicknameQuota}
            onSave={props.onUpdateNickname}
            variant="sidebar"
            editing={true}
            onEditingChange={setEditing}
          />
        </div>
      ) : (
        <button type="button" ref={trigger} className="workspace-account-name" aria-label={`${props.userName}，账号菜单`} aria-haspopup="menu"
          aria-expanded={open} aria-controls={open ? menuId : undefined} onClick={toggle}
          onKeyDown={event => { if ((event.key === "ArrowUp" || event.key === "ArrowDown") && !open) { event.preventDefault(); toggle(); } }}>
          <span className="account-avatar" aria-hidden="true">{portrait}<i className={props.connected ? "online" : "offline"}/></span>
          {props.compact ? null : (
            <span className="workspace-account-copy">
              <strong
                className={props.onUpdateNickname ? "nickname-value is-editable" : undefined}
                title={props.onUpdateNickname ? (quotaHint ? `双击修改昵称 · ${quotaHint}` : "双击修改昵称") : undefined}
                onDoubleClick={props.onUpdateNickname ? (event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  setOpen(false);
                  setEditing(true);
                } : undefined}
              >
                {props.userName}
              </strong>
              {props.connected ? null : <small>正在重新连接…</small>}
            </span>
          )}
        </button>
      )}
      {props.compact ? null : (
        <button type="button" className="icon-button workspace-account-settings" aria-label="设置" title="设置"
          aria-current={props.settingsSelected ? "page" : undefined} onClick={props.onSettings}>
          <Settings size={17} aria-hidden="true"/>
        </button>
      )}
      {panel}
    </footer>
  );
}
