import { Eye, EyeOff } from "lucide-react";
import { useEffect, useId, useRef, useState, type FormEvent, type RefObject } from "react";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import type { LoginSession } from "./LoginMethods";

export interface PasswordFieldProps {
  label?: string;
  name?: string;
  creating?: boolean;
  disabled: boolean;
  mobile?: boolean;
  placeholder?: string;
  autoFocus?: boolean;
  value?: string;
  onChange?: (value: string) => void;
  isError?: boolean;
  inputRef?: RefObject<HTMLInputElement | null>;
  revealLabel?: string;
  hideLabel?: string;
}

export function PasswordField({
  label = "密码",
  name = "password",
  creating = false,
  disabled,
  mobile,
  placeholder,
  autoFocus = false,
  value,
  onChange,
  isError = false,
  inputRef,
  revealLabel = "显示密码",
  hideLabel = "隐藏密码",
}: PasswordFieldProps) {
  const id = useId();
  const [visible, setVisible] = useState(false);
  useEffect(() => { if (disabled) setVisible(false); }, [disabled]);
  const Icon = visible ? EyeOff : Eye;
  return (
    <div className="field">
      <label className="field-label" htmlFor={id}>{label}</label>
      <div className={isError ? "login-password is-error" : "login-password"}>
        <input
          ref={inputRef}
          id={id}
          type={visible && !(mobile && disabled) ? "text" : "password"}
          name={name}
          required
          autoFocus={autoFocus}
          disabled={disabled && !mobile}
          aria-invalid={isError || undefined}
          minLength={creating ? 8 : undefined}
          maxLength={creating ? 128 : 4096}
          autoComplete={creating ? "new-password" : "current-password"}
          placeholder={placeholder ?? (creating ? "至少 8 个字符" : "输入密码")}
          {...(value !== undefined ? { value, onChange: (event) => { if (!disabled) onChange?.(event.target.value); } } : {})}
        />
        <button
          type="button"
          className="login-reveal"
          aria-label={visible ? hideLabel : revealLabel}
          aria-pressed={visible}
          disabled={disabled}
          onClick={() => setVisible((prev) => !prev)}
        >
          <Icon size={17} aria-hidden="true" />
        </button>
      </div>
    </div>
  );
}

type Operation = "email-code" | "register";
type IssueField = "code" | "password" | "passwordConfirm";
type Issue = { text: string; field?: IssueField };
type RegisterResponse =
  | ({ status: "registered" } & LoginSession & { needsNickname?: boolean })
  | { status: "registered"; autoLoginFailed?: boolean };

export interface RegistrationFormProps {
  email: string;
  initialResendAt: number;
  disabled: boolean;
  mobile?: boolean;
  busy: string;
  setBusy(value: Operation | ""): void;
  finish(session: LoginSession): Promise<void>;
  onAutoLoginFailed(email: string): void;
  clientName: string;
  clientInstanceId?: string;
}

export function RegistrationForm({
  email,
  initialResendAt,
  disabled,
  mobile,
  busy,
  setBusy,
  finish,
  onAutoLoginFailed,
  clientName,
  clientInstanceId,
}: RegistrationFormProps) {
  const codeInput = useRef<HTMLInputElement>(null);
  const passwordInput = useRef<HTMLInputElement>(null);
  const confirmInput = useRef<HTMLInputElement>(null);
  const mountedRef = useRef(true);
  const requestController = useRef<AbortController | null>(null);
  const codeId = useId();
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [passwordConfirm, setPasswordConfirm] = useState("");
  const [issue, setIssue] = useState<Issue>();
  const [resendAt, setResendAt] = useState(initialResendAt);
  const [now, setNow] = useState(Date.now);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      requestController.current?.abort();
      requestController.current = null;
    };
  }, []);

  useEffect(() => {
    setResendAt(initialResendAt);
    setNow(Date.now());
  }, [initialResendAt, email]);

  useEffect(() => {
    codeInput.current?.focus({ preventScroll: true });
  }, [email]);

  const wait = resendAt ? Math.max(0, Math.ceil((resendAt - now) / 1000)) : 0;
  useEffect(() => {
    if (!wait) return;
    const timer = setTimeout(() => setNow(Date.now()), 1000);
    return () => clearTimeout(timer);
  }, [wait, now]);

  async function resendCode() {
    if (disabled || wait > 0) return;
    setIssue(undefined);
    setBusy("email-code");
    requestController.current?.abort();
    const controller = new AbortController();
    requestController.current = controller;
    try {
      const result = await api<{ status: string }>("auth/register/code", { email }, controller.signal);
      if (!mountedRef.current || controller.signal.aborted) return;
      if (result.status !== "accepted") throw new Error("验证码发送失败，请重试");
      const at = Date.now();
      setResendAt(at + 60_000);
      setNow(at);
      setCode("");
      codeInput.current?.focus();
    } catch (error) {
      if (!mountedRef.current || controller.signal.aborted) return;
      setIssue({ text: userErrorText(error, "验证码发送失败，请重试") });
    } finally {
      if (requestController.current === controller) requestController.current = null;
      if (mountedRef.current && !controller.signal.aborted) setBusy("");
    }
  }

  async function register(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (disabled) return;
    if (!/^[0-9]{6}$/.test(code)) {
      setIssue({ text: "请输入 6 位邮箱验证码", field: "code" });
      codeInput.current?.focus();
      return;
    }
    if (Array.from(password).length < 8) {
      setIssue({ text: "密码至少需要 8 个字符", field: "password" });
      passwordInput.current?.focus();
      return;
    }
    if (new TextEncoder().encode(password).length > 128) {
      setIssue({ text: "密码过长，请缩短后重试", field: "password" });
      passwordInput.current?.focus();
      return;
    }
    if (!passwordConfirm) {
      setIssue({ text: "请再次输入密码", field: "passwordConfirm" });
      confirmInput.current?.focus();
      return;
    }
    if (password !== passwordConfirm) {
      setIssue({ text: "两次输入的密码不一致", field: "passwordConfirm" });
      confirmInput.current?.focus();
      return;
    }
    setBusy("register");
    setIssue(undefined);
    requestController.current?.abort();
    const controller = new AbortController();
    requestController.current = controller;
    try {
      const result = await api<RegisterResponse>("auth/register", {
        email,
        code,
        password,
        passwordConfirm,
        autoLogin: true,
        name: clientName,
        ...(clientInstanceId ? { clientInstanceId } : {}),
      }, controller.signal);
      if (!mountedRef.current || controller.signal.aborted) return;
      if ("token" in result && typeof result.token === "string" && result.token) {
        await finish(result);
        return;
      }
      if (result.status === "registered") {
        onAutoLoginFailed(email);
        return;
      }
      throw new Error("注册未完成，请重试");
    } catch (error) {
      if (!mountedRef.current || controller.signal.aborted) return;
      const status = (error as { status?: number } | undefined)?.status;
      if (status === 401) {
        setCode("");
        setIssue({ text: userErrorText(error, "验证码不正确，请重新输入"), field: "code" });
        codeInput.current?.focus();
      } else {
        setIssue({ text: userErrorText(error, "注册未完成，请重试") });
      }
    } finally {
      if (requestController.current === controller) requestController.current = null;
      if (mountedRef.current && !controller.signal.aborted) setBusy("");
    }
  }

  return (
    <form className="login-form" noValidate onSubmit={(event) => void register(event)}>
      <div className="field">
        <label className="field-label" htmlFor={codeId}>邮箱验证码</label>
        <div className={issue?.field === "code" ? "login-code is-error" : "login-code"}>
          <input
            ref={codeInput}
            id={codeId}
            name="code"
            inputMode="numeric"
            autoComplete="one-time-code"
            maxLength={6}
            required
            readOnly={disabled && !mobile}
            aria-invalid={issue?.field === "code" || undefined}
            placeholder="输入 6 位验证码"
            value={code}
            onChange={(event) => {
              if (disabled) return;
              setCode(event.target.value.replace(/\D/g, "").slice(0, 6));
              if (issue) setIssue(undefined);
            }}
          />
          <button type="button" disabled={disabled || wait > 0} onClick={() => void resendCode()}>
            {busy === "email-code" ? "正在发送…" : wait > 0 ? `${wait} 秒后重发` : "重新获取"}
          </button>
        </div>
        <p role="status" className="login-code-hint">验证码已发送，10 分钟内有效</p>
      </div>
      <PasswordField
        mobile={mobile}
        label="设置密码"
        name="password"
        creating
        disabled={disabled}
        placeholder="至少 8 个字符"
        inputRef={passwordInput}
        value={password}
        isError={issue?.field === "password"}
        onChange={(next) => {
          setPassword(next);
          if (issue) setIssue(undefined);
        }}
      />
      <PasswordField
        mobile={mobile}
        label="确认密码"
        name="passwordConfirm"
        creating
        disabled={disabled}
        placeholder="再次输入密码"
        revealLabel="显示确认密码"
        hideLabel="隐藏确认密码"
        inputRef={confirmInput}
        value={passwordConfirm}
        isError={issue?.field === "passwordConfirm"}
        onChange={(next) => {
          setPasswordConfirm(next);
          if (issue) setIssue(undefined);
        }}
      />
      {issue && <p className="login-error" role="alert">{issue.text}</p>}
      <button className="primary" disabled={disabled}>{busy === "register" ? "正在创建…" : "创建账号"}</button>
    </form>
  );
}
