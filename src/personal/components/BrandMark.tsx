/** NexBot is the blue plush and NexAgent the green one, without a tile, on every surface and theme.
 *  Both files come from scripts/build-nexbot-icons.mjs. */
export function BrandMark({ size = 32, agent = false }: { size?: number; agent?: boolean }) {
  return <img className="nex-brand-mark" src={`/brand/${agent ? "nexagent" : "nexbot"}-mark.webp`} width={size} height={size}
    alt={agent ? "NexAgent" : "NexBot"} draggable={false}/>;
}

/** The launch screen animates the plush eyes, so it keeps the body and eyes apart. */
export function LaunchMascot() {
  return <span className="launch-plush" role="status" aria-label="NexBot 正在启动">
    <img src="/companions/plush/blue.webp" alt="" draggable={false}/>
    <img className="launch-plush-eyes" src="/companions/plush/blue-eyes.webp" alt="" draggable={false}/>
  </span>;
}
