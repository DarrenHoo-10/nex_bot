// @vitest-environment happy-dom
import { readFileSync } from "node:fs";
import vm from "node:vm";
import { act, createElement, useState, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

type Bridge = {
  mode?: string;
  platform?: string;
  openExternal?: (url: string) => Promise<void>;
  focusWindow?: () => Promise<void>;
  stopDevice?: () => Promise<{ skipped?: boolean; reason?: string } | void>;
  forgetLogin?: () => Promise<{ kept?: boolean; reason?: string } | void>;
  checkSessionAuth?: (context?: unknown) => Promise<{ action: string; session?: { loginGeneration: number; tokenVersion: number } }>;
  workspaceReady?: () => Promise<unknown>;
};
const fixture = vi.hoisted(() => ({ api: vi.fn(), desktop: undefined as undefined | Bridge }));
vi.mock("./api", async (importOriginal) => ({
  ...await importOriginal<typeof import("./api")>(),
  api: fixture.api,
  get desktop() { return fixture.desktop; },
}));
vi.mock("./local-content-cache", () => ({ clearLocalCache: vi.fn(), purgeLocalCache: vi.fn(async () => {}) }));
import { DuoAuthStage } from "./components/DuoAuthStage";
import { AccountDeletion, LoginGate, useAccount } from "./auth";
import { resetSessionAuthVersion } from "./api";
import { AccountMethods } from "./AccountMethods";
import { LoginMethods, shownLoginMethods, type LoginSession } from "./LoginMethods";
import { DEFAULT_PRIVACY_URL, DEFAULT_TERMS_URL, privacyPolicyUrl, termsOfServiceUrl } from "./privacy-url";
import { createRegistrationResumeGuard, createWorkspaceFloatReadinessGate } from "../../electron/nex-client-daemon.mjs";

const session: LoginSession = { token: "t".repeat(43), coreId: "core-1", sessionId: "session-1", expiresAt: Date.now() + 3_600_000 };
const failure = (message: string, status: number) => Object.assign(new Error(message), { status });
let root: Root, host: HTMLDivElement;
const finish = vi.fn<(session: LoginSession) => Promise<void>>(async () => {});
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: true, json: async () => ({}) }));
  history.replaceState(null, "", "/");
  fixture.desktop = undefined;
  resetSessionAuthVersion();
  fixture.api.mockReset();
  finish.mockClear();
  host = document.createElement("div"); document.body.append(host); root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); vi.useRealTimers(); vi.restoreAllMocks(); });

/** Routes every `api` call by path; an unexpected route fails the test. */
function core(routes: Record<string, (body: Record<string, unknown>, signal?: AbortSignal) => unknown>) {
  fixture.api.mockImplementation(async (route: string, body: Record<string, unknown> = {}, signal?: AbortSignal) => {
    const handler = routes[route];
    if (!handler) throw new Error(`unexpected ${route}`);
    return handler(body, signal);
  });
}
function Harness({ passwordOnly = false }: { passwordOnly?: boolean }) {
  const [error, setError] = useState("");
  return createElement(LoginMethods, { passwordOnly, error, setError, finish });
}
const mount = (passwordOnly = false) => act(async () => root.render(createElement(Harness, { passwordOnly })));
const button = (label: string) => [...host.querySelectorAll<HTMLButtonElement>("button")].find((item) => item.textContent?.trim() === label);
const click = (target: HTMLElement | undefined | null) => act(async () => { target!.click(); });
const type = (input: HTMLInputElement, value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});
const submit = () => act(async () => host.querySelector<HTMLFormElement>(".login-form")!.requestSubmit());
const input = (name: string) => host.querySelector<HTMLInputElement>(`input[name="${name}"]`)!;
const routesCalled = () => fixture.api.mock.calls.map(([route]) => route);

async function selectMethod(label: string) {
  await click(host.querySelector<HTMLButtonElement>(".select-trigger"));
  const opt = [...host.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((item) => item.textContent?.trim() === label);
  expect(opt).toBeDefined();
  await click(opt);
}

it("shows only the methods this client supports, email first, and keeps email when Core offers nothing known", () => {
  expect(shownLoginMethods(["password", "sms", "browser:google", "browser:apple", "apple"])).toEqual(["password", "sms", "browser:google", "browser:apple"]);
  expect(shownLoginMethods(["password"])).toEqual(["password"]);
  expect(shownLoginMethods(["one-time-code"])).toEqual(["password"]);
  expect(shownLoginMethods(undefined)).toEqual(["password"]);
});

it("hides the method dropdown when Core offers only password and continues into Step 2a password login", async () => {
  core({
    "client/identity": () => ({ loginMethods: ["password"] }),
    "auth/email/continue": (body) => ({ status: "login", email: body.email }),
    "auth/start": () => ({ transactionId: "t", bindingToken: "b", stepId: "s" }),
    "auth/respond": () => session,
  });
  await mount();
  expect(host.querySelector("h1")?.textContent).toBe("登录或注册 NexBot");
  expect(host.querySelector("select")).toBeNull();
  expect(host.querySelector(".select-trigger")).toBeNull();
  expect(host.querySelector(".login-card-footer")?.textContent).toContain("服务条款");
  expect(host.querySelector(".login-card-footer")?.textContent).toContain("隐私政策");

  await type(input("email"), "user@example.test");
  await submit();
  expect(fixture.api).toHaveBeenCalledWith("auth/email/continue", { email: "user@example.test" }, expect.any(AbortSignal));
  expect(host.querySelector("h1")?.textContent).toBe("输入密码");
  expect(host.querySelector(".login-identity-pill")?.textContent).toBe("user@example.test");

  await type(input("password"), "synthetic-password");
  await submit();
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.not.objectContaining({ method: expect.anything() }), expect.any(AbortSignal));
  expect(fixture.api).toHaveBeenCalledWith("auth/respond", { transactionId: "t", bindingToken: "b", stepId: "s", password: "synthetic-password" }, expect.any(AbortSignal));
  expect(finish).toHaveBeenCalledWith(session);
});

function phoneViewport() {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(max-width: 720px)" || query === "(prefers-reduced-motion: reduce)",
    addEventListener() {}, removeEventListener() {},
  }));
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
}

it("keeps the phone stage across methods and discards edits during email lookup without dropping focus", async () => {
  phoneViewport();
  let resolveLookup!: (value: { status: string }) => void;
  core({
    "client/identity": () => ({ loginMethods: ["password", "sms", "browser:google", "browser:apple"] }),
    "auth/email/continue": () => new Promise(resolve => { resolveLookup = resolve; }),
  });
  await act(async () => root.render(createElement(DuoAuthStage, { children: createElement(Harness) })));
  const scene = host.querySelector(".duo-scene");
  expect(scene).not.toBeNull();
  expect(host.querySelector(".select-trigger")).toBeNull();
  expect([...host.querySelectorAll(".duo-methods button")].map(node => node.textContent)).toEqual(["手机号", "Google", "Apple"]);
  expect(document.activeElement).not.toBe(input("email"));
  await click(button("手机号"));
  expect(document.activeElement).toBe(input("phone"));
  expect(input("code").autocomplete).toBe("one-time-code");
  await click(button("返回"));
  await type(input("email"), "user@example.test");
  await submit();
  expect(input("email").disabled).toBe(false);
  expect(document.activeElement).toBe(input("email"));
  await type(input("email"), "ignored");
  expect(input("email").value).toBe("user@example.test");
  await act(async () => { resolveLookup({ status: "login" }); });
  expect(host.querySelector(".duo-scene")).toBe(scene);
  expect(document.activeElement).toBe(input("password"));
  expect(input("password").value).toBe("");
  expect(input("password").type).toBe("password");
  expect(input("password").autocomplete).toBe("current-password");
  await submit();
  expect(host.querySelector(".login-error")?.textContent).toBe("请输入密码");
  expect(routesCalled()).toEqual(["client/identity", "auth/email/continue"]);
});

it("keeps the dropdown in a narrow Windows client", async () => {
  phoneViewport();
  fixture.desktop = { mode: "client", platform: "win32" };
  core({ "client/identity": () => ({ loginMethods: ["password", "sms"] }) });
  await act(async () => root.render(createElement(DuoAuthStage, { children: createElement(Harness) })));
  expect(host.querySelector(".duo-scene")).toBeNull();
  expect(host.querySelector(".select-trigger")?.textContent).toBe("邮箱");
});

it("skips email/continue and enters Step 2a directly when passwordOnly is true", async () => {
  core({
    "auth/start": () => ({ transactionId: "t", bindingToken: "b", stepId: "s" }),
    "auth/respond": () => session,
  });
  await mount(true);
  expect(host.querySelector(".select-trigger")).toBeNull();
  await type(input("email"), "owner@example.test");
  await submit();
  expect(routesCalled()).not.toContain("auth/email/continue");
  expect(host.querySelector("h1")?.textContent).toBe("输入密码");
  await type(input("password"), "synthetic-password");
  await submit();
  expect(finish).toHaveBeenCalledWith(session);
});

it("uses a custom rounded dropdown with keyboard support, keeps drafts across switches, and logs in by phone", async () => {
  const respond = vi.fn().mockRejectedValueOnce(failure("验证码错误", 401)).mockResolvedValueOnce(session);
  core({
    "client/identity": () => ({ loginMethods: ["password", "sms", "browser:google", "browser:apple", "apple"] }),
    "auth/start": () => ({ transactionId: "sms-t", bindingToken: "sms-b", stepId: "sms-s", challenge: "sms_otp", expiresAt: Date.now() + 600_000, resendAfterSeconds: 60 }),
    "auth/respond": (body) => respond(body),
  });
  await mount();
  expect(host.querySelector("select")).toBeNull();
  const trigger = host.querySelector<HTMLButtonElement>(".select-trigger")!;
  expect(trigger.textContent?.trim()).toBe("邮箱");
  await type(input("email"), "draft@example.test");

  // Open via keyboard, inspect fixed option order, move to 手机号, confirm with Enter
  await act(async () => { trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })); });
  expect([...host.querySelectorAll('[role="option"]')].map((opt) => opt.textContent?.trim())).toEqual(["邮箱", "手机号", "Google", "Apple"]);
  await act(async () => { trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })); });
  await act(async () => { trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); });
  expect(trigger.textContent?.trim()).toBe("手机号");
  expect(host.querySelector('[role="listbox"]')).toBeNull();

  // Switch back to email via click and verify draft was kept
  await selectMethod("邮箱");
  expect(input("email").value).toBe("draft@example.test");

  // Switch to phone and complete SMS login with retry on same transaction
  await selectMethod("手机号");
  await type(input("phone"), "13800000000");
  await click(button("获取验证码"));
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.objectContaining({ method: "sms", account: "13800000000", name: "网页浏览器" }), expect.any(AbortSignal));
  expect(button("60 秒后重发")?.disabled).toBe(true);
  const code = input("code");
  await type(code, "111111");
  await submit();
  expect(host.querySelector(".login-error")?.textContent).toBe("验证码错误");
  expect(code.value).toBe("");
  await type(code, "123456");
  await submit();
  expect(respond).toHaveBeenLastCalledWith({ transactionId: "sms-t", bindingToken: "sms-b", stepId: "sms-s", code: "123456" });
  expect(routesCalled().filter((route) => route === "auth/start")).toHaveLength(1);
  expect(finish).toHaveBeenCalledWith(session);
});

it("opens the browser tab inside the click, polls until Core returns the login, then closes the tab", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const url = "https://user.example.test/nexbot/authorize?state=synthetic";
  const tab = { opener: {} as unknown, closed: false, location: { replace: vi.fn() }, close: vi.fn() };
  const open = vi.spyOn(window, "open").mockReturnValue(tab as unknown as Window);
  const poll = vi.fn().mockResolvedValueOnce({ status: "pending" }).mockResolvedValueOnce(session);
  core({
    "client/identity": () => ({ loginMethods: ["password", "browser:google"] }),
    "auth/start": () => ({ transactionId: "web-t", bindingToken: "web-b", authorizeUrl: url, expiresAt: Date.now() + 600_000, pollIntervalSeconds: 2 }),
    "auth/poll": (body) => poll(body),
  });
  await mount();
  await selectMethod("Google");
  // Selecting Google from dropdown must NOT auto-open browser until the user clicks the action button.
  expect(open).not.toHaveBeenCalled();
  await click(button("使用 Google 继续"));
  expect(open).toHaveBeenCalledWith("", "_blank");
  expect(tab.opener).toBeNull();
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.objectContaining({ method: "browser", provider: "google" }), expect.any(AbortSignal));
  expect(tab.location.replace).toHaveBeenCalledWith(url);
  expect(host.querySelector(".login-waiting [role=status]")?.textContent).toBe("请在浏览器中完成 Google 授权");
  await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
  expect(poll).toHaveBeenCalledWith({ transactionId: "web-t", bindingToken: "web-b" });
  expect(finish).not.toHaveBeenCalled();
  await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
  expect(finish).toHaveBeenCalledWith(session);
  expect(tab.close).toHaveBeenCalled();
});

it("stops on a refused browser sign-in and on cancel", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const tab = { opener: null, closed: false, location: { replace: vi.fn() }, close: vi.fn() };
  vi.spyOn(window, "open").mockReturnValue(tab as unknown as Window);
  const poll = vi.fn().mockRejectedValueOnce(failure("登录已取消", 401));
  core({
    "client/identity": () => ({ loginMethods: ["sms", "browser:apple"] }),
    "auth/start": () => ({ transactionId: "a", bindingToken: "b", authorizeUrl: "https://user.example.test/nexbot/authorize", expiresAt: Date.now() + 600_000, pollIntervalSeconds: 2 }),
    "auth/poll": (body) => poll(body),
  });
  await mount();
  await selectMethod("Apple");
  await click(button("使用 Apple 继续"));
  await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
  expect(host.querySelector(".login-waiting")).toBeNull();
  expect(host.querySelector(".login-error")?.textContent).toBe("登录已取消");
  expect(tab.close).toHaveBeenCalledTimes(1);

  await click(button("使用 Apple 继续"));
  await click(button("取消"));
  expect(host.querySelector(".login-waiting")).toBeNull();
  expect(tab.close).toHaveBeenCalledTimes(2);
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  expect(poll).toHaveBeenCalledTimes(1);
  expect(finish).not.toHaveBeenCalled();
});

it("hands the browser sign-in to the desktop bridge instead of opening a tab", async () => {
  const openExternal = vi.fn(async () => {});
  fixture.desktop = { mode: "client", openExternal };
  const open = vi.spyOn(window, "open");
  core({
    "client/identity": () => ({ loginMethods: ["password", "browser:google"] }),
    "auth/start": () => ({ transactionId: "a", bindingToken: "b", authorizeUrl: "https://user.example.test/nexbot/authorize", expiresAt: Date.now() + 600_000, pollIntervalSeconds: 2 }),
    "auth/poll": () => ({ status: "pending" }),
  });
  await mount();
  await selectMethod("Google");
  await click(button("使用 Google 继续"));
  expect(open).not.toHaveBeenCalled();
  expect(openExternal).toHaveBeenCalledWith("https://user.example.test/nexbot/authorize");
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.objectContaining({ method: "browser", provider: "google", name: "NexBot Client" }), expect.any(AbortSignal));
});

it("aborts in-flight auth/poll, auth/respond, and auth/register AbortSignals on cancel and unmount", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const tab = { opener: null, closed: false, location: { replace: vi.fn() }, close: vi.fn() };
  vi.spyOn(window, "open").mockReturnValue(tab as unknown as Window);

  // 1. OAuth poll signal aborted on cancel button click.
  let pollSignal: AbortSignal | undefined;
  let resolvePoll!: (value: unknown) => void;
  core({
    "client/identity": () => ({ loginMethods: ["password", "browser:google"] }),
    "auth/start": () => ({ transactionId: "web-t", bindingToken: "web-b", authorizeUrl: "https://user.example.test/authorize", expiresAt: Date.now() + 600_000, pollIntervalSeconds: 2 }),
    "auth/poll": (_body, signal) => {
      pollSignal = signal;
      return new Promise((resolve) => { resolvePoll = resolve; });
    },
  });
  await mount();
  await selectMethod("Google");
  await click(button("使用 Google 继续"));
  await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
  expect(pollSignal).toBeInstanceOf(AbortSignal);
  expect(pollSignal?.aborted).toBe(false);
  await click(button("取消"));
  expect(pollSignal?.aborted).toBe(true);
  await act(async () => { resolvePoll(session); await Promise.resolve(); });
  expect(finish).not.toHaveBeenCalled();

  // 2. Password auth/respond signal aborted on unmount.
  let respondSignal: AbortSignal | undefined;
  let resolveRespond!: (value: unknown) => void;
  core({
    "client/identity": () => ({ loginMethods: ["password"] }),
    "auth/email/continue": (body) => ({ status: "login", email: body.email }),
    "auth/start": () => ({ transactionId: "pw-t", bindingToken: "pw-b", stepId: "pw-s" }),
    "auth/respond": (_body, signal) => {
      respondSignal = signal;
      return new Promise((resolve) => { resolveRespond = resolve; });
    },
  });
  await act(async () => root.render(createElement(Harness, { key: "abort-password" })));
  await type(input("email"), "user@example.test");
  await submit();
  await type(input("password"), "synthetic-password");
  await submit();
  expect(respondSignal).toBeInstanceOf(AbortSignal);
  expect(respondSignal?.aborted).toBe(false);
  await act(async () => root.render(null));
  expect(respondSignal?.aborted).toBe(true);
  await act(async () => { resolveRespond(session); await Promise.resolve(); });
  expect(finish).not.toHaveBeenCalled();

  // 3. Auto-login auth/register signal aborted on unmount.
  let registerSignal: AbortSignal | undefined;
  let resolveRegister!: (value: unknown) => void;
  core({
    "client/identity": () => ({ loginMethods: ["password"] }),
    "auth/email/continue": (body) => ({ status: "register", email: body.email, resendAfterSeconds: 60 }),
    "auth/register": (_body, signal) => {
      registerSignal = signal;
      return new Promise((resolve) => { resolveRegister = resolve; });
    },
  });
  await act(async () => root.render(createElement(Harness, { key: "abort-register" })));
  await type(input("email"), "new@example.test");
  await submit();
  await type(input("code"), "123456");
  await type(input("password"), "synthetic-password");
  await type(input("passwordConfirm"), "synthetic-password");
  await submit();
  expect(registerSignal).toBeInstanceOf(AbortSignal);
  expect(registerSignal?.aborted).toBe(false);
  await act(async () => root.render(null));
  expect(registerSignal?.aborted).toBe(true);
  await act(async () => { resolveRegister({ status: "registered", ...session, needsNickname: true }); await Promise.resolve(); });
  expect(finish).not.toHaveBeenCalled();
});

it("routes an unregistered email to Step 2b, validates passwordConfirm, and auto-logs in directly", async () => {
  core({
    "client/identity": () => ({ loginMethods: ["password", "browser:google", "browser:apple"] }),
    "auth/email/continue": (body) => ({ status: "register", email: body.email, resendAfterSeconds: 60 }),
    "auth/register": () => ({ status: "registered", ...session, needsNickname: true }),
  });
  await mount();
  await type(input("email"), "new@example.test");
  await submit();
  expect(fixture.api).toHaveBeenCalledWith("auth/email/continue", { email: "new@example.test" }, expect.any(AbortSignal));
  expect(host.querySelector("h1")?.textContent).toBe("创建账号");
  expect(host.querySelector(".login-identity-pill")?.textContent).toBe("new@example.test");
  expect(host.querySelector('input[name="invite"]')).toBeNull();
  expect(host.querySelector('input[name="displayName"]')).toBeNull();
  expect(button("60 秒后重发")?.disabled).toBe(true);

  await type(input("code"), "123456");
  // 4 emojis = 8 UTF-16 code units, but only 4 Unicode code points: must be rejected before calling Core.
  await type(input("password"), "😀😀😀😀");
  await type(input("passwordConfirm"), "😀😀😀😀");
  await submit();
  expect(host.querySelector(".login-error")?.textContent).toBe("密码至少需要 8 个字符");
  expect(routesCalled()).not.toContain("auth/register");

  await type(input("password"), "synthetic-password");
  await type(input("passwordConfirm"), "different-password");
  await submit();
  expect(host.querySelector(".login-error")?.textContent).toBe("两次输入的密码不一致");
  expect(document.activeElement).toBe(input("passwordConfirm"));
  expect(routesCalled()).not.toContain("auth/register");

  await type(input("passwordConfirm"), "synthetic-password");
  await submit();
  expect(fixture.api).toHaveBeenCalledWith("auth/register", expect.objectContaining({
    email: "new@example.test",
    code: "123456",
    password: "synthetic-password",
    passwordConfirm: "synthetic-password",
    autoLogin: true,
    name: "网页浏览器",
  }), expect.any(AbortSignal));
  expect(finish).toHaveBeenCalledWith(expect.objectContaining({ token: session.token, sessionId: session.sessionId }));
});

it("falls back smoothly to Step 2a password login when register returns autoLoginFailed", async () => {
  core({
    "client/identity": () => ({ loginMethods: ["password"] }),
    "auth/email/continue": (body) => ({ status: "register", email: body.email, resendAfterSeconds: 0 }),
    "auth/register/code": () => ({ status: "accepted" }),
    "auth/register": () => ({ status: "registered", autoLoginFailed: true }),
  });
  await mount();
  await type(input("email"), "fallback@example.test");
  await submit();
  await click(button("重新获取"));
  expect(fixture.api).toHaveBeenCalledWith("auth/register/code", { email: "fallback@example.test" }, expect.any(AbortSignal));
  await type(input("code"), "123456");
  await type(input("password"), "synthetic-password");
  await type(input("passwordConfirm"), "synthetic-password");
  await submit();

  expect(finish).not.toHaveBeenCalled();
  expect(host.querySelector("h1")?.textContent).toBe("输入密码");
  expect(host.querySelector(".login-identity-pill")?.textContent).toBe("fallback@example.test");
  expect(host.querySelector(".login-notice")?.textContent).toBe("账号已创建，请输入密码登录");
  expect(input("password").value).toBe("");
});

const choiceIds = { transactionId: "choice-t", bindingToken: "choice-b", stepId: "choice-s" };
const choice = (provider: string) => ({ ...choiceIds, status: "choose_account", provider, expiresAt: Date.now() + 600_000 });

it("keeps a verified phone on the choice transaction when binding an existing email with a wrong password", async () => {
  const respond = vi.fn().mockResolvedValueOnce(choice("phone")).mockRejectedValueOnce(failure("密码错误", 400)).mockResolvedValueOnce(session);
  core({
    "client/identity": () => ({ loginMethods: ["sms", "password"] }),
    "auth/start": () => ({ transactionId: "t", bindingToken: "b", stepId: "s" }),
    "auth/respond": body => respond(body),
  });
  await mount();
  await selectMethod("手机号");
  await type(input("phone"), "13800000000"); await click(button("获取验证码"));
  await type(input("code"), "123456"); await submit();
  expect(finish).not.toHaveBeenCalled();
  expect(host.querySelector("h1")?.textContent).toBe("首次使用此手机号");
  await click(button("绑定已有邮箱账号"));
  expect(host.querySelector("h1")?.textContent).toBe("绑定已有邮箱账号");
  await type(input("email"), "original@example.test"); await type(input("password"), "wrong"); await submit();
  expect(host.querySelector(".login-error")?.textContent).toBe("密码错误");
  expect(input("password").value).toBe("");
  expect(input("email").value).toBe("original@example.test");
  await type(input("password"), "synthetic-password"); await submit();
  expect(respond).toHaveBeenLastCalledWith({ ...choiceIds, choice: "link", email: "original@example.test", password: "synthetic-password" });
  expect(routesCalled().filter(route => route === "auth/start")).toHaveLength(1);
  expect(finish).toHaveBeenCalledWith(session);
});

it("exits choose_account and shows Core's wording on 409, 410 and 401 instead of trapping or misreporting password errors", async () => {
  for (const [status, serverText] of [
    [409, "此邮箱已被其他账号使用"],
    [410, "验证已失效，请重新登录"],
    [401, "登录事务无效或已过期，请重新登录"],
  ] as const) {
    fixture.api.mockReset();
    const respond = vi.fn().mockResolvedValueOnce(choice("phone")).mockRejectedValueOnce(failure(serverText, status));
    core({
      "client/identity": () => ({ loginMethods: ["sms", "password"] }),
      "auth/start": () => ({ transactionId: "t", bindingToken: "b", stepId: "s" }),
      "auth/respond": body => respond(body),
    });
    await act(async () => root.render(createElement(Harness, { key: `choice-${status}` })));
    await selectMethod("手机号");
    await type(input("phone"), "13800000000"); await click(button("获取验证码"));
    await type(input("code"), "123456"); await submit();
    await click(button("绑定已有邮箱账号"));
    await type(input("email"), "original@example.test"); await type(input("password"), "secret"); await submit();
    expect(host.querySelector(".login-choice")).toBeNull();
    expect(host.querySelector(".login-error")?.textContent).toBe(serverText);
    expect(host.querySelector(".login-error")?.textContent).not.toContain("原邮箱或密码不正确");
    expect(finish).not.toHaveBeenCalled();
  }
});

it("exits choose_account immediately when a failed submit finishes after expiresAt", async () => {
  vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
  vi.setSystemTime(new Date("2026-12-19T00:00:00Z"));
  let rejectLink!: (reason: unknown) => void;
  const respond = vi.fn()
    .mockResolvedValueOnce({ ...choiceIds, status: "choose_account", provider: "phone", expiresAt: Date.now() + 5_000 })
    .mockImplementationOnce(() => new Promise((_, reject) => { rejectLink = reject; }));
  core({
    "client/identity": () => ({ loginMethods: ["sms", "password"] }),
    "auth/start": () => ({ transactionId: "t", bindingToken: "b", stepId: "s" }),
    "auth/respond": body => respond(body),
  });
  await mount();
  await selectMethod("手机号");
  await type(input("phone"), "13800000000"); await click(button("获取验证码"));
  await type(input("code"), "123456"); await submit();
  await click(button("绑定已有邮箱账号"));
  await type(input("email"), "original@example.test"); await type(input("password"), "wrong");
  await submit();
  await act(async () => { await vi.advanceTimersByTimeAsync(6_000); });
  expect(host.querySelector(".login-choice")).not.toBeNull();
  await act(async () => { rejectLink(failure("密码错误", 400)); await Promise.resolve(); });
  expect(host.querySelector(".login-choice")).toBeNull();
  expect(host.querySelector(".login-error")?.textContent).toBe("验证已过期，请重新登录");
  expect(finish).not.toHaveBeenCalled();
});

it("resolves privacy policy and terms URLs over HTTPS only and falls back to official hosted URLs", () => {
  expect(privacyPolicyUrl("https://core.example.com")).toBe("https://core.example.com/privacy.html");
  expect(privacyPolicyUrl("https://core.example.com:8443/path")).toBe("https://core.example.com:8443/privacy.html");
  expect(privacyPolicyUrl("http://127.0.0.1:8799")).toBe(DEFAULT_PRIVACY_URL);
  expect(privacyPolicyUrl("https://abc.nexbot.invalid")).toBe(DEFAULT_PRIVACY_URL);
  expect(privacyPolicyUrl("")).toBe(DEFAULT_PRIVACY_URL);
  expect(termsOfServiceUrl("https://core.example.com")).toBe("https://core.example.com/terms.html");
  expect(termsOfServiceUrl("http://127.0.0.1:8799")).toBe(DEFAULT_TERMS_URL);
});

it("stops Apple polling at single-screen Step 2c, allows back to Step 1, and submits register directly on click", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  fixture.desktop = { mode: "client", openExternal: vi.fn(async () => {}) };
  core({
    "client/identity": () => ({ loginMethods: ["browser:apple"] }),
    "auth/start": () => ({ transactionId: "a", bindingToken: "b", authorizeUrl: "https://user.example.test/authorize", expiresAt: Date.now() + 600_000 }),
    "auth/poll": () => choice("apple"),
    "auth/respond": () => session,
  });
  await mount();
  await click(button("使用 Apple 继续"));
  await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
  expect(host.querySelector("h1")?.textContent).toBe("首次使用此 Apple 账号");
  expect(host.textContent).toContain("创建新账号会开启独立工作区，已有邮箱账号可选择绑定。");
  // Back returns to Step 1 without calling auth/respond.
  await click(button("返回"));
  expect(routesCalled()).not.toContain("auth/respond");
  expect(finish).not.toHaveBeenCalled();

  await click(button("使用 Apple 继续"));
  await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
  // Single click directly registers without a second confirmation screen.
  await click(button("创建新账号"));
  expect(fixture.api).toHaveBeenLastCalledWith("auth/respond", { ...choiceIds, choice: "register" }, expect.any(AbortSignal));
  expect(finish).toHaveBeenCalledWith(session);
});

const methods = { email: "current@example.test", phone: "", google: false, apple: false, canBind: true, available: ["phone", "google"] };
const mountMethods = () => act(async () => root.render(createElement(AccountMethods)));
const bind = (label: string) => click(host.querySelector<HTMLButtonElement>(`button[aria-label="绑定${label}"]`)!);

it("omits the settings section on older Cores and exposes no actions for read-only accounts", async () => {
  core({ "account/methods": () => { throw failure("unsupported", 404); } });
  await mountMethods();
  expect(host.textContent).toBe("");
  core({ "account/methods": () => ({ ...methods, canBind: false, email: "", google: true }) });
  await act(async () => root.render(createElement(AccountMethods, { key: "read-only" })));
  expect(host.textContent).toContain("Google");
  expect(host.textContent).toContain("已绑定");
  expect(host.textContent).not.toContain("未绑定");
  expect(host.textContent).not.toContain("手机号");
  expect(host.querySelector("button")).toBeNull();
});

it("shows Core's real 400 error on link/start and clears password only for password errors", async () => {
  const start = vi.fn()
    .mockRejectedValueOnce(failure("目前仅支持中国大陆手机号", 400))
    .mockRejectedValueOnce(failure("当前账号密码不正确", 400));
  core({
    "account/methods": () => methods,
    "account/link/start": body => start(body),
  });
  await mountMethods(); await bind("手机号");
  await type(input("password"), "synthetic-password"); await type(input("phone"), "13800000000"); await click(button("获取验证码"));
  expect(host.querySelector(".method-error")?.textContent).toBe("目前仅支持中国大陆手机号");
  expect(input("password").value).toBe("synthetic-password");
  await click(button("获取验证码"));
  expect(host.querySelector(".method-error")?.textContent).toBe("当前账号密码不正确");
  expect(input("password").value).toBe("");
});

it("confirms a phone code on the same ticket after a typo and refreshes masked methods", async () => {
  let linked = false;
  core({
    "account/methods": () => ({ ...methods, phone: linked ? "138****0000" : "" }),
    "account/link/start": () => ({ ticket: "sms", expiresAt: Date.now() + 600_000, resendAfterSeconds: 30 }),
    "account/link/confirm": body => {
      if (body.code !== "123456") throw failure("验证码错误", 400);
      linked = true; return { status: "linked" };
    },
  });
  await mountMethods(); await bind("手机号");
  await type(input("password"), "synthetic-password"); await type(input("phone"), "13800000000"); await click(button("获取验证码"));
  expect(fixture.api).toHaveBeenLastCalledWith("account/link/start", { provider: "phone", phone: "13800000000", password: "synthetic-password" });
  expect(input("password")).toBeNull();
  await type(input("code"), "111111"); await click(button("验证并绑定"));
  expect(host.querySelector(".method-error")?.textContent).toBe("验证码错误");
  expect(input("code").value).toBe("");
  await type(input("code"), "123456"); await click(button("验证并绑定"));
  expect(fixture.api).toHaveBeenCalledWith("account/link/confirm", { ticket: "sms", code: "123456" });
  expect(routesCalled()).toEqual(["account/methods", "account/link/start", "account/link/confirm", "account/link/confirm", "account/methods"]);
  expect(host.textContent).toContain("138****0000");
  expect(host.querySelector('[aria-label="绑定手机号"]')).toBeNull();
});

it("uses Android's browser bridge and asks before linking the selected Google identity", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const openExternal = vi.fn(async () => {}), focusWindow = vi.fn(async () => {}), authorizeUrl = "https://user.example.test/authorize";
  fixture.desktop = { mode: "client", platform: "android", openExternal, focusWindow };
  const poll = vi.fn().mockResolvedValueOnce({ status: "pending" }).mockResolvedValueOnce({ status: "ready", label: "selected@example.test" });
  core({
    "account/methods": () => methods,
    "account/link/start": () => ({ ticket: "google", expiresAt: Date.now() + 600_000, authorizeUrl }),
    "account/link/poll": body => poll(body), "account/link/confirm": () => { throw failure("已绑定", 409); },
  });
  await mountMethods();
  expect(host.textContent).not.toContain("Apple");
  await bind("Google"); await type(input("password"), "synthetic-password"); await click(button("验证并继续"));
  expect(fixture.api).toHaveBeenCalledWith("account/link/start", { provider: "google", password: "synthetic-password", appReturn: true });
  expect(openExternal).toHaveBeenCalledWith(authorizeUrl);
  await act(async () => { await vi.advanceTimersByTimeAsync(6000); });
  expect(poll).toHaveBeenCalledTimes(2);
  expect(focusWindow).toHaveBeenCalledTimes(1);
  expect(host.querySelector("dialog")?.textContent).toContain("selected@example.test");
  expect(routesCalled()).not.toContain("account/link/confirm");
  await click(button("确认绑定"));
  expect(fixture.api).toHaveBeenLastCalledWith("account/link/confirm", { ticket: "google" });
  expect(host.textContent).toContain("两个账号的数据不会合并");
  await click(button("返回账号设置"));
  expect(host.querySelector("dialog")).toBeNull();
});

const renderGate = (child: ReactNode = createElement(AccountDeletion)) => act(async () => root.render(createElement(LoginGate, { children: child })));

it("opens a chat only on the Android workspace mount following nickname completion", async () => {
  phoneViewport();
  fixture.desktop = { mode: "client", platform: "android" };
  let needsNickname = true;
  core({
    "auth/status": () => ({ authenticated: true, initialized: true, coreId: "core", sessionId: "s",
      account: { needsNickname, suggestedNickname: "Alex" } }),
    "user/nickname": () => {
      needsNickname = false;
      return { nickname: "Alex", version: 1, isCustom: true, needsNickname, quota: { used: 0, limit: 3, remaining: 3 } };
    },
  });
  function Workspace() {
    const { openDefaultChat } = useAccount();
    const [initialChat] = useState(openDefaultChat);
    return createElement("span", null, initialChat ? "chat" : "directory");
  }
  await renderGate(createElement(Workspace));
  expect(host.querySelector('.duo-scene[data-step="nickname"]')).not.toBeNull();
  await submit();
  expect(host.textContent).toBe("chat");
  await act(async () => root.render(null));
  await renderGate(createElement(Workspace));
  expect(host.textContent).toBe("directory");
});

it("blocks workspace with Step 4 nickname onboarding until nickname is saved, and gates Windows workspaceReady", async () => {
  const forgetLogin = vi.fn(async () => {});
  const workspaceReady = vi.fn(async () => ({ ready: true }));
  fixture.desktop = { mode: "client", platform: "win32", forgetLogin, workspaceReady };
  core({
    "auth/status": () => ({
      authenticated: true,
      initialized: true,
      coreId: "core-1",
      sessionId: "session-1",
      account: { displayName: "user", needsNickname: true, suggestedNickname: "Alex" },
    }),
    "user/nickname": (body) => ({
      nickname: String(body.nickname),
      isCustom: true,
      version: 2,
      quota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
      needsNickname: false,
    }),
  });
  await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
  expect(host.querySelector(".workspace-marker")).toBeNull();
  expect(workspaceReady).not.toHaveBeenCalled();
  expect(host.querySelector("h1")?.textContent).toBe("怎么称呼你");
  expect(host.querySelector(".login-back")).toBeNull();
  expect(input("nickname").value).toBe("Alex");

  await type(input("nickname"), "   ");
  await submit();
  expect(host.querySelector(".login-error")?.textContent).toBe("请输入昵称");
  expect(routesCalled()).not.toContain("user/nickname");

  await type(input("nickname"), "林舟");
  await submit();
  expect(fixture.api).toHaveBeenCalledWith("user/nickname", { nickname: "林舟" });
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
  expect(workspaceReady).toHaveBeenCalledTimes(1);
});

it("restores Step 4 onboarding controls and refreshes status when stopDevice returns skipped or forgetLogin returns kept", async () => {
  // Branch 1: stopDevice returns { skipped: true } while session still needs nickname -> controls re-enable cleanly.
  const stopDevice = vi.fn<() => Promise<{ skipped?: boolean; reason?: string }>>(async () => ({ skipped: true, reason: "session_mismatch" }));
  const forgetLogin = vi.fn<() => Promise<{ kept?: boolean; reason?: string }>>(async () => ({ kept: true, reason: "use_newer_token" }));
  fixture.desktop = { mode: "client", platform: "win32", stopDevice, forgetLogin };
  let needsNickname = true;
  core({
    "auth/status": () => ({
      authenticated: true,
      initialized: true,
      coreId: "core-1",
      sessionId: "session-1",
      account: { displayName: "user", needsNickname, suggestedNickname: "Alex" },
    }),
    "auth/logout": () => ({ ok: true }),
  });
  await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
  expect(host.querySelector("h1")?.textContent).toBe("怎么称呼你");

  await click(button("退出登录"));
  expect(stopDevice).toHaveBeenCalledTimes(1);
  expect(routesCalled()).not.toContain("auth/logout");
  expect(forgetLogin).not.toHaveBeenCalled();
  expect(routesCalled().filter((r) => r === "auth/status")).toHaveLength(2);
  expect(input("nickname").disabled).toBe(false);
  expect(button("进入 NexBot")?.disabled).toBe(false);
  expect(button("退出登录")?.disabled).toBe(false);

  // Branch 2: stopDevice proceeds, forgetLogin returns { kept: true } -> refreshes auth/status and restores controls if still onboarding.
  stopDevice.mockResolvedValueOnce({ skipped: false });
  await click(button("退出登录"));
  expect(routesCalled()).toContain("auth/logout");
  expect(forgetLogin).toHaveBeenCalledTimes(1);
  expect(routesCalled().filter((r) => r === "auth/status")).toHaveLength(3);
  expect(input("nickname").disabled).toBe(false);
  expect(button("进入 NexBot")?.disabled).toBe(false);
  expect(button("退出登录")?.disabled).toBe(false);

  // If the refreshed newer session already completed onboarding, Step 4 transitions straight into workspace.
  needsNickname = false;
  stopDevice.mockResolvedValueOnce({ skipped: true, reason: "newer_account" });
  await click(button("退出登录"));
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
});

it("ignores delayed nickname save responses from session A after status switches to session B", async () => {
  let activeStatus = {
    authenticated: true,
    initialized: true,
    coreId: "core-1",
    sessionId: "session-A",
    account: { displayName: "userA", needsNickname: true, suggestedNickname: "Alice" },
  };
  let resolveNickname!: (value: unknown) => void;
  core({
    "auth/status": () => activeStatus,
    "user/nickname": () => new Promise((resolve) => { resolveNickname = resolve; }),
  });
  await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
  expect(host.querySelector("h1")?.textContent).toBe("怎么称呼你");
  expect(input("nickname").value).toBe("Alice");

  await type(input("nickname"), "林舟A");
  await submit();

  // Session switches to B (also needing nickname) while A's save is still in flight.
  activeStatus = {
    authenticated: true,
    initialized: true,
    coreId: "core-1",
    sessionId: "session-B",
    account: { displayName: "userB", needsNickname: true, suggestedNickname: "Bob" },
  };
  await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
  expect(host.querySelector("h1")?.textContent).toBe("怎么称呼你");
  expect(input("nickname").value).toBe("Bob");

  // A's delayed save resolves: must NOT clear B's needsNickname or mount workspace.
  await act(async () => {
    resolveNickname({
      nickname: "林舟A",
      isCustom: true,
      version: 2,
      quota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
      needsNickname: false,
    });
    await Promise.resolve();
  });
  expect(host.querySelector(".workspace-marker")).toBeNull();
  expect(host.querySelector("h1")?.textContent).toBe("怎么称呼你");
  expect(input("nickname").value).toBe("Bob");
});

it("retries Windows workspaceReady after { ready: false } on online, session rotation, and auth/status refresh until confirmed", async () => {
  const workspaceReady = vi.fn()
    .mockResolvedValueOnce({ ready: false })
    .mockResolvedValueOnce({ ready: false })
    .mockResolvedValueOnce({ ready: false })
    .mockResolvedValueOnce({ ready: true });
  fixture.desktop = { mode: "client", platform: "win32", workspaceReady };
  core({
    "auth/status": () => ({
      authenticated: true,
      initialized: true,
      coreId: "core-1",
      sessionId: "session-1",
      account: { displayName: "林舟", needsNickname: false },
    }),
  });
  await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
  expect(workspaceReady).toHaveBeenCalledTimes(1);

  await act(async () => { window.dispatchEvent(new Event("online")); });
  expect(workspaceReady).toHaveBeenCalledTimes(2);

  await act(async () => { window.dispatchEvent(new Event("nex-session-rotated")); });
  expect(workspaceReady).toHaveBeenCalledTimes(3);

  await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
  expect(workspaceReady).toHaveBeenCalledTimes(4);

  // Confirmed for this session: further events do not re-trigger redundant checks.
  await act(async () => { window.dispatchEvent(new Event("online")); });
  expect(workspaceReady).toHaveBeenCalledTimes(4);
});

it("ignores delayed stale auth/status after Step 4 nickname save on both normal and retry branches, while honoring switch and invalidation", async () => {
  let statusCall = 0;
  let resolveStaleNormal!: (value: unknown) => void;
  let resolveStaleRetried!: (value: unknown) => void;
  const checkSessionAuth = vi.fn(async () => ({ action: "use_newer_token", session: { loginGeneration: 1, tokenVersion: 2 } }));
  fixture.desktop = { mode: "client", platform: "win32", checkSessionAuth };

  const staleV1 = {
    authenticated: true,
    initialized: true,
    coreId: "core-1",
    sessionId: "session-A",
    account: {
      displayName: "userA",
      nickname: "userA",
      nicknameIsCustom: false,
      nicknameVersion: 1,
      needsNickname: true,
      suggestedNickname: "Alice",
    },
  };
  core({
    "client/identity": () => ({ loginMethods: ["password"] }),
    "auth/status": () => {
      statusCall += 1;
      if (statusCall === 1) return staleV1;
      if (statusCall === 2) return new Promise((resolve) => { resolveStaleNormal = resolve; });
      if (statusCall === 3) return { authenticated: false, initialized: true, coreId: "core-1" };
      if (statusCall === 4) return new Promise((resolve) => { resolveStaleRetried = resolve; });
      if (statusCall === 5) {
        return {
          authenticated: true,
          initialized: true,
          coreId: "core-1",
          sessionId: "session-B",
          account: { displayName: "userB", nickname: "userB", nicknameVersion: 1, needsNickname: true, suggestedNickname: "Bob" },
        };
      }
      return { authenticated: false, initialized: true, coreId: "core-1" };
    },
    "user/nickname": () => ({
      nickname: "林舟",
      isCustom: true,
      version: 2,
      quota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
      needsNickname: false,
    }),
  });

  await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
  expect(host.querySelector("h1")?.textContent).toBe("怎么称呼你");

  // Start a normal refresh that will resolve late with stale nicknameVersion=1.
  await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
  expect(statusCall).toBe(2);

  // User saves Step 4 nickname -> version 2, needsNickname=false -> mounts workspace.
  await type(input("nickname"), "林舟");
  await submit();
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");

  // Delayed normal auth/status (version 1, needsNickname=true) arrives: must NOT revert to Step 4.
  await act(async () => {
    resolveStaleNormal(staleV1);
    await Promise.resolve();
  });
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
  expect(host.querySelector("h1")).toBeNull();

  // Trigger checkSessionAuth -> use_newer_token -> retried auth/status (line 300 branch) returning stale version 1.
  await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
  expect(checkSessionAuth).toHaveBeenCalledTimes(1);
  expect(statusCall).toBe(4);
  await act(async () => {
    resolveStaleRetried(staleV1);
    await Promise.resolve();
  });
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
  expect(host.querySelector("h1")).toBeNull();

  // Different session (session-B) with nicknameVersion=1 must still switch cleanly.
  await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
  expect(host.querySelector(".workspace-marker")).toBeNull();
  expect(host.querySelector("h1")?.textContent).toBe("怎么称呼你");
  expect(input("nickname").value).toBe("Bob");

  // Invalidation must still work normally (keep a client bridge without checkSessionAuth so LoginGate renders the bare login card).
  fixture.desktop = { mode: "client", platform: "win32" };
  await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
  expect(host.querySelector(".workspace-marker")).toBeNull();
  expect(host.querySelector("main.login-screen h1")?.textContent).toBe("登录或注册 NexBot");
});

it("never sends Electron float auth/status request when saved.origin mismatches window origin or Daemon snapshot belongs to another identity", async () => {
  const requestAuthStatus = vi.fn();
  let windowOrigin = "https://core-a.example";
  let saved = {
    origin: "https://core-b.example",
    coreId: "core-b",
    sessionId: "sess-b",
    token: "token-for-core-b",
  };
  let daemonSnap: { state: string; origin: string; coreId: string; sessionId: string; token: string } = {
    state: "active",
    origin: "https://core-b.example",
    coreId: "core-b",
    sessionId: "sess-b",
    token: "token-for-core-b",
  };
  const onReady = vi.fn();
  const gate = createWorkspaceFloatReadinessGate({
    getLoginEpoch: () => 1,
    getOrigin: () => windowOrigin,
    getSaved: () => saved,
    getDaemon: () => ({ sessionSnapshot: () => daemonSnap }),
    requestAuthStatus,
    onReady,
  });

  // Daemon switched saved to Core B while main window origin is still Core A: MUST NOT send Core B token to Core A!
  expect(await gate.ensureReady()).toBe(false);
  expect(requestAuthStatus).not.toHaveBeenCalled();
  expect(gate.floatOrigin()).toBeUndefined();

  // Even if saved still points to Core A, an authoritative Daemon snapshot for Core B MUST NOT fall back to saved.token.
  saved = { origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-a", token: "token-for-core-a" };
  expect(await gate.ensureReady()).toBe(false);
  expect(requestAuthStatus).not.toHaveBeenCalled();

  // Same origin & coreId, different sessionId in Daemon snapshot: MUST NOT send request.
  daemonSnap = { state: "active", origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-other", token: "token-other" };
  expect(await gate.ensureReady()).toBe(false);
  expect(requestAuthStatus).not.toHaveBeenCalled();

  // Mid-flight identity change or mismatched response coreId/sessionId MUST NOT unlock float.
  daemonSnap = { state: "active", origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-a", token: "fresh-token-a" };
  let resolveStatus!: (value: { authenticated: boolean; coreId: string; sessionId: string; account?: { needsNickname: boolean } }) => void;
  requestAuthStatus.mockImplementationOnce(() => new Promise((resolve) => { resolveStatus = resolve; }));
  const pending = gate.ensureReady();
  expect(requestAuthStatus).toHaveBeenCalledWith("https://core-a.example", "fresh-token-a");
  saved = { origin: "https://core-b.example", coreId: "core-b", sessionId: "sess-b", token: "token-for-core-b" };
  daemonSnap = { state: "active", origin: "https://core-b.example", coreId: "core-b", sessionId: "sess-b", token: "token-for-core-b" };
  resolveStatus({ authenticated: true, coreId: "core-a", sessionId: "sess-a", account: { needsNickname: false } });
  expect(await pending).toBe(false);
  expect(gate.floatOrigin()).toBeUndefined();
  expect(onReady).not.toHaveBeenCalled();

  // Matching origin, coreId, sessionId, but mismatched response coreId/sessionId MUST NOT unlock float.
  windowOrigin = "https://core-b.example";
  const onReset = vi.fn();
  const guardedGate = createWorkspaceFloatReadinessGate({
    getLoginEpoch: () => 1,
    getOrigin: () => windowOrigin,
    getSaved: () => saved,
    getDaemon: () => ({ sessionSnapshot: () => daemonSnap }),
    requestAuthStatus,
    onReset,
    onReady,
  });
  requestAuthStatus.mockResolvedValueOnce({
    authenticated: true,
    coreId: "core-wrong",
    sessionId: "sess-b",
    account: { needsNickname: false },
  });
  expect(await guardedGate.ensureReady()).toBe(false);
  expect(guardedGate.floatOrigin()).toBeUndefined();
  expect(onReset).toHaveBeenCalledTimes(1);

  // Matching origin, coreId, sessionId, and completed nickname unlocks float.
  requestAuthStatus.mockResolvedValueOnce({
    authenticated: true,
    coreId: "core-b",
    sessionId: "sess-b",
    account: { needsNickname: false },
  });
  expect(await gate.ensureReady()).toBe(true);
  expect(gate.floatOrigin()).toBe("https://core-b.example");
  expect(onReady).toHaveBeenCalledTimes(1);

  // Legacy mode (no daemon) with mismatched saved.origin MUST also send zero requests.
  const legacyRequest = vi.fn();
  const legacyGate = createWorkspaceFloatReadinessGate({
    getLoginEpoch: () => 1,
    getOrigin: () => "https://core-a.example",
    getSaved: () => ({ origin: "https://core-b.example", coreId: "core-b", sessionId: "sess-b", token: "tok-b" }),
    requestAuthStatus: legacyRequest,
  });
  expect(await legacyGate.ensureReady()).toBe(false);
  expect(legacyRequest).not.toHaveBeenCalled();
});

it("keeps Electron pending registration resume pinned to the registered session and cancels manual retry when Daemon switches accounts", () => {
  let saved = { origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-A" };
  let daemonSnap = { state: "active", origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-A" };
  const guard = createRegistrationResumeGuard({
    getSaved: () => saved,
    getDaemon: () => ({ sessionSnapshot: () => daemonSnap }),
    createId: () => "resume-1",
  });

  const armed = guard.arm({ origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-A" });
  expect(armed).toEqual({ id: "resume-1", origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-A" });
  expect(guard.resolveManualResume("resume-1")).toEqual({
    mode: "registration",
    expected: { id: "resume-1", origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-A" },
  });

  // Daemon switches to Account B on the SAME Core while waiting on the connection page.
  saved = { origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-B" };
  daemonSnap = { state: "active", origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-B" };
  expect(guard.isSuperseded()).toBe(true);
  expect(guard.resolveManualResume("resume-1")).toEqual({ mode: "cancelled" });
  expect(guard.get()).toBeUndefined();

  // Even after main clears pending onCommit, a stale click still carrying resume-1 is cancelled rather than resuming Account B.
  expect(guard.resolveManualResume("resume-1")).toEqual({ mode: "cancelled" });
});

it("keeps Electron connection.js registration retry bound to its resumeId across email continue/back and cancels when Daemon switches to Account B", async () => {
  const html = readFileSync(new URL("../../electron/client/index.html", import.meta.url), "utf8");
  const script = readFileSync(new URL("../../electron/client/connection.js", import.meta.url), "utf8");
  const bodyMatch = html.match(/<body[^>]*>([\s\S]*?)<script\s+src="connection\.js"><\/script>/);
  expect(bodyMatch).not.toBeNull();
  host.innerHTML = bodyMatch![1];

  let saved: { origin: string; coreId: string; sessionId: string } | undefined;
  let daemonSnap: { state: string; origin: string; coreId: string; sessionId: string } | undefined;
  let resumeSeq = 0;
  const guard = createRegistrationResumeGuard({
    getSaved: () => saved,
    getDaemon: () => (daemonSnap ? { sessionSnapshot: () => daemonSnap } : undefined),
    createId: () => `resume-${++resumeSeq}`,
  });

  let continueMode: "register" | "login" | "fail" = "register";
  let sessionChangedListener: (() => void) | undefined;
  const connectCalls: Array<Record<string, unknown>> = [];
  const nexBridge = {
    connection: vi.fn(async () => {
      if (guard.isSuperseded()) guard.clear();
      const pending = guard.get();
      return {
        origin: "https://core-a.example",
        name: "我的电脑",
        saved: Boolean(saved),
        resuming: false,
        error: "",
        ...(pending ? { registrationResumeId: pending.id } : {}),
      };
    }),
    loginMethods: vi.fn(async () => ["password"]),
    continueEmail: vi.fn(async ({ email }: { email: string }) => {
      if (continueMode === "fail") throw new Error("网络繁忙，请稍后重试");
      if (continueMode === "register") return { status: "register", email, resendAfterSeconds: 60 };
      return { status: "login", email };
    }),
    requestRegistrationCode: vi.fn(async () => ({ status: "accepted" })),
    registerEmail: vi.fn(async () => {
      saved = { origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-A" };
      daemonSnap = { state: "active", ...saved };
      const armed = guard.arm(saved);
      return {
        status: "registered",
        resumePending: true,
        resumeId: armed?.id,
        error: "账号已创建，但恢复工作台失败，请点击重新连接",
      };
    }),
    connect: vi.fn(async (settings: Record<string, unknown>) => {
      connectCalls.push(settings);
      if (!settings.resume) {
        guard.clear();
        throw new Error("邮箱或密码不正确");
      }
      const resolution = guard.resolveManualResume(settings.registrationResumeId);
      if (resolution.mode === "cancelled") {
        return { status: "resume_cancelled" };
      }
      return { status: "connected", mode: resolution.mode };
    }),
    cancelLogin: vi.fn(async () => { guard.clear(); }),
    cancelResume: vi.fn(async () => { guard.clear(); }),
    openExternal: vi.fn(async () => {}),
    onSessionChanged: vi.fn((cb: () => void) => {
      sessionChangedListener = cb;
      return () => { if (sessionChangedListener === cb) sessionChangedListener = undefined; };
    }),
  };

  const addedDocListeners: Array<[string, EventListenerOrEventListenerObject, AddEventListenerOptions | boolean | undefined]> = [];
  const activeTimers = new Set<ReturnType<typeof setTimeout>>();
  const sandboxDocument = new Proxy(document, {
    get(target, prop) {
      if (prop === "addEventListener") {
        return (type: string, listener: EventListenerOrEventListenerObject, options?: AddEventListenerOptions | boolean) => {
          addedDocListeners.push([type, listener, options]);
          target.addEventListener(type, listener, options);
        };
      }
      const value = Reflect.get(target, prop, target);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
  const sandboxWindow = new Proxy(window, {
    get(target, prop) {
      if (prop === "nex") return nexBridge;
      const value = Reflect.get(target, prop, target);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });

  const flush = async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await new Promise((resolve) => setTimeout(resolve, 0));
  };

  try {
    vm.runInNewContext(script, {
      window: sandboxWindow,
      document: sandboxDocument,
      TextEncoder,
      URL,
      console,
      setTimeout: (fn: (...args: unknown[]) => void, ms?: number, ...args: unknown[]) => {
        const id = setTimeout(() => {
          activeTimers.delete(id);
          fn(...args);
        }, ms);
        activeTimers.add(id);
        return id;
      },
      clearTimeout: (id: ReturnType<typeof setTimeout>) => {
        activeTimers.delete(id);
        clearTimeout(id);
      },
    });
    await flush();

    const emailEl = document.getElementById("email") as HTMLInputElement;
    const entryForm = document.getElementById("connection") as HTMLFormElement;
    const emailCodeEl = document.getElementById("email-code") as HTMLInputElement;
    const regPassEl = document.getElementById("reg-password") as HTMLInputElement;
    const regConfirmEl = document.getElementById("reg-password-confirm") as HTMLInputElement;
    const regForm = document.getElementById("step-email-register") as HTMLFormElement;
    const backBtn = document.getElementById("btn-back") as HTMLButtonElement;
    const retryBtn = document.getElementById("retry") as HTMLButtonElement;
    const errorEl = document.getElementById("error") as HTMLElement;
    const passEl = document.getElementById("password") as HTMLInputElement;
    const loginForm = document.getElementById("step-email-login") as HTMLFormElement;

    // 1. Register Account A -> receives resumePending with resume-1.
    emailEl.value = "alice@example.com";
    entryForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    emailCodeEl.value = "123456";
    regPassEl.value = "Secret123!";
    regConfirmEl.value = "Secret123!";
    regForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    expect(retryBtn.hidden).toBe(false);
    expect(errorEl.textContent).toContain("重新连接");

    // 2. Click email "继续" (enters password step) then click "返回" back to entry -> retry stays bound to resume-1.
    continueMode = "login";
    entryForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    expect(document.getElementById("step-email-login")?.hidden).toBe(false);
    backBtn.click();
    await flush();
    expect(retryBtn.hidden).toBe(false);

    // 3. Daemon switches to Account B on the SAME Core and main clears pending via clearIfDifferent (no onSessionChanged yet).
    saved = { origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-B" };
    daemonSnap = { state: "active", ...saved };
    expect(guard.clearIfDifferent(saved)).toBe(true);

    // 4. Click "重新连接": MUST still carry registrationResumeId="resume-1", get cancelled, hide retryBtn, and clear error.
    retryBtn.click();
    await flush();
    expect(connectCalls[0]).toEqual({ resume: true, registrationResumeId: "resume-1" });
    expect(retryBtn.hidden).toBe(true);
    expect(errorEl.textContent).toBe("");

    // 5. Re-arm registration resume-2, fail continueEmail, switch to B, click retry -> also carries resume-2 and cancels.
    continueMode = "register";
    entryForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    emailCodeEl.value = "123456";
    regPassEl.value = "Secret123!";
    regConfirmEl.value = "Secret123!";
    regForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    expect(retryBtn.hidden).toBe(false);

    continueMode = "fail";
    entryForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    expect(retryBtn.hidden).toBe(false);
    saved = { origin: "https://core-a.example", coreId: "core-a", sessionId: "sess-C" };
    daemonSnap = { state: "active", ...saved };
    guard.clearIfDifferent(saved);
    retryBtn.click();
    await flush();
    expect(connectCalls[1]).toEqual({ resume: true, registrationResumeId: "resume-2" });
    expect(retryBtn.hidden).toBe(true);
    expect(errorEl.textContent).toBe("");

    // 6. Explicitly abandoning recovery by submitting password login hides retryBtn even after login fails and user clicks back.
    continueMode = "register";
    entryForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    emailCodeEl.value = "123456";
    regPassEl.value = "Secret123!";
    regConfirmEl.value = "Secret123!";
    regForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    expect(retryBtn.hidden).toBe(false);

    continueMode = "login";
    entryForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    passEl.value = "wrong-pass";
    loginForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await flush();
    backBtn.click();
    await flush();
    expect(retryBtn.hidden).toBe(true);
  } finally {
    for (const id of activeTimers) clearTimeout(id);
    activeTimers.clear();
    for (const [type, listener, options] of addedDocListeners) {
      document.removeEventListener(type, listener, options);
    }
    document.body.classList.remove("ready");
  }
});

it("deletes the account and leaves through the same path as logout", async () => {
  const forgetLogin = vi.fn(async () => {});
  fixture.desktop = { mode: "client", platform: "android", forgetLogin };
  core({ "auth/status": () => ({ authenticated: true, initialized: true, sessionId: "session-1" }), "account/delete": () => ({ status: "deleting" }), "auth/logout": () => ({ ok: true }) });
  await renderGate();
  await click(button("注销账号"));
  expect(host.querySelector("dialog.account-logout-modal p")?.textContent).toBe("注销后账号立即失效，所有数据将被删除且无法恢复。");
  expect(button("取消")).toBeDefined();
  await click(button("注销"));
  expect(fixture.api).toHaveBeenCalledWith("account/delete", { confirm: "DELETE" });
  expect(forgetLogin).toHaveBeenCalledTimes(1);
});

it("shows Core's refusal for the owner account and stays signed in", async () => {
  const forgetLogin = vi.fn(async () => {});
  fixture.desktop = { mode: "client", platform: "android", forgetLogin };
  core({ "auth/status": () => ({ authenticated: true, initialized: true, sessionId: "session-1" }), "account/delete": () => { throw failure("这是这台 NexBot 的主账号，不能在这里注销", 403); } });
  await renderGate();
  await click(button("注销账号"));
  await click(button("注销"));
  expect(host.querySelector("dialog.account-logout-modal .login-error")?.textContent).toBe("这是这台 NexBot 的主账号，不能在这里注销");
  expect(forgetLogin).not.toHaveBeenCalled();
  expect(button("注销账号")).toBeDefined();
});

it("consults desktop.checkSessionAuth on auth/status HTTP 403/401 and keeps workspace mounted when authority reports valid or network_error", async () => {
  const checkSessionAuth = vi.fn();
  const forgetLogin = vi.fn<() => Promise<{ kept?: boolean; reason?: string }>>(async () => ({ kept: false }));
  fixture.desktop = { mode: "client", platform: "win32", checkSessionAuth, forgetLogin };
  const authed = {
    authenticated: true,
    initialized: true,
    coreId: "core-1",
    sessionId: "session-1",
    account: { displayName: "林舟", needsNickname: false },
  };
  let statusHandler: () => unknown = () => authed;
  core({ "auth/status": () => statusHandler() });

  let rotatedEvents = 0;
  let expiredEvents = 0;
  const onRotated = () => { rotatedEvents += 1; };
  const onExpired = () => { expiredEvents += 1; };
  window.addEventListener("nex-session-rotated", onRotated);
  window.addEventListener("nex-session-expired", onExpired);
  try {
    await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
    expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");

    // 1. Transient HTTP 403 from proxy/WAF -> consults checkSessionAuth -> valid -> retries GET auth/status and stays mounted.
    let failOnce403 = true;
    statusHandler = () => {
      if (failOnce403) {
        failOnce403 = false;
        throw failure("Forbidden", 403);
      }
      return authed;
    };
    checkSessionAuth.mockResolvedValueOnce({ action: "valid", session: { loginGeneration: 1, tokenVersion: 1 } });
    await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
    expect(checkSessionAuth).toHaveBeenCalledTimes(1);
    expect(forgetLogin).not.toHaveBeenCalled();
    expect(rotatedEvents).toBeGreaterThanOrEqual(1);
    expect(expiredEvents).toBe(0);
    expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");

    // 2. HTTP 401 -> checkSessionAuth returns network_error -> keeps workspace mounted and surfaces retry prompt.
    statusHandler = () => { throw failure("Unauthorized", 401); };
    checkSessionAuth.mockResolvedValueOnce({ action: "network_error" });
    await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
    expect(checkSessionAuth).toHaveBeenCalledTimes(2);
    expect(forgetLogin).not.toHaveBeenCalled();
    expect(expiredEvents).toBe(0);
    expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
    expect(host.querySelector(".boot [role='alert']")?.textContent).toBe("网络暂不可用，请重试");

    // 3. Retry check hits HTTP 403 -> authority returns use_newer_token -> retried GET auth/status still fails transiently -> stays mounted with visible transient banner!
    statusHandler = () => { throw failure("Forbidden", 403); };
    checkSessionAuth.mockResolvedValueOnce({ action: "use_newer_token", session: { loginGeneration: 1, tokenVersion: 2 } });
    await click(button("重新检查"));
    expect(checkSessionAuth).toHaveBeenCalledTimes(3);
    expect(forgetLogin).not.toHaveBeenCalled();
    expect(expiredEvents).toBe(0);
    expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
    expect(host.querySelector(".boot")).toBeNull();
    expect((host.querySelector(".workspace-marker")?.parentElement as HTMLElement | null)?.style.display).toBe("contents");
    expect(host.querySelector(".auth-transient-banner")?.textContent).toContain("登录状态同步中，请稍后重试");

    // 4. Confirmed invalidated by checkSessionAuth, but forgetLogin keeps session -> stays mounted without nex-session-expired.
    statusHandler = () => { throw failure("Unauthorized", 401); };
    checkSessionAuth.mockResolvedValueOnce({ action: "invalidated" });
    forgetLogin.mockResolvedValueOnce({ kept: true, reason: "network_error" });
    await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
    expect(checkSessionAuth).toHaveBeenCalledTimes(4);
    expect(forgetLogin).toHaveBeenCalledTimes(1);
    expect(expiredEvents).toBe(0);
    expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");

    // 5. Confirmed invalidated by both checkSessionAuth and forgetLogin -> tears down workspace and emits nex-session-expired.
    checkSessionAuth.mockResolvedValueOnce({ action: "invalidated" });
    forgetLogin.mockResolvedValueOnce({ kept: false });
    await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
    expect(checkSessionAuth).toHaveBeenCalledTimes(5);
    expect(forgetLogin).toHaveBeenCalledTimes(2);
    expect(expiredEvents).toBe(1);
    expect(host.querySelector(".workspace-marker")).toBeNull();
  } finally {
    window.removeEventListener("nex-session-rotated", onRotated);
    window.removeEventListener("nex-session-expired", onExpired);
  }
});

it("treats HTTP 403 on auth/status as transient in plain browsers while still clearing login on HTTP 401", async () => {
  fixture.desktop = undefined;
  let statusHandler: () => unknown = () => ({
    authenticated: true,
    initialized: true,
    coreId: "core-1",
    sessionId: "session-1",
    account: { displayName: "林舟", needsNickname: false },
  });
  core({
    "client/identity": () => ({ loginMethods: ["password"] }),
    "auth/status": () => statusHandler(),
  });

  await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");

  // Proxy/WAF 403 must not evict an authenticated plain-browser workspace.
  statusHandler = () => { throw failure("Forbidden", 403); };
  await act(async () => { window.dispatchEvent(new Event("nex-session-check")); });
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");

  // Genuine HTTP 401 still clears authenticated state and returns to login.
  statusHandler = () => { throw failure("Unauthorized", 401); };
  await click(button("重新检查"));
  expect(host.querySelector(".workspace-marker")).toBeNull();
});

it("displays a visible non-blocking transient banner on background/foreground refresh errors and clears it on recovery", async () => {
  vi.useFakeTimers();
  const checkSessionAuth = vi.fn();
  const forgetLogin = vi.fn<() => Promise<{ kept?: boolean; reason?: string }>>(async () => ({ kept: false }));
  fixture.desktop = { mode: "client", platform: "win32", checkSessionAuth, forgetLogin };
  const authed = {
    authenticated: true,
    initialized: true,
    coreId: "core-bg",
    sessionId: "session-bg",
    account: { displayName: "林舟", needsNickname: false },
  };
  let statusHandler: () => unknown = () => authed;
  core({ "auth/status": () => statusHandler() });

  await renderGate(createElement("div", { className: "workspace-marker" }, "工作台内容"));
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
  expect(host.querySelector(".auth-transient-banner")).toBeNull();

  // Trigger a normal foreground/background refresh (denied=false) after FOREGROUND_CHECK_MIN_INTERVAL.
  statusHandler = () => { throw failure("Forbidden", 403); };
  checkSessionAuth.mockResolvedValueOnce({ action: "network_error" });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(60_000);
    window.dispatchEvent(new Event("online"));
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(checkSessionAuth).toHaveBeenCalledTimes(1);
  expect(forgetLogin).not.toHaveBeenCalled();
  expect(host.querySelector(".boot")).toBeNull();
  expect((host.querySelector(".workspace-marker")?.parentElement as HTMLElement | null)?.style.display).toBe("contents");
  expect(host.querySelector(".auth-transient-banner")?.textContent).toContain("网络暂不可用，请重试");

  // Retrying via the banner button when authority says valid but retried GET still fails shows sync copy visibly.
  checkSessionAuth.mockResolvedValueOnce({ action: "valid", session: { loginGeneration: 1, tokenVersion: 1 } });
  await click(button("重新检查"));
  expect(checkSessionAuth).toHaveBeenCalledTimes(2);
  expect(host.querySelector(".boot")).toBeNull();
  expect((host.querySelector(".workspace-marker")?.parentElement as HTMLElement | null)?.style.display).toBe("contents");
  expect(host.querySelector(".auth-transient-banner")?.textContent).toContain("登录状态同步中，请稍后重试");

  // Once connectivity recovers, clicking retry clears the transient banner cleanly.
  statusHandler = () => authed;
  await click(button("重新检查"));
  expect(host.querySelector(".auth-transient-banner")).toBeNull();
  expect(host.querySelector(".workspace-marker")?.textContent).toBe("工作台内容");
});
