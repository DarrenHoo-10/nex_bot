// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const fixture = vi.hoisted(() => ({ api: vi.fn(), desktop: undefined as undefined | { mode: string } }));
vi.mock("./api", () => ({ api: fixture.api, get desktop() { return fixture.desktop; } }));
import { AccountControls, LoginGate } from "./auth";
import { UserAvatarProvider } from "./components/UserAvatar";

let root: Root, host: HTMLDivElement;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: true, json: async () => ({}) }));
  history.replaceState(null, "", "/");
  fixture.desktop = undefined;
  fixture.api.mockReset().mockResolvedValue({ authenticated: true, initialized: true });
  host = document.createElement("div"); document.body.append(host); root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); vi.useRealTimers(); });
const render = () => act(async () => root.render(createElement(LoginGate, { children: createElement("textarea", { "aria-label": "草稿", defaultValue: "未发送的消息" }) })));
async function navigate(hash: string) {
  await act(async () => { history.pushState(null, "", hash); window.dispatchEvent(new HashChangeEvent("hashchange")); });
}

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
