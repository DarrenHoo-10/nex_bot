import { desktop } from "../api";
import { usePhoneWidth } from "../cli-agents/use-phone-width";

export function useMobileAuth() {
  usePhoneWidth();
  return isMobileAuthViewport();
}

export function isMobileAuthViewport() {
  return desktop ? desktop.platform === "android" : window.matchMedia?.("(max-width: 720px)").matches ?? window.innerWidth <= 720;
}

const SPRING = "cubic-bezier(.22,1.08,.36,1)";

function visibleTarget(selector: string) {
  const target = document.querySelector<HTMLElement>(selector);
  const rect = target?.getBoundingClientRect();
  return rect && rect.width && rect.height && rect.right > 0 && rect.left < innerWidth
    && rect.bottom > 0 && rect.top < innerHeight ? rect : null;
}

/** Called during layout cleanup, before React removes the source dialog.
 * Carry only decoration across the commit, never a form or a credential. */
export function leaveStage(scene: HTMLElement) {
  if (document.hidden || !scene.animate || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const origin = scene.getBoundingClientRect();
  if (!origin.width || !origin.height) return;
  const fromNickname = scene.dataset.step === "nickname";
  const art = scene.cloneNode(true) as HTMLElement;
  // Resolve the current theme before the dialog (and its CSS variables) goes away.
  const screen = scene.parentElement!;
  const sky = getComputedStyle(screen).backgroundImage;
  const skyHeight = screen.clientHeight;
  const positions = Array.from(scene.children, node => getComputedStyle(node).transform);
  queueMicrotask(() => {
    if (scene.isConnected || document.hidden) return;
    const nickname = document.querySelector<HTMLElement>('.duo-scene[data-step="nickname"]');
    if (nickname && !fromNickname) {
      // The dialog and the signed-in main are different DOM roots.
      Array.from(nickname.children).forEach((node, index) => {
        const start = positions[index];
        if (!start || start === "none") return;
        node.animate([{ transform: start }, { transform: getComputedStyle(node).transform }], { duration: 460, easing: SPRING });
        if (node.matches(".home-blue, .home-green")) {
          node.querySelector(".home-plush")?.animate([
            { translate: "0 0" }, { translate: "0 -16px", offset: .32 }, { translate: "0 0" },
          ], { duration: 500 });
        }
      });
      return;
    }
    const workspace = document.querySelector("[data-auth-workspace]");
    if (!workspace) return; // Closed, logged out or crossed the desktop breakpoint.
    art.classList.add("duo-departure");
    Object.assign(art.style, { top: origin.top + "px", left: origin.left + "px", width: origin.width + "px", height: origin.height + "px" });
    art.style.setProperty("--duo-backdrop", sky);
    art.style.setProperty("--duo-backdrop-height", skyHeight + "px");
    document.body.append(art);
    const motions = Array.from(art.children, (node, index) => {
      const start = positions[index];
      if (!node.matches(".home-blue, .home-green")) {
        return node.animate([{ transform: start }, { transform: start, opacity: 0 }], { duration: 190, fill: "forwards" }).finished;
      }
      const blue = node.matches(".home-blue");
      const jump = node.animate([{ transform: start }, { transform: "translateY(-14px) " + start },
        { transform: start }], { duration: 200, easing: "ease-out" });
      // Look once at touchdown. Never wait for workspace data or delay navigation.
      return jump.finished.then(() => {
        const target = blue
          ? visibleTarget(fromNickname ? ".assistant-switch-trigger .agent-glyph" : ".assistant-contact-row .contact-item > .agent-glyph")
          : !fromNickname && visibleTarget('.workspace-tab[data-tab="agent"] .workspace-tab-plush');
        const x = target ? target.left + target.width / 2 - origin.left : origin.width * .78;
        const y = target ? target.top + target.height / 2 - origin.top : 20;
        const scale = target ? target.width / (blue ? 160 : 152) : .3;
        const end = target || !blue ? `translate(${x}px, ${y}px) scale(${scale}) rotate(${target ? 0 : 14}deg)` : start;
        const timing = { duration: target ? 360 : 220, fill: "forwards" as const };
        node.animate([{ opacity: 1, offset: target ? .56 : 0 }, { opacity: 0 }], timing);
        return node.animate([{ transform: start }, { transform: end }],
          { ...timing, easing: "cubic-bezier(.16,1,.3,1)" }).finished;
      });
    });
    void Promise.allSettled(motions).then(() => art.remove());
  });
}
