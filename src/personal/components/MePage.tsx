import { useEffect } from "react";
import { UserAvatar, useEditUserAvatar } from "./UserAvatar";
import { BarChart3, ChevronRight, Cpu, LogOut, Moon, Plug, Settings } from "lucide-react";
import type { SettingsCategory } from "../panels";
import { eventOrigin, SegmentedControl } from "../ui/motion";
import type { ThemePreference } from "./WorkspaceAccount";

export interface MePageProps {
  userName: string;
  connected: boolean;
  onlineDevices?: number;
  theme: ThemePreference;
  asSheet?: boolean;
  onSettings(category?: SettingsCategory): void;
  onTheme(next: ThemePreference, origin?: { x: number; y: number }): void;
  onLogout(): void;
  onClose?(): void;
}

const THEME_OPTIONS = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
] as const;

const SHEET_THEME_OPTIONS = [
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
  { value: "system", label: "自动" },
] as const;

/** Phone account sheet (or full-page fallback); desktop uses the sidebar account menu. */
export function MePage({
  userName,
  connected,
  onlineDevices = 0,
  theme,
  asSheet = false,
  onSettings,
  onTheme,
  onLogout,
  onClose,
}: MePageProps) {
  const editAvatar = useEditUserAvatar();
  const profile = <span className="account-avatar me-avatar" aria-hidden="true">
    {editAvatar ? <UserAvatar/> : Array.from(userName.trim())[0] || "?"}
    <i className={connected ? "online" : "offline"} />
  </span>;

  useEffect(() => {
    if (!asSheet || !onClose) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [asSheet, onClose]);

  const content = (
    <div className="me-page-inner">
      <div className="me-profile-card">
        {editAvatar ? <button className="me-edit-avatar" type="button" aria-label="更换我的头像" aria-haspopup="dialog"
          onClick={editAvatar}>{profile}</button> : profile}
        <button className="me-account-details" type="button" aria-label="账号与登录设备" onClick={() => onSettings("account")}>
          <span className="me-profile-meta">
            <strong>{userName}</strong>
            <span>{connected ? "在线 · 账号与登录设备" : "正在重新连接…"}</span>
          </span>
          <ChevronRight size={16} className="me-menu-chevron" aria-hidden="true" />
        </button>
      </div>

      <section className="me-menu-card" aria-label="常用功能">
        <button type="button" className="me-menu-row" onClick={() => onSettings("devices")}>
          <span className="me-menu-icon" aria-hidden="true">
            <Cpu size={18} />
          </span>
          <span className="me-menu-label">设备</span>
          {onlineDevices > 0 ? <span className="me-menu-value">{onlineDevices} 台在线</span> : null}
          <ChevronRight size={16} className="me-menu-chevron" aria-hidden="true" />
        </button>

        <button type="button" className="me-menu-row" onClick={() => onSettings("stats")}>
          <span className="me-menu-icon" aria-hidden="true">
            <BarChart3 size={18} />
          </span>
          <span className="me-menu-label">用量统计</span>
          <ChevronRight size={16} className="me-menu-chevron" aria-hidden="true" />
        </button>

        <button type="button" className="me-menu-row" onClick={() => onSettings("connectors")}>
          <span className="me-menu-icon" aria-hidden="true">
            <Plug size={18} />
          </span>
          <span className="me-menu-label">连接器</span>
          <ChevronRight size={16} className="me-menu-chevron" aria-hidden="true" />
        </button>

        <button type="button" className="me-menu-row" onClick={() => onSettings()}>
          <span className="me-menu-icon" aria-hidden="true">
            <Settings size={18} />
          </span>
          <span className="me-menu-label">设置</span>
          <ChevronRight size={16} className="me-menu-chevron" aria-hidden="true" />
        </button>
      </section>

      <section className="me-menu-card" aria-label="账号操作">
        <div className="me-menu-row me-menu-appearance">
          <span className="me-menu-icon" aria-hidden="true">
            <Moon size={18} />
          </span>
          <span className="me-menu-label">外观</span>
          <SegmentedControl
            label="外观"
            options={asSheet ? SHEET_THEME_OPTIONS : THEME_OPTIONS}
            value={theme}
            onChange={(value, event) => onTheme(value, eventOrigin(event))}
          />
        </div>

        <div className="me-menu-divider" role="separator" />

        <button
          type="button"
          className="me-menu-row me-menu-danger"
          onClick={onLogout}
        >
          <span className="me-menu-icon" aria-hidden="true">
            <LogOut size={18} />
          </span>
          <span className="me-menu-label">退出登录</span>
        </button>
      </section>
    </div>
  );

  if (asSheet) {
    return (
      <div
        className="me-sheet-backdrop"
        onClick={(event) => {
          if (event.target === event.currentTarget) onClose?.();
        }}
      >
        <div className="me-sheet" role="dialog" aria-modal="true" aria-label="账号与快捷入口">
          <span className="me-sheet-grabber" aria-hidden="true" />
          {content}
        </div>
      </div>
    );
  }

  return <div className="me-page">{content}</div>;
}
