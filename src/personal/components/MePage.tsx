import { ChevronRight, LogOut, Moon, Settings, Sun } from "lucide-react";

export interface MePageProps {
  userName: string;
  connected: boolean;
  dark: boolean;
  onSettings(): void;
  onTheme(): void;
  onLogout(): void;
}

export function MePage({
  userName,
  connected,
  dark,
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

          <button type="button" className="me-menu-row" onClick={onTheme}>
            <span className="me-menu-icon" aria-hidden="true">
              {dark ? <Sun size={18} /> : <Moon size={18} />}
            </span>
            <span className="me-menu-label">
              {dark ? "切换浅色模式" : "切换深色模式"}
            </span>
            <small className="me-menu-value">{dark ? "深色" : "浅色"}</small>
          </button>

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
