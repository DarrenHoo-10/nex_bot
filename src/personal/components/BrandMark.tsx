import agentMark from "../assets/nexagent-mark.svg?url";

export function BrandMark({ size = 32, agent = false }: { size?: number; agent?: boolean }) {
  if (agent) return <img className="nex-brand-mark" src={agentMark} width={size} height={size} alt="NexAgent" draggable={false}/>;
  return <span className="nex-brand-icon" style={{ width: size, height: size }} role="img" aria-label="NexBot">
    <img className="is-light" src="/brand/nexbot-icon-light.webp" width={size} height={size} alt="" draggable={false}/>
    <img className="is-dark" src="/brand/nexbot-icon-dark.webp" width={size} height={size} alt="" draggable={false}/>
  </span>;
}
