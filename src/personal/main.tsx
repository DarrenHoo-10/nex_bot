import { createRoot } from "react-dom/client";
import { AgentDesktop } from "./AgentDesktop";
import { LoginGate } from "./auth";
import { api, desktop } from "./api";
import { ErrorBoundary } from "./ErrorBoundary";
import "./theme.css";
async function boot() {
 if (desktop?.platform === "win32" && desktop.floating) {
   const bridge = desktop.floating;
   window.addEventListener("nex-session-expired", () => bridge.expired(), { once: true });
   document.documentElement.classList.add("nex-float-host");
   const { FloatingWorkspace } = await import("./cli-agents/FloatingWorkspace");
   createRoot(document.getElementById("root")!).render(<ErrorBoundary><FloatingWorkspace bridge={bridge}/></ErrorBoundary>);
   return;
 }
 const token = new URLSearchParams(location.hash.slice(1)).get("token");
 if (token) { await api("session", { token }); history.replaceState(null, "", location.pathname); }
 createRoot(document.getElementById("root")!).render(<ErrorBoundary><LoginGate><AgentDesktop/></LoginGate></ErrorBoundary>);
}
void boot().catch(() => { document.getElementById("root")!.textContent = "NexBot 连接失败，请重启应用。"; });
