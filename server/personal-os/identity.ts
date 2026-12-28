import { createHash, randomBytes } from "node:crypto";
import { defaultNicknameFromIdentity, looksLikeEmail } from "../../shared/user-profile.ts";
import { CoreStore, hash, id, now, text, type Row } from "./store.ts";
import { ClientIdentity } from "./clients.ts";
import { identityBase, IdentityError, NexUserProvider, NEX_USER_ORIGIN, type AccountAction, type AccountChoice, type BrowserProvider, type ClientContext, type ProviderCapabilities, type UpstreamSession } from "./identity-provider.ts";
import { rateLimitIpKey } from "./net-guard.ts";

/** Longest a Core login lives without a refresh; the upstream session can end it sooner. */
export const SESSION_MAX_MS = 30 * 24 * 60 * 60_000;
/** Within this window of an unextendable upstream expiry, refresh stays idempotent instead of rotating live tokens. */
const REFRESH_CEILING_WINDOW_MS = 30 * 60_000;
/** A texted code stays valid upstream for ten minutes; the transaction lives as long. */
const SMS_TRANSACTION_MS = 10 * 60_000;
/** Mistyped codes may be retried on one transaction; the user center also caps attempts per code. */
const SMS_ATTEMPTS = 5;
/** Browser and native Apple sign-in: time for the user to finish in the browser or system sheet. */
const BROWSER_TRANSACTION_MS = 10 * 60_000, APPLE_TRANSACTION_MS = 10 * 60_000;
/** How often clients poll a browser sign-in. */
export const BROWSER_POLL_SECONDS = 2;
/** The user center's offer changes rarely; a failed lookup is retried sooner. */
const CAPABILITIES_TTL_MS = 5 * 60_000, CAPABILITIES_RETRY_MS = 30_000;
/** Max concurrent pending login transactions allowed per client IP / IPv6 /64 prefix. */
const MAX_PENDING_PER_CLIENT = 10;
type Challenge = "password" | "sms_otp" | "browser" | "apple_id_token" | "account_choice";

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}
function parseRegisterEmail(value: unknown): string {
  if (typeof value !== "string" || value.length > 254 || hasControlChars(value)) {
    throw new IdentityError(400, "请输入有效的邮箱地址");
  }
  const email = value.trim().toLowerCase();
  if (!looksLikeEmail(email)) throw new IdentityError(400, "请输入有效的邮箱地址");
  return email;
}
function parseInstanceHash(instanceId: unknown): string | undefined {
  return typeof instanceId === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(instanceId)
    ? hash(instanceId.toLowerCase())
    : undefined;
}
function parseRegisterDisplayName(value: unknown): string {
  if (typeof value !== "string" || value.length > 320) throw new IdentityError(400, "请输入有效昵称");
  if (hasControlChars(value)) throw new IdentityError(400, "昵称不能包含换行或控制字符");
  const displayName = value.trim();
  if (!displayName) throw new IdentityError(400, "请输入昵称");
  if (Array.from(displayName).length > 80) throw new IdentityError(400, "昵称不能超过 80 个字符");
  return displayName;
}
function parseRegisterCode(value: unknown): string {
  if (typeof value !== "string" || value.length > 32 || hasControlChars(value)) {
    throw new IdentityError(400, "请输入 6 位验证码");
  }
  const code = value.trim();
  if (!/^[0-9]{6}$/.test(code)) throw new IdentityError(400, "请输入 6 位验证码");
  return code;
}
function parseRegisterPassword(value: unknown): string {
  if (typeof value !== "string") throw new IdentityError(400, "密码至少 8 个字符");
  if (value.length > 512 || Buffer.byteLength(value, "utf8") > 128) throw new IdentityError(400, "密码过长，请缩短后重试");
  if (Array.from(value).length < 8) throw new IdentityError(400, "密码至少 8 个字符");
  return value;
}

interface LoginClient { name: string; instanceHash?: string }
export interface VerifiedLoginOptions { isNewAccount?: boolean; suggestedNickname?: string }
interface LoginSecret extends LoginClient {
  account: string; nonce: string; version: number; purpose: "login" | "link"; operator?: string; method?: "password" | "sms" | "browser" | "apple";
  /** Browser sign-in: PKCE verifier and the callback the user center returns to; `upstream` is held until the client polls. */
  provider?: BrowserProvider; verifier?: string; redirectUri?: string; appReturn?: boolean; upstream?: UpstreamSession; callbackStatus?: "completed";
  /** Native Apple sign-in: the raw nonce whose SHA-256 the identity token must carry. */
  appleNonce?: string;
  choice?: AccountChoice;
}
export class CoreIdentity {
  private readonly controller = new AbortController();
  private readonly checked = new Map<string, { version: number; wall: number; mono: number }>();
  private readonly checking = new Map<string, Promise<Row | undefined>>();
  private readonly completingChoices = new Set<string>();
  private readonly inFlightCallbacks = new Map<string, Promise<boolean>>();
  private readonly pendingByClient = new Map<string, Set<string>>();
  private readonly clientByTransaction = new Map<string, string>();
  private deletingAccount = false;
  private accountDeleted = false;
  onSessionLost?: (sessionId: string, temporary?: boolean) => void;
  /** Runs when upstream login or session verification reports account-level flags (for example `isInternal`). */
  onAccountFlags?: (flags: { subject: string; isInternal: boolean }) => void;
  /** Server-owned routing after successful upstream password/session verification. */
  routeVerified?: (session: UpstreamSession, client: LoginClient, options?: VerifiedLoginOptions) => Promise<ReturnType<CoreIdentity["acceptVerified"]>>;
  /** Core-owned work whose authorization anchor is a live channel (e.g. a connected Feishu app), not a client session. */
  channelAuthorize?: (task: Row) => Promise<boolean> | boolean;
  /** A bound task cannot substitute a client session when its channel is revoked. */
  boundChannelAuthorization?: (task: Row) => boolean | undefined;
  private closed = false;
  private revoking?: Promise<void>;
  /** Shared with the user center; signs the client address of logins (see identity-provider.ts). */
  private readonly attestationSecret?: Buffer;
  private readonly phoneLoginEnabled: boolean;
  private offered?: { value: ProviderCapabilities; until: number };
  private offering?: Promise<ProviderCapabilities>;
  /** Server-owned check for permanently tombstoned subjects (deleted accounts). */
  isSubjectDeleted?: (subject: string) => boolean;
  /** Runs before calling upstream deletion to persist an `unknown` intent and guard reentrancy. */
  prepareAccountDelete?: (subject: string) => void | Promise<void>;
  /** Runs once upstream explicitly returns 202, atomically upgrading the intent to `confirmed`. */
  confirmAccountDelete?: (subject: string) => void | Promise<void>;
  /** Runs when upstream fails with an uncertain 5xx/network outcome, atomically marking `unknown` for quarantine. */
  markAccountDeleteUnknown?: (subject: string) => void | Promise<void>;
  /** Runs only when upstream definitely refused without deleting; removes the `prepared` intent and releases the lock. */
  cancelAccountDelete?: () => void;
  /**
   * Set by the account-workspace service for non-owner workspaces: runs after
   * the user center deleted the account. Unset (the owner's Core) refuses deletion.
   */
  onAccountDeleted?: () => void;
  constructor(readonly store: CoreStore, readonly clients: ClientIdentity, readonly fixtureOrigin?: string, options: { userServiceSecret?: Buffer; phoneLoginEnabled?: boolean } = {}) {
    this.attestationSecret = options.userServiceSecret;
    this.phoneLoginEnabled = options.phoneLoginEnabled === true;
    const base = fixtureOrigin ? identityBase(fixtureOrigin, true) : NEX_USER_ORIGIN;
    if (fixtureOrigin && (new URL(base).protocol !== "http:" || !["127.0.0.1", "localhost", "[::1]"].includes(new URL(base).hostname))) throw new Error("Identity fixture must be loopback HTTP");
    store.run("INSERT OR IGNORE INTO identity_provider(id,type,base_url,display_name) VALUES(1,'nex-user',?,'NexorAI 账号')", base);
    if (this.configuration()?.base_url !== base) throw new Error("用户中心地址与这个 Core 的身份绑定不一致");
  }
  configuration() { return this.store.get("SELECT * FROM identity_provider WHERE id=1"); }
  connected() { return this.configuration()?.connected === 1; }
  private routingOnly = false;
  enableLoginRelay() {
    if (!this.routeVerified || this.connected()) throw new IdentityError(409, "账号路由未就绪");
    this.routingOnly = true;
  }
  private loginAvailable() { return this.routingOnly ? Boolean(this.routeVerified) : this.connected(); }
  private provider(config = this.configuration()) {
    if (!config) throw new IdentityError(503, "用户中心配置不可用");
    return new NexUserProvider(identityBase(config.base_url, !!this.fixtureOrigin), this.controller.signal, this.attestationSecret);
  }
  /** Everything beyond email and password needs the user center to trust this Core's account of the client address. */
  async loginMethods() {
    if (!this.attestationSecret) return ["password"];
    const offer = await this.capabilities();
    return [
      "password",
      ...(this.phoneLoginEnabled && offer.phone ? ["sms"] : []),
      ...(offer.google ? ["browser:google"] : []),
      ...(offer.apple ? ["browser:apple"] : []),
      ...(offer.appleNative ? ["apple"] : []),
    ];
  }
  private async capabilities(): Promise<ProviderCapabilities> {
    if (this.offered && this.offered.until > now()) return this.offered.value;
    this.offering ??= this.provider().capabilities()
      .then((value) => { this.offered = { value, until: now() + CAPABILITIES_TTL_MS }; return value; })
      .catch(() => { const value = this.offered?.value ?? { phone: false, google: false, apple: false, appleNative: false }; this.offered = { value, until: now() + CAPABILITIES_RETRY_MS }; return value; })
      .finally(() => { this.offering = undefined; });
    return this.offering;
  }
  private linkedForLogin() {
    const config = this.configuration();
    if (!config) throw new IdentityError(409, "请先在主设备设置用户中心地址");
    if (!this.loginAvailable()) throw new IdentityError(409, "请先在主设备关联账号");
    return config;
  }
  publicConfiguration() {
    const row = this.configuration();
    return { mode: "connected", loginRequired: true, initialized: this.loginAvailable(), provider: { type: "nex-user", name: row?.display_name, baseUrl: row?.base_url } };
  }
  locallyAllowed(token: string) {
    const session = this.clients.authenticate(token);
    if (!session) return undefined;
    if (!this.connected()) return undefined;
    const config = this.configuration()!;
    return session.protocol === "native-v1" && session.external_identity_id === config.external_identity_id && this.store.get("SELECT id FROM external_identities WHERE id=? AND status='active'", session.external_identity_id) ? session : undefined;
  }
  async authenticate(token: string, fresh = false) {
    const session = this.locallyAllowed(token);
    return session?.protocol === "native-v1" ? this.verify(session, fresh) : session;
  }
  async status(token: string, bootstrap?: Row) {
    const session = await this.authenticate(token);
    const profile = session ? this.store.userProfile(String(session.user_id)) : undefined;
    return {
      ...this.publicConfiguration(),
      version: 1,
      coreId: this.clients.coreId(),
      authenticated: !!session,
      canInitialize: !this.routingOnly && !this.connected() && bootstrap?.id === this.store.session,
      ...(session && profile ? {
        sessionId: session.id,
        expiresAt: session.expires_at,
        account: {
          displayName: profile.nickname,
          nickname: profile.nickname,
          nicknameIsCustom: profile.isCustom,
          nicknameVersion: profile.version,
          nicknameQuota: profile.quota,
          needsNickname: profile.needsNickname === true,
          ...(profile.suggestedNickname ? { suggestedNickname: profile.suggestedNickname } : {}),
          protocol: session.protocol,
          deviceName: session.client_name,
        },
      } : {}),
    };
  }
  start(data: Record<string, unknown>, operator?: Row, client?: ClientContext) {
    const config = this.configuration();
    if (!config) throw new IdentityError(409, "请先在主设备设置用户中心地址");
    const purpose = this.routingOnly || this.connected() ? "login" : "link";
    if (purpose === "link" && (this.loginAvailable() || operator?.id !== this.store.session)) throw new IdentityError(403, "账号关联必须由主设备 owner 发起");
    if (purpose === "login" && !this.loginAvailable()) throw new IdentityError(409, "请先在主设备关联账号");
    return this.openTransaction(data, config, purpose, "password", 5 * 60_000, operator, {}, undefined, client);
  }
  /** Determines whether an email should proceed to password login or registration, sending a code when unregistered. */
  async continueEmail(data: Record<string, unknown>, client?: ClientContext) {
    const email = parseRegisterEmail(data.email);
    const config = this.configuration();
    if (!config || !this.loginAvailable()) return { status: "login" as const, email };
    try {
      const next = await this.provider(config).continueEmail({ email }, client);
      if (next.status === "register") {
        return { status: "register" as const, email, resendAfterSeconds: next.resendAfterSeconds };
      }
      return { status: "login" as const, email };
    } catch (error) {
      if (error instanceof IdentityError && error.code === "email_continue_unavailable") {
        return { status: "login" as const, email };
      }
      throw error;
    }
  }
  /** Requests an email registration code from the configured user center without creating local state. */
  async requestRegisterCode(data: Record<string, unknown>, client?: ClientContext) {
    const config = this.linkedForLogin();
    const email = parseRegisterEmail(data.email);
    return this.provider(config).requestRegisterCode({ email }, client);
  }
  /** Registers an email account through the configured user center, optionally signing the client in. */
  async register(data: Record<string, unknown>, client?: ClientContext) {
    const config = this.linkedForLogin();
    const email = parseRegisterEmail(data.email);
    const displayName =
      data.displayName === undefined ||
      data.displayName === null ||
      (typeof data.displayName === "string" && !hasControlChars(data.displayName) && !data.displayName.trim())
        ? defaultNicknameFromIdentity({ email })
        : parseRegisterDisplayName(data.displayName);
    const code = parseRegisterCode(data.code);
    const password = parseRegisterPassword(data.password);
    if (data.passwordConfirm !== undefined && (typeof data.passwordConfirm !== "string" || data.passwordConfirm !== password)) {
      throw new IdentityError(400, "两次输入的密码不一致");
    }
    const provider = this.provider(config);
    await provider.register({ email, displayName, code, password }, client);
    if (data.autoLogin !== true) {
      return { status: "registered" as const };
    }
    let upstream: UpstreamSession | undefined;
    try {
      const rawUpstream = await provider.login(email, password, client);
      upstream = !rawUpstream.email && looksLikeEmail(email)
        ? { ...rawUpstream, email }
        : rawUpstream;
      if (this.closed || this.configuration()?.version !== Number(config.version) || this.isSubjectDeleted?.(upstream.subject)) {
        throw new IdentityError(410, "该账号已注销，请重新注册");
      }
      const rawName = typeof data.name === "string" ? data.name.trim().slice(0, 80).trim() : "";
      const loginClient: LoginClient = { name: text(rawName || "这台设备", 80), instanceHash: parseInstanceHash(data.clientInstanceId) };
      const loginOptions: VerifiedLoginOptions = { isNewAccount: true, suggestedNickname: "" };
      const login = this.routeVerified
        ? await this.routeVerified(upstream, loginClient, loginOptions)
        : this.acceptVerified(upstream, loginClient, loginOptions);
      return { status: "registered" as const, ...login, needsNickname: true as const };
    } catch {
      if (upstream) await provider.revoke(upstream).catch(() => {});
      return { status: "registered" as const, autoLoginFailed: true as const };
    }
  }
  /**
   * Texts a login code to `data.account`, then opens a transaction whose one
   * step is that code. Only for login on a linked Core: the owner link stays a
   * password step. The number itself is validated by the user center.
   */
  async startSms(data: Record<string, unknown>, client: ClientContext) {
    if (!this.phoneLoginEnabled || !this.attestationSecret) throw new IdentityError(503, "手机号登录暂未开放");
    if (!this.configuration()) throw new IdentityError(409, "请先在主设备设置用户中心地址");
    if (!this.loginAvailable()) throw new IdentityError(409, "请先在主设备关联账号");
    const phone = typeof data.account === "string" ? data.account.trim() : "";
    if (!/^\+?[0-9][0-9 ()-]{5,30}$/.test(phone)) throw new IdentityError(400, "请输入有效的手机号");
    this.prunePending(client);
    const { resendAfterSeconds } = await this.provider().requestSmsCode(phone, client);
    const config = this.configuration();
    if (this.closed || !config || !this.loginAvailable()) throw new IdentityError(409, "登录事务已失效，请重新登录");
    return { ...this.openTransaction({ ...data, account: phone }, config, "login", "sms_otp", SMS_TRANSACTION_MS, undefined, {}, undefined, client), resendAfterSeconds };
  }
  private untrackPending(transactionId: string) {
    const key = this.clientByTransaction.get(transactionId);
    if (!key) return;
    this.clientByTransaction.delete(transactionId);
    const set = this.pendingByClient.get(key);
    if (set) {
      set.delete(transactionId);
      if (set.size === 0) this.pendingByClient.delete(key);
    }
  }
  private clientBucketKey(client?: ClientContext): string | undefined {
    if (!client) return undefined;
    if (client.bucket) return client.bucket;
    return client.ip ? rateLimitIpKey(client.ip) : undefined;
  }
  private prunePending(client?: ClientContext) {
    this.prune();
    if (Number(this.store.get("SELECT COUNT(*) n FROM login_transactions WHERE status='pending'")?.n) >= 1000) throw new IdentityError(429, "登录事务过多，请稍后重试");
    const key = this.clientBucketKey(client);
    if (key) {
      const tracked = this.pendingByClient.get(key);
      if (tracked) {
        for (const txnId of tracked) {
          const row = this.store.get("SELECT status,expires_at FROM login_transactions WHERE id=?", txnId);
          if (!row || row.status !== "pending" || Number(row.expires_at) <= now()) this.untrackPending(txnId);
        }
        if ((this.pendingByClient.get(key)?.size ?? 0) >= MAX_PENDING_PER_CLIENT) {
          throw new IdentityError(429, "当前登录请求过多，请稍后重试");
        }
      }
    }
  }
  private openTransaction(data: Record<string, unknown>, config: Row, purpose: LoginSecret["purpose"], challenge: Challenge, lifetime: number, operator?: Row, extra: Partial<LoginSecret> = {}, stateHash?: string, client?: ClientContext) {
    this.prunePending(client);
    const transactionId = id(), secretRef = `identity-login:${transactionId}`, bindingToken = randomBytes(32).toString("base64url"), stepId = id(), nonce = randomBytes(32).toString("base64url"), expiresAt = now() + lifetime;
    const instanceHash = parseInstanceHash(data.clientInstanceId);
    const method = ({ password: "password", sms_otp: "sms", browser: "browser", apple_id_token: "apple", account_choice: extra.method } as const)[challenge];
    const secret: LoginSecret = { account: text(data.account, 254), name: text(data.name ?? "这台设备", 80), instanceHash, version: Number(config.version), nonce, purpose, method, ...extra, ...(operator ? { operator: String(operator.id) } : {}) };
    this.store.transaction(() => {
      this.store.insert("secrets", { id: secretRef, ciphertext: this.store.encrypt(JSON.stringify(secret)) });
      // A browser sign-in is found again by its state when the user center returns.
      this.store.insert("login_transactions", { id: transactionId, provider_id: "1", protocol: stateHash ? "oidc" : "native-v1", client_binding_hash: hash(bindingToken), nonce_hash: hash(nonce), status: "pending", state_hash: stateHash ?? null, secret_ref: secretRef, challenge_json: JSON.stringify({ type: challenge, stepId }), created_at: now(), expires_at: expiresAt });
    });
    const bucketKey = this.clientBucketKey(client);
    if (bucketKey) {
      let set = this.pendingByClient.get(bucketKey);
      if (!set) { set = new Set(); this.pendingByClient.set(bucketKey, set); }
      set.add(transactionId);
      this.clientByTransaction.set(transactionId, bucketKey);
    }
    return { transactionId, bindingToken, stepId, challenge, expiresAt };
  }
  /**
   * Opens a browser sign-in through the user center (Google everywhere, Apple
   * off Apple platforms). The client opens `authorizeUrl` in the system
   * browser and polls; no credential ever travels in a URL to the client.
   */
  async startBrowser(data: Record<string, unknown>, origin: string, client?: ClientContext) {
    if (!this.attestationSecret) throw new IdentityError(503, "该登录方式暂未开放");
    const provider = data.provider === "google" || data.provider === "apple" ? data.provider : undefined;
    if (!provider) throw new IdentityError(400, "请选择登录方式");
    let config = this.linkedForLogin();
    if (!(await this.capabilities())[provider]) throw new IdentityError(503, "该登录方式暂未开放");
    config = this.linkedForLogin();
    const state = randomBytes(32).toString("base64url"), verifier = randomBytes(32).toString("base64url");
    const challenge = createHash("sha256").update(verifier).digest("base64url"), redirectUri = new URL("/api/auth/callback", origin).toString();
    const opened = this.openTransaction({ ...data, account: provider }, config, "login", "browser", BROWSER_TRANSACTION_MS, undefined, { provider, verifier, redirectUri, appReturn: data.appReturn === true }, hash(state), client);
    return { transactionId: opened.transactionId, bindingToken: opened.bindingToken, authorizeUrl: this.provider(config).authorizeUrl(provider, state, challenge, redirectUri), expiresAt: opened.expiresAt, pollIntervalSeconds: BROWSER_POLL_SECONDS };
  }
  /**
   * The user center returns the browser here. The one-time code is redeemed
   * at once with the PKCE verifier only this Core holds, and the upstream
   * session waits in the transaction until the client polls for it.
   */
  async browserCallback(params: URLSearchParams, client: ClientContext): Promise<{ ok: boolean; appReturn: boolean }> {
    const state = params.get("state") ?? "";
    const transaction = /^[A-Za-z0-9_-]{43}$/.test(state) ? this.store.get("SELECT * FROM login_transactions WHERE state_hash=? AND protocol='oidc' AND status='pending' AND expires_at>?", hash(state), now()) : undefined;
    if (!transaction) return { ok: false, appReturn: false };
    const transactionId = String(transaction.id), secret = this.loginSecret(transaction);
    if (!secret) return { ok: false, appReturn: false };
    const appReturn = secret.appReturn === true, code = params.get("code") ?? "";
    if (secret.callbackStatus === "completed" || secret.upstream || secret.choice) return { ok: true, appReturn };
    if (params.has("error") || !/^[A-Za-z0-9_-]{16,256}$/.test(code)) { this.closeTransaction(transactionId); return { ok: false, appReturn }; }
    // One redemption per transaction, even when the page is reloaded concurrently.
    const claimed = this.store.run("UPDATE login_transactions SET attempts=attempts+1,version=version+1 WHERE id=? AND status='pending' AND attempts=0", transactionId);
    if (Number(claimed.changes) !== 1) {
      const inFlight = this.inFlightCallbacks.get(transactionId);
      if (inFlight) await inFlight.catch(() => {});
      const latest = this.store.get("SELECT * FROM login_transactions WHERE id=?", transactionId);
      const latestSecret = latest ? this.loginSecret(latest) : undefined;
      const completed = latest?.status === "consumed" || (latest?.status === "pending" && Boolean(latestSecret && (latestSecret.callbackStatus === "completed" || latestSecret.upstream || latestSecret.choice)));
      return { ok: completed, appReturn };
    }
    const run = (async (): Promise<boolean> => {
      const config = this.configuration();
      if (!config || config.version !== secret.version) { this.closeTransaction(transactionId); return false; }
      const provider = this.provider(config);
      let result: UpstreamSession | AccountChoice;
      try { result = await provider.exchangeCode(code, secret.verifier!, secret.redirectUri!, client); }
      catch (error) {
        // The transaction is permanently closed to `denied` here: always surface a terminal 4xx to pollers
        // (never 5xx or 429) so clients stop polling immediately and show the safe reason.
        const terminalStatus = error instanceof IdentityError && [400, 401, 403, 409, 410].includes(error.status) ? error.status : 401;
        const message = error instanceof IdentityError ? error.message : "登录验证失败，请稍后重试";
        this.closeTransaction(transactionId, { status: terminalStatus, message });
        return false;
      }
      if (!("ticket" in result) && this.isSubjectDeleted?.(result.subject)) {
        await provider.revoke(result).catch(() => {});
        this.closeTransaction(transactionId, { status: 410, message: "该账号已注销，请重新注册" });
        return false;
      }
      const next = "ticket" in result ? { choice: result } : { upstream: result };
      let deletedSubject = false;
      const held = this.store.transaction(() => {
        if (!("ticket" in result) && this.isSubjectDeleted?.(result.subject)) {
          deletedSubject = true;
          return false;
        }
        if (!this.store.get("SELECT id FROM login_transactions WHERE id=? AND status='pending'", transactionId)) return false;
        this.store.run("UPDATE secrets SET ciphertext=? WHERE id=?", this.store.encrypt(JSON.stringify({ ...secret, ...next, callbackStatus: "completed" as const })), transaction.secret_ref);
        return true;
      });
      if (!held) {
        if (next.upstream) await provider.revoke(next.upstream).catch(() => {});
        if (deletedSubject) this.closeTransaction(transactionId, { status: 410, message: "该账号已注销，请重新注册" });
        return false;
      }
      return true;
    })();
    this.inFlightCallbacks.set(transactionId, run);
    try { return { ok: await run, appReturn }; }
    finally { this.inFlightCallbacks.delete(transactionId); }
  }
  /** The client's side of a browser sign-in: pending until the user center has returned, then the Core session once. */
  async pollBrowser(data: Record<string, unknown>, client?: ClientContext) {
    const transactionId = text(data.transactionId, 100), binding = text(data.bindingToken, 100);
    const transaction = this.store.get("SELECT * FROM login_transactions WHERE id=? AND protocol='oidc'", transactionId);
    if (!transaction || transaction.client_binding_hash !== hash(binding)) throw new IdentityError(401, "登录事务无效或已过期，请重新登录");
    if (transaction.status !== "pending") {
      if (transaction.status === "consumed") throw new IdentityError(401, "登录事务已使用，请重新登录");
      if (transaction.status === "expired") throw new IdentityError(410, "登录已过期，请重新登录");
      if (transaction.challenge_json) {
        try {
          const challenge = JSON.parse(String(transaction.challenge_json)) as { errorStatus?: unknown; errorMessage?: unknown };
          if (typeof challenge.errorMessage === "string" && challenge.errorMessage) {
            const status = typeof challenge.errorStatus === "number" && [400, 401, 403, 409, 410].includes(challenge.errorStatus) ? challenge.errorStatus : 401;
            throw new IdentityError(status, challenge.errorMessage);
          }
        } catch (error) {
          if (error instanceof IdentityError) throw error;
        }
      }
      throw new IdentityError(401, "登录未完成，请重试");
    }
    if (Number(transaction.expires_at) <= now()) { this.prune(); throw new IdentityError(410, "登录已过期，请重新登录"); }
    const secret = this.loginSecret(transaction);
    if (!secret) throw new IdentityError(401, "登录事务已失效，请重新登录");
    const failClosedTransaction = (error: unknown): never => {
      // Once closeTransaction() consumed/closed the OAuth transaction it cannot be retried.
      // Persist and return a terminal 4xx (never 5xx/429) so polling clients stop immediately and show the real reason.
      const terminalStatus = error instanceof IdentityError && [400, 401, 403, 409, 410].includes(error.status)
        ? error.status
        : error instanceof IdentityError && (error.status === 503 || error.status === 429)
          ? 409
          : 400;
      const message = error instanceof IdentityError && error.message ? error.message : "登录未能完成，请重试";
      try {
        const row = this.store.get("SELECT challenge_json FROM login_transactions WHERE id=?", transactionId);
        const parsed = row?.challenge_json ? JSON.parse(String(row.challenge_json)) as Record<string, unknown> : {};
        this.store.run("UPDATE login_transactions SET challenge_json=? WHERE id=?", JSON.stringify({ ...parsed, errorStatus: terminalStatus, errorMessage: message }), transactionId);
      } catch { /* best effort persistence */ }
      throw new IdentityError(terminalStatus, message);
    };
    if (secret.choice) {
      if (!this.closeTransaction(transactionId)) throw new IdentityError(401, "登录事务已使用，请重新登录");
      try {
        return { login: this.offerChoice(secret, secret.choice, transaction, client) };
      } catch (error) {
        return failClosedTransaction(error);
      }
    }
    if (!secret.upstream) return { pending: true as const };
    const config = this.configuration(), provider = this.provider(config);
    if (!config || config.version !== secret.version || hash(secret.nonce) !== transaction.nonce_hash) {
      if (this.closeTransaction(transactionId)) await provider.revoke(secret.upstream).catch(() => {});
      throw new IdentityError(409, "用户中心配置已变化，请重新登录");
    }
    if (!this.closeTransaction(transactionId)) throw new IdentityError(401, "登录事务已使用，请重新登录");
    try {
      if (this.isSubjectDeleted?.(secret.upstream.subject)) {
        await provider.revoke(secret.upstream).catch(() => {});
        throw new IdentityError(410, "该账号已注销，请重新注册");
      }
      // Re-verify the held upstream session right before minting a Core session so an account deleted
      // between callback and poll cannot reopen or recreate a workspace.
      let verified: { subject: string; displayName: string; email?: string };
      try {
        verified = await provider.status(secret.upstream);
      } catch (error) {
        await provider.revoke(secret.upstream).catch(() => {});
        throw error;
      }
      if (verified.subject !== secret.upstream.subject || this.isSubjectDeleted?.(verified.subject)) {
        await provider.revoke(secret.upstream).catch(() => {});
        throw new IdentityError(410, "该账号已注销，请重新注册");
      }
      const email = verified.email ?? secret.upstream.email;
      const freshUpstream: UpstreamSession = { ...secret.upstream, subject: verified.subject, displayName: verified.displayName, ...(email ? { email } : {}) };
      return { login: await this.finishVerified(freshUpstream, provider, secret, transaction) };
    } catch (error) {
      return failClosedTransaction(error);
    }
  }
  /** Native Sign in with Apple: the client hashes `nonce` into its request; the token must carry that hash. */
  async startApple(data: Record<string, unknown>, client?: ClientContext) {
    if (!this.attestationSecret) throw new IdentityError(503, "Apple 登录暂未开放");
    this.linkedForLogin();
    if (!(await this.capabilities()).appleNative) throw new IdentityError(503, "Apple 登录暂未开放");
    const appleNonce = randomBytes(32).toString("base64url");
    const opened = this.openTransaction({ ...data, account: "apple" }, this.linkedForLogin(), "login", "apple_id_token", APPLE_TRANSACTION_MS, undefined, { appleNonce }, undefined, client);
    return { ...opened, nonce: appleNonce };
  }
  private loginSecret(transaction: Row) {
    const encrypted = transaction.secret_ref ? this.store.get("SELECT ciphertext FROM secrets WHERE id=?", transaction.secret_ref) : undefined;
    return encrypted ? JSON.parse(this.store.decrypt(String(encrypted.ciphertext))) as LoginSecret : undefined;
  }
  /** Owner bootstrap and internal password callers never participate in account choice. */
  async respond(data: Record<string, unknown>, operator?: Row, client: ClientContext = {}) {
    const result = await this.respondLogin(data, operator, client);
    if ("status" in result) throw new IdentityError(409, "请在客户端完成账号选择");
    return result;
  }
  async respondLogin(data: Record<string, unknown>, operator?: Row, client: ClientContext = {}) {
    const transactionId = text(data.transactionId, 100), binding = text(data.bindingToken, 100), step = text(data.stepId, 100);
    const transaction = this.store.get("SELECT * FROM login_transactions WHERE id=? AND status='pending' AND expires_at>?", transactionId, now());
    const challenge = transaction ? JSON.parse(String(transaction.challenge_json)) as { type?: string; stepId?: string } : undefined;
    if (!transaction || transaction.client_binding_hash !== hash(binding) || challenge?.stepId !== step) throw new IdentityError(401, "登录事务无效或已过期，请重新登录");
    const encrypted = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", transaction.secret_ref);
    if (!encrypted) throw new IdentityError(401, "登录事务已失效，请重新登录");
    const secret = JSON.parse(this.store.decrypt(String(encrypted.ciphertext))) as LoginSecret;
    const config = this.configuration();
    if (!config || config.version !== secret.version || hash(secret.nonce) !== transaction.nonce_hash) throw new IdentityError(409, "用户中心配置已变化，请重新登录");
    if (secret.purpose === "link" && (this.routingOnly || this.connected() || operator?.id !== this.store.session || operator.id !== secret.operator)) throw new IdentityError(403, "关联操作的本机登录已失效");
    if (challenge?.type === "account_choice") return this.respondChoice(data, transaction, secret, config, client);
    if (challenge?.type === "sms_otp") return this.respondSms(data, transaction, secret, config, client);
    if (challenge?.type === "apple_id_token") return this.respondApple(data, transaction, secret, config, client);
    if (challenge?.type !== "password") throw new IdentityError(400, "该登录事务不接受这个步骤");
    if (typeof data.password !== "string" || !data.password.length || data.password.length > 4096) throw new IdentityError(400, "请输入有效密码");
    // Consume before network I/O: a dropped response never retries a password,
    // creates a second upstream session, or reuses a one-step challenge.
    this.store.transaction(() => {
      const update = this.store.run("UPDATE login_transactions SET status='denied',secret_ref=NULL,attempts=attempts+1,version=version+1 WHERE id=? AND status='pending'", transactionId);
      if (Number(update.changes) !== 1) throw new IdentityError(401, "登录事务已使用，请重新登录");
      this.store.run("DELETE FROM secrets WHERE id=?", transaction.secret_ref);
    });
    this.untrackPending(transactionId);
    const provider = this.provider(config), rawUpstream = await provider.login(secret.account, data.password, client);
    const upstream: UpstreamSession = !rawUpstream.email && looksLikeEmail(secret.account) ? { ...rawUpstream, email: secret.account.trim() } : rawUpstream;
    return this.finishVerified(upstream, provider, secret, transaction, operator);
  }
  /** Rotate both client credentials after verification. Only Core holds the upstream ticket. */
  private offerChoice(secret: LoginSecret, choice: AccountChoice, transaction: Row, client?: ClientContext) {
    const config = this.linkedForLogin();
    const expected = secret.method === "sms" ? "phone" : secret.provider ?? "apple";
    const remaining = Math.min(choice.expiresAt - now(), SMS_TRANSACTION_MS);
    if (this.closed || config.version !== secret.version || secret.purpose !== "login" || choice.provider !== expected ||
        hash(secret.nonce) !== transaction.nonce_hash || Number(transaction.expires_at) <= now() || remaining < 1000) {
      throw new IdentityError(410, "验证已失效，请重新登录");
    }
    const opened = this.openTransaction({ account: choice.provider, name: secret.name }, config, "login", "account_choice", remaining,
      undefined, { method: secret.method, instanceHash: secret.instanceHash, choice }, undefined, client);
    return { ...opened, status: "choose_account" as const, provider: choice.provider };
  }
  private async respondChoice(data: Record<string, unknown>, transaction: Row, secret: LoginSecret, config: Row, client: ClientContext) {
    if (!secret.choice || secret.purpose !== "login" || secret.choice.expiresAt <= now()) throw new IdentityError(410, "验证已失效，请重新登录");
    const selection = data.choice === "register" ? { choice: "register" as const } :
      data.choice === "link" && typeof data.email === "string" && data.email.trim() && data.email.length <= 254 &&
      typeof data.password === "string" && data.password && data.password.length <= 4096 ?
        { choice: "link" as const, email: data.email.trim(), password: data.password } : undefined;
    if (!selection) throw new IdentityError(400, "请选择注册或输入原邮箱和密码");
    const transactionId = String(transaction.id), provider = this.provider(config);
    if (this.completingChoices.has(transactionId)) throw new IdentityError(429, "正在处理账号选择，请稍候");
    this.completingChoices.add(transactionId);
    let upstream: UpstreamSession;
    try { upstream = await provider.completeChoice(secret.choice.ticket, selection, client); }
    catch (error) {
      if (error instanceof IdentityError && (error.status === 410 || error.status === 409)) this.closeTransaction(transactionId);
      throw error;
    } finally { this.completingChoices.delete(transactionId); }
    if (!this.closeTransaction(transactionId)) { await provider.revoke(upstream).catch(() => {}); throw new IdentityError(410, "验证已失效，请重试"); }
    const enriched: UpstreamSession = selection.choice === "link" && !upstream.email && looksLikeEmail(selection.email)
      ? { ...upstream, email: selection.email.trim() }
      : upstream;
    const loginOptions: VerifiedLoginOptions | undefined = selection.choice === "register"
      ? { isNewAccount: true, suggestedNickname: upstream.displayName }
      : undefined;
    return this.finishVerified(enriched, provider, secret, transaction, undefined, loginOptions);
  }
  private async respondSms(data: Record<string, unknown>, transaction: Row, secret: LoginSecret, config: Row, client: ClientContext) {
    const code = typeof data.code === "string" ? data.code.trim() : "";
    if (!/^[0-9]{6}$/.test(code)) throw new IdentityError(400, "请输入 6 位验证码");
    const transactionId = String(transaction.id);
    // Unlike a password, a code is single-use upstream, so a mistyped one may be
    // retried here without texting a new one. Attempts are counted before
    // network I/O, so concurrent replies cannot exceed the cap.
    const counted = this.store.run("UPDATE login_transactions SET attempts=attempts+1,version=version+1 WHERE id=? AND status='pending' AND attempts<?", transactionId, SMS_ATTEMPTS);
    if (Number(counted.changes) !== 1) { this.closeTransaction(transactionId); throw new IdentityError(401, "验证码错误次数过多，请重新获取"); }
    const provider = this.provider(config);
    let upstream: UpstreamSession | AccountChoice;
    try { upstream = await provider.smsLogin(secret.account, code, client); }
    catch (error) {
      if (error instanceof IdentityError && error.status === 401 && Number(transaction.attempts) + 1 >= SMS_ATTEMPTS) this.closeTransaction(transactionId);
      throw error;
    }
    if ("ticket" in upstream) {
      if (!this.closeTransaction(transactionId)) throw new IdentityError(401, "登录事务已使用，请重新登录");
      return this.offerChoice(secret, upstream, transaction, client);
    }
    // The code is spent upstream; closing the transaction keeps a concurrent reply from finishing it too.
    if (!this.closeTransaction(transactionId)) { await provider.revoke(upstream).catch(() => {}); throw new IdentityError(401, "登录事务已使用，请重新登录"); }
    return this.finishVerified(upstream, provider, secret, transaction);
  }
  private async respondApple(data: Record<string, unknown>, transaction: Row, secret: LoginSecret, config: Row, client: ClientContext) {
    const field = (value: unknown, max: number) => typeof value === "string" && value.length <= max && !/[\r\n\0]/.test(value) ? value.trim() : undefined;
    const identityToken = field(data.identityToken, 8192), authorizationCode = field(data.authorizationCode, 1024);
    if (!identityToken || !/^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(identityToken)) throw new IdentityError(400, "Apple 登录结果无效，请重试");
    // Like a password, the token is submitted once: a dropped reply never reuses it.
    if (!this.closeTransaction(String(transaction.id))) throw new IdentityError(401, "登录事务已使用，请重新登录");
    const provider = this.provider(config);
    const upstream = await provider.appleLogin({ identityToken, nonce: secret.appleNonce!, ...(authorizationCode ? { authorizationCode } : {}), ...(field(data.givenName, 80) ? { givenName: field(data.givenName, 80) } : {}), ...(field(data.familyName, 80) ? { familyName: field(data.familyName, 80) } : {}) }, client);
    if ("ticket" in upstream) return this.offerChoice(secret, upstream, transaction, client);
    return this.finishVerified(upstream, provider, secret, transaction);
  }
  async accountAction(action: AccountAction, token: string, data: Record<string, unknown>, origin: string, client: ClientContext) {
    if (!this.attestationSecret) throw new IdentityError(404, "账号绑定暂未开放");
    const session = await this.authenticate(token, action === "link/start" || action === "link/confirm");
    if (!session || session.protocol !== "native-v1") throw new IdentityError(401, "登录已失效，请重新登录");
    const encrypted = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", session.upstream_session_ref);
    if (!encrypted) throw new IdentityError(401, "登录已失效，请重新登录");
    const upstream = JSON.parse(this.store.decrypt(String(encrypted.ciphertext))) as UpstreamSession;
    const provider = this.provider();
    if (action === "methods") {
      const result = await provider.account(action, {}, upstream, client);
      if ("email" in result && typeof result.email === "string" && looksLikeEmail(result.email)) {
        this.store.syncUpstreamUserIdentity({ email: result.email.trim() }, String(session.user_id));
      }
      return result;
    }
    if (action === "link/start") {
      if (data.provider !== "phone" && data.provider !== "google" && data.provider !== "apple") throw new IdentityError(400, "请选择绑定方式");
      if (typeof data.password !== "string" || !data.password || data.password.length > 4096) throw new IdentityError(400, "请输入当前账号密码");
      if (data.provider === "phone" && (typeof data.phone !== "string" || !data.phone || data.phone.length > 32)) throw new IdentityError(400, "请输入有效的手机号");
      return provider.account(action, { provider: data.provider, password: data.password,
        ...(data.provider === "phone" ? { phone: text(data.phone, 32) } : { redirectUri: new URL("/api/auth/callback", origin).href, appReturn: data.appReturn === true }) }, upstream, client);
    }
    if (typeof data.ticket !== "string" || !/^[\w-]{43}$/.test(data.ticket)) throw new IdentityError(410, "验证已失效，请重试");
    const result = await provider.account(action, { ticket: data.ticket, ...(action === "link/confirm" && data.code ? { code: text(data.code, 6) } : {}) }, upstream, client);
    if (action === "link/confirm") this.store.audit("identity.bind", "session", String(session.id), {});
    return result;
  }
  /**
   * Deletes the signed-in account: the user center disables it at once and
   * purges it in the background; this Core revokes every local session and
   * hands the workspace to `onAccountDeleted`. The owner's workspace cannot be deleted here.
   */
  async deleteAccount(token: string, client: ClientContext) {
    if (this.accountDeleted) throw new IdentityError(410, "该账号正在注销，请稍后重试");
    const session = await this.authenticate(token, true);
    if (!session || session.protocol !== "native-v1") throw new IdentityError(401, "登录已失效，请重新登录");
    if (!this.onAccountDeleted) throw new IdentityError(403, "这是这台 NexBot 的主账号，不能在这里注销");
    if (this.deletingAccount) throw new IdentityError(409, "账号正在注销中，请稍候");
    const encrypted = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", session.upstream_session_ref);
    if (!encrypted) throw new IdentityError(401, "登录已失效，请重新登录");
    const upstream = JSON.parse(this.store.decrypt(String(encrypted.ciphertext))) as UpstreamSession;
    this.deletingAccount = true;
    let prepared = false;
    try {
      try {
        await this.prepareAccountDelete?.(upstream.subject);
        prepared = true;
        await this.provider().deleteAccount(upstream, client);
      } catch (error) {
        if (prepared) {
          const definiteRefusal = error instanceof IdentityError && error.definiteRefusal;
          if (definiteRefusal) {
            try { this.cancelAccountDelete?.(); } catch { /* best effort cleanup */ }
          } else {
            await Promise.resolve(this.markAccountDeleteUnknown?.(upstream.subject)).catch(() => {});
          }
        }
        throw error;
      }
      // Upstream explicitly accepted deletion (202): freeze/detach the live workspace FIRST, then confirm intent & revoke local sessions.
      this.accountDeleted = true;
      try {
        await this.confirmAccountDelete?.(upstream.subject);
      } catch (error) {
        console.error("Failed to confirm account deletion intent after upstream 202", error instanceof Error ? error.message : String(error));
      }
      try {
        const sessions = this.store.all("SELECT id FROM user_sessions WHERE revoked_at IS NULL AND id<>?", this.store.session);
        this.store.transaction(() => {
          this.store.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE revoked_at IS NULL AND id<>?", now(), this.store.session);
          this.store.run("UPDATE external_identities SET status='revoked',revoked_at=? WHERE status='active'", now());
          this.store.audit("identity.delete", "session", String(session.id), {});
        });
        for (const row of sessions) this.sessionLost(String(row.id));
      } catch (error) {
        console.error("Failed to revoke local sessions after upstream 202 deletion", error instanceof Error ? error.message : String(error));
      }
      this.onAccountDeleted();
    } finally {
      this.deletingAccount = false;
    }
  }
  /** Ends a pending transaction and drops its secret; false when it was no longer pending. */
  private closeTransaction(transactionId: string, failure?: { status: number; message: string }) {
    const closed = this.store.transaction(() => {
      const row = this.store.get("SELECT secret_ref,challenge_json FROM login_transactions WHERE id=? AND status='pending'", transactionId);
      if (!row) return false;
      let nextChallenge = row.challenge_json;
      if (failure) {
        try {
          const parsed = row.challenge_json ? JSON.parse(String(row.challenge_json)) as Record<string, unknown> : {};
          nextChallenge = JSON.stringify({ ...parsed, errorStatus: failure.status, errorMessage: failure.message });
        } catch {
          nextChallenge = JSON.stringify({ errorStatus: failure.status, errorMessage: failure.message });
        }
      }
      this.store.run("UPDATE login_transactions SET status='denied',secret_ref=NULL,challenge_json=?,version=version+1 WHERE id=? AND status='pending'", nextChallenge, transactionId);
      if (row.secret_ref) this.store.run("DELETE FROM secrets WHERE id=?", row.secret_ref);
      return true;
    });
    if (closed) this.untrackPending(transactionId);
    return closed;
  }
  /** Invalidates any pending login/browser transactions already holding an upstream session for a deleted subject. */
  invalidatePendingForSubject(subject: string) {
    if (!subject) return;
    const config = this.configuration();
    const provider = config ? this.provider(config) : undefined;
    for (const row of this.store.all("SELECT id, secret_ref FROM login_transactions WHERE status='pending'")) {
      let secret: LoginSecret | undefined;
      try {
        secret = this.loginSecret(row);
      } catch {
        continue;
      }
      if (secret?.upstream?.subject !== subject) continue;
      const upstream = secret.upstream;
      const closed = this.closeTransaction(String(row.id), { status: 410, message: "该账号已注销，请重新注册" });
      if (closed && provider) void provider.revoke(upstream).catch(() => {});
    }
  }
  /** After the user center verified the credential: route or issue the Core session, or revoke the upstream one. */
  private async finishVerified(upstream: UpstreamSession, provider: NexUserProvider, secret: LoginSecret, transaction: Row, operator?: Row, options?: VerifiedLoginOptions) {
    const transactionId = String(transaction.id);
    try {
      if (this.isSubjectDeleted?.(upstream.subject)) throw new IdentityError(410, "该账号已注销，请重新注册");
      if (this.routeVerified && secret.purpose === "login") {
        if (this.closed || this.configuration()?.version !== secret.version || Number(transaction.expires_at) <= now()) throw new IdentityError(409, "登录事务已失效，请重新登录");
        const login = await this.routeVerified(upstream, { name: secret.name, instanceHash: secret.instanceHash }, options);
        this.store.run("UPDATE login_transactions SET status='consumed',consumed_at=? WHERE id=?", now(), transactionId);
        this.untrackPending(transactionId);
        return login;
      }
      return this.issueVerified(upstream, secret, operator, transactionId, Number(transaction.expires_at), options);
    } catch (error) { await provider.revoke(upstream).catch(() => {}); throw error; }
  }
  /** Internal provisioning only; caller must have verified NexUserProvider.login. Never an HTTP route. */
  acceptVerified(upstream: UpstreamSession, client: LoginClient, options?: VerifiedLoginOptions) {
    if (this.accountDeleted || this.isSubjectDeleted?.(upstream.subject)) throw new IdentityError(410, "该账号已注销，请重新注册");
    const config = this.configuration()!;
    const operator = this.store.get("SELECT * FROM user_sessions WHERE id=?", this.store.session);
    if (this.routingOnly) throw new IdentityError(403, "此入口仅支持账号转交");
    return this.issueVerified(upstream, { ...client, account: "", nonce: "", version: Number(config.version), purpose: this.connected() ? "login" : "link" }, operator, undefined, Infinity, options);
  }
  private issueVerified(upstream: UpstreamSession, secret: LoginSecret, operator?: Row, transactionId?: string, expiresAtLimit = Infinity, options?: VerifiedLoginOptions) {
    const config = this.configuration()!;
    const sessionId = id();
    const token = randomBytes(32).toString("base64url"), expiresAt = Math.min(upstream.expiresAt, now() + SESSION_MAX_MS);
    const ref = `identity-session:${sessionId}`;
    const replaced = this.store.transaction(() => {
      const current = this.configuration();
      if (this.closed || !current || current.version !== secret.version || expiresAtLimit <= now()) throw new IdentityError(409, "登录事务已失效，请重新登录");
      let externalId = current.external_identity_id;
      if (secret.purpose === "link") {
        if (current.connected || !operator || !this.clients.authenticateTokenSession(String(operator.id))) throw new IdentityError(403, "本机登录已失效");
        externalId = id();
        this.store.insert("external_identities", { id: externalId, user_id: this.store.owner, protocol: "native-v1", issuer: config.base_url, subject: upstream.subject, status: "active", created_at: now() });
        this.store.run("UPDATE identity_provider SET external_identity_id=?,connected=1,version=version+1 WHERE id=1", externalId);
        this.store.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE protocol='local' AND id<>? AND revoked_at IS NULL", now(), this.store.session);
        this.store.run("UPDATE client_invites SET consumed_at=? WHERE consumed_at IS NULL", now());
      } else {
        const identity = this.store.get("SELECT * FROM external_identities WHERE id=? AND user_id=? AND protocol='native-v1' AND status='active'", externalId, this.store.owner);
        if (!current.connected || !identity || identity.issuer !== config.base_url || identity.subject !== upstream.subject) throw new IdentityError(403, "此账号未获准访问这个 Core");
      }
      this.store.run("DELETE FROM client_sessions WHERE session_id IN (SELECT id FROM user_sessions WHERE revoked_at IS NOT NULL OR expires_at<=?)", now());
      const previous = secret.instanceHash ? this.store.all(
        "SELECT s.id,s.upstream_session_ref FROM client_sessions c JOIN user_sessions s ON s.id=c.session_id WHERE c.client_instance_hash=? AND s.workspace_id=? AND s.user_id=? AND s.external_identity_id=? AND s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>?",
        secret.instanceHash, this.store.workspace, this.store.owner, externalId!, now(),
      ) : [];
      const previousIds = previous.map((row) => String(row.id));
      for (const session of previous) {
        this.store.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE id=?", now(), session.id);
        this.queueRevocation(session, upstream.cookie);
        this.store.audit("identity.logout", "session", String(session.id), { reason: "replaced" });
      }
      const matchingDevice = secret.instanceHash
        ? (this.store.get(
            "SELECT id,name,machine_id FROM devices WHERE workspace_id=? AND owner_user_id=? AND status!='revoked' AND platform!='android' AND machine_id=? LIMIT 1",
            this.store.workspace, this.store.owner, secret.instanceHash,
          ) ?? (previousIds.length
            ? this.store.get(
                `SELECT id,name,machine_id FROM devices WHERE workspace_id=? AND owner_user_id=? AND status!='revoked' AND platform!='android' AND session_id IN (${previousIds.map(() => "?").join(",")}) ORDER BY (status='bound') DESC, COALESCE(last_seen_at, created_at) DESC LIMIT 1`,
                this.store.workspace, this.store.owner, ...previousIds,
              )
            : undefined))
        : undefined;
      const sessionDisplayName =
        typeof matchingDevice?.name === "string" && matchingDevice.name.trim()
          ? matchingDevice.name.trim().slice(0, 80)
          : secret.name;
      this.store.insert("secrets", { id: ref, ciphertext: this.store.encrypt(JSON.stringify(upstream)) });
      this.store.insert("user_sessions", { id: sessionId!, workspace_id: this.store.workspace, user_id: this.store.owner, token_hash: hash(token), protocol: "native-v1", external_identity_id: externalId!, upstream_session_ref: ref, revocation_mode: "native_status", status_checked_at: now(), created_at: now(), expires_at: expiresAt });
      this.store.insert("client_sessions", { session_id: sessionId!, name: sessionDisplayName, last_seen_at: now(), client_instance_hash: secret.instanceHash ?? null });
      if (matchingDevice) {
        const deviceId = String(matchingDevice.id);
        this.store.run("UPDATE devices SET session_id=? WHERE id=?", sessionId!, deviceId);
        if (!matchingDevice.machine_id && secret.instanceHash) {
          try {
            this.store.run(
              `UPDATE devices SET machine_id=?
               WHERE id=? AND machine_id IS NULL
                 AND NOT EXISTS (SELECT 1 FROM devices WHERE workspace_id=? AND owner_user_id=? AND machine_id=?)`,
              secret.instanceHash, deviceId, this.store.workspace, this.store.owner, secret.instanceHash,
            );
          } catch { /* another row claimed this machine_id concurrently */ }
        }
      }
      const evicted = this.clients.evictExcessSessions(sessionId!);
      for (const session of evicted) {
        if (session.upstream_session_ref) this.queueRevocation(session, upstream.cookie);
        this.store.audit("identity.logout", "session", String(session.id), { reason: "session_limit" });
      }
      this.store.syncUpstreamUserIdentity({ displayName: upstream.displayName, email: upstream.email }, this.store.owner);
      if (options?.isNewAccount) {
        this.store.markNicknameOnboardingPending(options.suggestedNickname ?? "", this.store.owner);
      }
      if (transactionId) {
        this.store.run("UPDATE login_transactions SET status='consumed',consumed_at=? WHERE id=?", now(), transactionId);
        this.untrackPending(transactionId);
      }
      this.store.audit(secret.purpose === "link" ? "identity.link" : "identity.login", "session", sessionId!, { protocol: "native-v1", providerType: "nex-user" });
      return [...previous, ...evicted];
    });
    this.checked.set(sessionId, { version: 1, wall: now(), mono: performance.now() });
    this.onAccountFlags?.({ subject: upstream.subject, isInternal: upstream.isInternal === true });
    for (const session of replaced) this.sessionLost(String(session.id));
    if (replaced.length) void this.retryRevocations();
    return { token, sessionId, expiresAt, coreId: this.clients.coreId(), protocol: "native-v1", version: 1 };
  }
  private async verify(session: Row, fresh = false): Promise<Row | undefined> {
    const sessionId = String(session.id), cached = this.checked.get(sessionId);
    if (!fresh && cached?.version === session.version && now() >= cached.wall && now() - cached.wall < 60_000 && performance.now() >= cached.mono && performance.now() - cached.mono < 60_000) return session;
    const pending = this.checking.get(sessionId); if (pending) return pending;
    const check = (async () => {
      const encrypted = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", session.upstream_session_ref);
      if (!encrypted) { this.revokeLocal(sessionId); return undefined; }
      const upstream = JSON.parse(this.store.decrypt(String(encrypted.ciphertext))) as UpstreamSession;
      try {
        const user = await this.provider().status(upstream);
        if (this.closed) return undefined;
        if (user.subject !== upstream.subject || !this.store.get("SELECT id FROM external_identities WHERE id=? AND subject=? AND status='active'", session.external_identity_id, user.subject)) { this.revokeLocal(sessionId); return undefined; }
        const current = this.clients.authenticateTokenSession(sessionId);
        if (!current || current.version !== session.version || !this.connected()) return undefined;
        this.checked.set(sessionId, { version: Number(session.version), wall: now(), mono: performance.now() });
        this.store.run("UPDATE user_sessions SET status_checked_at=? WHERE id=?", now(), sessionId);
        this.onAccountFlags?.({ subject: user.subject, isInternal: user.isInternal === true });
        return current;
      } catch (error) {
        if (this.closed) return undefined;
        if (error instanceof IdentityError && error.status === 401) { this.revokeLocal(sessionId); return undefined; }
        this.onSessionLost?.(sessionId, true); throw error;
      }
    })();
    this.checking.set(sessionId, check);
    try { return await check; } finally { this.checking.delete(sessionId); }
  }
  private revokeLocal(sessionId: string) {
    this.store.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE id=? AND revoked_at IS NULL", now(), sessionId);
    this.sessionLost(sessionId);
  }
  private sessionLost(sessionId: string) {
    this.checked.delete(sessionId); this.onSessionLost?.(sessionId);
  }
  private queueRevocation(session: Row, keepCookie?: string) {
    const encrypted = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", session.upstream_session_ref);
    if (!encrypted) return;
    const upstream = JSON.parse(this.store.decrypt(String(encrypted.ciphertext))) as UpstreamSession;
    if (upstream.cookie === keepCookie) {
      this.store.run("DELETE FROM secrets WHERE id=?", session.upstream_session_ref);
      return;
    }
    this.store.run("INSERT OR IGNORE INTO identity_revocations(session_id,secret_ref,next_attempt_at,expires_at) VALUES(?,?,?,?)", session.id, session.upstream_session_ref, now(), upstream.expiresAt);
  }
  async revoke(sessionId: string) {
    const session = this.store.get("SELECT s.* FROM user_sessions s JOIN client_sessions c ON c.session_id=s.id WHERE s.id=? AND s.workspace_id=? AND s.user_id=?", sessionId, this.store.workspace, this.store.owner);
    if (!session) throw new IdentityError(404, "客户端会话不存在");
    this.revokeLocal(sessionId);
    this.store.audit("identity.logout", "session", sessionId, {});
    if (session.upstream_session_ref) {
      this.queueRevocation(session);
      await this.retryRevocations();
    }
  }
  async retryRevocations() {
    if (this.closed) return;
    if (this.revoking) return this.revoking;
    this.revoking = (async () => {
      for (const row of this.store.all("SELECT * FROM identity_revocations WHERE next_attempt_at<=? ORDER BY next_attempt_at LIMIT 1", now())) {
        const encrypted = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", row.secret_ref);
        let done = !encrypted || Number(row.expires_at) <= now() || Number(row.attempts) >= 3;
        if (!done) try { await this.provider().revoke(JSON.parse(this.store.decrypt(String(encrypted!.ciphertext))) as UpstreamSession); done = true; } catch { /* local revocation already enforced */ }
        if (this.closed) return;
        this.store.transaction(() => {
          if (done || Number(row.attempts) >= 2) { this.store.run("DELETE FROM identity_revocations WHERE session_id=?", row.session_id); this.store.run("DELETE FROM secrets WHERE id=?", row.secret_ref); }
          else this.store.run("UPDATE identity_revocations SET attempts=attempts+1,next_attempt_at=? WHERE session_id=?", now() + 60_000, row.session_id);
        });
      }
    })();
    try { await this.revoking; } finally { this.revoking = undefined; }
  }
  async logout(token: string) {
    const session = this.store.get("SELECT id FROM user_sessions WHERE token_hash=? AND workspace_id=? AND user_id=?", hash(token), this.store.workspace, this.store.owner);
    if (session && session.id !== this.store.session) await this.revoke(String(session.id));
  }
  /**
   * Extend one already-authenticated client session without asking for the
   * password again. The device can rotate its login without storing a password.
   *
   * The presented bearer is rotated, so a copy taken from a backup stops
   * working the next time the real device refreshes. The upstream session is
   * rechecked first through the same `authenticate` path every request uses,
   * which means a revoked account cannot refresh its way past local
   * revocation, and an outage fails closed with 503 instead of extending.
   * Expiry still follows the original rule: never beyond the upstream session
   * and never beyond `SESSION_MAX_MS` from now.
   */
  async refresh(token: string) {
    const session = await this.authenticate(token);
    if (!session) throw new IdentityError(401, "登录已失效，请重新登录");
    const encrypted = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", session.upstream_session_ref);
    if (!encrypted) throw new IdentityError(401, "登录已失效，请重新登录");
    const upstream = JSON.parse(this.store.decrypt(String(encrypted.ciphertext))) as UpstreamSession;
    const upstreamExpiry = Number(upstream.expiresAt);
    if (!Number.isSafeInteger(upstreamExpiry)) throw new IdentityError(409, "账号会话信息不完整，请重新登录");
    const at = now(), currentExpiry = Number(session.expires_at), expiresAt = Math.min(upstreamExpiry, at + SESSION_MAX_MS);
    if (expiresAt <= at) throw new IdentityError(401, "登录已失效，请重新登录");
    // When already within 30 minutes of a hard upstream ceiling that cannot be extended further,
    // rotating the token adds zero lifetime while racing with in-flight cookies/requests.
    if (expiresAt <= currentExpiry && expiresAt - at <= REFRESH_CEILING_WINDOW_MS) {
      this.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", at, session.id);
      return { token, sessionId: String(session.id), expiresAt: currentExpiry, coreId: this.clients.coreId(), protocol: "native-v1", version: 1 };
    }
    const next = randomBytes(32).toString("base64url");
    const rotated = this.store.transaction(() => {
      // The old hash is part of the predicate: two concurrent refreshes cannot
      // both win, and one of them is told to use the token it already got.
      const update = this.store.run("UPDATE user_sessions SET token_hash=?,expires_at=?,status_checked_at=?,version=version+1 WHERE id=? AND token_hash=? AND revoked_at IS NULL AND expires_at>?", hash(next), expiresAt, at, session.id, hash(token), at);
      if (Number(update.changes) !== 1) return false;
      this.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", at, session.id);
      this.store.audit("identity.refresh", "session", String(session.id), { protocol: "native-v1" });
      return true;
    });
    if (!rotated) {
      // Either another refresh won the rotation (send the client back to the
      // token it already received) or the row expired between the read and the
      // write (nothing can be extended any more).
      if (!this.clients.authenticateTokenSession(String(session.id))) throw new IdentityError(401, "登录已失效，请重新登录");
      throw new IdentityError(409, "登录已刷新，请使用新凭据");
    }
    const current = this.clients.authenticateTokenSession(String(session.id));
    if (current) this.checked.set(String(session.id), { version: Number(current.version), wall: at, mono: performance.now() });
    return { token: next, sessionId: String(session.id), expiresAt, coreId: this.clients.coreId(), protocol: "native-v1", version: 1 };
  }
  async authorizeTask(task: Row, fresh = false) {
    const sessionId = String(task.authorized_session_id);
    if (!this.connected()) return false;
    const bound = this.boundChannelAuthorization?.(task);
    if (bound !== undefined) return bound;
    if (sessionId === this.store.session) {
      // Core-owned routines have no browser principal. They still need a live
      // associated owner session; one client's logout does not revoke another.
      for (const candidate of this.store.all("SELECT * FROM user_sessions WHERE protocol='native-v1' AND external_identity_id=? AND workspace_id=? AND user_id=? AND revoked_at IS NULL AND expires_at>? ORDER BY created_at DESC", this.configuration()!.external_identity_id, this.store.workspace, this.store.owner, now())) if (this.clients.authenticateTokenSession(String(candidate.id)) && await this.verify(candidate, fresh)) return true;
      return await this.channelAuthorize?.(task) ?? false;
    }
    return this.authorizeClient(sessionId, fresh);
  }
  async authorizeClient(sessionId: string, fresh = false) {
    const session = this.clients.authenticateTokenSession(sessionId);
    if (!session || session.protocol !== "native-v1" || !this.connected() || session.external_identity_id !== this.configuration()!.external_identity_id) return false;
    return !!await this.verify(session, fresh);
  }
  prune() {
    const current = now();
    for (const txn of this.store.all("SELECT id,secret_ref FROM login_transactions WHERE status='pending' AND expires_at<=?", current)) {
      try {
        // A browser sign-in the client never collected still holds an upstream session: end it too.
        let held: UpstreamSession | undefined;
        try {
          held = this.loginSecret(txn)?.upstream;
        } catch {
          // Corrupted or undecryptable secret: discard cleanly so one bad row never blocks pruning.
        }
        if (held && !this.closed) void this.provider().revoke(held).catch(() => {});
        this.store.transaction(() => {
          this.store.run("UPDATE login_transactions SET status='expired',secret_ref=NULL WHERE id=?", txn.id);
          if (txn.secret_ref) this.store.run("DELETE FROM secrets WHERE id=?", txn.secret_ref);
        });
        this.untrackPending(String(txn.id));
      } catch (error) {
        console.warn("Failed to prune expired login transaction", txn.id, error instanceof Error ? error.message : String(error));
      }
    }
    try {
      const historyCutoff = current - 24 * 60 * 60_000;
      const stale = this.store.all(
        "SELECT id,secret_ref FROM login_transactions WHERE status IN ('consumed','denied','expired') AND expires_at<=? LIMIT 500",
        historyCutoff,
      );
      if (stale.length) {
        this.store.transaction(() => {
          for (const row of stale) {
            if (row.secret_ref) this.store.run("DELETE FROM secrets WHERE id=?", row.secret_ref);
            this.store.run("DELETE FROM login_transactions WHERE id=?", row.id);
          }
        });
      }
    } catch (error) {
      console.warn("Failed to reap terminal login transactions", error instanceof Error ? error.message : String(error));
    }
  }
  async close() { this.closed = true; this.controller.abort(); await Promise.allSettled([...this.checking.values(), ...this.inFlightCallbacks.values(), ...(this.revoking ? [this.revoking] : [])]); }
}
