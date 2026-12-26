// @vitest-environment happy-dom
import { act, createElement, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

type Bridge = { mode?: string; platform?: string; openExternal?: (url: string) => Promise<void>; focusWindow?: () => Promise<void>; forgetLogin?: () => Promise<void> };
const fixture = vi.hoisted(() => ({ api: vi.fn(), desktop: undefined as undefined | Bridge }));
vi.mock("./api", async (importOriginal) => ({
  ...await importOriginal<typeof import("./api")>(),
  api: fixture.api,
  get desktop() { return fixture.desktop; },
}));
vi.mock("./local-content-cache", () => ({ clearLocalCache: vi.fn(), purgeLocalCache: vi.fn(async () => {}) }));
import { AccountDeletion, LoginGate } from "./auth";
import { AccountMethods } from "./AccountMethods";
import { LoginMethods, RegistrationPage, shownLoginMethods, type LoginSession } from "./LoginMethods";
import { DEFAULT_PRIVACY_URL, privacyPolicyUrl } from "./privacy-url";

const session: LoginSession = { token: "t".repeat(43), coreId: "core-1", sessionId: "session-1", expiresAt: Date.now() + 3_600_000 };
const failure = (message: string, status: number) => Object.assign(new Error(message), { status });
let root: Root, host: HTMLDivElement;
const finish = vi.fn<(session: LoginSession) => Promise<void>>(async () => {});
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: true, json: async () => ({}) }));
  history.replaceState(null, "", "/");
  fixture.desktop = undefined;
  fixture.api.mockReset();
  finish.mockClear();
  host = document.createElement("div"); document.body.append(host); root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); vi.useRealTimers(); vi.restoreAllMocks(); });

/** Routes every `api` call by path; an unexpected route fails the test. */
function core(routes: Record<string, (body: Record<string, unknown>) => unknown>) {
  fixture.api.mockImplementation(async (route: string, body: Record<string, unknown> = {}) => {
    const handler = routes[route];
    if (!handler) throw new Error(`unexpected ${route}`);
    return handler(body);
  });
}
function Harness({ passwordOnly = false }: { passwordOnly?: boolean }) {
  const [error, setError] = useState("");
  return createElement(LoginMethods, { passwordOnly, error, setError, finish });
}
const mount = () => act(async () => root.render(createElement(Harness)));
const button = (label: string) => [...host.querySelectorAll<HTMLButtonElement>("button")].find((item) => item.textContent?.trim() === label);
const click = (target: HTMLElement | undefined) => act(async () => { target!.click(); });
const type = (input: HTMLInputElement, value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});
const submit = () => act(async () => host.querySelector<HTMLFormElement>(".login-form")!.requestSubmit());
const routesCalled = () => fixture.api.mock.calls.map(([route]) => route);

it("shows only the methods this client supports, email first, and keeps email when Core offers nothing known", () => {
  expect(shownLoginMethods(["password", "sms", "browser:google", "browser:apple", "apple"])).toEqual(["password", "sms", "browser:google", "browser:apple"]);
  expect(shownLoginMethods(["password"])).toEqual(["password"]);
  expect(shownLoginMethods(["one-time-code"])).toEqual(["password"]);
  expect(shownLoginMethods(undefined)).toEqual(["password"]);
});

it("keeps the email and password form unchanged when Core offers only password", async () => {
  core({ "client/identity": () => ({ loginMethods: ["password"] }), "auth/start": () => ({ transactionId: "t", bindingToken: "b", stepId: "s" }), "auth/respond": () => session });
  await mount();
  expect(host.querySelector(".login-tabs")).toBeNull();
  expect(host.querySelector(".login-provider")).toBeNull();
  expect(host.querySelector(".login-signup a")?.textContent).toBe("去注册");
  await type(host.querySelector<HTMLInputElement>('input[name="email"]')!, "user@example.test");
  await type(host.querySelector<HTMLInputElement>('input[name="password"]')!, "synthetic-password");
  await submit();
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.not.objectContaining({ method: expect.anything() }));
  expect(fixture.api).toHaveBeenCalledWith("auth/respond", { transactionId: "t", bindingToken: "b", stepId: "s", password: "synthetic-password" });
  expect(finish).toHaveBeenCalledWith(session);
});

it("logs in by phone: one code, a wrong attempt retried on the same transaction, then the login result", async () => {
  const respond = vi.fn().mockRejectedValueOnce(failure("验证码错误", 401)).mockResolvedValueOnce(session);
  core({
    "client/identity": () => ({ loginMethods: ["password", "sms", "browser:google", "browser:apple", "apple"] }),
    "auth/start": () => ({ transactionId: "sms-t", bindingToken: "sms-b", stepId: "sms-s", challenge: "sms_otp", expiresAt: Date.now() + 600_000, resendAfterSeconds: 60 }),
    "auth/respond": (body) => respond(body),
  });
  await mount();
  expect([...host.querySelectorAll(".login-tabs button")].map((item) => [item.textContent, item.getAttribute("aria-pressed")])).toEqual([["邮箱", "true"], ["手机号", "false"]]);
  expect([...host.querySelectorAll(".login-provider")].map((item) => item.textContent)).toEqual(["使用 Google 继续", "使用 Apple 继续"]);
  await click(button("手机号"));
  await type(host.querySelector<HTMLInputElement>('input[name="phone"]')!, "13800000000");
  await click(button("获取验证码"));
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.objectContaining({ method: "sms", account: "13800000000", name: "网页浏览器" }));
  expect(button("60 秒后重发")?.disabled).toBe(true);
  const code = host.querySelector<HTMLInputElement>('input[name="code"]')!;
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
  expect(host.querySelector(".login-tabs")).toBeNull();
  await click(button("使用 Google 继续"));
  expect(open).toHaveBeenCalledWith("", "_blank");
  expect(tab.opener).toBeNull();
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.objectContaining({ method: "browser", provider: "google" }));
  expect(tab.location.replace).toHaveBeenCalledWith(url);
  expect(host.querySelector(".login-waiting [role=status]")?.textContent).toBe("请在浏览器中完成 Google 登录");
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
  await click(button("使用 Google 继续"));
  expect(open).not.toHaveBeenCalled();
  expect(openExternal).toHaveBeenCalledWith("https://user.example.test/nexbot/authorize");
  expect(fixture.api).toHaveBeenCalledWith("auth/start", expect.objectContaining({ method: "browser", provider: "google", name: "NexBot Client" }));
});

const input = (name: string) => host.querySelector<HTMLInputElement>(`input[name="${name}"]`)!;

it("defaults registration to email and keeps form data and the resend timer across method switches", async () => {
  core({
    "client/identity": () => ({ loginMethods: ["sms", "password", "browser:google", "browser:apple"] }),
    "auth/register/code": () => ({ status: "accepted" }),
    "auth/register": () => ({ status: "registered" }),
  });
  await act(async () => root.render(createElement(RegistrationPage, { available: true, privacyLink: null, finish })));
  expect(host.querySelector(".login-tabs button")?.textContent).toBe("邮箱");
  expect(button("邮箱")?.getAttribute("aria-pressed")).toBe("true");
  await type(input("displayName"), "  林舟  ");
  await type(input("email"), "lin@example.test");
  await click(button("获取验证码"));
  expect(fixture.api).toHaveBeenCalledWith("auth/register/code", { email: "lin@example.test" });
  await click(button("手机号"));
  expect(button("继续")).toBeDefined();
  expect(host.querySelectorAll(".login-provider")).toHaveLength(2);
  await click(button("邮箱"));
  expect(input("email").value).toBe("lin@example.test");
  expect(host.querySelector<HTMLButtonElement>(".login-code button")?.disabled).toBe(true);
  await type(input("code"), "123456");
  await type(input("password"), "synthetic-password");
  await submit();
  expect(fixture.api).toHaveBeenCalledWith("auth/register", {
    email: "lin@example.test", displayName: "林舟", code: "123456", password: "synthetic-password",
  });
  expect(host.querySelector("h1")?.textContent).toBe("注册成功");
  expect(host.querySelector("a.primary")?.getAttribute("href")).toBe("#login");
  expect(finish).not.toHaveBeenCalled();
});

it("retries a legacy invitation challenge in place without discarding the email or nickname", async () => {
  const invite = "ABCDEFGH-JKLMNOPQ-RSTUVWXY";
  core({
    "client/identity": () => ({ loginMethods: ["password"] }),
    "auth/register/code": body => {
      if (body.invite !== invite) throw Object.assign(failure("需要邀请码", 409), { code: "invite_required" });
      return { status: "accepted" };
    },
    "auth/register": () => ({ status: "registered" }),
  });
  await act(async () => root.render(createElement(RegistrationPage, { available: true, privacyLink: null, finish })));
  expect(host.querySelector(".login-tabs")).toBeNull();
  expect(input("invite")).toBeNull();
  await type(input("displayName"), "林舟");
  await type(input("email"), "lin@example.test");
  await click(button("获取验证码"));
  expect(host.querySelector(".login-error a")).toBeNull();
  await type(input("invite"), invite);
  await click(button("获取验证码"));
  expect(fixture.api).toHaveBeenLastCalledWith("auth/register/code", { email: "lin@example.test", invite });
  await type(input("code"), "123456");
  await type(input("password"), "synthetic-password");
  await submit();
  expect(fixture.api).toHaveBeenLastCalledWith("auth/register", {
    email: "lin@example.test", displayName: "林舟", code: "123456", password: "synthetic-password", invite,
  });
  expect(host.querySelector("h1")?.textContent).toBe("注册成功");
  expect(finish).not.toHaveBeenCalled();
});

const choiceIds = { transactionId: "choice-t", bindingToken: "choice-b", stepId: "choice-s" };
const choice = (provider: string) => ({ ...choiceIds, status: "choose_account", provider, expiresAt: Date.now() + 600_000 });

it("keeps a verified phone on the choice transaction when the original password is wrong", async () => {
  const respond = vi.fn().mockResolvedValueOnce(choice("phone")).mockRejectedValueOnce(failure("密码错误", 400)).mockResolvedValueOnce(session);
  core({
    "client/identity": () => ({ loginMethods: ["sms", "password"] }),
    "auth/start": () => ({ transactionId: "t", bindingToken: "b", stepId: "s" }),
    "auth/respond": body => respond(body),
  });
  await mount();
  await click(button("手机号"));
  await type(input("phone"), "13800000000"); await click(button("获取验证码"));
  await type(input("code"), "123456"); await submit();
  expect(finish).not.toHaveBeenCalled();
  await click(button("用原邮箱登录并绑定"));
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
    await click(button("手机号"));
    await type(input("phone"), "13800000000"); await click(button("获取验证码"));
    await type(input("code"), "123456"); await submit();
    await click(button("用原邮箱登录并绑定"));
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
  await click(button("手机号"));
  await type(input("phone"), "13800000000"); await click(button("获取验证码"));
  await type(input("code"), "123456"); await submit();
  await click(button("用原邮箱登录并绑定"));
  await type(input("email"), "original@example.test"); await type(input("password"), "wrong");
  await submit();
  await act(async () => { await vi.advanceTimersByTimeAsync(6_000); });
  expect(host.querySelector(".login-choice")).not.toBeNull();
  await act(async () => { rejectLink(failure("密码错误", 400)); await Promise.resolve(); });
  expect(host.querySelector(".login-choice")).toBeNull();
  expect(host.querySelector(".login-error")?.textContent).toBe("验证已过期，请重新登录");
  expect(finish).not.toHaveBeenCalled();
});

it("resolves privacy policy URL over HTTPS only and falls back to official hosted URL", () => {
  expect(privacyPolicyUrl("https://core.example.com")).toBe("https://core.example.com/privacy.html");
  expect(privacyPolicyUrl("https://core.example.com:8443/path")).toBe("https://core.example.com:8443/privacy.html");
  expect(privacyPolicyUrl("http://127.0.0.1:8799")).toBe(DEFAULT_PRIVACY_URL);
  expect(privacyPolicyUrl("https://abc.nexbot.invalid")).toBe(DEFAULT_PRIVACY_URL);
  expect(privacyPolicyUrl("")).toBe(DEFAULT_PRIVACY_URL);
});

it("stops Apple polling at the choice, allows cancellation and requires a second click to register", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  fixture.desktop = { mode: "client", openExternal: vi.fn(async () => {}) };
  core({
    "client/identity": () => ({ loginMethods: ["browser:apple"] }),
    "auth/start": () => ({ transactionId: "a", bindingToken: "b", authorizeUrl: "https://user.example.test/authorize", expiresAt: Date.now() + 600_000 }),
    "auth/poll": () => choice("apple"), "auth/respond": () => session,
  });
  await mount();
  for (let attempt = 0; attempt < 2; attempt++) {
    await click(button("使用 Apple 继续"));
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    await click(button("注册新账号"));
    expect(host.textContent).toContain("空白工作区");
    expect(routesCalled()).not.toContain("auth/respond");
    expect(finish).not.toHaveBeenCalled();
    if (attempt === 0) await click(button("取消"));
  }
  expect(routesCalled().filter(route => route === "auth/poll")).toHaveLength(2);
  await click(button("确认注册新账号"));
  expect(fixture.api).toHaveBeenLastCalledWith("auth/respond", { ...choiceIds, choice: "register" });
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

const renderGate = () => act(async () => root.render(createElement(LoginGate, { children: createElement(AccountDeletion) })));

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
