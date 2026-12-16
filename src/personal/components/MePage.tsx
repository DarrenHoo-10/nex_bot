import { ChevronRight, LogOut, Moon, Settings } from "lucide-react";
import { eventOrigin, SegmentedControl } from "../ui/motion";
import type { ThemePreference } from "./WorkspaceAccount";

export interface MePageProps {
  userName: string;
  connected: boolean;
  theme: ThemePreference;
  onSettings(): void;
  onTheme(next: ThemePreference, origin?: { x: number; y: number }): void;
  onLogout(): void;
}

const THEME_OPTIONS = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
] as const;

/** Phones keep 我的 as a tab; desktop has the same actions in the sidebar's account menu. */
export function MePage({
  userName,
  connected,
  theme,
  onSettings,
  onTheme,
  onLogout,
}: MePageProps) {
  const initial = Array.from(userName.trim())[0] || "?";

  return (
    <div className="me-page">
      <div className="me-page-inner">
        <section className="me-profile-card" aria-label="账号信息">
          <span className="account-avatar me-avatar" aria-hidden="true">
            {initial}
            <i className={connected ? "online" : "offline"} />
          </span>
          <div className="me-profile-meta">
            <strong>{userName}</strong>
            <span>{connected ? "在线" : "正在重新连接…"}</span>
          </div>
        </section>

        <section className="me-menu-card" aria-label="账号操作">
          <button type="button" className="me-menu-row" onClick={onSettings}>
            <span className="me-menu-icon" aria-hidden="true">
              <Settings size={18} />
            </span>
            <span className="me-menu-label">设置</span>
            <ChevronRight size={16} className="me-menu-chevron" aria-hidden="true" />
          </button>

          <div className="me-menu-row me-menu-appearance">
            <span className="me-menu-icon" aria-hidden="true">
              <Moon size={18} />
            </span>
            <span className="me-menu-label">外观</span>
            <SegmentedControl label="外观" options={THEME_OPTIONS} value={theme} onChange={(value, event) => onTheme(value, eventOrigin(event))} />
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
            <span className="me-menu-label">退出当前账号</span>
          </button>
        </section>
      </div>
    </div>
  );
}
