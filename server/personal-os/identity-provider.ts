// A first-party bridge for the existing nex_user service. It is deliberately
// separate from Core's identity mapping and from the future native-v1 adapter.
import { createHash, createHmac, randomBytes } from "node:crypto";
import { looksLikeEmail } from "../../shared/user-profile.ts";
import { canonicalIp } from "./net-guard.ts";

export const NEX_USER_ORIGIN = "https://user.nexorai.com.cn";
const NEXBOT_COOKIE_NAME = "nexbot_session";
const isNexBotCookie = (value: string) => /^nexbot_[a-f0-9]{64}$/.test(value);
const SMS_CODE_ROUTE = "/v1/nexbot/sms/code", SMS_LOGIN_ROUTE = "/v1/nexbot/login/sms";
const EMAIL_CONTINUE_ROUTE = "/v1/nexbot/email/continue";
const REGISTER_CODE_ROUTE = "/v1/nexbot/register/code", REGISTER_ROUTE = "/v1/nexbot/register";
const TOKEN_ROUTE = "/v1/nexbot/token", APPLE_LOGIN_ROUTE = "/v1/nexbot/login/apple", DELETE_ROUTE = "/v1/nexbot/account/delete", PROVIDERS_ROUTE = "/v1/nexbot/providers";
/** Sign-in methods the user center offers besides email and password. */
export interface ProviderCapabilities { phone: boolean; google: boolean; apple: boolean; appleNative: boolean }
export type BrowserProvider = "google" | "apple";
export type AccountAction = "methods" | "link/start" | "link/poll" | "link/confirm";
export interface AccountChoice { provider: BrowserProvider | "phone"; ticket: string; expiresAt: number }
interface RegisterAddress { email: string; invite?: string }
export interface RegisterInput extends RegisterAddress { displayName: string; code: string; password: string }
const CHOICE_ROUTE = "/v1/nexbot/login/choice", ACCOUNT_PREFIX = "/v1/nexbot/account/";
export interface AppleCredential { identityToken: string; nonce: string; authorizationCode?: string; givenName?: string; familyName?: string }
export class IdentityError extends Error {
  /** True when upstream or local preflight definitely refused without mutating state. */
  readonly definiteRefusal: boolean;
  readonly code?: string;
  constructor(readonly status: number, message: string, options?: { definiteRefusal?: boolean; code?: string }) {
    super(message);
    this.definiteRefusal = options?.definiteRefusal ?? (status >= 400 && status < 500);
    this.code = options?.code;
  }
}
export interface UpstreamSession { cookie: string; csrf: string; subject: string; displayName: string; email?: string; expiresAt: number; isInternal?: boolean }
/** The client a login request came from, as Core saw it. `bucket` carries the rate-limit key (including "unknown") when `ip` is missing. */
export interface ClientContext { ip?: string; bucket?: string }
export interface IdentityProvider {
  login(account: string, password: string, client?: ClientContext): Promise<UpstreamSession>;
  status(session: UpstreamSession): Promise<{ subject: string; displayName: string; email?: string; isInternal?: boolean }>;
  revoke(session: UpstreamSession): Promise<void>;
}
export function identityBase(value: unknown, allowFixtureHttp = false) {
  if (typeof value !== "string" || value.length > 2048) throw new IdentityError(400, "请输入有效的用户中心地址");
  let url: URL;
  try { url = new URL(value); } catch { throw new IdentityError(400, "请输入有效的用户中心地址"); }
  const fixture = allowFixtureHttp && url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname);
  if ((!fixture && url.protocol !== "https:") || url.username || url.password || url.search || url.hash || url.pathname !== "/") throw new IdentityError(400, "用户中心须使用 HTTPS 根地址");
  return url.origin;
}
/** The canonical text form nex_user expects (Go netip), or undefined when the address is unusable. */
export function clientAddress(value: string | undefined) {
  return canonicalIp(value);
}
/**
 * nex_user sees every NexBot login arrive from this Core. Core vouches for the
 * client address it saw so the user center can rate-limit per client (see
 * nex_user docs/nexbot-registration.md). Without a secret or a usable address
 * no headers are sent, and the phone endpoints refuse the request.
 */
export function clientAttestation(secret: Buffer | undefined, method: string, route: string, ip: string | undefined, at = Date.now()): Record<string, string> {
  const address = clientAddress(ip);
  if (!secret || !address) return {};
  const timestamp = String(Math.floor(at / 1000));
  const signature = createHmac("sha256", secret).update(`nexbot-client-v1\n${method}\n${route}\n${address}\n${timestamp}`).digest("base64url");
  return { "X-NexBot-Client-IP": address, "X-NexBot-Client-Timestamp": timestamp, "X-NexBot-Client-Signature": signature };
}
/**
 * Extends clientAttestation with a one-time nonce and HMAC over the exact raw
 * request body bytes so captured headers cannot be replayed or reused with a
 * substituted payload (used by /v1/nexbot/email/continue).
 */
export function clientBodyAttestation(
  secret: Buffer | undefined,
  method: string,
  route: string,
  ip: string | undefined,
  bodyText: string,
  at = Date.now(),
  nonce = randomBytes(16).toString("hex"),
): Record<string, string> {
  const base = clientAttestation(secret, method, route, ip, at);
  const address = base["X-NexBot-Client-IP"];
  const timestamp = base["X-NexBot-Client-Timestamp"];
  if (!secret || !address || !timestamp) return {};
  const bodyHash = createHash("sha256").update(bodyText, "utf8").digest("hex");
  const bodySignature = createHmac("sha256", secret)
    .update(`nexbot-body-v1\n${method}\n${route}\n${address}\n${timestamp}\n${nonce}\n${bodyHash}`)
    .digest("base64url");
  return {
    ...base,
    "X-NexBot-Client-Nonce": nonce,
    "X-NexBot-Client-Body-Signature": bodySignature,
  };
}
function bounded(value: unknown, max = 200): string {
  if (typeof value !== "string" || !value.trim() || value.length > max || ["\r", "\n", "\0"].some((character) => value.includes(character))) throw new IdentityError(502, "用户中心返回了无效的身份结果");
  return value;
}
async function errorCode(response: Response) {
  if (!response.headers.get("content-type")?.includes("application/json")) { await response.body?.cancel(); return ""; }
  try {
    const text = await response.text();
    const code = text.length <= 4096 ? (JSON.parse(text) as { error?: unknown }).error : undefined;
    return typeof code === "string" ? code : "";
  } catch { return ""; }
}
function failure(route: string, status: number, code: string) {
  if (route === EMAIL_CONTINUE_ROUTE) {
    if (status === 400) return new IdentityError(400, "请输入有效的邮箱地址");
    if (status === 429) return new IdentityError(429, "验证码发送太频繁，请稍后再试");
    if (
      status === 404 ||
      (status === 403 && (code === "client_attestation_required" || code === "invalid_invite" || code === "invite_required")) ||
      (status === 409 && code === "invite_required") ||
      (status === 503 && code === "registration_unavailable")
    ) {
      return new IdentityError(503, "邮箱注册暂未开放", { code: "email_continue_unavailable" });
    }
    if (status === 503 && code === "email_unavailable") {
      return new IdentityError(503, "邮件暂时无法发送，请稍后重试");
    }
    if (status === 503) return new IdentityError(503, "用户中心暂时不可用，请稍后重试");
    return new IdentityError(502, "用户中心服务异常，请稍后重试");
  }
  if (route === REGISTER_CODE_ROUTE || route === REGISTER_ROUTE) {
    if (code === "invalid_invite" || code === "invite_required" || code === "registration_unavailable") {
      return new IdentityError(503, "邮箱注册暂未开放");
    }
    if (status === 409) return new IdentityError(409, "该邮箱已注册，请直接登录");
    if (status === 400) {
      return new IdentityError(
        400,
        route === REGISTER_CODE_ROUTE ? "请输入有效的邮箱地址" : "请检查填写的注册信息，密码至少 8 个字符",
      );
    }
    if (status === 401 && route === REGISTER_ROUTE) return new IdentityError(401, "邮箱验证码错误或已过期");
    if (status === 429) {
      return new IdentityError(
        429,
        route === REGISTER_CODE_ROUTE ? "验证码发送太频繁，请稍后再试" : "注册尝试过多，请稍后重试",
      );
    }
    if (status === 503 && code === "email_unavailable") return new IdentityError(503, "邮件暂时无法发送，请稍后重试");
    if (status === 503) return new IdentityError(503, "用户中心暂时不可用，请稍后重试");
    if (status === 404 || status === 403) return new IdentityError(503, "邮箱注册暂未开放");
    return new IdentityError(502, "用户中心服务异常，请稍后重试");
  }
  if (route === SMS_CODE_ROUTE || route === SMS_LOGIN_ROUTE) {
    if (status === 400) return new IdentityError(400, code === "unsupported_phone_region" ? "目前仅支持中国大陆手机号" : "请输入有效的手机号");
    if (status === 401) return new IdentityError(401, "验证码错误或已过期");
    if (status === 429) return new IdentityError(429, route === SMS_CODE_ROUTE ? "验证码发送太频繁，请稍后再试" : "尝试次数过多，请稍后重试");
    if (status === 503 && code === "sms_unavailable") return new IdentityError(503, "短信暂时无法发送，请稍后重试");
    // An older user center (404), a missing Core secret there (403) or no SMS provider.
    if (status === 404 || status === 403 || code === "phone_login_unavailable") return new IdentityError(503, "手机号登录暂未开放");
    return new IdentityError(503, "用户中心暂时不可用，请稍后重试");
  }
  // An older user center has no capability route: it offers nothing beyond email and password.
  if (route === PROVIDERS_ROUTE) return new IdentityError(status === 404 ? 404 : 503, "用户中心暂时不可用，请稍后重试");
  if (route === TOKEN_ROUTE) {
    if (status === 400 || status === 401) return new IdentityError(401, "登录已失效，请重新登录");
    if (status === 429) return new IdentityError(429, "尝试次数过多，请稍后重试");
    if (status === 403 || status === 404) return new IdentityError(503, "该登录方式暂未开放");
    return new IdentityError(503, "用户中心暂时不可用，请稍后重试");
  }
  if (route === APPLE_LOGIN_ROUTE) {
    if (status === 401 || status === 400) return new IdentityError(401, "Apple 登录失败，请重试");
    if (status === 409) return new IdentityError(409, "该邮箱已注册，请先用原来的方式登录");
    if (status === 429) return new IdentityError(429, "尝试次数过多，请稍后重试");
    if (status === 403 || status === 404 || code === "apple_login_unavailable") return new IdentityError(503, "Apple 登录暂未开放");
    return new IdentityError(503, "用户中心暂时不可用，请稍后重试");
  }
  if (route === CHOICE_ROUTE || (route.startsWith(ACCOUNT_PREFIX) && route !== DELETE_ROUTE)) {
    if (status === 410 || code === "invalid_grant") return new IdentityError(410, code === "authorization_cancelled" ? "已取消授权" : "验证已过期，请重试");
    if (status === 409) return new IdentityError(409, code === "email_in_use" ? "该邮箱已关联其他账号" : "该登录方式已绑定，不能重复绑定或合并账号");
    if (status === 401 && route === CHOICE_ROUTE) return new IdentityError(400, "原邮箱或密码不正确");
    if (status === 401 && route.startsWith(ACCOUNT_PREFIX)) {
      if (code === "wrong_password") return new IdentityError(400, "当前账号密码不正确");
      if (code === "wrong_code") return new IdentityError(400, "验证码错误或已过期");
      return new IdentityError(401, "登录已失效，请重新登录");
    }
    if (status === 400) return new IdentityError(400, code === "wrong_password" ? "当前账号密码不正确" : code === "wrong_code" ? "验证码错误或已过期" : code === "unsupported_phone_region" ? "目前仅支持中国大陆手机号" : "请检查填写的信息");
    if (status === 403 || status === 404) {
      if (route === CHOICE_ROUTE) return new IdentityError(503, "当前暂不支持完成账号注册或绑定，请稍后重试");
      if (status === 403 && code === "client_attestation_required") return new IdentityError(503, "服务认证配置异常，请稍后重试");
      return new IdentityError(503, "账号绑定暂未开放");
    }
  }
  if (route === DELETE_ROUTE) {
    if (status === 400) return new IdentityError(400, "注销请求无效", { definiteRefusal: true });
    if (status === 403 && code === "admin_cannot_delete") return new IdentityError(403, "管理员账号不能注销", { definiteRefusal: true });
    if (status === 401) return new IdentityError(401, "登录已失效，请重新登录", { definiteRefusal: true });
    if (status === 429) return new IdentityError(429, "请求过于频繁，请稍后重试", { definiteRefusal: true });
    if (status === 403 || status === 404) return new IdentityError(503, "暂时无法注销账号，请稍后重试", { definiteRefusal: true });
    return new IdentityError(503, "用户中心暂时不可用，请稍后重试", { definiteRefusal: false });
  }
  if (status === 404 && route === "/v1/nexbot/login") return new IdentityError(404, "用户中心尚未支持 NexBot 独立登录");
  if (status === 401 || status === 403) return new IdentityError(401, "邮箱或密码不正确，或登录已失效");
  if (status === 429) return new IdentityError(429, "登录尝试过多，请稍后重试");
  return new IdentityError(503, "用户中心暂时不可用，请稍后重试");
}
export class NexUserProvider implements IdentityProvider {
  constructor(readonly base: string, readonly signal: AbortSignal, private readonly attestationSecret?: Buffer) {}
  private async request(route: string, data?: unknown, session?: UpstreamSession, client?: ClientContext, bindBody = false) {
    let response: Response;
    const cookieName = session && isNexBotCookie(session.cookie) ? NEXBOT_COOKIE_NAME : "user_session";
    const bodyText = data === undefined ? undefined : JSON.stringify(data);
    const attestation = bodyText !== undefined && client
      ? (bindBody
        ? clientBodyAttestation(this.attestationSecret, "POST", route, client.ip, bodyText)
        : clientAttestation(this.attestationSecret, "POST", route, client.ip))
      : {};
    try {
      response = await fetch(this.base + route, { method: bodyText === undefined ? "GET" : "POST", redirect: "error", signal: AbortSignal.any([this.signal, AbortSignal.timeout(5_000)]), headers: { Accept: "application/json", ...(bodyText === undefined ? {} : { "Content-Type": "application/json", Origin: this.base }), ...attestation, ...(session ? { Cookie: `${cookieName}=${session.cookie}`, "X-CSRF-Token": session.csrf } : {}) }, ...(bodyText === undefined ? {} : { body: bodyText }) });
    } catch { throw new IdentityError(503, "用户中心暂时无法连接，请稍后重试"); }
    if (!response.ok) throw failure(route, response.status, await errorCode(response));
    if (route === "/v1/logout" || route === "/v1/nexbot/logout") { await response.body?.cancel(); return { response, data: {} as Record<string, unknown> }; }
    try {
      if (!response.headers.get("content-type")?.includes("application/json")) throw new Error();
      const chunks: Uint8Array[] = []; let size = 0;
      const reader = response.body!.getReader();
      try { for (;;) { const { value, done } = await reader.read(); if (done) break; size += value.length; if (size > 64_000) throw new Error(); chunks.push(value); } }
      finally { await reader.cancel(); reader.releaseLock(); }
      const parsed: unknown = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error();
      return { response, data: parsed as Record<string, unknown> };
    } catch { throw new IdentityError(502, "用户中心返回了无效的身份结果"); }
  }
  private user(data: Record<string, unknown>) {
    const user = data.user as Record<string, unknown> | undefined;
    const email = typeof user?.email === "string" && looksLikeEmail(user.email)
      ? user.email.trim()
      : undefined;
    return { subject: bounded(user?.userId), displayName: bounded(user?.displayName, 160), ...(email ? { email } : {}), isInternal: user?.isInternal === true };
  }
  /** The upstream session a login response set, checked once against the session endpoint. */
  private async session(response: Response, data: Record<string, unknown>, scoped: boolean) {
    const user = this.user(data), csrf = bounded(data.csrfToken, 256);
    const prefix = scoped ? `${NEXBOT_COOKIE_NAME}=` : "user_session=";
    const cookies = response.headers.getSetCookie().filter((cookie) => cookie.startsWith(prefix));
    const usable = cookies.map((cookie) => {
      const value = cookie.split(";", 1)[0].slice(prefix.length);
      const age = cookie.match(/;\s*max-age=(\d+)/i), until = cookie.match(/;\s*expires=([^;]+)/i);
      const expiresAt = age ? Date.now() + Number(age[1]) * 1000 : until ? Date.parse(until[1]) : 0;
      return { value, expiresAt, httpOnly: /;\s*httponly(?:;|$)/i.test(cookie) };
    }).filter((cookie) => cookie.expiresAt > Date.now() && cookie.httpOnly &&
      (scoped ? isNexBotCookie(cookie.value) : /^[A-Za-z0-9_-]{20,256}$/.test(cookie.value) && !isNexBotCookie(cookie.value)));
    if (usable.length !== 1 || !Number.isSafeInteger(usable[0].expiresAt)) throw new IdentityError(502, "用户中心没有返回有效的登录会话");
    const session: UpstreamSession = { ...user, csrf, cookie: usable[0].value, expiresAt: usable[0].expiresAt };
    try {
      const verified = await this.status(session);
      if (verified.subject !== session.subject) throw new IdentityError(502, "用户中心身份不一致");
      const email = verified.email ?? session.email;
      return { ...session, displayName: verified.displayName, ...(email ? { email } : {}), isInternal: verified.isInternal === true };
    }
    catch (error) { await this.revoke(session).catch(() => {}); throw error; }
  }
  async login(account: string, password: string, client?: ClientContext) {
    const input = { email: account, password };
    let scoped = true;
    const { response, data } = await this.request("/v1/nexbot/login", input, undefined, client).catch((error: unknown) => {
      if (!(error instanceof IdentityError) || error.status !== 404) throw error;
      // Older user centers continue to issue their existing, shorter sessions.
      scoped = false;
      return this.request("/v1/login", input, undefined, client);
    });
    return this.session(response, data, scoped);
  }
  /** Routes an email address between login and open registration using Core client attestation. */
  async continueEmail(
    { email }: { email: string },
    client?: ClientContext,
  ): Promise<{ status: "login" } | { status: "register"; resendAfterSeconds: number }> {
    const { data } = await this.request(EMAIL_CONTINUE_ROUTE, { email }, undefined, client, true);
    if (data.status === "login") return { status: "login" };
    if (data.status === "register") {
      const resend = Number(data.resendAfterSeconds);
      return {
        status: "register",
        resendAfterSeconds: Number.isSafeInteger(resend) && resend > 0 && resend <= 600 ? resend : 60,
      };
    }
    throw new IdentityError(502, "用户中心返回了无效的邮箱验证结果");
  }
  /** Asks the user center to email a registration code without forwarding any credentials. */
  async requestRegisterCode({ email, invite }: RegisterAddress, client?: ClientContext): Promise<{ status: "accepted" }> {
    const { data } = await this.request(REGISTER_CODE_ROUTE, { email, ...(invite && { invite }) }, undefined, client);
    if (data.status !== "accepted") throw new IdentityError(502, "用户中心返回了无效的注册结果");
    return { status: "accepted" };
  }
  /** Registers an email account upstream and discards any upstream session cookie or CSRF token. */
  async register(input: RegisterInput, client?: ClientContext): Promise<{ status: "registered" }> {
    const { data } = await this.request(
      REGISTER_ROUTE,
      { email: input.email, displayName: input.displayName, code: input.code, password: input.password, ...(input.invite && { invite: input.invite }) },
      undefined,
      client,
    );
    if (data.status !== "registered") throw new IdentityError(502, "用户中心返回了无效的注册结果");
    return { status: "registered" };
  }
  /** Asks the user center to text a login code. The number is validated there (mainland China only). */
  async requestSmsCode(phone: string, client: ClientContext) {
    const { data } = await this.request(SMS_CODE_ROUTE, { phone }, undefined, client);
    const resend = Number(data.resendAfterSeconds);
    return { resendAfterSeconds: Number.isSafeInteger(resend) && resend > 0 && resend <= 600 ? resend : 60 };
  }
  private async verifiedCredential(route: string, payload: unknown, client: ClientContext): Promise<UpstreamSession | AccountChoice> {
    const { response, data } = await this.request(route, payload, undefined, client);
    if (response.status !== 202) return this.session(response, data, true);
    const { provider, ticket, expiresAt } = data;
    if (data.status !== "choose_account" || (provider !== "phone" && provider !== "google" && provider !== "apple") ||
        typeof ticket !== "string" || !/^[\w-]{43}$/.test(ticket) || typeof expiresAt !== "number" || !Number.isSafeInteger(expiresAt)) {
      throw new IdentityError(502, "用户中心返回了无效的验证结果");
    }
    return { provider, ticket, expiresAt };
  }
  async smsLogin(phone: string, code: string, client: ClientContext) {
    return this.verifiedCredential(SMS_LOGIN_ROUTE, { phone, code }, client);
  }
  async completeChoice(ticket: string, selection: { choice: "link"; email: string; password: string } | { choice: "register" }, client: ClientContext) {
    const { response, data } = await this.request(CHOICE_ROUTE, { ticket, ...selection }, undefined, client);
    return this.session(response, data, true);
  }
  async account(action: AccountAction, payload: unknown, session: UpstreamSession, client: ClientContext) {
    // A legacy user_session is valid for the old session endpoint only. Do not
    // turn a settings capability probe into a 401 that logs this client out.
    if (!isNexBotCookie(session.cookie)) throw new IdentityError(404, "请重新登录后再绑定账号");
    const { data } = await this.request(ACCOUNT_PREFIX + action, payload, session, client);
    if (action === "methods") return {
      email: typeof data.email === "string" ? data.email : "", phone: typeof data.phone === "string" ? data.phone : "",
      google: data.google === true, apple: data.apple === true, canBind: data.canBind === true,
      available: Array.isArray(data.available) ? data.available.filter(x => ["phone", "google", "apple"].includes(x)) : [],
    };
    if (action === "link/start") {
      const ticket = bounded(data.ticket), expiresAt = Number(data.expiresAt);
      if (!/^[\w-]{43}$/.test(ticket) || !Number.isSafeInteger(expiresAt)) throw new IdentityError(502, "无效的绑定事务");
      if (!data.authorizeUrl) {
        const resend = Number(data.resendAfterSeconds);
        return { ticket, expiresAt, resendAfterSeconds: Number.isSafeInteger(resend) && resend > 0 && resend <= 600 ? resend : 60 };
      }
      let url: URL;
      try { url = new URL(bounded(data.authorizeUrl, 4096)); } catch { throw new IdentityError(502, "无效的授权地址"); }
      if (url.origin !== this.base || url.pathname !== "/nexbot/authorize" || url.username || url.password || url.searchParams.get("intent") !== "bind") throw new IdentityError(502, "无效的授权地址");
      return { ticket, expiresAt, authorizeUrl: url.href };
    }
    if (action === "link/poll" && data.status === "ready") return { status: "ready", label: bounded(data.label, 320) };
    if (action === "link/poll" && data.status === "pending") return { status: "pending" };
    if (action === "link/confirm" && data.status === "linked") return { status: "linked" };
    throw new IdentityError(502, "无效的绑定结果");
  }
  /** What the user center offers; an older user center without this route offers nothing extra. */
  async capabilities(): Promise<ProviderCapabilities> {
    const none = { phone: false, google: false, apple: false, appleNative: false };
    try {
      const { data } = await this.request(PROVIDERS_ROUTE);
      return { phone: data.phone === true, google: data.google === true, apple: data.apple === true, appleNative: data.appleNative === true };
    } catch (error) {
      if (error instanceof IdentityError && error.status === 404) return none;
      throw error;
    }
  }
  /** The user-center page a browser opens; it returns to redirectUri with a one-time code bound to the PKCE challenge. */
  authorizeUrl(provider: BrowserProvider, state: string, codeChallenge: string, redirectUri: string) {
    const url = new URL("/nexbot/authorize", this.base);
    url.search = new URLSearchParams({ provider, state, code_challenge: codeChallenge, code_challenge_method: "S256", redirect_uri: redirectUri }).toString();
    return url.toString();
  }
  /** Redeems the one-time code from the browser flow; only this Core holds the PKCE verifier. */
  async exchangeCode(code: string, codeVerifier: string, redirectUri: string, client: ClientContext) {
    return this.verifiedCredential(TOKEN_ROUTE, { code, codeVerifier, redirectUri }, client);
  }
  /** Native Sign in with Apple; the user center verifies the token, its audience and the nonce. */
  async appleLogin(credential: AppleCredential, client: ClientContext) {
    return this.verifiedCredential(APPLE_LOGIN_ROUTE, credential, client);
  }
  /** Deletes the account upstream: it stops working at once, and the user center purges it in the background. */
  async deleteAccount(session: UpstreamSession, client: ClientContext) {
    if (!this.attestationSecret) throw new IdentityError(503, "暂时无法注销账号，请稍后重试", { definiteRefusal: true });
    if (!isNexBotCookie(session.cookie)) throw new IdentityError(403, "请重新登录后再注销账号", { definiteRefusal: true });
    const { response } = await this.request(DELETE_ROUTE, {}, session, client);
    if (response.status !== 202) throw new IdentityError(502, "用户中心未确认注销结果", { definiteRefusal: false });
  }
  async status(session: UpstreamSession) {
    if (session.expiresAt <= Date.now()) throw new IdentityError(401, "登录已过期，请重新登录");
    const route = isNexBotCookie(session.cookie) ? "/v1/nexbot/session" : "/v1/session";
    return this.user((await this.request(route, undefined, session)).data);
  }
  async revoke(session: UpstreamSession) {
    const route = isNexBotCookie(session.cookie) ? "/v1/nexbot/logout" : "/v1/logout";
    await this.request(route, {}, session);
  }
}
