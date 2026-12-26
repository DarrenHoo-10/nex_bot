// @vitest-environment happy-dom
import { readFileSync } from "node:fs";
import path from "node:path";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { UserProfile } from "../../shared/user-profile";
import type { State } from "./api";

const fixture = vi.hoisted(() => ({ api: vi.fn(), desktop: undefined as undefined | { mode: string } }));
vi.mock("./api", async (original) => ({
  ...await original<typeof import("./api")>(),
  api: fixture.api,
  get desktop() { return fixture.desktop; },
}));
vi.mock("../../shared/html-preview", async (original) => {
  const actual = await original<typeof import("../../shared/html-preview")>();
  return { ...actual, htmlPreviewParts: vi.fn(actual.htmlPreviewParts) };
});

import { AgentDesktop } from "./AgentDesktop";
import { AccountControls, LoginGate, useAccount } from "./auth";
import { WorkspaceAccount } from "./components/WorkspaceAccount";
import { WorkspaceTabs } from "./components/WorkspaceTabs";

let root: Root, host: HTMLDivElement;
const sseSources: FakeEventSource[] = [];

class FakeEventSource {
  onerror: ((event: Event) => void) | null = null;
  onopen: ((event: Event) => void) | null = null;
  readyState = 0;
  private listeners = new Map<string, (event: Event) => void>();
  constructor(public url: string) { sseSources.push(this); }
  addEventListener(type: string, listener: (event: Event) => void) { this.listeners.set(type, listener); }
  close() {}
  emit(type: string, data: unknown) { this.listeners.get(type)?.(new MessageEvent(type, { data: JSON.stringify(data) })); }
}

class FakeResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

beforeEach(() => {
  sseSources.length = 0;
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("EventSource", FakeEventSource);
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  if (typeof URL.createObjectURL !== "function") URL.createObjectURL = () => "blob:preview";
  if (typeof URL.revokeObjectURL !== "function") URL.revokeObjectURL = () => {};
  localStorage.clear();
  history.replaceState(null, "", "/");
  fixture.desktop = undefined;
  fixture.api.mockReset();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("inline nickname display and editing", () => {
  it("shows user nickname right of mobile top-left avatar and saves on double-click", async () => {
    const onSelect = vi.fn();
    let currentName = "alice";
    let quota = { used: 0, limit: 3, remaining: 3, resetAt: null as number | null, window: "month" as const };
    const onUpdateNickname = vi.fn(async (nickname: string): Promise<UserProfile> => {
      currentName = nickname;
      quota = { used: 1, limit: 3, remaining: 2, resetAt: null, window: "month" };
      return { nickname, isCustom: true, version: 2, quota };
    });

    const renderTabs = () => act(async () => root.render(createElement(WorkspaceTabs, {
      active: "bot",
      showAgent: true,
      agentWaiting: 0,
      userName: currentName,
      nicknameQuota: quota,
      onUpdateNickname,
      connected: true,
      onSelect,
    })));

    await renderTabs();
    const topUser = host.querySelector(".workspace-top-user")!;
    expect(topUser).not.toBeNull();
    const nameEl = topUser.querySelector<HTMLElement>(".nickname-value")!;
    expect(nameEl.textContent).toBe("alice");

    // Double-click enters inline edit without triggering tab switch.
    await act(async () => {
      nameEl.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, cancelable: true }));
    });
    expect(onSelect).not.toHaveBeenCalled();

    const input = host.querySelector<HTMLInputElement>("input.nickname-input")!;
    expect(input).not.toBeNull();
    expect(host.querySelector(".nickname-feedback")?.textContent).toContain("本月还可修改 3 次");

    await act(async () => {
      setInputValue(input, "小爱");
      host.querySelector<HTMLFormElement>("form.nickname-editor")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });

    expect(onUpdateNickname).toHaveBeenCalledWith("小爱");
    await renderTabs();
    expect(host.querySelector<HTMLElement>(".workspace-top-user .nickname-value")?.textContent).toBe("小爱");
  });

  it("edits nickname on single click without opening account menu, and opens menu only from avatar", async () => {
    const onUpdateNickname = vi.fn(async (nickname: string): Promise<UserProfile> => ({
      nickname,
      isCustom: true,
      version: 2,
      quota: { used: 1, limit: 3, remaining: 2, resetAt: null, window: "month" },
    }));

    await act(async () => root.render(createElement(WorkspaceAccount, {
      userName: "darren",
      nicknameQuota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
      onUpdateNickname,
      connected: true,
      theme: "system",
      settingsSelected: false,
      onSettings: vi.fn(),
      onTheme: vi.fn(),
      onLogout: vi.fn(),
    })));

    // Clicking empty space in the account row neither opens the menu nor edits the nickname.
    const rowEl = host.querySelector<HTMLElement>(".workspace-account-name")!;
    expect(rowEl.tagName).toBe("DIV");
    await act(async () => {
      rowEl.click();
    });
    expect(document.querySelector(".acct-menu")).toBeNull();
    expect(host.querySelector("input.nickname-input")).toBeNull();

    // Single-clicking the name edits inline without opening the account menu popup.
    const nameEl = host.querySelector<HTMLElement>(".workspace-account-copy strong")!;
    expect(nameEl.textContent).toBe("darren");
    await act(async () => {
      nameEl.click();
    });

    const input = host.querySelector<HTMLInputElement>("input.nickname-input")!;
    expect(input).not.toBeNull();
    // Ensure input is never nested inside a <button>.
    expect(input.closest("button")).toBeNull();
    // Account menu popover stays closed while editing inline.
    expect(document.querySelector(".acct-menu")).toBeNull();

    await act(async () => {
      setInputValue(input, "大仁");
      host.querySelector<HTMLFormElement>("form.nickname-editor")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(onUpdateNickname).toHaveBeenCalledWith("大仁");
    expect(document.querySelector(".acct-menu")).toBeNull();

    // Only clicking the avatar opens the account menu popup.
    const avatarBtn = host.querySelector<HTMLButtonElement>("button.workspace-account-avatar")!;
    expect(avatarBtn).not.toBeNull();
    await act(async () => {
      avatarBtn.click();
    });
    expect(document.querySelector(".acct-menu")).not.toBeNull();

    // Clicking the name while the menu is open closes the menu and starts inline editing.
    const nameAgain = host.querySelector<HTMLElement>(".workspace-account-copy strong")!;
    await act(async () => {
      nameAgain.click();
    });
    expect(document.querySelector(".acct-menu")).toBeNull();
    expect(host.querySelector<HTMLInputElement>("input.nickname-input")).not.toBeNull();
  });

  it("updates AccountControls immediately and shows clear error + quota when rate-limited", async () => {
    fixture.api.mockImplementation(async (route: string, body?: { nickname?: string }) => {
      if (route === "auth/status") {
        return {
          authenticated: true,
          initialized: true,
          canInitialize: false,
          coreId: "core-1",
          sessionId: "sess-1",
          account: {
            displayName: "alice",
            nickname: "alice",
            nicknameIsCustom: false,
            nicknameVersion: 1,
            nicknameQuota: { used: 2, limit: 3, remaining: 1, resetAt: null, window: "month" },
          },
        };
      }
      if (route === "user/nickname" && body?.nickname === "阿丽") {
        return {
          nickname: "阿丽",
          isCustom: true,
          version: 2,
          quota: { used: 3, limit: 3, remaining: 0, resetAt: Date.UTC(2027, 0, 20), window: "month" },
        };
      }
      if (route === "user/nickname") {
        throw Object.assign(new Error("每月最多修改 3 次昵称，本月次数已用完"), {
          status: 429,
          code: "nickname_rate_limited",
          quota: { used: 3, limit: 3, remaining: 0, resetAt: Date.UTC(2027, 0, 20), window: "month" },
        });
      }
      return {};
    });

    await act(async () => root.render(createElement(LoginGate, { children: createElement(AccountControls) })));

    expect(host.querySelector(".ds-account-meta button")).toBeNull();
    expect(host.querySelector(".ds-account-name")?.textContent).toBe("alice");
    expect(host.querySelector(".nickname-quota-line")?.textContent).toContain("本月还可修改 1 次");

    // 3rd change succeeds and immediately updates AccountControls without page reload.
    await act(async () => {
      host.querySelector(".ds-account-name")!.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, cancelable: true }));
    });
    const input1 = host.querySelector<HTMLInputElement>("input.nickname-input")!;
    await act(async () => {
      setInputValue(input1, "阿丽");
      host.querySelector<HTMLFormElement>("form.nickname-editor")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });

    expect(host.querySelector(".ds-account-name")?.textContent).toBe("阿丽");
    expect(host.querySelector(".nickname-quota-line")?.textContent).toContain("本月修改次数已用完");

    // 4th attempt displays clear server rate-limit error.
    await act(async () => {
      host.querySelector(".ds-account-name")!.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, cancelable: true }));
    });
    const input2 = host.querySelector<HTMLInputElement>("input.nickname-input")!;
    await act(async () => {
      setInputValue(input2, "再改一次");
      host.querySelector<HTMLFormElement>("form.nickname-editor")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });

    expect(host.querySelector('[role="alert"]')?.textContent).toContain("每月最多修改 3 次");
    expect(host.querySelector<HTMLInputElement>("input.nickname-input")).not.toBeNull();
  });

  it("syncs AccountControls immediately when another device updates userProfile via state/SSE", async () => {
    fixture.api.mockResolvedValue({
      authenticated: true,
      initialized: true,
      canInitialize: false,
      coreId: "core-1",
      sessionId: "sess-1",
      account: {
        displayName: "alice",
        nickname: "alice",
        nicknameIsCustom: false,
        nicknameVersion: 1,
        nicknameQuota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
      },
    });

    let pushProfile: ((profile: UserProfile) => void) | undefined;
    function SyncHarness() {
      const { syncUserProfile } = useAccount();
      pushProfile = syncUserProfile;
      return createElement(AccountControls);
    }

    await act(async () => root.render(createElement(LoginGate, { children: createElement(SyncHarness) })));
    expect(host.querySelector(".ds-account-name")?.textContent).toBe("alice");
    expect(host.querySelector(".nickname-quota-line")?.textContent).toContain("本月还可修改 3 次");

    await act(async () => {
      pushProfile?.({
        nickname: "同步后的昵称",
        isCustom: true,
        version: 2,
        quota: { used: 1, limit: 3, remaining: 2, resetAt: null, window: "month" },
      });
    });

    expect(host.querySelector(".ds-account-name")?.textContent).toBe("同步后的昵称");
    expect(host.querySelector(".nickname-quota-line")?.textContent).toContain("本月还可修改 2 次");
    // Only the initial auth/status call ran; SSE/state sync updated AccountControls locally.
    expect(fixture.api).toHaveBeenCalledTimes(1);
  });

  it("drives real AgentDesktop SSE/state userProfile reload into LoginGate Account Context and AccountControls", async () => {
    await import("./panels");
    vi.useFakeTimers();
    history.replaceState(null, "", "/?settings=account");
    localStorage.setItem("nexbot.selectedAgent", "agent");

    let currentState: State = {
      sync: { cursor: 1, privacyEpoch: 1, coreId: "core-1", bootId: "boot-1" },
      bots: [{ id: "agent", name: "Fixture", instructions: "" }],
      conversations: [],
      approvals: [],
      memories: [],
      delegations: [],
      devices: [],
      tasks: [],
      onlineDevices: [],
      routines: [],
      occurrences: [],
      journal: [],
      dataDir: "",
      address: "",
      lanEnabled: false,
      userProfile: {
        nickname: "alice",
        isCustom: false,
        version: 1,
        quota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
      },
      node: { status: "", origin: "", root: "", exec: false, connected: false, unknownCalls: [] },
    };

    fixture.api.mockImplementation(async (route: string) => {
      if (route === "auth/status") {
        return {
          authenticated: true,
          initialized: true,
          canInitialize: false,
          coreId: "core-1",
          sessionId: "sess-1",
          account: {
            displayName: "alice",
            nickname: "alice",
            nicknameIsCustom: false,
            nicknameVersion: 1,
            nicknameQuota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
          },
        };
      }
      if (route.startsWith("state?view=workspace")) return currentState;
      if (route.startsWith("agents/messages")) return { sync: currentState.sync, messages: [], streaming: [], hasMore: false };
      if (route === "clients") return { sessions: [] };
      if (route === "account/methods") return { email: "alice@example.com", phone: "", google: false, apple: false, canBind: false, available: [] };
      return {};
    });

    await act(async () => {
      root.render(createElement(LoginGate, { children: createElement(AgentDesktop) }));
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20);
    });

    // Open Settings -> 账号与登录设备 inside the real AgentDesktop.
    const settingsBtn = host.querySelector<HTMLButtonElement>("button.workspace-account-settings")!;
    expect(settingsBtn).not.toBeNull();
    await act(async () => {
      settingsBtn.click();
    });
    const accountTab = [...host.querySelectorAll<HTMLButtonElement>(".preferences-nav button")].find((el) => el.textContent?.includes("账号与登录设备"))!;
    expect(accountTab).not.toBeNull();
    await act(async () => {
      accountTab.click();
    });

    expect(sseSources.length).toBeGreaterThanOrEqual(1);
    expect(host.querySelector(".workspace-account-copy strong")?.textContent).toBe("alice");
    expect(host.querySelector(".ds-account-name")?.textContent).toBe("alice");
    expect(host.querySelector(".nickname-quota-line")?.textContent).toContain("本月还可修改 3 次");

    const authCallsBefore = fixture.api.mock.calls.filter(([route]) => route === "auth/status").length;

    // Simulate another device updating the nickname: Core advances cursor and emits SSE change.
    currentState = {
      ...currentState,
      sync: { ...currentState.sync, cursor: 2 },
      userProfile: {
        nickname: "远端同步名",
        isCustom: true,
        version: 2,
        quota: { used: 1, limit: 3, remaining: 2, resetAt: null, window: "month" },
      },
    };

    await act(async () => {
      sseSources[sseSources.length - 1]!.emit("change", currentState.sync);
      await vi.advanceTimersByTimeAsync(200);
    });

    // Real AgentDesktop state reload synced into LoginGate Account Context -> AccountControls & WorkspaceAccount.
    expect(host.querySelector(".workspace-account-copy strong")?.textContent).toBe("远端同步名");
    expect(host.querySelector(".ds-account-name")?.textContent).toBe("远端同步名");
    expect(host.querySelector(".nickname-quota-line")?.textContent).toContain("本月还可修改 2 次");
    expect(fixture.api.mock.calls.filter(([route]) => route === "auth/status").length).toBe(authCallsBefore);
  });

  it("keeps Mac ContactsList WorkspaceAccountTrigger opening popover only from avatar and single-click editing name", () => {
    const swiftPath = path.resolve(process.cwd(), "apps/apple/NexBotMac/ContactsList.swift");
    const source = readFileSync(swiftPath, "utf8").replace(/\r\n/g, "\n");
    const start = source.indexOf("private struct WorkspaceAccountTrigger: View");
    const end = source.indexOf("// MARK: - Sidebar Buttons & Rows", start);
    expect(start).toBeGreaterThan(-1);
    expect(end).toBeGreaterThan(start);
    const triggerSource = source.slice(start, end);
    expect(triggerSource).not.toContain(".onTapGesture");
    expect(triggerSource.match(/Button\(action:\s*action\)/g)).toHaveLength(1);
    expect(triggerSource).toContain("Button(action: action) {\n                UserAvatar(");
    expect(triggerSource).toContain("EditableNicknameView(");
    expect(triggerSource).toContain("tapCount: 1");
    expect(triggerSource).not.toContain("Color.clear");
  });

  it("avoids negative horizontal margin on sidebar editable nickname that triggers premature ellipsis", () => {
    const cssPath = path.resolve(process.cwd(), "src/personal/motion.css");
    const css = readFileSync(cssPath, "utf8").replace(/\r\n/g, "\n");
    const copyRule = css.match(/\.rk-workspace\s+\.workspace-account-copy\s*\{[^}]*\}/)?.[0] ?? "";
    const editableRule = css.match(/\.rk-workspace\s+\.workspace-account-copy\s+strong\.is-editable\s*\{[^}]*\}/)?.[0] ?? "";
    expect(copyRule).toContain("grid-template-columns: minmax(0, 1fr)");
    expect(editableRule).toContain("padding: 2px 5px");
    expect(editableRule).not.toMatch(/margin\s*:[^;]*-/);
  });
});
