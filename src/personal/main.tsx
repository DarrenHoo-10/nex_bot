import type { ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { TooltipLayer } from "./ui";
import { AgentDesktop } from "./AgentDesktop";
import { LoginGate } from "./auth";
import { api, desktop } from "./api";
import { ErrorBoundary } from "./ErrorBoundary";
// Bundled UI fonts (Tone redesign, 2026-12-16): Inter for Latin, MiSans VF for CJK.
// Both are served from the app itself in unicode-range slices; nothing is hotlinked.
import "@fontsource-variable/inter";
import "@luzixu/mi-sans";
import "./theme.css";
import { installMenuGlide } from "./ui/glide";
import { installKeepKeyboard } from "./ui/keep-keyboard";
import { installThemeSync } from "./theme-sync";
async function boot() {
 installMenuGlide();
 installKeepKeyboard();
 const render = (content: ReactNode) => createRoot(document.getElementById("root")!).render(
   <ErrorBoundary><TooltipLayer/>{content}</ErrorBoundary>
 );
 if (desktop?.platform === "win32" && desktop.floating) {
   const bridge = desktop.floating;
   const forwardSuspectedExpiry = (event: Event) => {
     const detail = (event as CustomEvent<{ loginGeneration?: number; tokenVersion?: number } | undefined>).detail;
     (bridge.expired as (version?: { loginGeneration?: number; tokenVersion?: number }) => void)(detail);
   };
   window.addEventListener("nex-auth-check-needed", forwardSuspectedExpiry);
   window.addEventListener("nex-session-expired", forwardSuspectedExpiry);
   window.addEventListener("nex-session-check", forwardSuspectedExpiry);
   document.documentElement.classList.add("nex-float-host");
   const { FloatingWorkspace } = await import("./cli-agents/FloatingWorkspace");
   render(<FloatingWorkspace bridge={bridge}/>);
   return;
 }
 installThemeSync();
 const token = new URLSearchParams(location.hash.slice(1)).get("token");
 if (token) { await api("session", { token }); history.replaceState(null, "", location.pathname); }
 render(<LoginGate><AgentDesktop/></LoginGate>);
}
void boot().catch(() => { document.getElementById("root")!.textContent = "NexBot 连接失败，请重启应用。"; });
