import { createContext, useContext, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { desktop } from "../api";
import { COMPANION_KEYS, Plush } from "./HomeCompanions";
import { leaveStage, useMobileAuth } from "./auth-handoff";

type Step = "entry" | "email" | "password" | "register" | "phone" | "waiting" | "newid" | "bind" | "nickname";
interface Presentation { step: Step; busy: boolean }
const Stage = createContext<((state: Presentation) => void) | null>(null);

export function useAuthStep(step: Step | null, busy: boolean) {
  const show = useContext(Stage);
  useLayoutEffect(() => {
    if (step) show?.({ step, busy });
  }, [show, step, busy]);
  return !!show;
}

// x coordinates are fractions of the viewport. Vertical offsets and key sizes
// are relative to the blue companion's scale in the approved 390px layout.
interface Pose {
  blue: [number, number, number];
  green: [number, number, number, number];
  enter: [number, number, number];
  command: [number, number, number, number];
  prompt: [number, number, number, number];
  center: number;
}
const identity: Pose = {
  blue: [.355, .86, 3], green: [.67, .8, -12, -5], enter: [.37, 55, .96],
  command: [.145, -76, .74, -12], prompt: [.855, -72, .74, 12], center: .5,
};
const entry: Pose = {
  blue: [.42, .89, -2], green: [.655, .74, -30, 5.5], enter: [.435, 56, .98],
  command: [.16, -80, .76, -11], prompt: [.86, 28, .78, 9], center: .51,
};
const poses: Record<Step, Pose> = {
  entry, email: { ...entry, blue: [.42, .94, -2], green: [.655, .78, -30, 5.5], center: .52 },
  password: {
    blue: [.455, .94, 1.5], green: [.745, .62, -42, 7], enter: [.47, 56, .96],
    command: [.15, -62, .72, -15], prompt: [.86, 22, .62, 14], center: .5,
  },
  register: {
    blue: [.38, .82, -1.5], green: [.635, .74, -10, 4], enter: [.395, 52, .94],
    command: [.135, -44, .66, -12], prompt: [.87, 16, .66, 10], center: .46,
  },
  phone: {
    blue: [.36, .84, -3], green: [.665, .84, -12, -3.5], enter: [.375, 55, .96],
    command: [.14, -66, .7, -12], prompt: [.865, -58, .82, 11], center: .5,
  },
  waiting: {
    blue: [.35, .88, -3], green: [.68, .86, -28, 4], enter: [.365, 56, .98],
    command: [.16, -82, .8, -10], prompt: [.86, 32, .78, 10], center: .5,
  },
  newid: identity, bind: identity,
  nickname: {
    blue: [.415, .95, -1], green: [.675, .8, -28, -4], enter: [.435, 56, .98],
    command: [.15, -78, .76, -11], prompt: [.865, 30, .76, 9], center: .51,
  },
};

function arrange(scene: HTMLElement, step: Step) {
  const width = scene.clientWidth, height = scene.clientHeight;
  if (!width || !height) return;
  const top = parseFloat(getComputedStyle(scene).paddingTop);
  const room = Math.max(0, height - top);
  const place = (name: string, x: number, y: number, scale: number, tilt = 0) => {
    scene.style.setProperty("--" + name, `translate3d(${width * x}px, ${y}px, 0) scale(${scale}) rotate(${tilt}deg)`);
  };
  if (scene.hasAttribute("data-launch")) {
    const size = Math.min(width / 390, height / 844);
    const y = height * .43;
    place("blue", .5, y - 2 * size, .98 * size, -1);
    place("green", .62, y - 26 * size, .52 * size, 8);
    place("enter", .5, y + 88 * size, .94 * size);
    place("command", .18, height * .255, .86 * size, -12);
    place("prompt", .83, height * .525, .86 * size, 10);
    return;
  }
  if (scene.hasAttribute("data-compact")) {
    const scale = Math.min(width / 390, (room + 8) / 86);
    const peek = step === "register" ? Math.min(.35, .37 * scale) : .39 * scale;
    const y = height - 30 * scale;
    place("blue", .425, y, peek, -2);
    place("green", .585, y - 2 * scale, peek * .92, 5);
    place("enter", .43, height + 14, .42);
    place("command", .16, top + 16, .42, -14);
    place("prompt", .84, top + 18, .42, 14);
    return;
  }
  const { blue, green, enter, command, prompt, center } = poses[step];
  const scale = step === "register" ? Math.min(width / 390, room / 190, .84) : Math.min(width / 390, room / 260, 1.06);
  const b = blue[1] * scale;
  const y = Math.min(top + room * center, height - 18 - (enter[1] + 46) * b);
  place("blue", blue[0], y, b, blue[2]);
  place("green", green[0], y + green[2] * b, green[1] * scale, green[3]);
  place("enter", enter[0], y + enter[1] * b, enter[2] * b);
  place("command", command[0], y + command[1] * b, command[2] * b, command[3]);
  place("prompt", prompt[0], y + prompt[1] * b, prompt[2] * b, prompt[3]);
}

function Companions({ step, launch }: { step: Step; launch: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const scene = ref.current!;
    const screen = scene.parentElement!;
    const host = screen.closest("dialog") ?? screen;
    const viewport = window.visualViewport;
    const visibility = () => screen.toggleAttribute("data-paused", document.hidden);
    visibility();
    document.addEventListener("visibilitychange", visibility);
    let fullHeight = innerHeight;
    const resize = () => {
      if (viewport && viewport.scale > 1) return;
      const height = viewport?.height || innerHeight;
      fullHeight = Math.max(fullHeight, innerHeight);
      const compact = height < 560 || height < fullHeight * .78;
      scene.toggleAttribute("data-compact", compact);
      scene.toggleAttribute("data-short", height < 445);
      host.style.setProperty("--duo-height", height + "px");
      host.style.setProperty("--duo-offset", (viewport?.offsetTop || 0) + "px");
    };
    resize();
    window.addEventListener("resize", resize);
    viewport?.addEventListener("resize", resize);
    viewport?.addEventListener("scroll", resize);
    return () => {
      leaveStage(scene);
      document.removeEventListener("visibilitychange", visibility);
      screen.removeAttribute("data-paused");
      screen.style.removeProperty("--duo-y");
      window.removeEventListener("resize", resize);
      viewport?.removeEventListener("resize", resize);
      viewport?.removeEventListener("scroll", resize);
      host.style.removeProperty("--duo-height");
      host.style.removeProperty("--duo-offset");
    };
  }, []);
  useLayoutEffect(() => {
    const scene = ref.current!;
    const layout = () => {
      if (!scene.offsetHeight) return;
      arrange(scene, step);
      scene.parentElement!.style.setProperty("--duo-y", (scene.offsetHeight + (launch ? 28 : 0)) + "px");
    };
    layout();
    const observer = new ResizeObserver(layout);
    observer.observe(scene);
    return () => observer.disconnect();
  }, [step, launch]);
  return <div ref={ref} className="duo-scene" data-step={step} data-launch={launch || undefined} aria-hidden="true">
    <span className="duo-enter"><img src={COMPANION_KEYS.enterLight} alt=""/></span>
    <img className="duo-command" src={COMPANION_KEYS.commandKey} alt=""/>
    <img className="duo-prompt" src={COMPANION_KEYS.promptKey} alt=""/>
    <span className="home-green"><Plush agent compact/></span>
    <span className="home-blue"><Plush compact/></span>
    <span className="duo-wordmark">NexBot</span>
  </div>;
}

export function DuoAuthStage({ nickname, saving, children }: { nickname?: boolean; saving?: boolean; children: ReactNode }) {
  const mobile = useMobileAuth() && (!desktop || !!nickname);
  const [launch, setLaunch] = useState(() => mobile && !nickname && !matchMedia("(prefers-reduced-motion: reduce)").matches);
  useLayoutEffect(() => {
    if (!launch) return;
    if (!mobile) { setLaunch(false); return; }
    let timer: number;
    const advance = () => {
      clearTimeout(timer);
      if (!document.hidden) timer = window.setTimeout(() => setLaunch(false), 900);
    };
    advance();
    document.addEventListener("visibilitychange", advance);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", advance);
    };
  }, [launch, mobile]);
  const [state, setState] = useState<Presentation>();
  const step = nickname ? "nickname" : state?.step;
  const busy = mobile && (saving || state?.busy);
  const card = useRef<HTMLElement>(null);
  const previous = useRef<Step | undefined>(undefined);
  useLayoutEffect(() => {
    if (!mobile || !step || launch) return;
    const panel = card.current!;
    const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
    const first = !previous.current;
    const changed = first || previous.current !== step;
    previous.current = step;
    if (!changed) return;
    const opacity = first ? 0 : .35;
    panel.animate?.(reduced ? [{ opacity }, { opacity: 1 }] : [
      { opacity, transform: "translateY(10px)" }, { opacity: 1, transform: "none" },
    ], { duration: reduced ? 180 : 280, easing: "ease-out" });
    // Never open the keyboard for the initial method, including SMS-only servers.
    if (first && !nickname) return;
    panel.scrollTop = 0;
    const field = panel.querySelector<HTMLInputElement>('input:not([type="hidden"])');
    const heading = panel.querySelector("h1");
    if (!field && heading) heading.tabIndex = -1;
    (field ?? heading)?.focus({ preventScroll: true });
    if (nickname) field?.select();
  }, [mobile, nickname, step, launch]);
  useLayoutEffect(() => {
    if (!busy) return;
    const panel = card.current!;
    // Reject edits before paint. Controlled fields also reject non-cancellable
    // input events (e.g. composition) without disabling the active IME target.
    const freeze = (event: Event) => event.preventDefault();
    panel.addEventListener("beforeinput", freeze);
    return () => panel.removeEventListener("beforeinput", freeze);
  }, [busy]);
  return <Stage.Provider value={mobile ? setState : null}>
    {mobile && <Companions step={step ?? "entry"} launch={launch}/>}
    <section ref={card} className="login-card" aria-label={nickname ? "设置昵称" : undefined}
      inert={launch || undefined} aria-busy={busy || undefined} data-keep-keyboard={mobile || undefined}>
      {children}
    </section>
    {mobile && launch && <button type="button" className="duo-skip" aria-label="继续" onClick={() => setLaunch(false)}/>}
  </Stage.Provider>;
}
