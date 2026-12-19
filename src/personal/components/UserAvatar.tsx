import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { customAvatarUrl, type UserAppearance, type UserAvatarPreference } from "../../../shared/personal-appearance";

const fallback: UserAppearance = { kind: "preset", id: "shades" };
const AccountAvatar = createContext<{ preference?: UserAvatarPreference; motion: boolean; edit?: () => void }>({ motion: false });
export function useEditUserAvatar() { return useContext(AccountAvatar).edit; }

export function UserAvatarProvider({ preference, motion, edit, children }: {
  preference?: UserAvatarPreference; motion: boolean; edit(): void; children: ReactNode;
}) {
  const [reduce] = useState(() => globalThis.matchMedia?.("(prefers-reduced-motion: reduce)"));
  const [still, setStill] = useState(() => reduce?.matches || typeof document === "undefined" || document.hidden);
  useEffect(() => {
    const update = () => setStill(reduce?.matches || document.hidden);
    reduce?.addEventListener("change", update);
    document.addEventListener("visibilitychange", update);
    return () => {
      reduce?.removeEventListener("change", update);
      document.removeEventListener("visibilitychange", update);
    };
  }, [reduce]);
  return <AccountAvatar.Provider value={{ preference, motion: motion && !still, edit: preference ? edit : undefined }}>
    {children}
  </AccountAvatar.Provider>;
}

// Drawing an animated image to canvas selects its poster frame, without converting the stored file.
function StillPortrait({ src, failed }: { src: string; failed(): void }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const image = new Image();
    image.onload = () => {
      const target = canvas.current;
      if (!target) return;
      const side = Math.min(image.naturalWidth, image.naturalHeight);
      target.width = target.height = Math.min(side, Math.ceil(target.clientWidth * devicePixelRatio) || 144);
      target.getContext("2d")?.drawImage(image, (image.naturalWidth - side) / 2, (image.naturalHeight - side) / 2,
        side, side, 0, 0, target.width, target.height);
    };
    image.onerror = failed;
    image.src = src;
    return () => { image.onload = image.onerror = null; };
  }, [src, failed]);
  return <canvas ref={canvas}/>;
}

export function UserAvatar({ size, appearance, animated }: { size?: number; appearance?: UserAppearance; animated?: boolean }) {
  const { preference, motion } = useContext(AccountAvatar);
  const selected = appearance ?? preference?.appearance ?? fallback;
  const playing = motion && animated !== false;
  const [failedId, setFailedId] = useState("");
  const failed = useCallback(() => setFailedId(selected.id), [selected.id]);
  const look = selected.id === failedId ? fallback : selected;
  const style = { width: size ?? "100%", height: size ?? "100%" };
  if (look.kind === "custom") {
    const src = customAvatarUrl(look.id);
    return <span aria-hidden="true" className="user-portrait user-photo" style={style}>
      {playing ? <img src={src} alt="" draggable={false} onError={failed}/> : <StillPortrait src={src} failed={failed}/>}
    </span>;
  }
  const src = `/companions/plush/user-${look.id}.webp`;
  return <span aria-hidden="true" className="user-portrait" style={style}>
    <img src={src} alt="" draggable={false} onError={failed}/>
    {playing && <span key={look.id} className="portrait-motion"
      style={{ backgroundImage: `url("/companions/plush/motion-${look.id}.webp")` }}/>}
  </span>;
}

export function UserAvatarPreview({ appearance }: { appearance: UserAppearance }) {
  const { motion } = useContext(AccountAvatar);
  const [replay, setReplay] = useState(0);
  const portrait = <UserAvatar key={replay} appearance={appearance} size={158}/>;
  if (!motion || appearance.kind !== "preset") return portrait;
  return <button type="button" className="portrait-replay" aria-label="重播头像动效" title="重播头像动效"
    onClick={() => setReplay(value => value + 1)}>
    {portrait}
  </button>;
}
