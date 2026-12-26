// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

const fixture = vi.hoisted(() => ({
  api: vi.fn(),
  desktop: undefined as undefined | {
    mode: string;
    openExternal?: ReturnType<typeof vi.fn>;
    checkSessionAuth?: ReturnType<typeof vi.fn>;
    stopDevice?: ReturnType<typeof vi.fn>;
    forgetLogin?: ReturnType<typeof vi.fn>;
    onSessionChanged?: (cb: (snap: { loginGeneration: number; tokenVersion: number; state?: string }) => void) => () => void;
  },
}));
vi.mock("./api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./api")>();
  return {
    ...actual,
    api: fixture.api,
    get desktop() { return fixture.desktop; },
  };
});
import { resetSessionAuthVersion, updateSessionAuthVersion } from "./api";
import { AccountControls, LoginGate, useAccount } from "./auth";
import { UserAvatarProvider } from "./components/UserAvatar";

let root: Root, host: HTMLDivElement;
beforeAll(async () => { await import("./HomePage"); });
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: true, json: async () => ({}) }));
  history.replaceState(null, "", "/");
  resetSessionAuthVersion();
  fixture.desktop = undefined;
  fixture.api.mockReset().mockResolvedValue({ authenticated: true, initialized: true });
  host = document.createElement("div"); document.body.append(host); root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); vi.useRealTimers(); });
const render = () => act(async () => root.render(createElement(LoginGate, { children: createElement("textarea", { "aria-label": "草稿", defaultValue: "未发送的消息" }) })));
async function navigate(hash: string) {
  await act(async () => { history.pushState(null, "", hash); window.dispatchEvent(new HashChangeEvent("hashchange")); });
}

it("consumes the startup status once and verifies the session again on expiry", async () => {
  const initialStatus = Promise.resolve({ authenticated: true, initialized: true, coreId: "core", sessionId: "one", canInitialize: false });
  await act(async () => root.render(createElement(LoginGate, { initialStatus, children: "workspace" })));
  expect(host.textContent).toContain("workspace");
  expect(fixture.api).not.toHaveBeenCalled();
  await act(async () => window.dispatchEvent(new Event("nex-session-expired")));
  expect(fixture.api.mock.calls.map(([route]) => route)).toEqual(["auth/status"]);
});

it("falls back to a fresh status when the startup check failed", async () => {
  await act(async () => root.render(createElement(LoginGate, { initialStatus: Promise.resolve(undefined), children: "workspace" })));
  expect(host.textContent).toContain("workspace");
  expect(fixture.api.mock.calls.map(([route]) => route)).toEqual(["auth/status"]);
});

it("opens the account picker directly from the settings portrait without a second action", async () => {
  const edit = vi.fn();
  await act(async () => root.render(createElement(UserAvatarProvider, {
    preference: { appearance: { kind: "preset", id: "shades" }, version: 1, animated: true },
    edit, motion: true, children: createElement(AccountControls),
  })));
  const portrait = host.querySelector<HTMLButtonElement>("button.account-avatar")!;
  expect(portrait.getAttribute("aria-haspopup")).toBe("dialog");
  expect(host.querySelector(".ds-account-meta button")).toBeNull();
  await act(async () => portrait.click());
  expect(edit).toHaveBeenCalledTimes(1);
});

it("returns home without logout and restores the same draft when reentering the workspace", async () => {
  await render();
  const draft = host.querySelector("textarea")!;
  draft.value = "继续编辑的草稿";
  await navigate("#home");
  expect(host.querySelector(".home")).not.toBeNull();
  expect(draft.parentElement!.style.display).toBe("none");
  expect(host.querySelector(".login-form")).toBeNull();
  expect(host.querySelector('.home-nav-actions a')?.getAttribute("href")).toBe("#workspace");
  expect(host.querySelector('.home-nav a[href="#features"], .home-nav a[href="#platforms"]')).toBeNull();
  expect(host.querySelector('.home-cta a[href="#platforms"]')).not.toBeNull();
  expect(host.querySelector('.home-cta a[href="#workspace"]')).not.toBeNull();
  await navigate("#platforms");
  expect(host.querySelector(".home")).not.toBeNull();
  await navigate("#workspace");
  expect(host.querySelector(".home")).toBeNull();
  expect(host.querySelector("textarea")).toBe(draft);
  expect(draft.value).toBe("继续编辑的草稿");
  expect(draft.parentElement!.style.display).toBe("contents");
  expect(fixture.api.mock.calls.map(([route]) => route)).toEqual(["auth/status"]);
});
it("restores an authenticated homepage after refresh and still checks session expiry", async () => {
  history.replaceState(null, "", "/#platforms");
  await render();
  expect(host.querySelector(".home")).not.toBeNull();
  fixture.api.mockResolvedValue({ authenticated: false, initialized: true });
  await act(async () => window.dispatchEvent(new Event("nex-session-expired")));
  expect(host.querySelector("textarea")).toBeNull();
  expect(host.querySelector(".login-form")).not.toBeNull();
});
it("checks every five minutes while visible and coalesces rapid foreground events", async () => {
  vi.useFakeTimers();
  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  try {
    await render();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
      document.dispatchEvent(new Event("visibilitychange"));
      window.dispatchEvent(new Event("online"));
    });
    expect(fixture.api).toHaveBeenCalledTimes(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(270_000); });
    expect(fixture.api).toHaveBeenCalledTimes(2);
    visibility.mockReturnValue("hidden");
    await act(async () => { await vi.advanceTimersByTimeAsync(300_000); });
    expect(fixture.api).toHaveBeenCalledTimes(2);
  } finally {
    visibility.mockRestore();
  }
});

it("keeps the workspace during a transient check failure and tears it down on revocation", async () => {
  vi.useFakeTimers();
  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  try {
    await render();
    const draft = host.querySelector("textarea");
    fixture.api.mockRejectedValueOnce(new Error("Network unavailable"));
    await act(async () => { await vi.advanceTimersByTimeAsync(300_000); });
    expect(fixture.api).toHaveBeenCalledTimes(2);
    expect(host.querySelector("textarea")).toBe(draft);
    await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
    expect(fixture.api).toHaveBeenCalledTimes(3);
    expect(host.querySelector("textarea")).toBe(draft);
    fixture.api.mockResolvedValue({ authenticated: false, initialized: true });
    await act(async () => window.dispatchEvent(new Event("nex-session-expired")));
    expect(host.querySelector("textarea")).toBeNull();
    expect(host.querySelector(".login-form")).not.toBeNull();
  } finally {
    visibility.mockRestore();
  }
});

it("confirms concurrent HTTP denials once without losing a valid draft, but always honors revocation", async () => {
  await render();
  const draft = host.querySelector("textarea")!;
  draft.value = "临时草稿";
  let complete!: (value: unknown) => void;
  fixture.api.mockImplementationOnce(() => new Promise(resolve => { complete = resolve; }));
  await act(async () => {
    window.dispatchEvent(new Event("nex-session-check"));
    window.dispatchEvent(new Event("nex-session-check"));
  });
  expect(fixture.api).toHaveBeenCalledTimes(2);
  expect(host.querySelector("textarea")).toBe(draft);
  await act(async () => complete({ authenticated: true, initialized: true }));
  expect(host.querySelector("textarea")).toBe(draft);
  expect(draft.value).toBe("临时草稿");
  fixture.api.mockResolvedValue({ authenticated: false, initialized: true });
  await act(async () => window.dispatchEvent(new Event("nex-session-check")));
  expect(host.querySelector("textarea")).toBeNull();
});

it("locks the same workspace until a failed denial check can be verified", async () => {
  vi.useFakeTimers();
  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  try {
    await render();
    const draft = host.querySelector("textarea")!;
    fixture.api.mockRejectedValueOnce(new Error("Network unavailable"));
    await act(async () => window.dispatchEvent(new Event("nex-session-check")));
    expect(host.querySelector("textarea")).toBe(draft);
    expect(draft.parentElement!.style.display).toBe("none");
    await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
    expect(host.querySelector("textarea")).toBe(draft);
    expect(draft.parentElement!.style.display).toBe("contents");
  } finally { visibility.mockRestore(); }
});

it("keeps native client shells in their workspace even with a homepage fragment", async () => {
  fixture.desktop = { mode: "client" };
  history.replaceState(null, "", "/#home");
  await render();
  expect(host.querySelector(".home")).toBeNull();
  expect(host.querySelector("textarea")?.parentElement!.style.display).toBe("contents");
});

it("uses manifest downloads for all four clients and keeps source links out of the homepage", async () => {
  const downloads = Object.fromEntries(["windows", "android", "mac", "ios"].map((platform, index) => [platform, {
    version: `1.2.${index}`, url: `https://downloads.example.test/${platform}`, publishedAt: "2026-10-25T12:00:00Z",
  }]));
  vi.mocked(fetch).mockResolvedValue({ ok: true, json: async () => downloads } as Response);
  history.replaceState(null, "", "/#home");
  await render();
  for (const [platform, { url, version }] of Object.entries(downloads)) {
    const card = host.querySelector(`.home-platforms [data-platform="${platform}"]`);
    expect(card?.textContent).toContain(version);
    expect(card?.querySelector("a")?.getAttribute("href")).toBe(url);
  }
  expect(host.querySelectorAll(".home-primary [data-platform]")).toHaveLength(1);
  expect(host.querySelectorAll(".home-others [data-platform]")).toHaveLength(3);
  expect(host.querySelector('.home-downloads a[href="#workspace"]')).toBeNull();
  expect(host.textContent).not.toContain("需从源码构建");
  expect(host.querySelector('a[href*="tree/main/apps/apple"]')).toBeNull();
});

it("lands a scanned iPhone link on both regional stores without promoting the unsigned IPA", async () => {
  vi.stubGlobal("navigator", { userAgent: "iPhone", platform: "iPhone", maxTouchPoints: 5 });
  const ios = { version: "1.2.3", url: "/unsigned.ipa", testFlightUrl: "https://testflight.apple.com/join/example", appStoreUrl: "https://apps.apple.com/app/id123" };
  vi.mocked(fetch).mockResolvedValue({ ok: true, json: async () => ({ ios }) } as Response);
  history.replaceState(null, "", "/#platforms");
  const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
  try {
    await render();
    expect(scroll.mock.contexts).toContain(host.querySelector("#platforms"));
  } finally { scroll.mockRestore(); }
  const card = host.querySelector('.home-primary [data-platform="ios"]');
  expect(card?.textContent).toContain("当前设备");
  expect(card?.querySelector(`a[href="${ios.testFlightUrl}"]`)?.textContent).toContain("中国大陆区1.2.3 预览版");
  expect(card?.querySelector(`a[href="${ios.appStoreUrl}"]`)?.textContent).toContain("其他地区正式版");
  expect(host.querySelector('.home-phone,a[href="/unsigned.ipa"]')).toBeNull();
});

it("keeps web login in the header and hero, separate from the installer and mobile QR", async () => {
  vi.stubGlobal("navigator", { userAgent: "Windows NT 10.0", platform: "Win32", maxTouchPoints: 0 });
  fixture.api.mockResolvedValue({ authenticated: false, initialized: true });
  const windows = { version: "1.2.3", name: "NexBot-1.2.3-x64-Client-Setup.exe", size: 154183014, url: "https://downloads.example.test/setup?signature=temporary" };
  vi.mocked(fetch).mockResolvedValue({ ok: true, json: async () => ({ windows }) } as Response);
  await render();
  const card = host.querySelector('.home-primary [data-platform="windows"]');
  expect(card?.textContent).toContain("147 MB");
  expect(card?.querySelector("a")?.getAttribute("href")).toBe(windows.url);
  expect(card?.querySelector("details")?.open).toBe(false);
  expect(host.querySelector(".home-phone svg title")?.textContent).toBe("手机端下载二维码");
  expect(host.querySelector('.home-nav-actions a[href="#login"]')).not.toBeNull();
  expect(host.querySelector('.home-cta a[href="#login"]')).not.toBeNull();
  expect(host.querySelector('.home-downloads a[href="#login"]')).toBeNull();
  expect(host.querySelectorAll('.home-others a[href$="/releases"]')).toHaveLength(3);
});

it("opens the standalone registration page from the homepage and defaults to email on both screens", async () => {
  fixture.api.mockImplementation(async route => route === "client/identity"
    ? { loginMethods: ["sms", "password", "browser:google", "browser:apple"] }
    : { authenticated: false, initialized: true });
  await render();
  expect(host.querySelector(".home-nav-actions a[href='#register']")).not.toBeNull();
  expect(host.querySelector(".login-signup a")?.getAttribute("href")).toBe("#register");
  await navigate("#register");
  expect(host.querySelector(".registration-screen h1")?.textContent).toBe("注册 NexBot");
  expect(host.querySelector(".login-tabs [aria-pressed=true]")?.textContent).toBe("邮箱");
  expect(host.querySelector(".login-signup a")?.getAttribute("href")).toBe("#login");
  await navigate("#login");
  expect(host.querySelector(".registration-screen")).toBeNull();
  expect(host.querySelector(".home-auth .login-tabs [aria-pressed=true]")?.textContent).toBe("邮箱");
});

it("keeps registration inside the desktop fallback and returns only the email to login", async () => {
  const openExternal = vi.fn();
  fixture.desktop = { mode: "client", openExternal };
  fixture.api.mockImplementation(async route => {
    if (route === "client/identity") return { loginMethods: ["password"] };
    if (route === "auth/register") return { status: "registered" };
    return { authenticated: false, initialized: true };
  });
  await render();
  expect(host.querySelector(".login-signup a")?.getAttribute("href")).toBe("#register");
  await navigate("#register");
  const field = (name: string) => host.querySelector<HTMLInputElement>(`input[name="${name}"]`)!;
  field("email").value = "new@example.test";
  field("displayName").value = "新用户";
  field("code").value = "123456";
  field("password").value = "synthetic-password";
  await act(async () => host.querySelector<HTMLFormElement>(".login-form")!.requestSubmit());
  expect(host.querySelector("h1")?.textContent).toBe("注册成功");
  await navigate("#login");
  expect(field("email").value).toBe("new@example.test");
  expect(field("password").value).toBe("");
  expect(field("code")).toBeNull();
  expect(openExternal).not.toHaveBeenCalled();
});

it("focuses the email input when the login dialog opens instead of leaving focus on the close button (U7)", async () => {
  let resolveMethods!: (value: { loginMethods: string[] }) => void;
  const methodsPromise = new Promise<{ loginMethods: string[] }>((resolve) => { resolveMethods = resolve; });
  fixture.api.mockImplementation((route: string) => {
    if (route === "auth/status") return Promise.resolve({ authenticated: false, initialized: true });
    if (route === "client/identity") return methodsPromise;
    return Promise.resolve({});
  });
  const origShowModal = HTMLDialogElement.prototype.showModal;
  HTMLDialogElement.prototype.showModal = function showModalMock(this: HTMLDialogElement) {
    this.setAttribute("open", "");
    // Simulate native browser showModal() focusing the first focusable descendant (the close button while loading).
    this.querySelector<HTMLElement>("button, input")?.focus();
  };
  try {
    history.replaceState(null, "", "/#login");
    await render();
    const dialog = host.querySelector<HTMLDialogElement>("dialog.home-auth")!;
    const closeBtn = dialog.querySelector<HTMLButtonElement>(".home-close")!;
    expect(dialog.open).toBe(true);
    expect(document.activeElement).not.toBe(closeBtn);

    await act(async () => {
      resolveMethods({ loginMethods: ["password"] });
      await methodsPromise;
    });
    const emailInput = dialog.querySelector<HTMLInputElement>('input[name="email"]')!;
    expect(emailInput).not.toBeNull();
    expect(document.activeElement).toBe(emailInput);

    // Re-opening after methods are already loaded also focuses the email input directly.
    closeBtn.focus();
    dialog.removeAttribute("open");
    await act(async () => {
      host.querySelector<HTMLAnchorElement>('.home-nav-actions a[href="#login"]')!.click();
    });
    expect(dialog.open).toBe(true);
    expect(document.activeElement).toBe(emailInput);
  } finally {
    HTMLDialogElement.prototype.showModal = origShowModal;
  }
});

it("keeps the workspace alive when a late invalidated reply loses to a newer session version or main-process kept guard (R2.04 / S2.09)", async () => {
  let resolveAuthCheck!: (val: { action: "invalidated" | "valid" | "use_newer_token" | "network_error"; reason?: string }) => void;
  let onSessionCb: ((snap: { loginGeneration: number; tokenVersion: number; state?: string }) => void) | null = null;
  const checkSessionAuth = vi.fn().mockImplementation(
    () => new Promise((resolve) => { resolveAuthCheck = resolve; }),
  );
  const forgetLogin = vi.fn().mockResolvedValue({ kept: true, reason: "valid" });
  fixture.desktop = {
    mode: "client",
    checkSessionAuth,
    forgetLogin,
    onSessionChanged: (cb) => { onSessionCb = cb; return () => { onSessionCb = null; }; },
  };
  updateSessionAuthVersion({ loginGeneration: 1, tokenVersion: 1 });
  await render();
  const draft = host.querySelector("textarea")!;
  draft.value = "正在编辑的内容";

  let expiredEvents = 0;
  let rotatedEvents = 0;
  const onExp = () => { expiredEvents += 1; };
  const onRot = () => { rotatedEvents += 1; };
  window.addEventListener("nex-session-expired", onExp);
  window.addEventListener("nex-session-rotated", onRot);
  try {
    // 1. Trigger suspected auth failure for V1; while Daemon check is in flight, V2 arrives via sessionChanged.
    await act(async () => {
      window.dispatchEvent(new CustomEvent("nex-auth-check-needed", { detail: { loginGeneration: 1, tokenVersion: 1 } }));
    });
    expect(checkSessionAuth).toHaveBeenCalledTimes(1);
    await act(async () => {
      onSessionCb?.({ loginGeneration: 1, tokenVersion: 2, state: "active" });
      resolveAuthCheck({ action: "invalidated", reason: "stale_v1" });
      await Promise.resolve();
    });
    expect(expiredEvents).toBe(0);
    expect(rotatedEvents).toBeGreaterThanOrEqual(1);
    expect(forgetLogin).not.toHaveBeenCalled();
    expect(host.querySelector("textarea")).toBe(draft);
    expect(draft.value).toBe("正在编辑的内容");

    // 2. When checkSessionAuth returns invalidated for current V2, but main process forgetLogin returns { kept: true },
    //    UI MUST remain usable (not stuck in loading / returningToLogin) and MUST NOT emit nex-session-expired!
    checkSessionAuth.mockResolvedValueOnce({ action: "invalidated", reason: "race" });
    await act(async () => {
      window.dispatchEvent(new CustomEvent("nex-auth-check-needed", { detail: { loginGeneration: 1, tokenVersion: 2 } }));
      await Promise.resolve();
    });
    expect(forgetLogin).toHaveBeenCalledTimes(1);
    expect(expiredEvents).toBe(0);
    expect(host.querySelector("textarea")).toBe(draft);
    expect(draft.value).toBe("正在编辑的内容");
  } finally {
    window.removeEventListener("nex-session-expired", onExp);
    window.removeEventListener("nex-session-rotated", onRot);
  }
});

it("aborts renderer logout immediately when desktop.stopDevice returns skipped=true so Account B is never logged out (S2.19)", async () => {
  const stopDevice = vi.fn().mockResolvedValue({ skipped: true, reason: "session_mismatch" });
  const forgetLogin = vi.fn().mockResolvedValue({ kept: false });
  fixture.desktop = {
    mode: "client",
    stopDevice,
    forgetLogin,
  };
  fixture.api.mockResolvedValue({ authenticated: true, initialized: true, sessionId: "sess-B" });
  const TriggerLogout = () => {
    const account = useAccount();
    return createElement("button", { type: "button", className: "trigger-logout", onClick: () => void account?.logout() }, "退出");
  };
  await act(async () =>
    root.render(
      createElement(
        LoginGate,
        null,
        createElement("div", null, createElement("textarea", { "aria-label": "草稿", defaultValue: "账号 B 草稿" }), createElement(TriggerLogout)),
      ),
    ),
  );
  const draft = host.querySelector("textarea")!;
  let rotatedEvents = 0;
  const onRot = () => { rotatedEvents += 1; };
  window.addEventListener("nex-session-rotated", onRot);
  try {
    const trigger = host.querySelector<HTMLButtonElement>("button.trigger-logout")!;
    await act(async () => trigger.click());
    const confirmBtn = host.querySelector<HTMLButtonElement>(".account-logout-modal .logout-actions button.primary");
    expect(confirmBtn).toBeTruthy();
    await act(async () => { confirmBtn!.click(); await Promise.resolve(); });
    expect(stopDevice).toHaveBeenCalledTimes(1);
    expect(fixture.api.mock.calls.some(([route]) => route === "auth/logout")).toBe(false);
    expect(forgetLogin).not.toHaveBeenCalled();
    expect(rotatedEvents).toBeGreaterThanOrEqual(1);
    expect(host.querySelector("textarea")).toBe(draft);
    expect(draft.value).toBe("账号 B 草稿");
  } finally {
    window.removeEventListener("nex-session-rotated", onRot);
  }
});
