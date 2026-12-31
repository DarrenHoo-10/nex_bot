import { clearActivity, showActivity } from "./activity.js";
import { clearMemory, showMemory } from "./memory.js";

const byId = id => document.getElementById(id);
let active = "";

function clear() {
  clearActivity();
  clearMemory();
  active = "";
  byId("activity").hidden = true;
  byId("memory").hidden = true;
  byId("notice").hidden = true;
}

function navigate(account) {
  const memory = location.hash === "#memory";
  const key = memory ? "memory" : "users";
  if (document.hidden || active === key) return;
  clear();
  active = key;
  byId("usersLink").removeAttribute("aria-current");
  byId("memoryLink").removeAttribute("aria-current");
  byId(key+"Link").setAttribute("aria-current","page");
  byId("memory").hidden = !memory;
  byId("activity").hidden = memory;
  document.title = "NexBot · " + (memory ? "记忆模型" : "用户概览");
  if (memory) void showMemory(account);
  else void showActivity();
}

// Keep account names out of URLs, history state, and access logs.
byId("userRows").addEventListener("click", event => {
  const button = event.target.closest("button[data-memory-handle]");
  if (!button) return;
  history.pushState(null, "", "#memory");
  navigate({handle:button.dataset.memoryHandle, days:button.dataset.days});
  window.scrollTo(0,0);
});

window.addEventListener("hashchange", () => navigate());
window.addEventListener("admin-access-ended", clear);
window.addEventListener("pagehide", clear);
window.addEventListener("pageshow", () => navigate());
document.addEventListener("visibilitychange", () => {
  if (document.hidden) clear();
  else navigate();
});
navigate();
