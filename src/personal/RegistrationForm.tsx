import { Eye, EyeOff } from "lucide-react";
import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";

export function PasswordField({ creating = false, disabled }: { creating?: boolean; disabled: boolean }) {
  const id = useId();
  const [visible, setVisible] = useState(false);
  useEffect(() => { if (disabled) setVisible(false); }, [disabled]);
  const Icon = visible ? EyeOff : Eye;
  return <div className="field">
    <label htmlFor={id}>密码</label>
    <div className="login-password">
      <input id={id} type={visible ? "text" : "password"} name="password" required disabled={disabled}
        minLength={creating ? 8 : undefined} maxLength={creating ? 128 : 4096}
        autoComplete={creating ? "new-password" : "current-password"} placeholder={creating ? "至少 8 个字符" : "输入密码"}/>
      <button type="button" className="login-reveal" aria-label={visible ? "隐藏密码" : "显示密码"}
        disabled={disabled} onClick={() => setVisible(!visible)}><Icon size={18} aria-hidden="true"/></button>
    </div>
  </div>;
}

type Operation = "email-code" | "register";
type Issue = { text: string; code?: boolean };

export function RegistrationForm({ active, disabled, setBusy, complete }: {
  active: boolean;
  disabled: boolean;
  setBusy(value: Operation | ""): void;
  complete(email: string): void;
}) {
  const email = useRef<HTMLInputElement>(null);
  const invite = useRef<HTMLInputElement>(null);
  const [inviteRequired, setInviteRequired] = useState(false);
  const code = useRef<HTMLInputElement>(null);
  const codeId = useId();
  const [issue, setIssue] = useState<Issue>();
  const [sent, setSent] = useState<{ address: string; resendAt: number }>();
  const [now, setNow] = useState(Date.now);
  const wait = sent ? Math.max(0, Math.ceil((sent.resendAt - now) / 1000)) : 0;
  useEffect(() => {
    if (!wait) return;
    const timer = setTimeout(() => setNow(Date.now()), 1000);
    return () => clearTimeout(timer);
  }, [wait, now]);

  function showError(error: unknown) {
    const failure = error as { status?: number; code?: string } | undefined;
    if (failure?.status === 409 && failure.code === "invite_required") {
      setInviteRequired(true);
      setIssue({ text: "请输入有效的邀请码" });
      return;
    }
    setIssue({ text: userErrorText(error, "注册暂时不可用，请稍后重试"), code: failure?.status === 401 });
  }

  function resetCode() {
    setSent(undefined);
    if (code.current) code.current.value = "";
  }

  function registrationAddress() {
    if (!email.current?.reportValidity()) return;
    const address = email.current.value.trim();
    if (!inviteRequired) return { email: address };
    const value = invite.current?.value.trim();
    if (!value) {
      setIssue({ text: "请输入邀请码" });
      invite.current?.focus();
      return;
    }
    return { email: address, invite: value };
  }

  async function send() {
    if (!active || disabled || wait) return;
    const recipient = registrationAddress();
    if (!recipient) return;
    setIssue(undefined);
    setBusy("email-code");
    try {
      const result = await api<{ status: string }>("auth/register/code", recipient);
      if (result.status !== "accepted") throw new Error("验证码发送失败，请重试");
      const at = Date.now();
      setSent({ address: recipient.email, resendAt: at + 60_000 });
      setNow(at);
      if (code.current) code.current.value = "";
      code.current?.focus();
    } catch (error) { showError(error); }
    finally { setBusy(""); }
  }

  async function register(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!active || disabled) return;
    const fields = new FormData(event.currentTarget);
    const displayName = String(fields.get("displayName")).trim();
    const recipient = registrationAddress();
    if (!recipient) return;
    const password = String(fields.get("password"));
    if (!displayName) return setIssue({ text: "请输入昵称" });
    if (new TextEncoder().encode(password).length > 128) return setIssue({ text: "密码过长，请缩短后重试" });
    setBusy("register");
    setIssue(undefined);
    try {
      const result = await api<{ status: string }>("auth/register", { ...recipient, displayName, code: fields.get("code"), password });
      if (result.status !== "registered") throw new Error("注册未完成，请重试");
      complete(recipient.email);
    } catch (error) { showError(error); }
    finally { setBusy(""); }
  }

  return <form hidden={!active} className="login-form" onSubmit={register} onInput={() => setIssue(undefined)}>
    {inviteRequired && <label className="field">邀请码<input ref={invite} name="invite" required maxLength={64} autoComplete="off"
      autoFocus disabled={disabled} placeholder="输入邀请码" onChange={resetCode}/></label>}
    <label className="field">昵称<input name="displayName" required maxLength={60} autoComplete="nickname" disabled={disabled} placeholder="怎么称呼你"/></label>
    <label className="field">邮箱<input ref={email} name="email" type="email" autoComplete="username" required maxLength={254} disabled={disabled}
      placeholder="输入邮箱地址" onChange={event => {
        if (event.target.value.trim() !== sent?.address) resetCode();
      }}/></label>
    <div className="field"><label htmlFor={codeId}>邮箱验证码</label>
      <div className="login-code">
        <input ref={code} id={codeId} name="code" inputMode="numeric" autoComplete="one-time-code" maxLength={6} pattern="[0-9]{6}"
          required readOnly={disabled} aria-invalid={issue?.code || undefined} placeholder="输入 6 位验证码"
          onInput={event => { event.currentTarget.value = event.currentTarget.value.replace(/\D/g, ""); }}/>
        <button type="button" disabled={disabled || wait > 0} onClick={() => void send()}>{wait ? `${wait} 秒后重发` : sent ? "重新获取" : "获取验证码"}</button>
      </div>
      {issue?.code ? <p role="alert" className="login-error">{issue.text}</p>
        : sent && !issue && <p role="status" className="login-code-hint">请查收邮件，验证码 10 分钟内有效。</p>}
    </div>
    <PasswordField creating disabled={disabled || !active}/>
    <button className="primary" disabled={disabled}>创建账号</button>
    {issue && !issue.code && <p className="login-error" role="alert">{issue.text}</p>}
  </form>;
}
