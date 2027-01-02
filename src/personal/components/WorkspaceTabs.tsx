import type { UserNicknameQuota, UserProfile } from "../../../shared/user-profile";
import { NicknameField } from "./NicknameField";
import { UserAvatar, useEditUserAvatar } from "./UserAvatar";
import { useEffect, useRef, type CSSProperties, type ReactNode } from "react";
import { ChevronLeft, Plus } from "lucide-react";
import { PhoneDock } from "./PhoneDock";
import { QuickMenu, type QuickAction } from "./QuickMenu";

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
  quickActions?: readonly QuickAction[];
  onQuickAction?(action: QuickAction): void;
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
  quickActions,
  onQuickAction,
}: WorkspaceTabsProps) {
  const lastWorkspace = useRef<"bot" | "agent">("bot");
  useEffect(() => {
    if (active === "bot" || active === "agent") {
      lastWorkspace.current = active;
    }
  }, [active]);
  const canEdit = useEditUserAvatar();
  const iconSize = 26;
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
        active === "me" ? <strong className="workspace-top-heading">我的</strong>
          : <span className="workspace-top-inline" aria-hidden="true">{active === "agent" ? "Agent" : "Bot"}</span>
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
          {showAgent ? (
            <PhoneDock<"bot" | "agent">
              value={active}
              onSelect={onSelect}
              create={quickActions && onQuickAction ? <QuickMenu actions={quickActions} onAction={onQuickAction}/> : null}
              accessory={tray}
              tabs={[
                { value: "bot", label: "Bot", icon: <PlushTabMark variant="bot" size={iconSize} />, badge: showBotBadge ? (botUnread > 99 ? "99+" : String(botUnread)) : undefined, ariaLabel: showBotBadge ? `Bot，${botUnread} 条未读` : "Bot" },
                { value: "agent", label: "Agent", icon: <PlushTabMark variant="agent" size={iconSize} />, badge: showAgentBadge ? (agentWaiting > 99 ? "99+" : String(agentWaiting)) : undefined, badgeTestId: "cli-waiting", ariaLabel: showAgentBadge ? `Agent，${agentWaiting} 个等你处理` : "Agent" },
              ]}
            />
          ) : tray}
        </div>
      ) : null}
    </nav>
  );
}
