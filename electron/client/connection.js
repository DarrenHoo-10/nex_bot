const main = document.querySelector("main"), form = document.getElementById("connection"), button = document.getElementById("connect"), error = document.getElementById("error"), retry = document.getElementById("retry");
const checking = document.getElementById("checking"), tabs = document.getElementById("tabs"), others = document.getElementById("others"), waiting = document.getElementById("waiting"), reopen = document.getElementById("reopen");
const emailInput = document.getElementById("email"), passwordInput = document.getElementById("password"), togglePassword = document.getElementById("toggle-password");
const eyeIcon = togglePassword.querySelector(".icon-eye"), eyeOffIcon = togglePassword.querySelector(".icon-eye-off");
const smsForm = document.getElementById("sms"), phone = document.getElementById("phone"), code = document.getElementById("code"), sendButton = document.getElementById("send-code"), smsButton = document.getElementById("sms-login");
const SUPPORTED_METHODS = ["password", "sms", "browser:google", "browser:apple"];
const REGISTER_URL = "https://bot.nexorai.com.cn/#register";
const PROVIDER_NAMES = { google: "Google", apple: "Apple" };
const heading = main.querySelector("h1"), choicePanel = document.getElementById("account-choice"), linkForm = document.getElementById("link-account");
const linkEmail = document.getElementById("link-email"), linkPassword = document.getElementById("link-password"), verifiedPhone = document.getElementById("verified-phone");
const confirmLink = document.getElementById("confirm-link"), confirmRegister = document.getElementById("confirm-register");
let choice, choiceTimer;
// `methods` stays undefined until Core's sign-in choices arrive; `attempt` retires a browser sign-in that was cancelled or replaced.
let methods, active, busy = "", sent, waitingFor, attempt = 0, ticker, canRetry = false;
function setResuming(on) { main.classList.toggle("resuming", on); }
function shownMethods(list) {
  const offered = Array.isArray(list) ? list : [];
  const shown = SUPPORTED_METHODS.filter((method) => offered.includes(method));
  return shown.length ? shown : ["password"];
}
function setPasswordVisible(visible) {
  passwordInput.type = visible ? "text" : "password";
  togglePassword.setAttribute("aria-pressed", String(visible));
  togglePassword.setAttribute("aria-label", visible ? "隐藏密码" : "显示密码");
  eyeIcon.toggleAttribute("hidden", visible);
  eyeOffIcon.toggleAttribute("hidden", !visible);
}
// ipcRenderer wraps a main-process throw; Core's own wording is shown as is.
function message(e, fallback) { return String(e?.message ?? "").replace(/^Error invoking remote method '[^']*':\s*(?:Error:\s*)?/, "").trim() || fallback; }
function isCancelled(e) { return message(e, "") === "已取消"; }
function target() { return { origin: document.getElementById("origin").value, name: document.getElementById("name").value }; }
function render() {
  const forms = methods ? ["password", "sms"].filter((method) => methods.includes(method)) : [];
  const current = forms.includes(active) ? active : forms[0];
  const providers = methods ? ["google", "apple"].filter((provider) => methods.includes(`browser:${provider}`)) : [];
  const away = !!waitingFor || !!choice, wait = sent ? Math.max(0, Math.ceil((sent.resendAt - Date.now()) / 1000)) : 0;
  choicePanel.hidden = !choice;
  if (choice) {
    for (const control of choicePanel.querySelectorAll("button, input")) control.disabled = !!busy;
    confirmLink.textContent = busy === "link" ? "正在绑定…" : "登录并绑定";
    confirmRegister.textContent = busy === "register" ? "正在注册…" : "确认注册新账号";
  }
  checking.hidden = !!methods;
  tabs.hidden = away || forms.length < 2;
  for (const tab of tabs.querySelectorAll("button")) { tab.setAttribute("aria-pressed", String(tab.dataset.method === current)); tab.disabled = !!busy; }
  form.hidden = away || current !== "password";
  smsForm.hidden = away || current !== "sms";
  if (form.hidden && passwordInput.type !== "password") setPasswordVisible(false);
  others.hidden = away || !providers.length;
  document.getElementById("divider").hidden = !forms.length;
  for (const provider of others.querySelectorAll("[data-provider]")) { provider.hidden = !providers.includes(provider.dataset.provider); provider.disabled = !!busy; }
  waiting.hidden = !waitingFor;
  retry.hidden = !canRetry || away;
  if (waitingFor) { document.getElementById("waiting-text").textContent = `请在浏览器中完成 ${PROVIDER_NAMES[waitingFor.provider]} 登录`; reopen.hidden = waitingFor.opened; }
  document.getElementById("signup").hidden = away;
  sendButton.disabled = !!busy || wait > 0;
  sendButton.textContent = busy === "send" ? "正在发送…" : wait > 0 ? `${wait} 秒后重发` : sent ? "重新获取" : "获取验证码";
  smsButton.textContent = busy === "sms" ? "正在登录…" : "登录";
  button.textContent = busy === "password" ? "正在登录…" : "登录";
  togglePassword.disabled = smsButton.disabled = button.disabled = retry.disabled = !!busy;
  clearTimeout(ticker);
  if (wait > 0) ticker = setTimeout(render, (sent.resendAt - Date.now()) % 1000 || 1000);
}
async function connect(value) {
  error.textContent = ""; busy = value.resume ? "resume" : "password"; render(); setResuming(!!value.resume);
  try { await window.nex.connect(value); } catch (e) { if (!e.message.includes("已取消")) error.textContent = message(e, "登录失败，请重试"); setResuming(false); }
  finally { passwordInput.value = ""; setPasswordVisible(false); busy = ""; render(); }
}
async function sendCode() {
  if (busy || !phone.reportValidity()) return;
  const account = phone.value.trim();
  busy = "send"; error.textContent = ""; render();
  try {
    const started = await window.nex.startLogin({ ...target(), method: "sms", phone: account });
    sent = { phone: account, resendAt: Date.now() + started.resendAfterSeconds * 1000 };
    code.value = ""; code.focus();
  } catch (e) { if (!isCancelled(e)) error.textContent = message(e, "验证码发送失败，请重试"); }
  finally { busy = ""; render(); }
}
function showChoiceStep(step) {
  const title = choice.provider === "phone" ? "这个号码还没有账号" : `此 ${PROVIDER_NAMES[choice.provider]} 账号尚未绑定`;
  heading.textContent = step === "link" ? "用原邮箱登录并绑定" : step === "register" ? "注册独立账号？" : title;
  document.getElementById("choose-account").hidden = step !== "choose";
  linkForm.hidden = step !== "link";
  document.getElementById("new-account").hidden = step !== "register";
  document.getElementById("back-choice").hidden = step === "choose";
  linkPassword.value = "";
  error.textContent = "";
  render();
  // Keep focus on the safe alternative when the registration warning opens.
  (step === "link" ? linkEmail : document.getElementById(step === "register" ? "switch-link" : "choose-link")).focus();
}
function leaveChoice(notice = "") {
  clearTimeout(choiceTimer);
  choice = undefined;
  linkForm.reset();
  verifiedPhone.textContent = "";
  heading.textContent = "登录 NexBot";
  error.textContent = notice === true ? "验证已过期，请重新登录" : (typeof notice === "string" ? notice : "");
  void window.nex.cancelLogin();
  render();
  if (!form.hidden) emailInput.focus();
  else if (!smsForm.hidden) phone.focus();
  else others.querySelector("button:not([hidden])")?.focus();
}
function handleVerified(result, account) {
  if (result?.status !== "choose_account" && result?.status !== "expired") return;
  waitingFor = undefined;
  busy = "";
  passwordInput.value = "";
  setPasswordVisible(false);
  if (account) { sent = undefined; code.value = ""; }
  if (result.status === "expired" || result.expiresAt <= Date.now()) { leaveChoice(true); return; }
  choice = result;
  verifiedPhone.hidden = !account;
  verifiedPhone.textContent = account || "";
  choiceTimer = setTimeout(() => { if (!busy) leaveChoice(true); }, choice.expiresAt - Date.now());
  showChoiceStep("choose");
}
async function submitChoice(action) {
  if (!choice || busy) return;
  if (choice.expiresAt <= Date.now()) { leaveChoice(true); return; }
  const credentials = action === "link" ? { email: linkEmail.value.trim(), password: linkPassword.value } : {};
  linkPassword.value = "";
  busy = action; error.textContent = ""; render();
  try {
    const result = await window.nex.connect({ ...target(), method: "choice", choice: action, ...credentials });
    if (result?.status === "expired") { busy = ""; leaveChoice(result.error || true); }
    else if (result?.status === "ended") { busy = ""; leaveChoice(result.error || "登录未完成，请重新登录"); }
  } catch (e) {
    busy = "";
    if (choice.expiresAt <= Date.now()) { leaveChoice(true); return; }
    error.textContent = message(e, action === "link" ? "原邮箱或密码不正确，请重新输入" : "登录失败，请重试");
    render();
    if (action === "link") linkPassword.focus();
  }
}
async function loginWithCode() {
  busy = "sms"; error.textContent = ""; render();
  // A wrong code may be retried on the same transaction; a new code means sending again.
  const account = sent.phone;
  try { handleVerified(await window.nex.connect({ ...target(), method: "sms", phone: account, code: code.value }), account); }
  catch (e) { if (!isCancelled(e)) error.textContent = message(e, "登录失败，请重试"); code.value = ""; code.focus(); }
  finally { busy = ""; render(); }
}
async function startBrowser(provider) {
  if (busy) return;
  const current = ++attempt;
  busy = "browser"; error.textContent = ""; render();
  let started;
  try { started = await window.nex.startLogin({ ...target(), method: "browser", provider }); }
  catch (e) { if (current === attempt) { busy = ""; if (!isCancelled(e)) error.textContent = message(e, "无法开始登录，请重试"); render(); } return; }
  if (current !== attempt) return;
  busy = ""; waitingFor = { provider, url: started.url, opened: started.opened }; render();
  try {
    const result = await window.nex.connect({ ...target(), method: "browser" });
    if (current === attempt) handleVerified(result);
  }
  catch (e) { if (current !== attempt) return; waitingFor = undefined; if (!isCancelled(e)) error.textContent = message(e, "登录未完成，请重试"); render(); }
}
form.addEventListener("submit", (event) => { event.preventDefault(); void connect({ origin: document.getElementById("origin").value, name: document.getElementById("name").value, email: emailInput.value, password: passwordInput.value }); });
togglePassword.addEventListener("click", () => { if (!busy) setPasswordVisible(passwordInput.type === "password"); });
smsForm.addEventListener("submit", (event) => {
  event.preventDefault();
  if (busy) return;
  if (!sent) { void sendCode(); return; }
  if (!/^[0-9]{6}$/.test(code.value)) { error.textContent = "请输入 6 位验证码"; code.focus(); return; }
  void loginWithCode();
});
for (const id of ["choose-link", "switch-link"]) document.getElementById(id).addEventListener("click", () => showChoiceStep("link"));
document.getElementById("choose-register").addEventListener("click", () => showChoiceStep("register"));
document.getElementById("back-choice").addEventListener("click", () => showChoiceStep("choose"));
document.getElementById("cancel-choice").addEventListener("click", () => leaveChoice(false));
choicePanel.addEventListener("keydown", (event) => { if (event.key === "Escape" && !busy) leaveChoice(false); });
linkForm.addEventListener("submit", (event) => { event.preventDefault(); void submitChoice("link"); });
confirmRegister.addEventListener("click", () => void submitChoice("register"));
sendButton.addEventListener("click", () => void sendCode());
phone.addEventListener("input", () => {
  const value = phone.value.replace(/^\+86\s*/, "");
  if (value !== phone.value) phone.value = value;
  if (sent && value.trim() !== sent.phone) { sent = undefined; code.value = ""; render(); }
});
code.addEventListener("input", () => { const digits = code.value.replace(/[^0-9]/g, "").slice(0, 6); if (digits !== code.value) code.value = digits; });
for (const tab of tabs.querySelectorAll("button")) tab.addEventListener("click", () => { active = tab.dataset.method; if (active !== "password") setPasswordVisible(false); error.textContent = ""; render(); });
for (const provider of others.querySelectorAll("[data-provider]")) provider.addEventListener("click", () => void startBrowser(provider.dataset.provider));
reopen.addEventListener("click", () => { if (waitingFor) void window.nex.openExternal(waitingFor.url).catch(() => { error.textContent = "无法打开登录页，请稍后重试"; }); });
document.getElementById("cancel-browser").addEventListener("click", () => { attempt++; waitingFor = undefined; render(); void window.nex.cancelLogin(); });
retry.addEventListener("click", () => void connect({ resume: true }));
document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape" || !main.classList.contains("resuming")) return;
  setResuming(false);
  void window.nex.cancelResume();
});
function privacyUrl() {
  try {
    const value = document.getElementById("origin").value.trim();
    if (value) {
      const url = new URL(value);
      if (url.protocol === "https:" && !url.username && !url.password && !url.hostname.endsWith(".nexbot.invalid")) {
        return `${url.origin}/privacy.html`;
      }
    }
  } catch { /* fallback */ }
  return "https://bot.nexorai.com.cn/privacy.html";
}
document.getElementById("register").addEventListener("click", () => { void window.nex.openExternal(REGISTER_URL).catch(() => { error.textContent = "无法打开注册页，请稍后重试"; }); });
document.getElementById("privacy").addEventListener("click", () => { void window.nex.openExternal(privacyUrl()).catch(() => { error.textContent = "无法打开隐私政策，请稍后重试"; }); });
void window.nex.connection().then((info) => {
  document.getElementById("origin").value = info.origin || "https://bot.nexorai.com.cn"; document.getElementById("name").value = info.name ?? "我的电脑"; canRetry = !!info.saved; error.textContent = info.error ?? "";
  setResuming(!!info.resuming);
}).finally(() => {
  render(); document.body.classList.add("ready");
  // An old or unreachable Core keeps email and password.
  void window.nex.loginMethods(document.getElementById("origin").value).catch(() => ["password"]).then((list) => { methods = shownMethods(list); render(); });
});
