import { api, desktop } from "./api";
import type { IdentityStatus } from "./auth";

async function boot() {
  const floating = desktop?.platform === "win32" && desktop.floating;
  const token = !floating && new URLSearchParams(location.hash.slice(1)).get("token");
  if (token) {
    await api("session", { token });
    history.replaceState(null, "", location.pathname);
  }
  // Android installs its bridge before importing this entry. Windows first
  // subscribes to the daemon's session changes inside LoginGate.
  const initialStatus = !desktop || desktop.platform === "android"
    ? api<IdentityStatus>("auth/status").catch(() => undefined)
    : undefined;
  const { mount } = await import("./workspace-entry");
  await mount(initialStatus);
}
void boot().catch(() => { document.getElementById("root")!.textContent = "NexBot 连接失败，请重启应用。"; });
