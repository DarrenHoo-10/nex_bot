import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { httpErrorText, userErrorText } from "../lib/http-errors";
import { api, desktop } from "./api";
import { BrandMark } from "./components/BrandMark";
import { PasswordField, RegistrationForm } from "./RegistrationForm";

export interface LoginSession { token: string; coreId: string; sessionId: string; expiresAt: number }
interface LoginTransaction { transactionId: string; bindingToken: string; stepId: string }
interface SmsTransaction extends LoginTransaction { resendAfterSeconds?: number }
interface SentCode extends LoginTransaction { phone: string; resendAt: number }
interface BrowserTransaction { transactionId: string; bindingToken: string; authorizeUrl: string; expiresAt: number; pollIntervalSeconds?: number }
type Provider = "google" | "apple";
export type LinkProvider = "phone" | Provider;
interface AccountChoice extends LoginTransaction { status: "choose_account"; provider: LinkProvider; expiresAt: number }
type LoginResult = LoginSession | AccountChoice;
export type LoginMethod = "sms" | "password" | "browser:google" | "browser:apple";

/** What this UI offers, in display order. Native `apple` belongs to the Apple apps only. */
const SUPPORTED: readonly LoginMethod[] = ["password", "sms", "browser:google", "browser:apple"];
const PASSWORD_ONLY: readonly LoginMethod[] = ["password"];
const PROVIDER_LABELS: Record<Provider, string> = { google: "使用 Google 继续", apple: "使用 Apple 继续" };
export const PROVIDER_NAMES: Record<LinkProvider, string> = { phone: "手机号", google: "Google", apple: "Apple" };

/** Core's `loginMethods` narrowed to the ones shown here; an old or unreachable Core keeps email and password. */
export function shownLoginMethods(offered: unknown): readonly LoginMethod[] {
  const list: unknown[] = Array.isArray(offered) ? offered : [];
  const shown = SUPPORTED.filter((method) => list.includes(method));
  return shown.length ? shown : PASSWORD_ONLY;
}

// Open synchronously during the click. A blocked tab can be retried with a direct link.
export function reserveAuthTab() {
  if (desktop?.openExternal) return null;
  let tab: Window | null = null;
  try { tab = window.open("", "_blank"); if (tab) tab.opener = null; return tab; }
  catch { tab?.close(); return null; }
}
export async function openAuthorization(tab: Window | null, url: string) {
  let valid = false;
  try { valid = /^https?:$/.test(new URL(url).protocol); } catch { /* invalid address */ }
  if (!valid) throw new Error("授权地址无效，请重试");
  try {
    if (desktop?.openExternal) await desktop.openExternal(url);
    else if (tab && !tab.closed) tab.location.replace(url);
    else return false;
    return true;
  } catch { return false; }
}
function clientName() { return desktop?.mode === "client" ? "NexBot Client" : "网页浏览器"; }
function browserClientInstanceId(): string | undefined {
  try {
    const key = "nexbot.clientInstanceId";
    const saved = localStorage.getItem(key);
    if (saved) return saved;
    const instanceId = crypto.randomUUID();
    localStorage.setItem(key, instanceId);
    return instanceId;
  } catch { return undefined; }
}

export function SignupLink() {
  return <div className="login-signup">没有账号？<a href="#register">去注册</a></div>;
}

export function RegistrationPage({ available, finish, privacyLink, onRegistered }: {
  available: boolean; finish(session: LoginSession): Promise<void>; privacyLink: ReactNode; onRegistered?(email: string): void;
}) {
  const [registered, setRegistered] = useState(false);
  const [error, setError] = useState("");
  return <main className={registered ? "login-screen registration-screen registration-complete" : "login-screen registration-screen"}>
    <section className="login-card">
      {registered ? <span className="registration-mark"><BrandMark size={60}/></span> : <BrandMark size={40}/>}
      <h1>{registered ? "注册成功" : "注册 NexBot"}</h1>
      {registered ? <>
        <p role="status" className="login-registration-notice">现在可以用邮箱和密码登录 NexBot 了。</p>
        <a className="primary" href="#login">返回 NexBot 登录</a>
      </> : available ? <LoginMethods passwordOnly={false} finish={finish} error={error} setError={setError}
        onRegistered={email => { setRegistered(true); onRegistered?.(email); }}/>
        : <><p role="alert" className="login-error">注册暂时不可用，请稍后重试</p><a className="primary" href="#login">返回 NexBot 登录</a></>}
      {privacyLink}
    </section>
  </main>;
}

function GoogleMark() {
  return <svg viewBox="0 0 48 48" aria-hidden="true" focusable="false">
    <path fill="#FBBC05" d="M43.611 20.083H42V20H24v8h11.303c-1.649 4.657-6.08 8-11.303 8-6.627 0-12-5.373-12-12s5.373-12 12-12c3.059 0 5.842 1.154 7.961 3.039l5.657-5.657C34.046 6.053 29.268 4 24 4 12.955 4 4 12.955 4 24s8.955 20 20 20 20-8.955 20-20c0-1.341-.138-2.65-.389-3.917z"/>
    <path fill="#EA4335" d="M6.306 14.691l6.571 4.819C14.655 15.108 18.961 12 24 12c3.059 0 5.842 1.154 7.961 3.039l5.657-5.657C34.046 6.053 29.268 4 24 4 16.318 4 9.656 8.337 6.306 14.691z"/>
    <path fill="#34A853" d="M24 44c5.166 0 9.86-1.977 13.409-5.192l-6.19-5.238C29.211 35.091 26.715 36 24 36c-5.202 0-9.619-3.317-11.283-7.946l-6.522 5.025C9.505 39.556 16.227 44 24 44z"/>
    <path fill="#4285F4" d="M43.611 20.083H42V20H24v8h11.303c-.792 2.237-2.231 4.166-4.087 5.571l.003-.002 6.19 5.238C36.971 39.205 44 34 44 24c0-1.341-.138-2.65-.389-3.917z"/>
  </svg>;
}
function AppleMark() {
  return <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path fill="currentColor" d="M12.152 6.896c-.948 0-2.415-1.078-3.96-1.04-2.04.027-3.91 1.183-4.961 3.014-2.117 3.675-.546 9.103 1.519 12.09 1.013 1.454 2.208 3.09 3.792 3.039 1.52-.065 2.09-.987 3.935-.987 1.831 0 2.35.987 3.96.948 1.637-.026 2.676-1.48 3.676-2.948 1.156-1.688 1.636-3.325 1.662-3.415-.039-.013-3.182-1.221-3.22-4.857-.026-3.04 2.48-4.494 2.597-4.559-1.429-2.09-3.623-2.324-4.39-2.376-2-.156-3.675 1.09-4.61 1.09zM15.53 3.83c.843-1.012 1.4-2.427 1.245-3.83-1.207.052-2.662.805-3.532 1.818-.78.896-1.454 2.338-1.273 3.714 1.338.104 2.715-.688 3.559-1.701"/></svg>;
}

export function ProviderMark({ provider }: { provider: Provider }) {
  return provider === "google" ? <GoogleMark/> : <AppleMark/>;
}

function serverErrorText(error: unknown, status: number | undefined, fallback: string): string {
  const text = userErrorText(error, "");
  return !text || (status !== undefined && text === httpErrorText(status)) ? fallback : text;
}

function ChooseAccount({ transaction, phone, finish, cancel }: {
  transaction: AccountChoice; phone: string; finish(session: LoginSession): Promise<void>; cancel(error?: string): void;
}) {
  const { transactionId, bindingToken, stepId, provider, expiresAt } = transaction;
  const [step, setStep] = useState<"choose" | "link" | "register">("choose");
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const exitedRef = useRef(false), cancelRef = useRef(cancel);
  cancelRef.current = cancel;
  useEffect(() => {
    if (busy || exitedRef.current) return;
    const remaining = expiresAt - Date.now();
    if (remaining <= 0) {
      exitedRef.current = true;
      cancelRef.current("验证已过期，请重新登录");
      return;
    }
    const timer = setTimeout(() => {
      if (!exitedRef.current) {
        exitedRef.current = true;
        cancelRef.current("验证已过期，请重新登录");
      }
    }, remaining);
    return () => clearTimeout(timer);
  }, [expiresAt, busy]);

  async function respond(choice: "link" | "register", form?: HTMLFormElement) {
    if (busy || exitedRef.current) return;
    if (Date.now() >= expiresAt) {
      exitedRef.current = true;
      cancel("验证已过期，请重新登录");
      return;
    }
    setBusy(true); setError("");
    const fields = form ? new FormData(form) : undefined;
    if (form) (form.elements.namedItem("password") as HTMLInputElement).value = "";
    try {
      const session = await api<LoginResult>("auth/respond", {
        transactionId, bindingToken, stepId, choice,
        ...(fields && { email: String(fields.get("email")).trim(), password: fields.get("password") }),
      });
      if (!("token" in session) || !session.token) throw new Error("登录未完成，请重试");
      await finish(session);
      exitedRef.current = true;
    } catch (e) {
      const status = (e as { status?: number }).status;
      if (status === 409 || status === 410 || status === 401) {
        const fallback = status === 409
          ? "此登录方式已绑定其他账号，请重新登录"
          : status === 410
            ? "验证已过期，请重新登录"
            : "登录事务无效或已过期，请重新登录";
        exitedRef.current = true;
        cancel(serverErrorText(e, status, fallback));
        return;
      }
      if (choice === "link" && status === 400) setError(serverErrorText(e, status, "原邮箱或密码不正确，请重新输入"));
      else setError(userErrorText(e, "登录失败，请重试"));
    } finally {
      setBusy(false);
      if (!exitedRef.current && Date.now() >= expiresAt) {
        exitedRef.current = true;
        cancelRef.current("验证已过期，请重新登录");
      }
    }
  }

  const link = () => { setError(""); setStep("link"); };
  return <div className="login-choice">
    {step === "choose" && <>
      <h2>{provider === "phone" ? "这个号码还没有账号" : `此 ${PROVIDER_NAMES[provider]} 账号尚未绑定`}</h2>
      <p>如果你以前用邮箱登录，绑定原账号就能继续使用原来的聊天和记忆。</p>
      {provider === "phone" && phone && <strong>{phone}</strong>}
      <button type="button" className="primary" onClick={link}>用原邮箱登录并绑定</button>
      <button type="button" className="login-provider" onClick={() => setStep("register")}>注册新账号</button>
    </>}
    {step === "link" && <>
      <h2>用原邮箱登录并绑定{PROVIDER_NAMES[provider]}</h2>
      <form className="login-form" onSubmit={(event) => { event.preventDefault(); void respond("link", event.currentTarget); }}>
        <label className="field">原邮箱<input name="email" type="email" required autoFocus autoComplete="username" maxLength={254} disabled={busy}/></label>
        <label className="field">原账号密码<input name="password" type="password" required autoComplete="current-password" maxLength={4096} disabled={busy}/></label>
        <button className="primary" disabled={busy}>{busy ? "正在绑定…" : "登录并绑定"}</button>
      </form>
    </>}
    {step === "register" && <>
      <h2>注册独立账号？</h2>
      <p>新账号会创建空白工作区，不包含原账号的聊天、记忆和文件。</p>
      <button type="button" className="primary" disabled={busy} onClick={link}>改为绑定原账号</button>
      <button type="button" className="login-provider" disabled={busy} onClick={() => void respond("register")}>{busy ? "正在注册…" : "确认注册新账号"}</button>
    </>}
    {error && <p className="login-error" role="alert">{error}</p>}
    <div className="login-signup">
      {step !== "choose" && <button type="button" disabled={busy} onClick={() => { setStep("choose"); setError(""); }}>重新选择</button>}
      <button type="button" disabled={busy} onClick={() => { exitedRef.current = true; cancel(); }}>取消</button>
    </div>
  </div>;
}

/**
 * The sign-in choices Core offers: phone code, email and password, and a
 * system-browser sign-in through the user center. Every path ends in `finish`
 * with the same Core login result.
 */
export function LoginMethods({ passwordOnly, error, setError, finish, onRegistered, initialEmail }: {
  passwordOnly: boolean; error: string; setError(message: string): void; finish(session: LoginSession): Promise<void>; onRegistered?(email: string): void; initialEmail?: string;
}) {
  const [offered, setOffered] = useState<readonly LoginMethod[]>();
  const [tab, setTab] = useState<"sms" | "password">();
  const [busy, setBusy] = useState<"" | "send" | "login" | "browser" | "email-code" | "register">("");
  const [phone, setPhone] = useState(""), [code, setCode] = useState(""), [sent, setSent] = useState<SentCode>();
  const [clock, setClock] = useState(() => Date.now());
  const [waiting, setWaiting] = useState<{ provider: Provider; url: string; opened: boolean }>();
  const [choice, setChoice] = useState<AccountChoice>();
  const emailInput = useRef<HTMLInputElement>(null), phoneInput = useRef<HTMLInputElement>(null), codeInput = useRef<HTMLInputElement>(null);
  const attempt = useRef(0), browserTab = useRef<Window | null>(null);
  const codeId = useId();
  useEffect(() => {
    if (passwordOnly) return;
    let live = true;
    void api<{ loginMethods?: unknown }>("client/identity").then((identity) => identity.loginMethods, () => undefined)
      .then((list) => { if (live) setOffered(shownLoginMethods(list)); });
    return () => { live = false; };
  }, [passwordOnly]);
  // Leaving the screen ends any browser sign-in still being polled.
  useEffect(() => () => { attempt.current++; closeTab(); }, []);
  const wait = sent ? Math.max(0, Math.ceil((sent.resendAt - clock) / 1000)) : 0;
  useEffect(() => {
    if (!wait) return;
    const timer = setTimeout(() => setClock(Date.now()), 1000);
    return () => clearTimeout(timer);
  }, [wait, clock]);

  const methods = passwordOnly ? PASSWORD_ONLY : offered;
  const forms = methods ? (["password", "sms"] as const).filter(method => methods.includes(method)) : [];
  const active = tab && forms.includes(tab) ? tab : forms[0];
  useEffect(() => {
    if (!methods || waiting || choice) return;
    const target = active === "password" ? emailInput.current : phoneInput.current;
    if (!target) return;
    const modal = target.closest("dialog");
    if (modal && !modal.open) return;
    const focused = document.activeElement;
    if (focused && modal?.contains(focused) && focused !== modal && !focused.classList.contains("home-close")) return;
    target.focus({ preventScroll: true });
  }, [methods, active, waiting, choice]);
  const errorLine = error ? <p className="login-error" role="alert">{error}</p> : null;
  if (!methods) return <><p role="status">正在检查登录状态…</p>{errorLine}</>;
  const providers = (["google", "apple"] as const).filter((provider) => methods.includes(`browser:${provider}`));

  function closeTab() { try { browserTab.current?.close(); } catch { /* already gone */ } browserTab.current = null; }

  async function accept(result: LoginResult) {
    if ("status" in result && result.status === "choose_account") {
      setSent(undefined); setCode(""); setError(""); setChoice(result);
    } else if ("token" in result && result.token) await finish(result);
    else throw new Error("登录未完成，请重试");
  }

  function submitPassword(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy || active !== "password") return;
    const form = event.currentTarget, data = new FormData(form); setBusy("login"); setError("");
    void (async () => {
      try {
        const transaction = await api<LoginTransaction>("auth/start", { account: data.get("email"), name: clientName(), clientInstanceId: browserClientInstanceId() });
        const result = await api<LoginResult>("auth/respond", { ...transaction, password: data.get("password") });
        form.reset();
        await accept(result);
      } catch (e) { setError(userErrorText(e, "登录失败，请重试")); const password = form.elements.namedItem("password") as HTMLInputElement; password.value = ""; }
      finally { setBusy(""); }
    })();
  }

  async function sendCode() {
    if (busy || !phoneInput.current?.reportValidity()) return;
    const account = phone.trim();
    setBusy("send"); setError("");
    try {
      const started = await api<SmsTransaction>("auth/start", { method: "sms", account, name: clientName(), clientInstanceId: browserClientInstanceId() });
      const at = Date.now(), resend = Number(started.resendAfterSeconds);
      setSent({ transactionId: started.transactionId, bindingToken: started.bindingToken, stepId: started.stepId, phone: account, resendAt: at + (Number.isFinite(resend) && resend >= 0 ? resend : 60) * 1000 });
      setClock(at); setCode("");
      codeInput.current?.focus();
    } catch (e) { setError(userErrorText(e, "验证码发送失败，请重试")); }
    finally { setBusy(""); }
  }

  function submitSms(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    if (!sent) { void sendCode(); return; }
    if (!/^[0-9]{6}$/.test(code)) { setError("请输入 6 位验证码"); codeInput.current?.focus(); return; }
    const { transactionId, bindingToken, stepId } = sent;
    setBusy("login"); setError("");
    void (async () => {
      try {
        // A wrong code (401) may be retried on the same transaction; a new code means a new start.
        const result = await api<LoginResult>("auth/respond", { transactionId, bindingToken, stepId, code });
        await accept(result);
      } catch (e) { setError(userErrorText(e, "登录失败，请重试")); setCode(""); codeInput.current?.focus(); }
      finally { setBusy(""); }
    })();
  }

  async function startBrowser(provider: Provider) {
    if (busy) return;
    const tab = reserveAuthTab();
    browserTab.current = tab;
    const current = ++attempt.current;
    setBusy("browser"); setError("");
    try {
      const started = await api<BrowserTransaction>("auth/start", { method: "browser", provider, name: clientName(), clientInstanceId: browserClientInstanceId() });
      if (current !== attempt.current) { closeTab(); return; }
      const opened = await openAuthorization(tab, started.authorizeUrl);
      if (current !== attempt.current) { closeTab(); return; }
      setWaiting({ provider, url: started.authorizeUrl, opened });
      void pollBrowser(started, current);
    } catch (e) {
      if (current === attempt.current) { closeTab(); setError(userErrorText(e, "无法开始登录，请重试")); }
    } finally { if (current === attempt.current) setBusy(""); }
  }

  async function pollBrowser(started: BrowserTransaction, current: number) {
    const interval = Math.min(Math.max(Number(started.pollIntervalSeconds) || 2, 1), 30) * 1000;
    const deadline = Number(started.expiresAt) || Date.now() + 10 * 60_000;
    const stop = (message: string) => { attempt.current++; closeTab(); setWaiting(undefined); setError(message); };
    while (current === attempt.current) {
      await new Promise((resolve) => setTimeout(resolve, interval));
      if (current !== attempt.current) return;
      if (Date.now() >= deadline) { stop("登录已超时，请重试"); return; }
      let result: LoginResult | { status: "pending" };
      try { result = await api<typeof result>("auth/poll", { transactionId: started.transactionId, bindingToken: started.bindingToken }); }
      catch (e) {
        if (current !== attempt.current) return;
        // 4xx ends the sign-in (cancelled, expired or refused); a timeout, throttle, outage or network drop is retried until expiry.
        const status = (e as { status?: number }).status ?? 0;
        if (status >= 400 && status < 500 && status !== 408 && status !== 429) { stop(userErrorText(e, "登录未完成，请重试")); return; }
        continue;
      }
      if (current !== attempt.current) return;
      if ("status" in result && result.status === "pending") continue;
      attempt.current++; closeTab();
      try { await accept(result); }
      catch (e) { setError(userErrorText(e, "登录失败，请重试")); }
      finally { setWaiting(undefined); }
      return;
    }
  }

  function cancelBrowser() { attempt.current++; closeTab(); setWaiting(undefined); setBusy(""); }

  if (choice) return <ChooseAccount transaction={choice} phone={phone} finish={finish} cancel={(message = "") => { setChoice(undefined); setError(message); }}/>;
  if (waiting) {
    const { url, provider, opened } = waiting;
    return <>
      <div className="login-waiting">
        <span className="spin" aria-hidden="true"/>
        <p role="status">请在浏览器中完成 {PROVIDER_NAMES[provider]} 登录</p>
        {!opened && (desktop
          ? <button type="button" onClick={() => { void desktop?.openExternal(url).catch(() => setError("无法打开登录页，请稍后重试")); }}>打开登录页</button>
          : <a href={url} target="_blank" rel="noopener noreferrer">打开登录页</a>)}
        <button type="button" onClick={cancelBrowser}>取消</button>
      </div>
      {errorLine}
    </>;
  }
  return <>
    {forms.length > 1 && <div className="login-tabs" role="group" aria-label={onRegistered ? "注册方式" : "登录方式"}>
      {forms.map((method) => <button key={method} type="button" aria-pressed={active === method} disabled={!!busy} onClick={() => { setTab(method); setError(""); }}>{method === "sms" ? "手机号" : "邮箱"}</button>)}
    </div>}
    {active === "sms" && <form className="login-form" onSubmit={submitSms}>
      <label className="field">手机号<span className="login-phone"><span>+86</span><input ref={phoneInput} disabled={!!busy} name="phone" type="tel" inputMode="tel" autoComplete="tel-national" required maxLength={20} placeholder="输入手机号" value={phone} onChange={(event) => {
        const value = event.target.value.replace(/^\+86\s*/, "");
        setPhone(value);
        if (sent && value.trim() !== sent.phone) { setSent(undefined); setCode(""); }
      }}/></span></label>
      <div className="field"><label htmlFor={codeId}>短信验证码</label><div className="login-code">
        <input ref={codeInput} id={codeId} name="code" inputMode="numeric" autoComplete="one-time-code" maxLength={6} placeholder="输入 6 位验证码" value={code} onChange={(event) => setCode(event.target.value.replace(/[^0-9]/g, "").slice(0, 6))}/>
        <button type="button" disabled={!!busy || wait > 0} onClick={() => void sendCode()}>{busy === "send" ? "正在发送…" : wait > 0 ? `${wait} 秒后重发` : sent ? "重新获取" : "获取验证码"}</button>
      </div></div>
      <button className="primary" disabled={!!busy}>{onRegistered ? "继续" : busy === "login" ? "正在登录…" : "登录"}</button>
    </form>}
    {onRegistered && methods.includes("password") && <RegistrationForm active={active === "password"} disabled={!!busy} setBusy={setBusy} complete={onRegistered}/>}
    {!onRegistered && methods.includes("password") && <form hidden={active !== "password"} className="login-form" onSubmit={submitPassword}>
      <label className="field">邮箱<input ref={emailInput} name="email" type="email" defaultValue={initialEmail} required maxLength={254} autoComplete="username" disabled={!!busy || active !== "password"} placeholder="输入邮箱地址"/></label>
      <PasswordField disabled={!!busy || active !== "password"}/>
      <button className="primary" disabled={!!busy || active !== "password"}>{busy === "login" ? "正在登录…" : "登录"}</button>
    </form>}
    {providers.length > 0 && <>
      {forms.length > 0 && <div className="login-divider">或</div>}
      <div className="login-providers">{providers.map((provider) => <button key={provider} type="button" className="login-provider" disabled={!!busy} onClick={() => void startBrowser(provider)}><ProviderMark provider={provider}/>{PROVIDER_LABELS[provider]}</button>)}</div>
    </>}
    {errorLine}
    {onRegistered ? <div className="login-signup">已有账号？<a href="#login">直接登录</a></div> : <SignupLink/>}
  </>;
}
