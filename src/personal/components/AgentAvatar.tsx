import { useEffect, useState, type CSSProperties } from "react";
import { plushArt, plushEyes } from "../../../shared/plush-art";
import type { RecordRow } from "../api";
import { appearanceOf, customAvatarUrl, firstCreatedBotId, type Appearance, type CompanionState } from "../avatars/appearance";
import { EXTERNAL_BOT_AVATARS } from "./external-bot-avatars";

/** A reply in progress uses the same portrait as the transcript, without a second status badge. */
export function ThinkingAvatar({ appearance, size }: { appearance: Appearance; size: number }) {
  const tint = appearance.kind === "plush" ? plushArt[appearance.id].tint : "var(--muted-foreground)";
  return <span className="thinking-avatar" aria-hidden="true" style={{ "--thinking-tint": tint } as CSSProperties}>
    <AgentAvatar appearance={appearance} size={size} state="thinking" animate showBadge={false}/>
  </span>;
}

export function AgentAvatar({ bot, allBots, size = 36, large, working, state, appearance, animate = false, podium = false, showBadge = true }: {
  bot?: RecordRow; allBots?: RecordRow[]; size?: number; large?: boolean; working?: boolean;
  state?: CompanionState; appearance?: Appearance; animate?: boolean; podium?: boolean; showBadge?: boolean;
}) {
  const look = appearance ?? appearanceOf(bot, firstCreatedBotId(allBots));
  const status = state ?? (working ? "working" : "idle");
  const dimension = large ? Math.max(64, size) : size;
  const [visible, setVisible] = useState(!document.hidden);
  useEffect(() => {
    if (!animate) return;
    const change = () => setVisible(!document.hidden);
    change();
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  }, [animate]);
  const style = { width: dimension, height: dimension };
  const badge = showBadge && status !== "idle" && <i className={`companion-badge state-${status}`}/>;
  if (look.kind === "custom") return <span className="agent-glyph custom-avatar" data-avatar={look.id} data-state={status} style={style} aria-hidden="true">
    <span className="custom-avatar-frame"><img className="custom-avatar-image" src={customAvatarUrl(look.id)} alt="" draggable={false}/></span>{badge}
  </span>;
  if (look.kind === "external") return <span className={`agent-glyph external-bot-avatar is-${look.id}`} data-avatar={`external-${look.id}`} data-state={status} style={style} aria-hidden="true">
    <span className="external-bot-avatar-frame"><img className="external-bot-avatar-img" src={EXTERNAL_BOT_AVATARS[look.id]} alt="" draggable={false}/></span>{badge}
  </span>;

  const { x, y, width, tilt } = plushArt[look.id];
  const eyes = { left: `${x}%`, top: `${y}%`, width: `${dimension <= 36 ? width * 1.11 : width}%`, "--tilt": `${tilt}deg` } as CSSProperties;
  return <span className="agent-glyph plush-avatar" data-avatar={look.id} data-state={status} data-small={dimension <= 48}
    data-animate={animate && visible ? "on" : "off"} data-podium={podium} style={style} aria-hidden="true">
    {podium && <span className="plush-key"><img src="/companions/plush/enter-light.webp" alt="" draggable={false}/></span>}
    <span className="plush-body">
      <img src={`/companions/plush/${look.id}.webp`} alt="" draggable={false}/>
      <span className="plush-eyes" style={eyes}>
        <span className="plush-gaze"><img src={`/companions/plush/${plushEyes(look.id)}.webp`} alt="" draggable={false}/></span>
      </span>
    </span>
    {!podium && badge}
  </span>;
}
