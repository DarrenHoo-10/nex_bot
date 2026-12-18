import mark from "../assets/nexbot-mark.svg?url";
import agentMark from "../assets/nexagent-mark.svg?url";
/**
 * NexBot's mark. From 40px up it is the plush app icon (light and dark art, picked by the
 * theme in CSS); below that the flat vector of the same silhouette. `agent` is NexAgent's green mark.
 */
export function BrandMark({ size = 32, agent = false }: { size?: number; agent?: boolean }) {
  if (agent || size < 40) return <img className="nex-brand-mark" src={agent ? agentMark : mark} width={size} height={size} alt={agent ? "NexAgent" : "NexBot"} draggable={false}/>;
  return <span className="nex-brand-icon" style={{ width: size, height: size }} role="img" aria-label="NexBot">
    <img className="is-light" src="/brand/nexbot-icon-light.webp" width={size} height={size} alt="" draggable={false}/>
    <img className="is-dark" src="/brand/nexbot-icon-dark.webp" width={size} height={size} alt="" draggable={false}/>
  </span>;
}
