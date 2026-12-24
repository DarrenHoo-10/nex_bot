import { AgentAvatar } from "./AgentAvatar";

const NEX_AGENT = { kind: "plush", id: "green" } as const;

export function BrandMark({ size = 32, agent = false }: { size?: number; agent?: boolean }) {
  if (agent) return <span className="nex-agent-mark" role="img" aria-label="NexAgent"><AgentAvatar appearance={NEX_AGENT} size={size}/></span>;
  return <span className="nex-brand-icon" style={{ width: size, height: size }} role="img" aria-label="NexBot">
    <img className="is-light" src="/brand/nexbot-icon-light.webp" width={size} height={size} alt="" draggable={false}/>
    <img className="is-dark" src="/brand/nexbot-icon-dark.webp" width={size} height={size} alt="" draggable={false}/>
  </span>;
}

/** The launch screen uses the transparent plush layers, without the app-icon tile. */
export function LaunchMascot() {
  return <span className="launch-plush" role="status" aria-label="NexBot 正在启动">
    <img src="/companions/plush/blue.webp" alt="" draggable={false}/>
    <img className="launch-plush-eyes" src="/companions/plush/blue-eyes.webp" alt="" draggable={false}/>
  </span>;
}
