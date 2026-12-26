import type { UserNicknameQuota, UserProfile } from "../../../shared/user-profile";
import { NicknameField } from "./NicknameField";
import { UserAvatar, useEditUserAvatar } from "./UserAvatar";
import { useRef, type CSSProperties, type ReactNode } from "react";
import { ChevronLeft, Plus } from "lucide-react";

export type WorkspaceTab = "bot" | "agent" | "me";

/** Phone main navigation (iOS-style top bar: avatar | Bot/Agent | +). Desktop uses ModeSwitch in the sidebar. */
export interface WorkspaceTabsProps {
  active: WorkspaceTab;
  hidden?: boolean;
  showAgent: boolean;
  botUnread?: number;
  agentWaiting: number;
  /** Hide the Agent tab numeric badge while the floating waiting tray is displayed. */
  hideAgentBadge?: boolean;
  userName: string;
  nicknameQuota?: UserNicknameQuota;
  onUpdateNickname?(nickname: string): Promise<UserProfile>;
  connected: boolean;
  onSelect(tab: WorkspaceTab): void;
  onCreate?(): void;
  createLabel?: string;
  /** Floating "等你处理" tray rendered directly above the mobile switcher. */
  tray?: ReactNode;
}

const PLUSH_SPECS = {
  bot: {
    body: "/companions/plush/blue.webp",
    eyes: "/companions/plush/blue-eyes.webp",
    x: 41.4,
    y: 54.2,
    width: 46.6,
    tilt: -9.4,
  },
  agent: {
    body: "/companions/plush/green.webp",
    eyes: "/companions/plush/green-eyes.webp",
    x: 45.53,
    y: 50.27,
    width: 46.7,
    tilt: 8.6,
  },
  me: {
    body: "/companions/plush/me.webp",
    eyes: "/companions/plush/blue-eyes.webp",
    x: 50,
    y: 54,
    width: 45.5,
    tilt: 0,
  },
} as const;

export function PlushTabMark({ variant, size }: { variant: WorkspaceTab; size: number }) {
  const spec = PLUSH_SPECS[variant];
  const eyesStyle = {
    left: `${spec.x}%`,
    top: `${spec.y}%`,
    width: `${spec.width}%`,
    transform: `translate(-50%, -50%) rotate(${spec.tilt}deg)`,
  } as CSSProperties;

  return (
    <span
      className="workspace-tab-plush"
      style={{ width: `var(--tab-plush-size, ${size}px)`, height: `var(--tab-plush-size, ${size}px)` }}
      aria-hidden="true"
    >
      <img className="workspace-tab-plush-body" src={spec.body} alt="" draggable={false} decoding="sync" />
      <img
        className="workspace-tab-plush-eyes"
        src={spec.eyes}
        alt=""
        draggable={false}
        decoding="sync"
        style={eyesStyle}
      />
    </span>
  );
}

export function WorkspaceTabs({
  active,
  hidden,
  showAgent,
  botUnread = 0,
  agentWaiting,
  hideAgentBadge = false,
  userName,
  nicknameQuota,
  onUpdateNickname,
  connected,
  onSelect,
  onCreate,
  createLabel = "新建",
  tray,
}: WorkspaceTabsProps) {
  const lastWorkspace = useRef<"bot" | "agent">("bot");
  if (active === "bot" || active === "agent") {
    lastWorkspace.current = active;
  }
  const canEdit = useEditUserAvatar();
  const iconSize = 28;
  const showBotBadge = active !== "bot" && botUnread > 0;
  const showAgentBadge = active !== "agent" && !hideAgentBadge && agentWaiting > 0;

  return (
    <nav hidden={hidden} className="workspace-tabs workspace-tabs-top" aria-label="主导航" data-active={active}>
      {active === "me" ? (
        <button
          type="button"
          className="workspace-top-avatar is-active"
          data-tab="me"
          aria-label="返回工作区"
          aria-current="page"
          onClick={() => onSelect(lastWorkspace.current)}
        >
          <ChevronLeft size={21} aria-hidden="true" />
        </button>
      ) : (
        <div className="workspace-top-user">
          <button
            type="button"
            className="workspace-top-avatar"
            data-tab="me"
            aria-label="我的"
            onClick={() => onSelect("me")}
          >
            <span className="account-avatar workspace-top-avatar-disc" aria-hidden="true">
              {canEdit ? <UserAvatar/> : Array.from(userName.trim())[0] || "?"}
              <i className={connected ? "online" : "offline"} />
            </span>
          </button>
          <NicknameField
            value={userName}
            quota={nicknameQuota}
            onSave={onUpdateNickname}
            variant="topbar"
            className="workspace-top-nickname"
          />
        </div>
      )}

      {showAgent ? (
        active === "me" ? <strong className="workspace-top-heading">我的</strong> : null
      ) : (
        <div className="workspace-top-title">
          <PlushTabMark variant="bot" size={24} />
          <strong>NexBot</strong>
        </div>
      )}

      {onCreate && active !== "me" ? (
        <button
          type="button"
          className="workspace-top-action"
          aria-label={createLabel}
          title={createLabel}
          onClick={onCreate}
        >
          <Plus size={21} aria-hidden="true" />
        </button>
      ) : (
        <span className="workspace-top-spacer" aria-hidden="true" />
      )}

      {(showAgent || tray) && active !== "me" ? (
        <div className="workspace-bottom-dock">
          {tray}
          {showAgent ? (
            <div className="workspace-top-switch" role="group" aria-label="切换 Bot 或 Agent">
              <button
                type="button"
                className={`workspace-tab ${active === "bot" ? "is-active" : ""}`}
                data-tab="bot"
                aria-label={showBotBadge ? `Bot，${botUnread} 条未读` : "Bot"}
                aria-current={active === "bot" ? "page" : undefined}
                onClick={() => onSelect("bot")}
              >
                <span className="workspace-tab-icon">
                  <PlushTabMark variant="bot" size={iconSize} />
                </span>
                <span className="workspace-tab-label">Bot</span>
                {showBotBadge ? (
                  <span className="workspace-tab-badge">
                    {botUnread > 99 ? "99+" : botUnread}
                  </span>
                ) : null}
              </button>

              <button
                type="button"
                className={`workspace-tab ${active === "agent" ? "is-active" : ""}`}
                data-tab="agent"
                aria-label={showAgentBadge ? `Agent，${agentWaiting} 个等你处理` : "Agent"}
                aria-current={active === "agent" ? "page" : undefined}
                onClick={() => onSelect("agent")}
              >
                <span className="workspace-tab-icon">
                  <PlushTabMark variant="agent" size={iconSize} />
                </span>
                <span className="workspace-tab-label">Agent</span>
                {showAgentBadge ? (
                  <span className="workspace-tab-badge" data-testid="cli-waiting">
                    {agentWaiting > 99 ? "99+" : agentWaiting}
                  </span>
                ) : null}
              </button>
            </div>
          ) : null}
        </div>
      ) : null}
    </nav>
  );
}
