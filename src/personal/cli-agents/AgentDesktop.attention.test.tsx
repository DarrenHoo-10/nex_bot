// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { AgentDesktop } from "../AgentDesktop";

const api = vi.hoisted(() => vi.fn());
vi.mock("../api", async original => ({ ...await original<typeof import("../api")>(), api }));
vi.mock("../auth", () => ({ useAccount: () => ({ status: {}, logout: vi.fn() }), AccountControls: () => null }));

it.each([
  { waiting: 8, needsYou: 3, expected: 3 },
  { waiting: 8, needsYou: 0, expected: 0 },
  { waiting: 8, needsYou: undefined, expected: 8 },
  { waiting: 0, needsYou: undefined, expected: 0 },
])("renders the AgentDesktop tab badge for needsYou=$needsYou and waiting=$waiting", async ({ waiting, needsYou, expected }) => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("EventSource", class extends EventTarget { close() {} });
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  localStorage.clear();
  localStorage.setItem("nexbot.selectedAgent", "bot");
  const sync = { cursor: 1, privacyEpoch: 1, coreId: "fixture", bootId: "boot" };
  api.mockImplementation(async (path: string) => {
    if (path.startsWith("state?view=workspace")) return {
      sync, bots: [{ id: "bot", name: "主理人" }], cliAgents: { waiting, needsYou, running: 0 },
      conversations: [], approvals: [], memories: [], delegations: [], devices: [], tasks: [], onlineDevices: [],
      routines: [], occurrences: [], journal: [], dataDir: "", address: "", lanEnabled: false,
      node: { status: "", origin: "", root: "", exec: false, connected: false, unknownCalls: [] },
    };
    if (path.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
    return {};
  });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => root.render(<AgentDesktop/>));
    const tab = host.querySelector('[data-tab="agent"]')!;
    expect(tab.getAttribute("aria-label")).toBe(expected ? `Agent，${expected} 个等你处理` : "Agent");
    expect(tab.querySelector('[data-testid="cli-waiting"]')?.textContent).toBe(expected ? String(expected) : undefined);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});
