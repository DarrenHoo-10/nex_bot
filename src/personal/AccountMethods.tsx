import { Check, Mail, ShieldCheck, Smartphone, X } from "lucide-react";
import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { httpErrorText, userErrorText } from "../lib/http-errors";
import { api, desktop } from "./api";
import { openAuthorization, PROVIDER_NAMES, ProviderMark, reserveAuthTab, type LinkProvider } from "./LoginMethods";

interface Methods { email: string; phone: string; google: boolean; apple: boolean; canBind: boolean; available: string[] }
interface Ticket { ticket: string; expiresAt: number }
interface Started extends Ticket { authorizeUrl?: string; resendAfterSeconds?: number }
type Verification = Ticket & (
  | { step: "code"; resendAt: number }
  | { step: "waiting"; url: string; opened: boolean }
  | { step: "ready"; label: string }
);
type BrowserStartResult = Verification | "expired" | "cancelled";
interface LinkTarget {
  provider: LinkProvider;
  initial?: Promise<BrowserStartResult>;
}
const providers: LinkProvider[] = ["phone", "google", "apple"];
const expired = "验证已过期，请重新绑定";

function serverErrorText(error: unknown, status: number | undefined, fallback: string): string {
  const text = userErrorText(error, "");
  return !text || (status !== undefined && text === httpErrorText(status)) ? fallback : text;
}

export function AccountMethods() {
  const [methods, setMethods] = useState<Methods>();
  const [target, setTarget] = useState<LinkTarget>();
  const [revision, setRevision] = useState(0), [notice, setNotice] = useState("");
  const tab = useRef<Window | null>(null), flowSeq = useRef(0);
  function closeTab() { tab.current?.close(); tab.current = null; }
  useEffect(() => () => { flowSeq.current += 1; closeTab(); }, []);
  useEffect(() => {
    let active = true;
    void api<Methods>("account/methods", {}).then((result) => {
      if (active && Array.isArray(result?.available)) setMethods(result);
    }).catch(() => {
      // Older Cores don't expose login methods. Keep the previous list on a failed refresh.
      if (active && revision) setNotice("已绑定，登录方式暂时无法刷新，请重新打开设置");
    });
    return () => { active = false; };
  }, [revision]);
  function closeDialog() {
    flowSeq.current += 1;
    closeTab();
    setTarget(undefined);
  }
  function beginBrowser(key: Exclude<LinkProvider, "phone">) {
    const seq = ++flowSeq.current;
    closeTab();
    tab.current = reserveAuthTab();
    const initial = api<Started>("account/link/start", {
      provider: key,
      ...(desktop?.platform === "android" ? { appReturn: true } : {}),
    }).then(async (started): Promise<BrowserStartResult> => {
      if (seq !== flowSeq.current) { closeTab(); return "cancelled"; }
      const { ticket, expiresAt } = started;
      if (!ticket || !(expiresAt > Date.now())) { closeTab(); return "expired"; }
      const url = started.authorizeUrl ?? "";
      const opened = await openAuthorization(tab.current, url);
      if (seq !== flowSeq.current) { closeTab(); return "cancelled"; }
      return { step: "waiting", ticket, expiresAt, url, opened };
    });
    void initial.catch(() => { if (seq === flowSeq.current) closeTab(); });
    setTarget({ provider: key, initial });
  }
  function begin(key: LinkProvider) {
    setNotice("");
    if (key === "phone") {
      flowSeq.current += 1;
      closeTab();
      setTarget({ provider: key });
      return;
    }
    beginBrowser(key);
  }
  if (!methods) return null;
  const visible = providers.filter(key => Boolean(methods[key]) || (methods.canBind && methods.available.includes(key)));
  if (!methods.email && !visible.length) return null;
  const bound = <span className="method-bound"><Check size={16} aria-hidden="true"/>已绑定</span>;
  return <section className="preferences-section account-methods" aria-label="登录方式">
    <div className="preferences-section-heading"><h3>登录方式</h3></div>
    <div className="method-list">
      {methods.email && <div className="method-row"><Mail aria-hidden="true"/><div><strong>邮箱</strong><small>{methods.email}</small></div>{bound}</div>}
      {visible.map(key => <div key={key} className="method-row">
        {key === "phone" ? <Smartphone aria-hidden="true"/> : <ProviderMark provider={key}/>}
        <div><strong>{PROVIDER_NAMES[key]}</strong>{!methods[key] ? <small>未绑定</small> : key === "phone" && <small>{methods.phone}</small>}</div>
        {methods[key] ? bound : methods.canBind && <button type="button" aria-label={`绑定${PROVIDER_NAMES[key]}`} onClick={() => begin(key)}>绑定</button>}
      </div>)}
    </div>
    <p className="method-note" role="status"><ShieldCheck size={16} aria-hidden="true"/>{notice || "已绑定的登录方式都能进入当前工作区。"}</p>
    {target && <LinkDialog provider={target.provider} initial={target.initial} email={methods.email} closeTab={closeTab}
      retryBrowser={target.provider === "phone" ? undefined : () => beginBrowser(target.provider as Exclude<LinkProvider, "phone">)}
      close={closeDialog} linked={() => {
        const linkedProvider = target.provider;
        closeDialog(); setNotice(`${PROVIDER_NAMES[linkedProvider]}已绑定，下次可以直接登录`); setRevision(value => value + 1);
      }}/>}
  </section>;
}

function LinkDialog({ provider, initial, email, closeTab, retryBrowser, close, linked }: {
  provider: LinkProvider; initial?: Promise<BrowserStartResult>; email: string;
  closeTab(): void; retryBrowser?: () => void; close(): void; linked(): void;
}) {
  const modal = useRef<HTMLDialogElement>(null), titleId = useId();
  const [verification, setVerification] = useState<Verification>();
  const [phone, setPhone] = useState(""), [wait, setWait] = useState(0);
  const [busy, setBusy] = useState(Boolean(initial)), [error, setError] = useState(""), [conflict, setConflict] = useState(false);
  const sms = provider === "phone", name = PROVIDER_NAMES[provider];
  const step = verification?.step;
  useEffect(() => {
    const dialog = modal.current!;
    dialog.showModal();
    return () => { dialog.close(); };
  }, []);
  useEffect(() => {
    const dialog = modal.current!;
    (dialog.querySelector<HTMLInputElement>("input") ?? dialog.querySelector<HTMLButtonElement>(".primary"))?.focus();
  }, [step, conflict]);

  function restart(message = "") {
    closeTab(); setVerification(undefined); setConflict(false); setError(message);
  }
  function fail(e: unknown, fallback: string): string {
    const status = (e as { status?: number }).status;
    if (status === 409) { restart(); setConflict(true); return ""; }
    if (status === 410) { const message = serverErrorText(e, status, expired); restart(message); return message; }
    if (status === 400) { const message = serverErrorText(e, status, fallback); setError(message); return message; }
    const message = userErrorText(e, "绑定未完成，请重试");
    setError(message);
    return message;
  }

  useEffect(() => {
    if (!initial) return;
    let active = true;
    setBusy(true); setConflict(false); setError(""); setVerification(undefined);
    void initial.then((result) => {
      if (!active || !modal.current || result === "cancelled") return;
      if (result === "expired") { restart(expired); return; }
      setVerification(result);
    }, (e) => {
      if (!active || !modal.current) return;
      fail(e, "授权未完成，请重试");
    }).finally(() => { if (active) setBusy(false); });
    return () => { active = false; };
  }, [initial]);

  useEffect(() => {
    if (!verification || busy) return;
    const { ticket, expiresAt } = verification;
    const timeout = setTimeout(() => restart(expired), Math.max(0, expiresAt - Date.now()));
    let stopped = false, timer: ReturnType<typeof setTimeout>;
    if (verification.step === "code") {
      const tick = () => {
        const seconds = Math.max(0, Math.ceil((verification.resendAt - Date.now()) / 1000));
        setWait(seconds);
        if (seconds) timer = setTimeout(tick, 1000);
      };
      tick();
    }
    if (verification.step === "waiting") {
      const poll = async () => {
        if (Date.now() >= expiresAt) { restart(expired); return; }
        try {
          const result = await api<{ status: "pending" } | { status: "ready"; label: string }>("account/link/poll", { ticket });
          if (stopped) return;
          if (result.status === "ready") {
            closeTab(); setError(""); setVerification({ step: "ready", ticket, expiresAt, label: result.label });
            void desktop?.focusWindow?.().catch(() => {});
            return;
          }
        } catch (e) {
          if (stopped) return;
          const status = (e as { status?: number }).status ?? 0;
          if (status >= 400 && status < 500 && status !== 408 && status !== 429) {
            restart(); fail(e, "授权未完成，请重试"); return;
          }
        }
        timer = setTimeout(poll, 2000);
      };
      timer = setTimeout(poll, 1000);
    }
    return () => { stopped = true; clearTimeout(timer); clearTimeout(timeout); };
  }, [verification, busy]);

  async function startPhone(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const number = phone.replace(/[\s-]/g, "").replace(/^\+86/, "");
    if (!/^1[3-9]\d{9}$/.test(number)) { setError("请输入正确的手机号"); return; }
    setBusy(true); setError("");
    try {
      const started = await api<Started>("account/link/start", { provider: "phone", phone: number });
      if (!modal.current) return;
      const { ticket, expiresAt } = started;
      if (!ticket || !(expiresAt > Date.now())) { restart(expired); return; }
      setPhone(number);
      const seconds = Math.max(0, started.resendAfterSeconds ?? 60);
      setWait(seconds); setVerification({ step: "code", ticket, expiresAt, resendAt: Date.now() + seconds * 1000 });
    } catch (e) {
      fail(e, "请输入正确的手机号");
    } finally { setBusy(false); }
  }

  async function confirm(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy || !verification || verification.step === "waiting") return;
    if (Date.now() >= verification.expiresAt) { restart(expired); return; }
    const code = event.currentTarget.elements.namedItem("code") as HTMLInputElement | null;
    if (sms && !/^\d{6}$/.test(code?.value ?? "")) { setError("请输入 6 位验证码"); return; }
    setBusy(true); setError("");
    try {
      const result = await api<{ status: "linked" }>("account/link/confirm", { ticket: verification.ticket, ...(code && { code: code.value }) });
      if (result.status !== "linked") throw new Error("绑定未完成，请重试");
      linked();
    } catch (e) {
      if (code) code.value = "";
      fail(e, sms ? "验证码不正确，请重新输入" : "绑定未完成，请重试");
    } finally { setBusy(false); }
  }

  const title = conflict ? `${name}已绑定其他账号` : step === "code" ? "输入验证码" : (step === "waiting" || (!sms && !verification && busy)) ? `${name} 授权` : step === "ready" ? `确认绑定 ${name}？` : `绑定${name}`;
  return <dialog className="method-dialog" ref={modal} aria-labelledby={titleId} onCancel={event => { event.preventDefault(); if (!busy) close(); }}>
    <div className="method-heading"><h2 id={titleId}>{sms ? <Smartphone aria-hidden="true"/> : <ProviderMark provider={provider}/>}{title}</h2>
      <button type="button" aria-label="关闭" disabled={busy} onClick={close}><X size={18}/></button>
    </div>
    {conflict ? <>
      <p role="alert">此登录方式已用于另一个 NexBot 账号。两个账号的数据不会合并。</p>
      <button type="button" className="primary" onClick={() => { if (sms) { setPhone(""); restart(); } else retryBrowser?.(); }}>{sms ? "换个号码" : "换个账号"}</button>
    </> : !verification ? sms ? <form key="start" onSubmit={startPhone}>
      {email && <div className="method-detail"><small>NexBot 账号</small>{email}</div>}
      <label className="field">手机号（+86）<input name="phone" type="tel" autoComplete="tel-national" maxLength={20} required value={phone} disabled={busy} onChange={event => setPhone(event.target.value)}/></label>
      <button className="primary" disabled={busy}>{busy ? "正在发送…" : "获取验证码"}</button>
    </form> : busy ? <p role="status">正在准备 {name} 授权…</p> : <>
      {email && <div className="method-detail"><small>NexBot 账号</small>{email}</div>}
      <button type="button" className="primary" onClick={() => retryBrowser?.()}>前往 {name} 授权</button>
    </> : verification.step === "waiting" ? <>
      <p role="status">请在浏览器中完成 {name} 授权</p>
      <a href={verification.url} target="_blank" rel="noopener noreferrer" onClick={event => {
        if (!desktop?.openExternal) return;
        event.preventDefault(); void desktop.openExternal(verification.url).catch(() => setError("无法打开浏览器，请重试"));
      }}>{verification.opened ? "重新打开授权页" : "打开授权页"}</a>
    </> : verification.step === "code" ? <form onSubmit={confirm}>
      <p>验证码已发送至 +86 {phone}</p>
      <label className="field">短信验证码<input name="code" inputMode="numeric" autoComplete="one-time-code" maxLength={6} required disabled={busy}/></label>
      <button className="primary" disabled={busy}>{busy ? "正在绑定…" : "验证并绑定"}</button>
      <div className="method-code-actions">
        <button type="button" disabled={busy || wait > 0} onClick={() => restart()}>{wait > 0 ? `${wait} 秒后重发` : "重新获取验证码"}</button>
        <button type="button" disabled={busy} onClick={() => { setPhone(""); restart(); }}>更换号码</button>
      </div>
    </form> : <form onSubmit={confirm}>
      <div className="method-detail">{email && <><small>NexBot 账号</small>{email}</>}<small>{name}</small>{verification.label}</div>
      <button className="primary" disabled={busy}>{busy ? "正在绑定…" : "确认绑定"}</button>
    </form>}
    {error && <p className="method-error" role="alert">{error}</p>}
    <button type="button" disabled={busy} onClick={close}>{conflict ? "返回账号设置" : "取消"}</button>
  </dialog>;
}
