import { Check, ChevronDown, ChevronLeft, Mail, Smartphone } from "lucide-react";
import { useEffect, useId, useRef, useState, type FormEvent, type KeyboardEvent, type MouseEvent } from "react";
import { looksLikeEmail } from "../../shared/user-profile";
import { httpErrorText, userErrorText } from "../lib/http-errors";
import { api, desktop } from "./api";
import { useAuthStep } from "./components/DuoAuthStage";
import { BrandMark } from "./components/BrandMark";
import { privacyPolicyUrl, termsOfServiceUrl } from "./privacy-url";
import { PasswordField, RegistrationForm } from "./RegistrationForm";

export interface LoginSession { token: string; coreId: string; sessionId: string; expiresAt: number }
interface LoginTransaction { transactionId: string; bindingToken: string; stepId: string }
interface SmsTransaction extends LoginTransaction { resendAfterSeconds?: number }
interface SentCode extends LoginTransaction { phone: string; resendAt: number }
interface BrowserTransaction { transactionId: string; bindingToken: string; authorizeUrl: string; expiresAt: number; pollIntervalSeconds?: number }
interface EmailContinueResult { status: "login" | "register"; email?: string; resendAfterSeconds?: number }
type Provider = "google" | "apple";
export type LinkProvider = "phone" | Provider;
interface AccountChoice extends LoginTransaction { status: "choose_account"; provider: LinkProvider; expiresAt: number; label?: string }
type LoginResult = LoginSession | AccountChoice;
export type LoginMethod = "sms" | "password" | "browser:google" | "browser:apple";

/** What this UI offers, in display order. Native `apple` belongs to the Apple apps only. */
const SUPPORTED: readonly LoginMethod[] = ["password", "sms", "browser:google", "browser:apple"];
const PASSWORD_ONLY: readonly LoginMethod[] = ["password"];
const METHOD_LABELS: Record<LoginMethod, string> = {
  password: "邮箱",
  sms: "手机号",
  "browser:google": "Google",
  "browser:apple": "Apple",
};
const NEW_IDENTITY_TITLES: Record<LinkProvider, string> = {
  phone: "首次使用此手机号",
  google: "首次使用此 Google 账号",
  apple: "首次使用此 Apple 账号",
};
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

function MethodIcon({ method }: { method: LoginMethod }) {
  if (method === "password") return <Mail size={17} aria-hidden="true"/>;
  if (method === "sms") return <Smartphone size={17} aria-hidden="true"/>;
  if (method === "browser:google") return <GoogleMark/>;
  return <AppleMark/>;
}

export function LegalFooter({ onError }: { onError(message: string): void }) {
  const openDoc = (url: string, label: string) => (event: MouseEvent<HTMLAnchorElement>) => {
    if (!desktop?.openExternal) return;
    event.preventDefault();
    void desktop.openExternal(url).catch(() => onError(`无法打开${label}，请稍后重试`));
  };
  const terms = termsOfServiceUrl();
  const privacy = privacyPolicyUrl();
  return (
    <div className="login-card-footer">
      <span>
        继续即同意{" "}
        <a href={terms} target="_blank" rel="noopener noreferrer" onClick={openDoc(terms, "服务条款")}>服务条款</a>
        {" "}和{" "}
        <a href={privacy} target="_blank" rel="noopener noreferrer" onClick={openDoc(privacy, "隐私政策")}>隐私政策</a>
      </span>
    </div>
  );
}

function MethodDropdown({ methods, selected, disabled, onSelect }: {
  methods: readonly LoginMethod[];
  selected: LoginMethod;
  disabled: boolean;
  onSelect(method: LoginMethod, fromKeyboard: boolean): void;
}) {
  const [open, setOpen] = useState(false);
  const [activeIndex, setActiveIndex] = useState(0);
  const [placement, setPlacement] = useState<"bottom" | "top">("bottom");
  const containerRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const labelId = useId();
  const triggerId = useId();
  const menuId = useId();

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      if (!containerRef.current?.contains(event.target as Node)) setOpen(false);
    };
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open]);

  if (methods.length <= 1) return null;

  function computePlacement(): "bottom" | "top" {
    const rect = triggerRef.current?.getBoundingClientRect();
    if (!rect || typeof window === "undefined") return "bottom";
    const needed = Math.min(methods.length * 42 + 16, 260);
    const spaceBelow = window.innerHeight - rect.bottom;
    const spaceAbove = rect.top;
    return spaceBelow < needed && spaceAbove > spaceBelow ? "top" : "bottom";
  }

  function openMenu() {
    setPlacement(computePlacement());
    setActiveIndex(Math.max(0, methods.indexOf(selected)));
    setOpen(true);
  }

  function toggleMenu() {
    if (disabled) return;
    if (open) setOpen(false);
    else openMenu();
  }

  function choose(method: LoginMethod, fromKeyboard: boolean) {
    setOpen(false);
    onSelect(method, fromKeyboard);
    if (fromKeyboard) triggerRef.current?.focus();
  }

  function onTriggerKeyDown(event: KeyboardEvent<HTMLButtonElement>) {
    if (disabled) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (!open) {
        openMenu();
      } else {
        const delta = event.key === "ArrowDown" ? 1 : -1;
        setActiveIndex((prev) => (prev + delta + methods.length) % methods.length);
      }
    } else if (event.key === "Home" && open) {
      event.preventDefault();
      setActiveIndex(0);
    } else if (event.key === "End" && open) {
      event.preventDefault();
      setActiveIndex(methods.length - 1);
    } else if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      if (open) choose(methods[activeIndex] ?? selected, true);
      else openMenu();
    } else if (event.key === "Escape" && open) {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
    } else if (event.key === "Tab" && open) {
      setOpen(false);
    }
  }

  return (
    <div className="field">
      <span className="field-label" id={labelId}>登录方式</span>
      <div className="method-select" ref={containerRef}>
        <button
          ref={triggerRef}
          type="button"
          id={triggerId}
          className="select-trigger"
          disabled={disabled}
          aria-haspopup="listbox"
          aria-expanded={open}
          aria-controls={menuId}
          aria-labelledby={`${labelId} ${triggerId}`}
          onClick={toggleMenu}
          onKeyDown={onTriggerKeyDown}
        >
          <span className="select-val">
            <MethodIcon method={selected} />
            <span>{METHOD_LABELS[selected]}</span>
          </span>
          <ChevronDown className="select-caret" size={16} aria-hidden="true" />
        </button>
        {open && (
          <div
            id={menuId}
            className="select-menu"
            role="listbox"
            aria-labelledby={labelId}
            data-placement={placement}
          >
            {methods.map((method, index) => {
              const isSelected = method === selected;
              const isActive = index === activeIndex;
              return (
                <button
                  key={method}
                  type="button"
                  className="select-opt"
                  role="option"
                  data-method={method}
                  aria-selected={isSelected}
                  data-active={isActive ? "true" : "false"}
                  onMouseEnter={() => setActiveIndex(index)}
                  onClick={() => choose(method, false)}
                >
                  <MethodIcon method={method} />
                  <span className="opt-label">{METHOD_LABELS[method]}</span>
                  {isSelected && <Check className="opt-check" size={16} aria-hidden="true" />}
                </button>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

function serverErrorText(error: unknown, status: number | undefined, fallback: string): string {
  const text = userErrorText(error, "");
  return !text || (status !== undefined && text === httpErrorText(status)) ? fallback : text;
}

function ChooseAccount({ transaction, phone, finish, cancel }: {
  transaction: AccountChoice; phone: string; finish(session: LoginSession): Promise<void>; cancel(error?: string): void;
}) {
  const { transactionId, bindingToken, stepId, provider, expiresAt, label } = transaction;
  const [step, setStep] = useState<"choose" | "link">("choose");
  const [busy, setBusy] = useState<"" | "register" | "link">("");
  const [error, setError] = useState("");
  const [errorField, setErrorField] = useState<"" | "email" | "password">("");
  const [linkEmail, setLinkEmail] = useState("");
  const [linkPassword, setLinkPassword] = useState("");
  const mobile = useAuthStep(step === "link" ? "bind" : "newid", !!busy);
  const linkEmailId = useId();
  const linkEmailInput = useRef<HTMLInputElement>(null);
  const linkPasswordInput = useRef<HTMLInputElement>(null);
  const exitedRef = useRef(false), cancelRef = useRef(cancel);
  const requestController = useRef<AbortController | null>(null);
  cancelRef.current = cancel;
  const abortInFlight = () => {
    requestController.current?.abort();
    requestController.current = null;
  };
  useEffect(() => {
    exitedRef.current = false;
    return () => {
      exitedRef.current = true;
      abortInFlight();
    };
  }, []);
  useEffect(() => {
    if (busy || exitedRef.current) return;
    const remaining = expiresAt - Date.now();
    if (remaining <= 0) {
      exitedRef.current = true;
      abortInFlight();
      cancelRef.current("验证已过期，请重新登录");
      return;
    }
    const timer = setTimeout(() => {
      if (!exitedRef.current) {
        exitedRef.current = true;
        abortInFlight();
        cancelRef.current("验证已过期，请重新登录");
      }
    }, remaining);
    return () => clearTimeout(timer);
  }, [expiresAt, busy]);

  async function respond(choice: "link" | "register") {
    if (busy || exitedRef.current) return;
    if (Date.now() >= expiresAt) {
      exitedRef.current = true;
      abortInFlight();
      cancel("验证已过期，请重新登录");
      return;
    }
    let trimmedEmail = "";
    let submittedPassword = "";
    if (choice === "link") {
      trimmedEmail = linkEmail.trim();
      if (!looksLikeEmail(trimmedEmail)) {
        setError("请输入原账号邮箱");
        setErrorField("email");
        linkEmailInput.current?.focus();
        return;
      }
      if (!linkPassword) {
        setError("请输入原账号密码");
        setErrorField("password");
        linkPasswordInput.current?.focus();
        return;
      }
      submittedPassword = linkPassword;
      if (!mobile) setLinkPassword("");
    }
    setBusy(choice); setError(""); setErrorField("");
    abortInFlight();
    const controller = new AbortController();
    requestController.current = controller;
    try {
      const session = await api<LoginResult>("auth/respond", {
        transactionId, bindingToken, stepId, choice,
        ...(choice === "link" ? { email: trimmedEmail, password: submittedPassword } : {}),
      }, controller.signal);
      if (exitedRef.current || controller.signal.aborted) return;
      if (!("token" in session) || !session.token) throw new Error("登录未完成，请重试");
      await finish(session);
      exitedRef.current = true;
    } catch (e) {
      if (exitedRef.current || controller.signal.aborted) return;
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
      if (mobile) setLinkPassword("");
      if (choice === "link" && status === 400) {
        setError(serverErrorText(e, status, "原邮箱或密码不正确，请重新输入"));
        setErrorField("password");
        linkPasswordInput.current?.focus();
      } else {
        setError(userErrorText(e, "登录失败，请重试"));
      }
    } finally {
      if (requestController.current === controller) requestController.current = null;
      if (!exitedRef.current && !controller.signal.aborted) {
        setBusy("");
        if (Date.now() >= expiresAt) {
          exitedRef.current = true;
          cancelRef.current("验证已过期，请重新登录");
        }
      }
    }
  }

  const identityDisplay = label
    || (provider === "phone" ? (phone ? `+86 ${phone}` : "已验证手机号") : provider === "google" ? "Google 账号" : "Apple 账号");

  if (step === "link") {
    return (
      <div className="login-choice login-stack">
        <div className="login-top-nav">
          <button
            type="button"
            className="login-back"
            disabled={!!busy}
            onClick={() => { setStep("choose"); setLinkPassword(""); setError(""); setErrorField(""); }}
          >
            <ChevronLeft size={16} aria-hidden="true" />返回
          </button>
        </div>
        <div className="login-card-header"><h1>绑定已有邮箱账号</h1></div>
        <form className="login-form" noValidate onSubmit={(event) => { event.preventDefault(); void respond("link"); }}>
          <div className="field">
            <label className="field-label" htmlFor={linkEmailId}>原账号邮箱</label>
            <div className={errorField === "email" ? "input-box is-error" : "input-box"}>
              <input
                ref={linkEmailInput}
                id={linkEmailId}
                name="email"
                type="email"
                required
                autoFocus={!mobile}
                autoComplete="username"
                maxLength={254}
                disabled={!mobile && !!busy}
                aria-invalid={errorField === "email" || undefined}
                placeholder="输入原账号邮箱"
                value={linkEmail}
                onChange={(event) => {
                  if (busy) return;
                  setLinkEmail(event.target.value);
                  if (error) { setError(""); setErrorField(""); }
                }}
              />
            </div>
          </div>
          <PasswordField
            mobile={mobile}
            label="原账号密码"
            name="password"
            placeholder="输入原账号密码"
            disabled={!!busy}
            inputRef={linkPasswordInput}
            value={linkPassword}
            isError={errorField === "password"}
            onChange={(next) => {
              setLinkPassword(next);
              if (error) { setError(""); setErrorField(""); }
            }}
          />
          {error && <p className="login-error" role="alert">{error}</p>}
          <button className="primary" disabled={!!busy}>{busy === "link" ? "正在绑定…" : "验证并绑定"}</button>
        </form>
      </div>
    );
  }

  return (
    <div className="login-choice login-stack">
      <div className="login-top-nav">
        <button
          type="button"
          className="login-back"
          disabled={!!busy}
          onClick={() => { exitedRef.current = true; abortInFlight(); cancel(); }}
        >
          <ChevronLeft size={16} aria-hidden="true" />返回
        </button>
      </div>
      <div className="login-card-header"><h1>{NEW_IDENTITY_TITLES[provider]}</h1></div>
      <div className="login-identity-pill">
        {provider === "phone" ? <Smartphone size={17} aria-hidden="true" /> : <ProviderMark provider={provider} />}
        <span>{identityDisplay}</span>
      </div>
      <p className="login-subtle-copy">创建新账号会开启独立工作区，已有邮箱账号可选择绑定。</p>
      {error && <p className="login-error" role="alert">{error}</p>}
      <div className="login-stack">
        <button type="button" className="primary" disabled={!!busy} onClick={() => void respond("register")}>
          {busy === "register" ? "正在创建…" : "创建新账号"}
        </button>
        <button type="button" className="login-secondary-btn" disabled={!!busy} onClick={() => { setError(""); setErrorField(""); setStep("link"); }}>
          绑定已有邮箱账号
        </button>
      </div>
    </div>
  );
}

/**
 * Unified sign-in and registration flow: Step 1 method dropdown + email continue
 * / SMS / browser OAuth, Step 2a password login, Step 2b email registration,
 * OAuth wait, Step 2c single-screen new-identity confirmation, and Step 3 bind.
 */
export function LoginMethods({ passwordOnly, error, setError, finish }: {
  passwordOnly: boolean; error: string; setError(message: string): void; finish(session: LoginSession): Promise<void>;
}) {
  const [offered, setOffered] = useState<readonly LoginMethod[]>();
  const [selectedMethod, setSelectedMethod] = useState<LoginMethod>();
  const [step, setStep] = useState<"entry" | "email-login" | "email-register">("entry");
  const [busy, setBusy] = useState<"" | "continue" | "send" | "login" | "browser" | "email-code" | "register">("");
  const [email, setEmail] = useState("");
  const [emailError, setEmailError] = useState(false);
  const [password, setPassword] = useState("");
  const [loginNotice, setLoginNotice] = useState("");
  const [registerResendAt, setRegisterResendAt] = useState(0);
  const [phone, setPhone] = useState(""), [code, setCode] = useState(""), [sent, setSent] = useState<SentCode>();
  const [clock, setClock] = useState(() => Date.now());
  const [waiting, setWaiting] = useState<{ provider: Provider; url: string; opened: boolean }>();
  const [choice, setChoice] = useState<AccountChoice>();
  const emailInput = useRef<HTMLInputElement>(null);
  const passwordInput = useRef<HTMLInputElement>(null);
  const phoneInput = useRef<HTMLInputElement>(null);
  const codeInput = useRef<HTMLInputElement>(null);
  const attempt = useRef(0), browserTab = useRef<Window | null>(null), mountedRef = useRef(true);
  const requestController = useRef<AbortController | null>(null);
  const emailId = useId(), phoneId = useId(), codeId = useId();

  function beginRequest(): AbortController {
    requestController.current?.abort();
    const controller = new AbortController();
    requestController.current = controller;
    return controller;
  }
  function abortRequest() {
    requestController.current?.abort();
    requestController.current = null;
  }

  useEffect(() => {
    if (passwordOnly) return;
    let live = true;
    const controller = new AbortController();
    void api<{ loginMethods?: unknown }>("client/identity", undefined, controller.signal).then((identity) => identity.loginMethods, () => undefined)
      .then((list) => { if (live && !controller.signal.aborted) setOffered(shownLoginMethods(list)); });
    return () => { live = false; controller.abort(); };
  }, [passwordOnly]);

  // Leaving the screen aborts any in-flight auth request / browser polling and closes reserved tabs.
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      attempt.current++;
      abortRequest();
      closeTab();
    };
  }, []);

  const wait = sent ? Math.max(0, Math.ceil((sent.resendAt - clock) / 1000)) : 0;
  useEffect(() => {
    if (!wait) return;
    const timer = setTimeout(() => setClock(Date.now()), 1000);
    return () => clearTimeout(timer);
  }, [wait, clock]);

  const methods = passwordOnly ? PASSWORD_ONLY : offered;
  const activeMethod: LoginMethod = methods && selectedMethod && methods.includes(selectedMethod)
    ? selectedMethod
    : (methods?.[0] ?? "password");

  const mobile = useAuthStep(choice || !methods ? null : waiting ? "waiting"
    : step === "email-login" ? "password" : step === "email-register" ? "register"
    : activeMethod === "sms" ? "phone" : methods?.length === 1 && activeMethod === "password" ? "email" : "entry", !!busy);

  useEffect(() => {
    if (mobile || !methods || waiting || choice || step !== "entry") return;
    const target = activeMethod === "password" ? emailInput.current : activeMethod === "sms" ? phoneInput.current : null;
    if (!target) return;
    const modal = target.closest("dialog");
    if (modal && !modal.open) return;
    const focused = document.activeElement;
    if (focused && modal?.contains(focused) && focused !== modal && !focused.classList.contains("home-close")) return;
    target.focus({ preventScroll: true });
  }, [mobile, methods, activeMethod, step, waiting, choice]);

  const errorLine = error ? <p className="login-error" role="alert">{error}</p> : null;
  if (!methods) {
    return (
      <>
        <div className="login-card-header"><BrandMark size={38} /><h1>登录或注册 NexBot</h1></div>
        <p className="login-checking" role="status">正在检查登录状态…</p>
        {errorLine}
        <LegalFooter onError={setError} />
      </>
    );
  }

  function closeTab() { try { browserTab.current?.close(); } catch { /* already gone */ } browserTab.current = null; }

  async function accept(result: LoginResult) {
    if (!mountedRef.current) return;
    if ("status" in result && result.status === "choose_account") {
      setSent(undefined); setCode(""); setError(""); setChoice(result);
    } else if ("token" in result && result.token) await finish(result);
    else throw new Error("登录未完成，请重试");
  }

  function backToEntry() {
    if (busy) return;
    abortRequest();
    setStep("entry");
    setPassword("");
    setLoginNotice("");
    setEmailError(false);
    setError("");
  }

  function submitEmailContinue(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy || activeMethod !== "password") return;
    const trimmed = email.trim();
    if (!looksLikeEmail(trimmed)) {
      setEmailError(true);
      setError("请输入有效的邮箱地址");
      emailInput.current?.focus();
      return;
    }
    const normalized = trimmed.toLowerCase();
    setEmail(normalized);
    setEmailError(false);
    setError("");
    setPassword("");
    setLoginNotice("");
    if (passwordOnly) {
      setStep("email-login");
      return;
    }
    setBusy("continue");
    const controller = beginRequest();
    void (async () => {
      try {
        const result = await api<EmailContinueResult>("auth/email/continue", { email: normalized }, controller.signal);
        if (!mountedRef.current || controller.signal.aborted) return;
        const resolvedEmail = typeof result.email === "string" && result.email ? result.email : normalized;
        setEmail(resolvedEmail);
        if (result.status === "register") {
          const resend = Number(result.resendAfterSeconds);
          setRegisterResendAt(Date.now() + (Number.isFinite(resend) && resend >= 0 ? resend : 60) * 1000);
          setStep("email-register");
        } else {
          setStep("email-login");
        }
      } catch (e) {
        if (!mountedRef.current || controller.signal.aborted) return;
        const status = (e as { status?: number })?.status;
        if (status === 404) {
          setStep("email-login");
        } else {
          setEmailError(status === 400);
          setError(userErrorText(e, "请稍后重试"));
        }
      } finally {
        if (requestController.current === controller) requestController.current = null;
        if (mountedRef.current && !controller.signal.aborted) setBusy("");
      }
    })();
  }

  function submitPassword(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy || step !== "email-login") return;
    if (!password) {
      setError("请输入密码");
      passwordInput.current?.focus();
      return;
    }
    const submitted = password;
    if (!mobile) setPassword("");
    setBusy("login"); setError("");
    const controller = beginRequest();
    void (async () => {
      try {
        const transaction = await api<LoginTransaction>("auth/start", { account: email, name: clientName(), clientInstanceId: browserClientInstanceId() }, controller.signal);
        if (!mountedRef.current || controller.signal.aborted) return;
        const result = await api<LoginResult>("auth/respond", { ...transaction, password: submitted }, controller.signal);
        if (!mountedRef.current || controller.signal.aborted) return;
        await accept(result);
      } catch (e) {
        if (!mountedRef.current || controller.signal.aborted) return;
        setError(userErrorText(e, "登录失败，请重试"));
        passwordInput.current?.focus();
      } finally {
        if (requestController.current === controller) requestController.current = null;
        if (mountedRef.current && !controller.signal.aborted) {
          if (mobile) setPassword("");
          setBusy("");
        }
      }
    })();
  }

  async function sendCode() {
    if (busy) return;
    const account = phone.trim();
    if (!account) {
      setError("请输入手机号");
      phoneInput.current?.focus();
      return;
    }
    setBusy("send"); setError("");
    const controller = beginRequest();
    try {
      const started = await api<SmsTransaction>("auth/start", { method: "sms", account, name: clientName(), clientInstanceId: browserClientInstanceId() }, controller.signal);
      if (!mountedRef.current || controller.signal.aborted) return;
      const at = Date.now(), resend = Number(started.resendAfterSeconds);
      setSent({ transactionId: started.transactionId, bindingToken: started.bindingToken, stepId: started.stepId, phone: account, resendAt: at + (Number.isFinite(resend) && resend >= 0 ? resend : 60) * 1000 });
      setClock(at); setCode("");
      codeInput.current?.focus();
    } catch (e) {
      if (mountedRef.current && !controller.signal.aborted) setError(userErrorText(e, "验证码发送失败，请重试"));
    } finally {
      if (requestController.current === controller) requestController.current = null;
      if (mountedRef.current && !controller.signal.aborted) setBusy("");
    }
  }

  function submitSms(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    if (!sent) { void sendCode(); return; }
    if (!/^[0-9]{6}$/.test(code)) { setError("请输入 6 位验证码"); codeInput.current?.focus(); return; }
    const { transactionId, bindingToken, stepId } = sent;
    setBusy("login"); setError("");
    const controller = beginRequest();
    void (async () => {
      try {
        // A wrong code (401) may be retried on the same transaction; a new code means a new start.
        const result = await api<LoginResult>("auth/respond", { transactionId, bindingToken, stepId, code }, controller.signal);
        if (!mountedRef.current || controller.signal.aborted) return;
        await accept(result);
      } catch (e) {
        if (!mountedRef.current || controller.signal.aborted) return;
        setError(userErrorText(e, "登录失败，请重试")); setCode(""); codeInput.current?.focus();
      } finally {
        if (requestController.current === controller) requestController.current = null;
        if (mountedRef.current && !controller.signal.aborted) setBusy("");
      }
    })();
  }

  async function startBrowser(provider: Provider) {
    if (busy) return;
    const tab = reserveAuthTab();
    browserTab.current = tab;
    const current = ++attempt.current;
    const controller = beginRequest();
    setBusy("browser"); setError("");
    let handoff = false;
    try {
      const started = await api<BrowserTransaction>("auth/start", { method: "browser", provider, name: clientName(), clientInstanceId: browserClientInstanceId() }, controller.signal);
      if (!mountedRef.current || current !== attempt.current || controller.signal.aborted) { closeTab(); return; }
      const opened = await openAuthorization(tab, started.authorizeUrl);
      if (!mountedRef.current || current !== attempt.current || controller.signal.aborted) { closeTab(); return; }
      setWaiting({ provider, url: started.authorizeUrl, opened });
      handoff = true;
      void pollBrowser(started, current, controller);
    } catch (e) {
      if (mountedRef.current && current === attempt.current && !controller.signal.aborted) { closeTab(); setError(userErrorText(e, "无法开始登录，请重试")); }
      else closeTab();
    } finally {
      if (!handoff && requestController.current === controller) requestController.current = null;
      if (mountedRef.current && current === attempt.current && !controller.signal.aborted) setBusy("");
    }
  }

  async function pollBrowser(started: BrowserTransaction, current: number, controller: AbortController) {
    const interval = Math.min(Math.max(Number(started.pollIntervalSeconds) || 2, 1), 30) * 1000;
    const deadline = Number(started.expiresAt) || Date.now() + 10 * 60_000;
    const sleep = (ms: number) => new Promise<void>((resolve) => {
      if (controller.signal.aborted) { resolve(); return; }
      const onAbort = () => { clearTimeout(timer); resolve(); };
      const timer = setTimeout(() => { controller.signal.removeEventListener("abort", onAbort); resolve(); }, ms);
      controller.signal.addEventListener("abort", onAbort, { once: true });
    });
    const stop = (message: string) => {
      attempt.current++;
      if (requestController.current === controller) requestController.current = null;
      controller.abort();
      closeTab();
      if (!mountedRef.current) return;
      setWaiting(undefined);
      setError(message);
    };
    while (mountedRef.current && current === attempt.current && !controller.signal.aborted) {
      await sleep(interval);
      if (!mountedRef.current || current !== attempt.current || controller.signal.aborted) return;
      if (Date.now() >= deadline) { stop("登录已超时，请重试"); return; }
      let result: LoginResult | { status: "pending" };
      try { result = await api<typeof result>("auth/poll", { transactionId: started.transactionId, bindingToken: started.bindingToken }, controller.signal); }
      catch (e) {
        if (!mountedRef.current || current !== attempt.current || controller.signal.aborted) return;
        // 4xx ends the sign-in (cancelled, expired or refused); a timeout, throttle, outage or network drop is retried until expiry.
        const status = (e as { status?: number }).status ?? 0;
        if (status >= 400 && status < 500 && status !== 408 && status !== 429) { stop(userErrorText(e, "登录未完成，请重试")); return; }
        continue;
      }
      if (!mountedRef.current || current !== attempt.current || controller.signal.aborted) return;
      if ("status" in result && result.status === "pending") continue;
      attempt.current++;
      if (requestController.current === controller) requestController.current = null;
      closeTab();
      try { await accept(result); }
      catch (e) { if (mountedRef.current) setError(userErrorText(e, "登录失败，请重试")); }
      finally { if (mountedRef.current) setWaiting(undefined); }
      return;
    }
  }

  function cancelBrowser() { attempt.current++; abortRequest(); closeTab(); setWaiting(undefined); setBusy(""); }

  if (choice) {
    return (
      <ChooseAccount
        transaction={choice}
        phone={phone}
        finish={finish}
        cancel={(message = "") => { setChoice(undefined); setError(message); }}
      />
    );
  }

  if (waiting) {
    const { url, provider, opened } = waiting;
    return (
      <>
        <div className="login-card-header">
          {!mobile && <BrandMark size={36} />}
          <h1>{mobile && <ProviderMark provider={provider}/>}{PROVIDER_NAMES[provider]} 授权</h1>
        </div>
        <div className="login-waiting">
          <span className="spin" aria-hidden="true" />
          <p role="status">请在浏览器中完成 {PROVIDER_NAMES[provider]} 授权</p>
          {!opened && (desktop
            ? <button type="button" className="login-secondary-btn" onClick={() => { void desktop?.openExternal(url).catch(() => setError("无法打开授权页，请稍后重试")); }}>打开授权页</button>
            : <a className="login-secondary-btn" href={url} target="_blank" rel="noopener noreferrer">打开授权页</a>)}
          <button type="button" className="login-secondary-btn" onClick={cancelBrowser}>取消</button>
        </div>
        {errorLine}
      </>
    );
  }

  if (step === "email-login") {
    return (
      <>
        <div className="login-top-nav">
          <button type="button" className="login-back" disabled={!!busy} onClick={backToEntry}>
            <ChevronLeft size={16} aria-hidden="true" />返回
          </button>
        </div>
        <div className="login-card-header"><h1>输入密码</h1></div>
        <div className="login-identity-pill"><Mail size={17} aria-hidden="true" /><span>{email}</span></div>
        {loginNotice && <p className="login-notice" role="status">{loginNotice}</p>}
        <form className="login-form" noValidate onSubmit={submitPassword}>
          <PasswordField
            mobile={mobile}
            autoFocus={!mobile}
            disabled={!!busy}
            inputRef={passwordInput}
            value={password}
            isError={!!error}
            onChange={(next) => {
              setPassword(next);
              if (error) setError("");
            }}
          />
          {errorLine}
          <button className="primary" disabled={!!busy}>{busy === "login" ? "正在登录…" : "登录"}</button>
        </form>
      </>
    );
  }

  if (step === "email-register") {
    return (
      <>
        <div className="login-top-nav">
          <button type="button" className="login-back" disabled={!!busy} onClick={backToEntry}>
            <ChevronLeft size={16} aria-hidden="true" />返回
          </button>
        </div>
        <div className="login-card-header"><h1>创建账号</h1></div>
        <div className="login-identity-pill"><Mail size={17} aria-hidden="true" /><span>{email}</span></div>
        <RegistrationForm
          mobile={mobile}
          email={email}
          initialResendAt={registerResendAt}
          disabled={!!busy}
          busy={busy}
          setBusy={setBusy}
          finish={finish}
          onAutoLoginFailed={(registeredEmail) => {
            setEmail(registeredEmail);
            setPassword("");
            setError("");
            setLoginNotice("账号已创建，请输入密码登录");
            setStep("email-login");
          }}
          clientName={clientName()}
          clientInstanceId={browserClientInstanceId()}
        />
        <LegalFooter onError={setError} />
      </>
    );
  }

  const phoneStep = mobile && activeMethod === "sms" && methods.includes("password");
  const alternatives = methods.filter(method => method !== activeMethod || method.startsWith("browser:"));
  function chooseMobile(method: LoginMethod) {
    setError("");
    setEmailError(false);
    if (method === "browser:google" || method === "browser:apple") {
      void startBrowser(method === "browser:google" ? "google" : "apple");
    } else {
      setSelectedMethod(method);
    }
  }

  return (
    <>
      {phoneStep && <div className="login-top-nav">
        <button type="button" className="login-back" disabled={!!busy} onClick={() => chooseMobile("password")}>
          <ChevronLeft size={16} aria-hidden="true" />返回
        </button>
      </div>}
      <div className="login-card-header"><BrandMark size={38} /><h1>登录或注册 NexBot</h1></div>
      <div className="login-stack">
        {!mobile && <MethodDropdown
          methods={methods}
          selected={activeMethod}
          disabled={!!busy}
          onSelect={(next, fromKeyboard) => {
            setSelectedMethod(next);
            setEmailError(false);
            setError("");
            if (!fromKeyboard) {
              requestAnimationFrame(() => {
                if (next === "password") emailInput.current?.focus({ preventScroll: true });
                else if (next === "sms") phoneInput.current?.focus({ preventScroll: true });
              });
            }
          }}
        />}
        {activeMethod === "password" && (
          <form key="email" className="login-form" noValidate onSubmit={submitEmailContinue}>
            <div className="field">
              <label className="field-label" htmlFor={emailId}>邮箱</label>
              <div className={emailError ? "input-box is-error" : "input-box"}>
                <input
                  ref={emailInput}
                  id={emailId}
                  name="email"
                  type="email"
                  required
                  maxLength={254}
                  autoComplete="username"
                  disabled={!mobile && !!busy}
                  aria-invalid={emailError || undefined}
                  placeholder="输入邮箱地址"
                  value={email}
                  onChange={(event) => {
                    if (busy) return;
                    setEmail(event.target.value);
                    if (emailError) setEmailError(false);
                    if (error) setError("");
                  }}
                />
              </div>
            </div>
            {errorLine}
            <button className="primary" disabled={!!busy}>{busy === "continue" || (mobile && busy === "browser") ? "正在继续…" : "继续"}</button>
          </form>
        )}
        {activeMethod === "sms" && (
          <form key="phone" className="login-form" noValidate onSubmit={submitSms}>
            <div className="field">
              <label className="field-label" htmlFor={phoneId}>手机号</label>
              <div className="login-phone">
                <span>+86</span>
                <input
                  ref={phoneInput}
                  id={phoneId}
                  disabled={!mobile && !!busy}
                  name="phone"
                  type="tel"
                  inputMode="tel"
                  autoComplete="tel-national"
                  required
                  maxLength={20}
                  placeholder="输入手机号"
                  value={phone}
                  onChange={(event) => {
                    if (busy) return;
                    const value = event.target.value.replace(/^\+86\s*/, "");
                    setPhone(value);
                    if (sent && value.trim() !== sent.phone) { setSent(undefined); setCode(""); }
                    if (error) setError("");
                  }}
                />
              </div>
            </div>
            <div className="field">
              <label className="field-label" htmlFor={codeId}>短信验证码</label>
              <div className="login-code">
                <input
                  ref={codeInput}
                  id={codeId}
                  name="code"
                  inputMode="numeric"
                  autoComplete="one-time-code"
                  maxLength={6}
                  placeholder="输入 6 位验证码"
                  value={code}
                  onChange={(event) => {
                    if (busy) return;
                    setCode(event.target.value.replace(/[^0-9]/g, "").slice(0, 6));
                    if (error) setError("");
                  }}
                />
                <button type="button" disabled={!!busy || wait > 0} onClick={() => void sendCode()}>
                  {busy === "send" ? "正在发送…" : wait > 0 ? `${wait} 秒后重发` : sent ? "重新获取" : "获取验证码"}
                </button>
              </div>
            </div>
            {errorLine}
            <button className="primary" disabled={!!busy}>{busy === "login" ? "正在登录…" : "继续"}</button>
          </form>
        )}
        {!mobile && activeMethod === "browser:google" && (
          <>
            {errorLine}
            <button type="button" className="login-provider is-google" disabled={!!busy} onClick={() => void startBrowser("google")}>
              <ProviderMark provider="google" /><span>使用 Google 继续</span>
            </button>
          </>
        )}
        {!mobile && activeMethod === "browser:apple" && (
          <>
            {errorLine}
            <button type="button" className="login-provider is-apple" disabled={!!busy} onClick={() => void startBrowser("apple")}>
              <ProviderMark provider="apple" /><span>使用 Apple 继续</span>
            </button>
          </>
        )}
        {mobile && activeMethod.startsWith("browser:") && (busy === "browser"
          ? <p className="login-checking" role="status">正在继续…</p> : errorLine)}
        {mobile && !phoneStep && alternatives.length > 0 && <div className="duo-methods">
          <span>登录方式</span>
          <div>
            {alternatives.map(method => <button type="button" key={method} data-method={method}
              disabled={!!busy} onClick={() => chooseMobile(method)}>
              <MethodIcon method={method}/>{METHOD_LABELS[method]}
            </button>)}
          </div>
        </div>}
      </div>
      <LegalFooter onError={setError} />
    </>
  );
}
