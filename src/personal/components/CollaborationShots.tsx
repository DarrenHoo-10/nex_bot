// What the work looked like before and after, on its card.
import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import type { BotCollaborationShot, BotCollaborationShots } from "../../../shared/bot-collaboration";
import { usePersistentPreview } from "../use-persistent-preview";
import { ImageLightbox, type LightboxImageItem } from "./ImageLightbox";

type Side = { shot: BotCollaborationShot; label: string };
const path = (shot: BotCollaborationShot) => `/api/cli-agents/images/${shot.id}`;

/** The two sides of one place. Something new has only the second. */
export function shotSides(place: BotCollaborationShots): Side[] {
  const sides: Side[] = [];
  if (place.before) sides.push({ shot: place.before, label: "之前" });
  if (place.after) sides.push({ shot: place.after, label: place.outdated ? "上一版" : "现在" });
  return sides;
}

/** One frame for both sides, so they line up; a very long page is cut at the bottom. */
export function shotRatio(place: BotCollaborationShots): number {
  const shot = place.after ?? place.before;
  return shot ? Math.min(2.4, Math.max(0.46, shot.width / shot.height)) : 1;
}

function Shot({ side, name, open }: { side: Side; name: string; open(): void }) {
  const button = useRef<HTMLButtonElement>(null);
  const source = usePersistentPreview(path(side.shot), button);
  const [failed, setFailed] = useState(false);
  useEffect(() => setFailed(false), [source]);
  return (
    <figure className="collab-shot">
      <button ref={button} type="button" aria-label={`${name}，${side.label}，看大图`} onClick={open}>
        {source && !failed ? <img src={source} alt="" onError={() => setFailed(true)} /> : failed ? <span>图片打不开</span> : null}
      </button>
      <figcaption>{side.label}</figcaption>
    </figure>
  );
}

export function CollaborationShots({ shots }: { shots: readonly BotCollaborationShots[] }) {
  const [all, setAll] = useState(false);
  const [viewing, setViewing] = useState<string>();
  const items = useMemo<LightboxImageItem[]>(() => shots.flatMap((place) => shotSides(place).map(({ shot, label }) => {
    const name = `${place.name} · ${label}`;
    return { key: shot.id, previewUrl: path(shot), url: path(shot), copyUrl: path(shot), name: `${name}.png`, alt: name, caption: name };
  })), [shots]);
  const index = items.findIndex((item) => item.key === viewing);
  const visible = all ? shots : shots.slice(0, 1);
  return (
    <div className="collab-shots">
      {visible.map((place) => {
        const sides = shotSides(place);
        const ratio = shotRatio(place);
        return (
          <section key={place.name} aria-label={place.name} data-wide={ratio > 1 ? "1" : undefined} data-single={sides.length === 1 ? "1" : undefined} style={{ "--shot-ratio": ratio } as CSSProperties}>
            <h4>{place.name}</h4>
            <div>{sides.map((side) => <Shot key={side.shot.id} side={side} name={place.name} open={() => setViewing(side.shot.id)} />)}</div>
          </section>
        );
      })}
      {!all && shots.length > 1 ? <button type="button" className="collab-shots-more" onClick={() => setAll(true)}>还有 {shots.length - 1} 处</button> : null}
      {index >= 0 ? <ImageLightbox items={items} initialIndex={index} onClose={() => setViewing(undefined)} /> : null}
    </div>
  );
}
