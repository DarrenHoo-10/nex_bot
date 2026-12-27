const main = document.querySelector("main");
const topNav = document.getElementById("top-nav");
const backButton = document.getElementById("btn-back");
const brandMark = document.getElementById("brand-mark");
const heading = document.getElementById("card-title");
const identityPill = document.getElementById("identity-pill");
const identityText = document.getElementById("identity-text");
const checking = document.getElementById("checking");
const stepEntry = document.getElementById("step-entry");
const methodField = document.getElementById("method-field");
const methodSelect = document.getElementById("method-select");
const selectTrigger = document.getElementById("select-trigger");
const selectLabel = document.getElementById("select-label");
const selectMenu = document.getElementById("select-menu");
const emailEntryForm = document.getElementById("connection");
const emailBox = document.getElementById("email-box");
const emailInput = document.getElementById("email");
const emailContinueBtn = document.getElementById("email-continue");
const smsForm = document.getElementById("sms");
const phoneInput = document.getElementById("phone");
const smsCodeInput = document.getElementById("code");
const sendSmsBtn = document.getElementById("send-code");
const smsSubmitBtn = document.getElementById("sms-login");
const googleBtn = document.getElementById("provider-google");
const appleBtn = document.getElementById("provider-apple");
const emailLoginForm = document.getElementById("step-email-login");
const loginNoticeEl = document.getElementById("login-notice");
const passwordBox = document.getElementById("password-box");
const passwordInput = document.getElementById("password");
const togglePassword = document.getElementById("toggle-password");
const connectBtn = document.getElementById("connect");
const emailRegisterForm = document.getElementById("step-email-register");
const emailCodeBox = document.getElementById("email-code-box");
const emailCodeInput = document.getElementById("email-code");
const sendEmailCodeBtn = document.getElementById("send-email-code");
const regPasswordBox = document.getElementById("reg-password-box");
const regPasswordInput = document.getElementById("reg-password");
const toggleRegPassword = document.getElementById("toggle-reg-password");
const regPasswordConfirmBox = document.getElementById("reg-password-confirm-box");
const regPasswordConfirmInput = document.getElementById("reg-password-confirm");
const toggleRegPasswordConfirm = document.getElementById("toggle-reg-password-confirm");
const registerSubmitBtn = document.getElementById("register-submit");
const waitingPanel = document.getElementById("waiting");
const waitingText = document.getElementById("waiting-text");
const reopenBtn = document.getElementById("reopen");
const cancelBrowserBtn = document.getElementById("cancel-browser");
const newIdentityPanel = document.getElementById("step-new-identity");
const chooseRegisterBtn = document.getElementById("choose-register");
const chooseLinkBtn = document.getElementById("choose-link");
const linkForm = document.getElementById("link-account");
const linkEmailBox = document.getElementById("link-email-box");
const linkEmailInput = document.getElementById("link-email");
const linkPasswordBox = document.getElementById("link-password-box");
const linkPasswordInput = document.getElementById("link-password");
const toggleLinkPassword = document.getElementById("toggle-link-password");
const confirmLinkBtn = document.getElementById("confirm-link");
const errorEl = document.getElementById("error");
const retryBtn = document.getElementById("retry");
const legalFooter = document.getElementById("legal-footer");

const SUPPORTED_METHODS = ["password", "sms", "browser:google", "browser:apple"];
const METHOD_LABELS = { password: "邮箱", sms: "手机号", "browser:google": "Google", "browser:apple": "Apple" };
const PROVIDER_NAMES = { google: "Google", apple: "Apple" };
const NEW_IDENTITY_TITLES = { phone: "首次使用此手机号", google: "首次使用此 Google 账号", apple: "首次使用此 Apple 账号" };
const STRICT_EMAIL_RE = /^[^\s@]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$/;

let methods;
let selectedMethod = "password";
let step = "entry"; // entry | email-login | email-register | oauth-wait | new-identity | bind-email
let dropdownOpen = false;
let dropdownActiveIdx = 0;
let activeEmail = "";
let loginNotice = "";
let emailResendAt = 0;
let sent;
let waitingFor;
let choice;
let choiceAccount = "";
let choiceTimer;
let busy = "";
let attempt = 0;
let ticker;
let retryState = { kind: "none" }; // { kind: "none" } | { kind: "saved" } | { kind: "registration", resumeId: string }
let registrationResumeSyncNeeded = false;
let errorField = "";

function activeRegistrationResumeId() {
  return retryState.kind === "registration" ? retryState.resumeId : undefined;
}
function abandonRegistrationResume() {
  if (retryState.kind === "registration") {
    retryState = { kind: "none" };
    registrationResumeSyncNeeded = false;
  }
}
function syncRegistrationResume() {
  const activeResumeId = activeRegistrationResumeId();
  if (!activeResumeId) {
    registrationResumeSyncNeeded = false;
    return;
  }
  if (busy) {
    registrationResumeSyncNeeded = true;
    return;
  }
  registrationResumeSyncNeeded = false;
  void window.nex.connection().then((info) => {
    if (activeRegistrationResumeId() !== activeResumeId) return;
    if (info?.registrationResumeId !== activeResumeId) {
      retryState = { kind: "none" };
      clearError();
      setResuming(false);
      render();
    }
  }).catch(() => {});
}

function setResuming(on) { main.classList.toggle("resuming", on); }
function looksLikeEmail(value) {
  const trimmed = String(value ?? "").trim();
  return Boolean(trimmed) && trimmed.length <= 254 && STRICT_EMAIL_RE.test(trimmed);
}
function shownMethods(list) {
  const offered = Array.isArray(list) ? list : [];
  const shown = SUPPORTED_METHODS.filter((method) => offered.includes(method));
  return shown.length ? shown : ["password"];
}
function message(e, fallback) {
  return String(e?.message ?? "").replace(/^Error invoking remote method '[^']*':\s*(?:Error:\s*)?/, "").trim() || fallback;
}
function isCancelled(e) { return message(e, "") === "已取消"; }
function target() {
  return { origin: document.getElementById("origin").value, name: document.getElementById("name").value };
}
function setPasswordFieldVisible(input, button, visible, showLabel = "显示密码", hideLabel = "隐藏密码") {
  input.type = visible ? "text" : "password";
  button.setAttribute("aria-pressed", String(visible));
  button.setAttribute("aria-label", visible ? hideLabel : showLabel);
  button.querySelector(".icon-eye").toggleAttribute("hidden", visible);
  button.querySelector(".icon-eye-off").toggleAttribute("hidden", !visible);
}
function resetAllPasswordVisibility() {
  setPasswordFieldVisible(passwordInput, togglePassword, false);
  setPasswordFieldVisible(regPasswordInput, toggleRegPassword, false);
  setPasswordFieldVisible(regPasswordConfirmInput, toggleRegPasswordConfirm, false, "显示确认密码", "隐藏确认密码");
  setPasswordFieldVisible(linkPasswordInput, toggleLinkPassword, false);
}
function setError(text, field = "") {
  errorEl.textContent = text;
  errorField = field;
}
function clearError() {
  errorEl.textContent = "";
  errorField = "";
}
function showIdentityPill(iconKind, text) {
  identityPill.hidden = false;
  for (const kind of ["email", "phone", "google", "apple"]) {
    document.getElementById(`identity-icon-${kind}`).toggleAttribute("hidden", kind !== iconKind);
  }
  identityText.textContent = text;
}
function hideIdentityPill() {
  identityPill.hidden = true;
  for (const kind of ["email", "phone", "google", "apple"]) {
    document.getElementById(`identity-icon-${kind}`).toggleAttribute("hidden", true);
  }
  identityText.textContent = "";
}
function computeDropdownPlacement() {
  const rect = selectTrigger.getBoundingClientRect();
  const visibleCount = methods ? methods.length : 1;
  const needed = Math.min(visibleCount * 42 + 16, 260);
  const spaceBelow = window.innerHeight - rect.bottom;
  const spaceAbove = rect.top;
  return spaceBelow < needed && spaceAbove > spaceBelow ? "top" : "bottom";
}
function renderDropdown() {
  const list = methods || [];
  methodField.hidden = list.length <= 1;
  if (list.length <= 1) {
    dropdownOpen = false;
    selectMenu.hidden = true;
    selectTrigger.setAttribute("aria-expanded", "false");
    return;
  }
  if (!list.includes(selectedMethod)) selectedMethod = list[0];
  selectLabel.textContent = METHOD_LABELS[selectedMethod];
  for (const icon of selectTrigger.querySelectorAll("[data-trigger-icon]")) {
    icon.toggleAttribute("hidden", icon.dataset.triggerIcon !== selectedMethod);
  }
  selectTrigger.disabled = !!busy;
  selectTrigger.setAttribute("aria-expanded", String(dropdownOpen));
  selectMenu.hidden = !dropdownOpen;
  if (dropdownOpen) {
    selectMenu.dataset.placement = computeDropdownPlacement();
  }
  const activeMethodId = list[dropdownActiveIdx] ?? selectedMethod;
  for (const opt of selectMenu.querySelectorAll(".select-opt")) {
    const id = opt.dataset.method;
    const available = list.includes(id);
    opt.hidden = !available;
    const isSelected = id === selectedMethod;
    opt.setAttribute("aria-selected", String(isSelected));
    opt.dataset.active = String(dropdownOpen && id === activeMethodId);
    opt.querySelector(".opt-check").toggleAttribute("hidden", !isSelected);
  }
}

function render() {
  const now = Date.now();
  const smsWait = sent ? Math.max(0, Math.ceil((sent.resendAt - now) / 1000)) : 0;
  const emailWait = Math.max(0, Math.ceil((emailResendAt - now) / 1000));

  checking.hidden = !!methods;
  const ready = Boolean(methods);
  if (ready && !methods.includes(selectedMethod)) selectedMethod = methods[0];

  const onEntry = ready && step === "entry";
  const onEmailLogin = ready && step === "email-login";
  const onEmailRegister = ready && step === "email-register";
  const onOAuthWait = ready && step === "oauth-wait" && Boolean(waitingFor);
  const onNewIdentity = ready && step === "new-identity" && Boolean(choice);
  const onBindEmail = ready && step === "bind-email" && Boolean(choice);

  topNav.hidden = !(onEmailLogin || onEmailRegister || onNewIdentity || onBindEmail);
  backButton.disabled = !!busy;
  brandMark.hidden = !(checking.hidden === false || onEntry || onOAuthWait);

  if (!ready || onEntry) {
    heading.textContent = "登录或注册 NexBot";
    hideIdentityPill();
  } else if (onEmailLogin) {
    heading.textContent = "输入密码";
    showIdentityPill("email", activeEmail);
  } else if (onEmailRegister) {
    heading.textContent = "创建账号";
    showIdentityPill("email", activeEmail);
  } else if (onOAuthWait) {
    heading.textContent = `${PROVIDER_NAMES[waitingFor.provider]} 授权`;
    hideIdentityPill();
  } else if (onNewIdentity) {
    heading.textContent = NEW_IDENTITY_TITLES[choice.provider];
    const display = choice.provider === "phone"
      ? (choiceAccount ? `+86 ${choiceAccount}` : "已验证手机号")
      : choice.provider === "google" ? "Google 账号" : "Apple 账号";
    showIdentityPill(choice.provider, display);
  } else if (onBindEmail) {
    heading.textContent = "绑定已有邮箱账号";
    hideIdentityPill();
  }

  stepEntry.hidden = !onEntry;
  emailLoginForm.hidden = !onEmailLogin;
  emailRegisterForm.hidden = !onEmailRegister;
  waitingPanel.hidden = !onOAuthWait;
  newIdentityPanel.hidden = !onNewIdentity;
  linkForm.hidden = !onBindEmail;
  legalFooter.hidden = !(checking.hidden === false || onEntry || onEmailRegister);
  retryBtn.hidden = retryState.kind === "none" || !onEntry;

  if (onEntry) {
    renderDropdown();
    emailEntryForm.hidden = selectedMethod !== "password";
    smsForm.hidden = selectedMethod !== "sms";
    googleBtn.hidden = selectedMethod !== "browser:google";
    appleBtn.hidden = selectedMethod !== "browser:apple";
    emailContinueBtn.textContent = busy === "continue" ? "正在继续…" : "继续";
    sendSmsBtn.disabled = !!busy || smsWait > 0;
    sendSmsBtn.textContent = busy === "send" ? "正在发送…" : smsWait > 0 ? `${smsWait} 秒后重发` : sent ? "重新获取" : "获取验证码";
    smsSubmitBtn.textContent = busy === "sms" ? "正在登录…" : "继续";
  } else {
    dropdownOpen = false;
    selectMenu.hidden = true;
    selectTrigger.setAttribute("aria-expanded", "false");
  }

  if (onEmailLogin) {
    loginNoticeEl.hidden = !loginNotice;
    loginNoticeEl.textContent = loginNotice;
    connectBtn.textContent = busy === "password" ? "正在登录…" : "登录";
  }

  if (onEmailRegister) {
    sendEmailCodeBtn.disabled = !!busy || emailWait > 0;
    sendEmailCodeBtn.textContent = busy === "email-code" ? "正在发送…" : emailWait > 0 ? `${emailWait} 秒后重发` : "重新获取";
    registerSubmitBtn.textContent = busy === "create" ? "正在创建…" : "创建账号";
  }

  if (onOAuthWait) {
    waitingText.textContent = `请在浏览器中完成 ${PROVIDER_NAMES[waitingFor.provider]} 授权`;
    reopenBtn.hidden = waitingFor.opened;
  }

  if (onNewIdentity) {
    chooseRegisterBtn.textContent = busy === "register" ? "正在创建…" : "创建新账号";
  }

  if (onBindEmail) {
    confirmLinkBtn.textContent = busy === "link" ? "正在绑定…" : "验证并绑定";
  }

  emailBox.classList.toggle("is-error", onEntry && errorField === "email");
  passwordBox.classList.toggle("is-error", onEmailLogin && Boolean(errorEl.textContent));
  emailCodeBox.classList.toggle("is-error", onEmailRegister && errorField === "ecode");
  regPasswordBox.classList.toggle("is-error", onEmailRegister && errorField === "reg-pass");
  regPasswordConfirmBox.classList.toggle("is-error", onEmailRegister && errorField === "reg-pass-confirm");
  linkEmailBox.classList.toggle("is-error", onBindEmail && errorField === "link-email");
  linkPasswordBox.classList.toggle("is-error", onBindEmail && errorField === "link-password");

  for (const input of [emailInput, phoneInput, smsCodeInput, passwordInput, emailCodeInput, regPasswordInput, regPasswordConfirmInput, linkEmailInput, linkPasswordInput]) {
    input.readOnly = !!busy;
  }
  for (const btn of [emailContinueBtn, smsSubmitBtn, googleBtn, appleBtn, togglePassword, connectBtn, toggleRegPassword, toggleRegPasswordConfirm, registerSubmitBtn, chooseRegisterBtn, chooseLinkBtn, toggleLinkPassword, confirmLinkBtn, retryBtn]) {
    btn.disabled = !!busy;
  }

  clearTimeout(ticker);
  if (smsWait > 0 || emailWait > 0) ticker = setTimeout(render, 1000);
}

function goBack() {
  if (busy) return;
  clearError();
  resetAllPasswordVisibility();
  if (step === "email-login" || step === "email-register") {
    passwordInput.value = "";
    emailCodeInput.value = "";
    regPasswordInput.value = "";
    regPasswordConfirmInput.value = "";
    loginNotice = "";
    step = "entry";
    render();
    if (registrationResumeSyncNeeded) syncRegistrationResume();
    emailInput.focus();
    return;
  }
  if (step === "bind-email") {
    linkPasswordInput.value = "";
    step = "new-identity";
    render();
    chooseRegisterBtn.focus();
    return;
  }
  if (step === "new-identity") {
    leaveChoice(false);
  }
}

async function submitEmailContinue() {
  if (busy || step !== "entry" || selectedMethod !== "password") return;
  const trimmed = emailInput.value.trim();
  if (!looksLikeEmail(trimmed)) {
    setError("请输入有效的邮箱地址", "email");
    render();
    emailInput.focus();
    return;
  }
  const normalized = trimmed.toLowerCase();
  emailInput.value = normalized;
  clearError();
  busy = "continue";
  render();
  let focusTarget;
  try {
    const result = await window.nex.continueEmail({ origin: target().origin, email: normalized });
    activeEmail = (result?.email || normalized).trim().toLowerCase();
    emailInput.value = activeEmail;
    passwordInput.value = "";
    emailCodeInput.value = "";
    regPasswordInput.value = "";
    regPasswordConfirmInput.value = "";
    loginNotice = "";
    resetAllPasswordVisibility();
    if (result?.status === "register") {
      const resend = Number(result.resendAfterSeconds);
      emailResendAt = Date.now() + (Number.isFinite(resend) && resend >= 0 ? resend : 60) * 1000;
      step = "email-register";
      focusTarget = emailCodeInput;
    } else {
      step = "email-login";
      focusTarget = passwordInput;
    }
  } catch (e) {
    if (!isCancelled(e)) setError(message(e, "请稍后重试"), "email");
  } finally {
    busy = "";
    render();
    if (registrationResumeSyncNeeded) syncRegistrationResume();
  }
  focusTarget?.focus();
}

async function connect(value) {
  clearError();
  if (!value.resume) abandonRegistrationResume();
  busy = value.resume ? "resume" : "password";
  render();
  setResuming(!!value.resume);
  let focusPassword = false;
  try {
    const result = await window.nex.connect(value);
    if (result?.status === "resume_cancelled") {
      retryState = { kind: "none" };
      registrationResumeSyncNeeded = false;
      clearError();
      setResuming(false);
    }
  } catch (e) {
    if (!isCancelled(e)) {
      setError(message(e, "登录失败，请重试"));
      focusPassword = !value.resume;
    } else if (value.resume) {
      retryState = { kind: "none" };
      registrationResumeSyncNeeded = false;
      clearError();
    }
    setResuming(false);
  } finally {
    passwordInput.value = "";
    setPasswordFieldVisible(passwordInput, togglePassword, false);
    busy = "";
    render();
    if (registrationResumeSyncNeeded) syncRegistrationResume();
  }
  if (focusPassword) passwordInput.focus();
}

async function resendEmailCode() {
  if (busy || step !== "email-register" || emailResendAt > Date.now()) return;
  clearError();
  busy = "email-code";
  render();
  let focusCode = false;
  try {
    await window.nex.requestRegistrationCode({ origin: target().origin, email: activeEmail });
    emailResendAt = Date.now() + 60_000;
    emailCodeInput.value = "";
    focusCode = true;
  } catch (e) {
    if (!isCancelled(e)) setError(message(e, "验证码发送失败，请重试"));
  } finally {
    busy = "";
    render();
  }
  if (focusCode) emailCodeInput.focus();
}

async function submitEmailRegister() {
  if (busy || step !== "email-register") return;
  const code = emailCodeInput.value.trim();
  const password = regPasswordInput.value;
  const passwordConfirm = regPasswordConfirmInput.value;
  if (!/^[0-9]{6}$/.test(code)) {
    setError("请输入 6 位邮箱验证码", "ecode");
    render();
    emailCodeInput.focus();
    return;
  }
  if (Array.from(password).length < 8) {
    setError("密码至少需要 8 个字符", "reg-pass");
    render();
    regPasswordInput.focus();
    return;
  }
  if (new TextEncoder().encode(password).length > 128) {
    setError("密码过长，请缩短后重试", "reg-pass");
    render();
    regPasswordInput.focus();
    return;
  }
  if (!passwordConfirm) {
    setError("请再次输入密码", "reg-pass-confirm");
    render();
    regPasswordConfirmInput.focus();
    return;
  }
  if (password !== passwordConfirm) {
    setError("两次输入的密码不一致", "reg-pass-confirm");
    render();
    regPasswordConfirmInput.focus();
    return;
  }
  clearError();
  abandonRegistrationResume();
  resetAllPasswordVisibility();
  busy = "create";
  render();
  let focusTarget;
  try {
    const result = await window.nex.registerEmail({
      ...target(),
      email: activeEmail,
      code,
      password,
      passwordConfirm,
    });
    if (result?.loggedIn) {
      return;
    }
    if (result?.resumePending) {
      retryState = result.resumeId
        ? { kind: "registration", resumeId: result.resumeId }
        : { kind: "none" };
      registrationResumeSyncNeeded = false;
      passwordInput.value = "";
      regPasswordInput.value = "";
      regPasswordConfirmInput.value = "";
      emailCodeInput.value = "";
      step = "entry";
      setError(result.error || "账号已创建，请点击重新连接进入工作台");
      focusTarget = retryBtn;
    } else if (result?.status === "registered") {
      passwordInput.value = "";
      regPasswordInput.value = "";
      regPasswordConfirmInput.value = "";
      emailCodeInput.value = "";
      loginNotice = "账号已创建，请输入密码登录";
      step = "email-login";
      focusTarget = passwordInput;
    }
  } catch (e) {
    if (isCancelled(e)) {
      abandonRegistrationResume();
      clearError();
    } else {
      const text = message(e, "注册未完成，请重试");
      const codeIssue = /验证码/.test(text);
      setError(text, codeIssue ? "ecode" : "");
      if (codeIssue) {
        emailCodeInput.value = "";
        focusTarget = emailCodeInput;
      }
    }
  } finally {
    busy = "";
    render();
    if (registrationResumeSyncNeeded) syncRegistrationResume();
  }
  focusTarget?.focus();
}

async function sendSmsCode() {
  if (busy) return;
  const account = phoneInput.value.trim();
  if (!account) {
    setError("请输入手机号");
    render();
    phoneInput.focus();
    return;
  }
  busy = "send";
  clearError();
  render();
  let focusCode = false;
  try {
    const started = await window.nex.startLogin({ ...target(), method: "sms", phone: account });
    sent = { phone: account, resendAt: Date.now() + started.resendAfterSeconds * 1000 };
    smsCodeInput.value = "";
    focusCode = true;
  } catch (e) {
    if (!isCancelled(e)) setError(message(e, "验证码发送失败，请重试"));
  } finally {
    busy = "";
    render();
  }
  if (focusCode) smsCodeInput.focus();
}

function leaveChoice(notice = "") {
  clearTimeout(choiceTimer);
  abandonRegistrationResume();
  choice = undefined;
  choiceAccount = "";
  linkForm.reset();
  resetAllPasswordVisibility();
  step = "entry";
  setError(notice === true ? "验证已过期，请重新登录" : (typeof notice === "string" ? notice : ""));
  void window.nex.cancelLogin();
  render();
  if (selectedMethod === "password") emailInput.focus();
  else if (selectedMethod === "sms") phoneInput.focus();
  else selectTrigger.focus();
}

function handleVerified(result, account = "") {
  if (result?.status !== "choose_account" && result?.status !== "expired") return;
  waitingFor = undefined;
  busy = "";
  passwordInput.value = "";
  resetAllPasswordVisibility();
  if (account) { sent = undefined; smsCodeInput.value = ""; }
  if (result.status === "expired" || result.expiresAt <= Date.now()) { leaveChoice(true); return; }
  choice = result;
  choiceAccount = account;
  choiceTimer = setTimeout(() => { if (!busy) leaveChoice(true); }, choice.expiresAt - Date.now());
  step = "new-identity";
  clearError();
  render();
  chooseRegisterBtn.focus();
}

async function submitChoice(action) {
  if (!choice || busy) return;
  if (choice.expiresAt <= Date.now()) { leaveChoice(true); return; }
  let credentials = {};
  if (action === "link") {
    const email = linkEmailInput.value.trim();
    const password = linkPasswordInput.value;
    if (!looksLikeEmail(email)) {
      setError("请输入原账号邮箱", "link-email");
      render();
      linkEmailInput.focus();
      return;
    }
    if (!password) {
      setError("请输入原账号密码", "link-password");
      render();
      linkPasswordInput.focus();
      return;
    }
    credentials = { email, password };
    linkPasswordInput.value = "";
    setPasswordFieldVisible(linkPasswordInput, toggleLinkPassword, false);
  }
  busy = action;
  abandonRegistrationResume();
  clearError();
  render();
  try {
    const result = await window.nex.connect({ ...target(), method: "choice", choice: action, ...credentials });
    if (result?.status === "expired") { busy = ""; leaveChoice(result.error || true); }
    else if (result?.status === "ended") { busy = ""; leaveChoice(result.error || "登录未完成，请重新登录"); }
  } catch (e) {
    busy = "";
    if (!choice || choice.expiresAt <= Date.now()) { leaveChoice(true); return; }
    setError(message(e, action === "link" ? "原邮箱或密码不正确，请重新输入" : "登录失败，请重试"), action === "link" ? "link-password" : "");
    render();
    if (action === "link") linkPasswordInput.focus();
  }
}

async function loginWithSmsCode() {
  busy = "sms";
  abandonRegistrationResume();
  clearError();
  render();
  const account = sent.phone;
  try {
    handleVerified(await window.nex.connect({ ...target(), method: "sms", phone: account, code: smsCodeInput.value }), account);
  } catch (e) {
    if (!isCancelled(e)) setError(message(e, "登录失败，请重试"));
    smsCodeInput.value = "";
    smsCodeInput.focus();
  } finally {
    busy = "";
    render();
  }
}

async function startBrowser(provider) {
  if (busy) return;
  const current = ++attempt;
  abandonRegistrationResume();
  busy = "browser";
  clearError();
  render();
  let started;
  try {
    started = await window.nex.startLogin({ ...target(), method: "browser", provider });
  } catch (e) {
    if (current === attempt) {
      busy = "";
      if (!isCancelled(e)) setError(message(e, "无法开始登录，请重试"));
      render();
    }
    return;
  }
  if (current !== attempt) return;
  busy = "";
  waitingFor = { provider, url: started.url, opened: started.opened };
  step = "oauth-wait";
  render();
  try {
    const result = await window.nex.connect({ ...target(), method: "browser" });
    if (current === attempt) handleVerified(result);
  } catch (e) {
    if (current !== attempt) return;
    waitingFor = undefined;
    step = "entry";
    if (!isCancelled(e)) setError(message(e, "登录未完成，请重试"));
    render();
  }
}

function chooseMethod(methodId, fromKeyboard) {
  selectedMethod = methodId;
  dropdownOpen = false;
  clearError();
  render();
  if (fromKeyboard) {
    selectTrigger.focus();
  } else if (selectedMethod === "password") {
    emailInput.focus();
  } else if (selectedMethod === "sms") {
    phoneInput.focus();
  }
}

// Custom dropdown interactions
selectTrigger.addEventListener("click", (event) => {
  event.stopPropagation();
  if (busy || !methods || methods.length <= 1) return;
  dropdownOpen = !dropdownOpen;
  dropdownActiveIdx = Math.max(0, methods.indexOf(selectedMethod));
  render();
});

selectTrigger.addEventListener("keydown", (event) => {
  if (busy || !methods || methods.length <= 1) return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    if (!dropdownOpen) {
      dropdownOpen = true;
      dropdownActiveIdx = Math.max(0, methods.indexOf(selectedMethod));
    } else {
      const delta = event.key === "ArrowDown" ? 1 : -1;
      dropdownActiveIdx = (dropdownActiveIdx + delta + methods.length) % methods.length;
    }
    render();
  } else if (event.key === "Home" && dropdownOpen) {
    event.preventDefault();
    dropdownActiveIdx = 0;
    render();
  } else if (event.key === "End" && dropdownOpen) {
    event.preventDefault();
    dropdownActiveIdx = methods.length - 1;
    render();
  } else if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    if (dropdownOpen) {
      chooseMethod(methods[dropdownActiveIdx] ?? selectedMethod, true);
    } else {
      dropdownOpen = true;
      dropdownActiveIdx = Math.max(0, methods.indexOf(selectedMethod));
      render();
    }
  } else if (event.key === "Escape" && dropdownOpen) {
    event.preventDefault();
    event.stopPropagation();
    dropdownOpen = false;
    render();
    selectTrigger.focus();
  } else if (event.key === "Tab" && dropdownOpen) {
    dropdownOpen = false;
    render();
  }
});

for (const opt of selectMenu.querySelectorAll(".select-opt")) {
  opt.addEventListener("click", (event) => {
    event.stopPropagation();
    chooseMethod(opt.dataset.method, false);
  });
  opt.addEventListener("mouseenter", () => {
    if (!methods) return;
    const idx = methods.indexOf(opt.dataset.method);
    if (idx >= 0) {
      dropdownActiveIdx = idx;
      renderDropdown();
    }
  });
}

document.addEventListener("pointerdown", (event) => {
  if (dropdownOpen && !methodSelect.contains(event.target)) {
    dropdownOpen = false;
    render();
  }
});

// Forms & Controls
backButton.addEventListener("click", goBack);
emailEntryForm.addEventListener("submit", (event) => { event.preventDefault(); void submitEmailContinue(); });
emailInput.addEventListener("input", () => { if (errorEl.textContent) { clearError(); render(); } });

emailLoginForm.addEventListener("submit", (event) => {
  event.preventDefault();
  if (busy || step !== "email-login") return;
  if (!passwordInput.value) {
    setError("请输入密码");
    render();
    passwordInput.focus();
    return;
  }
  void connect({ ...target(), email: activeEmail, password: passwordInput.value });
});
passwordInput.addEventListener("input", () => { if (errorEl.textContent) { clearError(); render(); } });
togglePassword.addEventListener("click", () => {
  if (!busy) setPasswordFieldVisible(passwordInput, togglePassword, passwordInput.type === "password");
});

emailRegisterForm.addEventListener("submit", (event) => { event.preventDefault(); void submitEmailRegister(); });
sendEmailCodeBtn.addEventListener("click", () => void resendEmailCode());
emailCodeInput.addEventListener("input", () => {
  const digits = emailCodeInput.value.replace(/\D/g, "").slice(0, 6);
  if (digits !== emailCodeInput.value) emailCodeInput.value = digits;
  if (errorEl.textContent) { clearError(); render(); }
});
regPasswordInput.addEventListener("input", () => { if (errorEl.textContent) { clearError(); render(); } });
regPasswordConfirmInput.addEventListener("input", () => { if (errorEl.textContent) { clearError(); render(); } });
toggleRegPassword.addEventListener("click", () => {
  if (!busy) setPasswordFieldVisible(regPasswordInput, toggleRegPassword, regPasswordInput.type === "password");
});
toggleRegPasswordConfirm.addEventListener("click", () => {
  if (!busy) setPasswordFieldVisible(regPasswordConfirmInput, toggleRegPasswordConfirm, regPasswordConfirmInput.type === "password", "显示确认密码", "隐藏确认密码");
});

smsForm.addEventListener("submit", (event) => {
  event.preventDefault();
  if (busy) return;
  if (!sent) { void sendSmsCode(); return; }
  if (!/^[0-9]{6}$/.test(smsCodeInput.value)) { setError("请输入 6 位验证码"); render(); smsCodeInput.focus(); return; }
  void loginWithSmsCode();
});
sendSmsBtn.addEventListener("click", () => void sendSmsCode());
phoneInput.addEventListener("input", () => {
  const value = phoneInput.value.replace(/^\+86\s*/, "");
  if (value !== phoneInput.value) phoneInput.value = value;
  if (sent && value.trim() !== sent.phone) { sent = undefined; smsCodeInput.value = ""; }
  if (errorEl.textContent) clearError();
  render();
});
smsCodeInput.addEventListener("input", () => {
  const digits = smsCodeInput.value.replace(/[^0-9]/g, "").slice(0, 6);
  if (digits !== smsCodeInput.value) smsCodeInput.value = digits;
  if (errorEl.textContent) { clearError(); render(); }
});

googleBtn.addEventListener("click", () => void startBrowser("google"));
appleBtn.addEventListener("click", () => void startBrowser("apple"));
reopenBtn.addEventListener("click", () => {
  if (waitingFor) void window.nex.openExternal(waitingFor.url).catch(() => { setError("无法打开授权页，请稍后重试"); render(); });
});
cancelBrowserBtn.addEventListener("click", () => {
  attempt++;
  abandonRegistrationResume();
  waitingFor = undefined;
  step = "entry";
  clearError();
  render();
  void window.nex.cancelLogin();
});

chooseRegisterBtn.addEventListener("click", () => void submitChoice("register"));
chooseLinkBtn.addEventListener("click", () => {
  clearError();
  linkPasswordInput.value = "";
  setPasswordFieldVisible(linkPasswordInput, toggleLinkPassword, false);
  step = "bind-email";
  render();
  linkEmailInput.focus();
});
linkForm.addEventListener("submit", (event) => { event.preventDefault(); void submitChoice("link"); });
linkEmailInput.addEventListener("input", () => { if (errorEl.textContent) { clearError(); render(); } });
linkPasswordInput.addEventListener("input", () => { if (errorEl.textContent) { clearError(); render(); } });
toggleLinkPassword.addEventListener("click", () => {
  if (!busy) setPasswordFieldVisible(linkPasswordInput, toggleLinkPassword, linkPasswordInput.type === "password");
});

retryBtn.addEventListener("click", () => {
  if (retryState.kind === "none") return;
  if (retryState.kind === "registration") {
    void connect({ resume: true, registrationResumeId: retryState.resumeId });
    return;
  }
  void connect({ resume: true });
});

document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape" || event.defaultPrevented) return;
  if (dropdownOpen) {
    event.preventDefault();
    dropdownOpen = false;
    render();
    selectTrigger.focus();
    return;
  }
  if (main.classList.contains("resuming")) {
    abandonRegistrationResume();
    setResuming(false);
    render();
    void window.nex.cancelResume();
    return;
  }
  if (!busy && (step === "email-login" || step === "email-register" || step === "new-identity" || step === "bind-email")) {
    event.preventDefault();
    goBack();
  }
});

function legalUrl(pathname, fallback) {
  try {
    const value = document.getElementById("origin").value.trim();
    if (value) {
      const url = new URL(value);
      if (url.protocol === "https:" && !url.username && !url.password && !url.hostname.endsWith(".nexbot.invalid")) {
        return `${url.origin}${pathname}`;
      }
    }
  } catch { /* fallback */ }
  return fallback;
}
document.getElementById("terms").addEventListener("click", () => {
  void window.nex.openExternal(legalUrl("/terms.html", "https://bot.nexorai.com.cn/terms.html")).catch(() => { setError("无法打开服务条款，请稍后重试"); render(); });
});
document.getElementById("privacy").addEventListener("click", () => {
  void window.nex.openExternal(legalUrl("/privacy.html", "https://bot.nexorai.com.cn/privacy.html")).catch(() => { setError("无法打开隐私政策，请稍后重试"); render(); });
});

window.nex.onSessionChanged?.(() => {
  syncRegistrationResume();
});

void window.nex.connection().then((info) => {
  document.getElementById("origin").value = info.origin || "https://bot.nexorai.com.cn";
  document.getElementById("name").value = info.name ?? "我的电脑";
  retryState = info.registrationResumeId
    ? { kind: "registration", resumeId: info.registrationResumeId }
    : (info.saved || info.canRetry)
      ? { kind: "saved" }
      : { kind: "none" };
  errorEl.textContent = info.error ?? "";
  setResuming(!!info.resuming);
}).finally(() => {
  render();
  document.body.classList.add("ready");
  // An old or unreachable Core keeps email and password.
  void window.nex.loginMethods(document.getElementById("origin").value).catch(() => ["password"]).then((list) => {
    methods = shownMethods(list);
    selectedMethod = methods[0];
    render();
    if (!main.classList.contains("resuming") && step === "entry" && selectedMethod === "password") {
      emailInput.focus();
    }
  });
});
