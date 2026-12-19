// Bot | Agent at the top of the persistent sidebar (desktop main navigation since 2026-12-16).
// Collapsed, it stands upright with marks only. Counts show on the mode you are not in.
// Choosing the current mode again leaves Settings or 待办 for that mode's chat, like a tab.
import { PlushTabMark } from "./WorkspaceTabs";
import { cn } from "../ui/cn";
import { SegmentedControl, type SegmentOption } from "../ui/motion";

export type WorkspaceMode = "bot" | "agent";

export function ModeSwitch({ active, botUnread, agentWaiting, compact = false, onSelect }: {
  active: WorkspaceMode;
  botUnread: number;
  agentWaiting: number;
  compact?: boolean;
  onSelect(mode: WorkspaceMode): void;
}) {
  const count = (value: number) => (value > 99 ? "99+" : String(value));
  const showBot = active !== "bot" && botUnread > 0, showAgent = active !== "agent" && agentWaiting > 0;
  const options: SegmentOption<WorkspaceMode>[] = [
    {
      value: "bot", title: compact ? "Bot" : undefined, data: { "data-tab": "bot" },
      ariaLabel: showBot ? `Bot，${botUnread} 条未读` : "Bot",
      label: <><PlushTabMark variant="bot" size={compact ? 20 : 26}/>{compact ? null : <span>Bot</span>}{showBot ? <span className="mode-badge">{compact ? "" : count(botUnread)}</span> : null}</>,
    },
    {
      value: "agent", title: compact ? "Agent" : undefined, data: { "data-tab": "agent" },
      ariaLabel: showAgent ? `Agent，${agentWaiting} 个等你处理` : "Agent",
      label: <><PlushTabMark variant="agent" size={compact ? 20 : 26}/>{compact ? null : <span>Agent</span>}{showAgent ? <span className="mode-badge" data-testid="cli-waiting">{compact ? "" : count(agentWaiting)}</span> : null}</>,
    },
  ];
  return (
    <SegmentedControl className={cn("mode-switch", compact && "is-compact")} label="切换 Bot 或 Agent" options={options}
      value={active} vertical={compact} onChange={mode => onSelect(mode)}/>
  );
}
