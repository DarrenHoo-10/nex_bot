import type { CSSProperties } from "react";

export type WorkspaceTab = "bot" | "agent" | "me";

/** Phone main navigation. Desktop uses ModeSwitch at the top of the sidebar and the account row at its foot. */
export interface WorkspaceTabsProps {
  active: WorkspaceTab;
  showAgent: boolean;
  botUnread?: number;
  agentWaiting: number;
  userName: string;
  connected: boolean;
  onSelect(tab: WorkspaceTab): void;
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
} as const;

function PlushTabMark({ variant, size }: { variant: "bot" | "agent"; size: number }) {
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
      style={{ width: size, height: size }}
      aria-hidden="true"
    >
      <img className="workspace-tab-plush-body" src={spec.body} alt="" draggable={false} />
      <img
        className="workspace-tab-plush-eyes"
        src={spec.eyes}
        alt=""
        draggable={false}
        style={eyesStyle}
      />
    </span>
  );
}

export function WorkspaceTabs({
  active,
  showAgent,
  botUnread = 0,
  agentWaiting,
  userName,
  connected,
  onSelect,
}: WorkspaceTabsProps) {
  const iconSize = 26;
  const initial = Array.from(userName.trim())[0] || "?";
  const showBotBadge = active !== "bot" && botUnread > 0;
  const showAgentBadge = active !== "agent" && agentWaiting > 0;

  return (
    <nav className="workspace-tabs workspace-tabs-bottom" aria-label="主导航" data-active={active}>
      <button
        type="button"
        className={`workspace-tab ${active === "bot" ? "is-active" : ""}`}
        data-tab="bot"
        aria-label={showBotBadge ? `Bot，${botUnread} 条未读` : "Bot"}
        aria-current={active === "bot" ? "page" : undefined}
        title="Bot"
        onClick={() => onSelect("bot")}
      >
        <span className="workspace-tab-icon">
          <PlushTabMark variant="bot" size={iconSize} />
          {showBotBadge ? (
            <span className="workspace-tab-badge">
              {botUnread > 99 ? "99+" : botUnread}
            </span>
          ) : null}
        </span>
        <span className="workspace-tab-label">Bot</span>
      </button>

      {showAgent ? (
        <button
          type="button"
          className={`workspace-tab ${active === "agent" ? "is-active" : ""}`}
          data-tab="agent"
          aria-label={showAgentBadge ? `Agent，${agentWaiting} 个需要你处理` : "Agent"}
          aria-current={active === "agent" ? "page" : undefined}
          title="Agent"
          onClick={() => onSelect("agent")}
        >
          <span className="workspace-tab-icon">
            <PlushTabMark variant="agent" size={iconSize} />
            {showAgentBadge ? (
              <span className="workspace-tab-badge" data-testid="cli-waiting">
                {agentWaiting > 99 ? "99+" : agentWaiting}
              </span>
            ) : null}
          </span>
          <span className="workspace-tab-label">Agent</span>
        </button>
      ) : null}

      <button
        type="button"
        className={`workspace-tab ${active === "me" ? "is-active" : ""}`}
        data-tab="me"
        aria-label="我的"
        aria-current={active === "me" ? "page" : undefined}
        title="我的"
        onClick={() => onSelect("me")}
      >
        <span className="workspace-tab-icon">
          <span className="workspace-tab-avatar" aria-hidden="true">
            {initial}
            <i className={connected ? "online" : "offline"} />
          </span>
        </span>
        <span className="workspace-tab-label">我的</span>
      </button>
    </nav>
  );
}
