// Real thin shell; Core and identity are independent disposable services.
import { mkdtempSync, readFileSync, writeFileSync, existsSync, rmSync, mkdirSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { execFileSync, spawn } from "node:child_process";
import { WebSocket } from "ws";
import { pathToFileURL } from "node:url";
import { startFakeIdentity } from "../server/personal-os/testing/fake-identity.ts";
import { startFakeModel } from "../server/runtime/pi/p0/fake-model.ts";

const root = mkdtempSync(path.join(os.tmpdir(), "nex-login-")), profile = path.join(root, "profile"), readyFile = path.join(root, "ready.json");
const appData = path.join(root, "AppData", "Roaming"), localAppData = path.join(root, "AppData", "Local");
mkdirSync(appData, { recursive: true });
mkdirSync(localAppData, { recursive: true });
const screenshots = path.resolve(process.env.NEX_SHELL_SMOKE_SCREENSHOTS || "release");
async function capture(instance, folder, file) {
  const dir = path.join(screenshots, folder);
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, file), Buffer.from((await instance.command("Page.captureScreenshot", { format: "png" })).data, "base64"));
}
function stopFixtureRuntimes() {
  // Detached Windows executors survive a GUI restart. Only this run's two
  // private NexBot runtime directories can contain processes we own.
  if (process.platform !== "win32") return;
  const command = `
    $ErrorActionPreference = 'Stop'
    $roots = @($env:NEX_SMOKE_TEMP, $env:NEX_SMOKE_LOCAL)
    $processes = Get-Process -Name node,herdr-core,nexbot-win-ipc,nex-computer-preview -ErrorAction SilentlyContinue
    foreach ($proc in $processes) {
      $exe = $proc.Path
      if (!$exe -or !($roots | Where-Object { $exe.StartsWith($_, [StringComparison]::OrdinalIgnoreCase) })) { continue }
      if (!$proc.HasExited) { $proc.Kill() }
      if (!$proc.WaitForExit(5000)) { throw 'Fixture runtime did not stop' }
    }
  `;
  const runtime = dir => path.join(dir, "NexBotClient", "runtime") + path.sep;
  execFileSync(path.join(process.env.SystemRoot, "System32/WindowsPowerShell/v1.0/powershell.exe"),
    ["-NoProfile", "-NonInteractive", "-Command", command],
    { env: { ...process.env, NEX_SMOKE_TEMP: runtime(root), NEX_SMOKE_LOCAL: runtime(localAppData) }, windowsHide: true, timeout: 20_000 });
}
const provider = await startFakeIdentity(), catalogModel = await startFakeModel(), instances = [], cases = [], failures = [], key = randomBytes(32), coreSecret = randomBytes(32);
// Email registration uses the same NexBot-scoped routes as the deployed provider.
provider.state.nexbotSessions = true;
provider.state.coreSecret = coreSecret;
const endpoint = catalogModel.origin + "/v1";
const accountWorkspaces = process.argv.includes("--account-workspaces");
const bundle = await import(pathToFileURL(path.resolve(`dist-personal/server/core/${accountWorkspaces ? "workspaces" : "index"}.js`)).href);
const createPersonalApp = accountWorkspaces ? bundle.createWorkspaceService : bundle.createPersonalApp;
let core = await createPersonalApp({ dir: path.join(root, "core"), key, token: "synthetic-bootstrap", uiDir: path.resolve(process.argv.find(arg => arg.startsWith("--ui-dir="))?.slice(9) ?? "dist-personal/server/ui"), userServiceSecret: coreSecret, identity: { fixtureOrigin: provider.origin } });
const operator = core.store.get("SELECT * FROM user_sessions WHERE id=?", core.store.session);
const transaction = core.identity.start({ account: "owner@example.test", name: "Service initialization" }, operator);
const initial = await core.identity.respond({ ...transaction, password: " synthetic password " }, operator); await core.identity.logout(initial.token);
const executable = process.argv.find((arg) => arg.startsWith("--exe="))?.slice(6);
async function until(check, timeout = 30_000) { const end = Date.now() + timeout; const ready = async () => { try { return await check(); } catch (error) { if (/Inspected target navigated|Execution context was destroyed|Cannot find context/.test(error.message)) return false; throw error; } }; while (!await ready()) { if (Date.now() > end) throw new Error("Shell login fixture timed out"); await new Promise((resolve) => setTimeout(resolve, 80)); } }
async function launch() {
  for (const file of [readyFile, path.join(profile, "DevToolsActivePort")]) if (existsSync(file)) rmSync(file);
  const child = spawn(executable ?? path.resolve("dist-personal/electron", process.platform === "darwin" ? "Electron.app/Contents/MacOS/Electron" : "electron.exe"), [...(executable ? [] : [path.resolve("electron/nex-client-main.mjs")]), `--profile=${profile}`, "--remote-debugging-port=0"], {
    // The shell queries login methods before the first form submission.
    env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, TEMP: root, TMP: root, HOME: root, USERPROFILE: root, APPDATA: appData, LOCALAPPDATA: localAppData, NEX_CLIENT_DEFAULT_ORIGIN: core.origin, NEX_CLIENT_SMOKE_OUTPUT: readyFile }, stdio: ["ignore", "pipe", "pipe"]
  });
  const instance = { child, exited: false, ws: undefined, sequence: 0, replies: new Map(), logs: "" }; instances.push(instance);
  // Descendants can inherit the log pipes and outlive the GUI. Stop reading
  // when our direct child exits so those handles cannot pin the smoke runner.
  child.once("exit", () => {
    instance.exited = true;
    child.stdout.destroy();
    child.stderr.destroy();
  });
  child.stdout.on("data", (raw) => { instance.logs = (instance.logs + raw).slice(-4000); }); child.stderr.on("data", (raw) => { instance.logs = (instance.logs + raw).slice(-4000); });
  await until(() => { if (instance.exited) throw new Error(`Shell exited before ready (${child.exitCode ?? child.signalCode}): ${instance.logs}`); return existsSync(readyFile) && existsSync(path.join(profile, "DevToolsActivePort")); }, 120_000);
  const port = readFileSync(path.join(profile, "DevToolsActivePort"), "utf8").split("\n")[0];
  const target = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((item) => item.type === "page");
  instance.ws = new WebSocket(target.webSocketDebuggerUrl); await new Promise((resolve) => instance.ws.once("open", resolve));
  instance.webLoginFrames = 0;
  instance.ws.on("message", (raw) => { const event = JSON.parse(raw.toString()); if (event.method === "Runtime.bindingCalled" && event.params.name === "fixtureWebLoginShown") instance.webLoginFrames++; const pending = instance.replies.get(event.id); if (!pending) return; instance.replies.delete(event.id); if (event.error) pending.reject(new Error(event.error.message)); else pending.resolve(event.result); });
  instance.command = (method, params = {}) => new Promise((resolve, reject) => { const id = ++instance.sequence; const timer = setTimeout(() => { instance.replies.delete(id); reject(new Error("Shell command timed out")); }, 30_000); instance.replies.set(id, { resolve: (result) => { clearTimeout(timer); resolve(result); }, reject: (error) => { clearTimeout(timer); reject(error); } }); instance.ws.send(JSON.stringify({ id, method, params })); });
  instance.evaluate = async (expression) => { const result = await instance.command("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }); if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text); return result.result.value; };
  await instance.command("Runtime.addBinding", { name: "fixtureWebLoginShown" });
  await instance.command("Page.addScriptToEvaluateOnNewDocument", { source: "new MutationObserver(()=>{if(!document.body.classList.contains('login-host')&&document.querySelector('.login-form')&&!document.querySelector('[aria-label=\"设置昵称\"]'))window.fixtureWebLoginShown('shown')}).observe(document,{childList:true,subtree:true});" });
  instance.quit = async () => { await instance.evaluate("void window.nex.quit();true"); await until(() => instance.exited); instance.ws.close(); };
  return instance;
}
async function showEmailLogin(instance) {
  await until(() => instance.evaluate("!!document.querySelector('body.ready #checking[hidden]')"));
  await until(() => instance.evaluate("!!document.querySelector('#connection:not([hidden]) #email-continue:enabled')?.checkVisibility()"));
  if (await instance.evaluate("document.querySelector('#origin').value") !== core.origin) throw new Error("Login is not targeting the fixture Core");
}
async function login(instance, password, account = "owner@example.test") {
  const normalized = account.trim().toLowerCase();
  const onPasswordStep = await instance.evaluate(`!!document.querySelector('#step-email-login:not([hidden])') && document.querySelector('#identity-text')?.textContent===${JSON.stringify(normalized)}`);
  if (!onPasswordStep) {
    const onSubstep = await instance.evaluate("!!document.querySelector('#btn-back')?.checkVisibility()");
    if (onSubstep) await instance.evaluate("document.querySelector('#btn-back').click();true");
    await showEmailLogin(instance);
    await instance.evaluate(`document.querySelector('#name').value='示例电脑';document.querySelector('#email').value=${JSON.stringify(account)};document.querySelector('#email-continue').click();true`);
    await until(() => instance.evaluate("!!document.querySelector('#step-email-login:not([hidden]) #connect:enabled')?.checkVisibility()"));
  }
  await instance.evaluate(`document.querySelector('#name').value='示例电脑';document.querySelector('#password').value=${JSON.stringify(password)};document.querySelector('#connect').click();true`);
}
try {
  const first = await launch(); await until(() => first.evaluate("!!document.querySelector('#connection')"));
  if (process.argv.includes("--expect-local-ui")) {
    await showEmailLogin(first);
    await first.command("Emulation.setFocusEmulationEnabled", { enabled: true });
    await first.command("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "light" }] });
    await first.command("Input.dispatchMouseEvent", { type: "mouseMoved", x: 1, y: 1 });
    if (await first.evaluate("/后端|高级/.test(document.body.innerText)||document.querySelector('#origin').type!=='hidden'")) throw new Error("Login still exposes connection settings");
    if (!await first.evaluate("document.querySelector('h1').textContent==='登录或注册 NexBot'&&document.querySelector('#name').type==='hidden'&&!document.querySelector('select')&&document.querySelector('#email').placeholder==='输入邮箱地址'&&document.querySelector('#legal-footer')?.textContent.includes('服务条款')&&document.querySelector('#legal-footer')?.textContent.includes('隐私政策')&&getComputedStyle(document.querySelector('#email-continue')).backgroundColor==='rgb(53, 105, 232)'")) throw new Error("Shell login does not match the new design");
    await capture(first, "personal-client-mac", "shell-login.png");
    await first.evaluate("document.querySelector('#email').value='owner@example.test';document.querySelector('#email-continue').click();true");
    await until(() => first.evaluate("!!document.querySelector('#step-email-login:not([hidden]) #toggle-password')?.checkVisibility()"));
    if (!await first.evaluate("(()=>{const input=document.querySelector('#password'),btn=document.querySelector('#toggle-password');input.value='sample';btn.click();const shown=input.type==='text'&&btn.getAttribute('aria-pressed')==='true'&&btn.getAttribute('aria-label')==='隐藏密码';btn.click();const hidden=input.type==='password'&&btn.getAttribute('aria-pressed')==='false'&&btn.getAttribute('aria-label')==='显示密码';input.value='';btn.blur();return shown&&hidden})()")) throw new Error("Shell login password reveal toggle failed");
    await first.evaluate("document.querySelector('#btn-back').click();true");
    await showEmailLogin(first);
  }
  if (await first.evaluate("!!document.querySelector('.workspace-brand')||typeof window.nex.configureNode!=='undefined'")) throw new Error("Shell exposes business/device state without login");
  if (!await first.evaluate("window.nex.deviceState().then(s=>s.available===false&&!s.deviceId,()=>true)")) throw new Error("Unauthenticated renderer can inspect device state");
  await showEmailLogin(first);
  const signupAddress = "signup@example.test";
  await first.evaluate(`document.querySelector('#email').value=${JSON.stringify(signupAddress)};document.querySelector('#email-continue').click();true`);
  await until(() => first.evaluate("!!document.querySelector('#step-email-register:not([hidden]) #email-code')?.checkVisibility()"));
  if (!await first.evaluate("document.querySelector('h1').textContent==='创建账号' && document.querySelector('#reg-password').autocomplete==='new-password' && document.querySelector('#reg-password-confirm').checkVisibility() && !document.querySelector('#display-name') && !document.querySelector('#invite')")) throw new Error("Shell registration must open Step 2b without nickname or invite fields");
  const signupCode = provider.state.registerCodes.get(signupAddress);
  if (!signupCode) throw new Error("No registration code at the fixture");
  await first.evaluate(`document.querySelector('#email-code').value=${JSON.stringify(signupCode)};document.querySelector('#reg-password').value='synthetic registration';document.querySelector('#reg-password-confirm').value='mismatch';document.querySelector('#register-submit').click();true`);
  await until(() => first.evaluate("document.querySelector('#error').textContent==='两次输入的密码不一致'"));
  await first.evaluate("document.querySelector('#reg-password-confirm').value='synthetic registration';document.querySelector('#register-submit').click();true");
  if (accountWorkspaces) {
    await until(() => first.evaluate("document.querySelector('h1')?.textContent==='怎么称呼你' && !!document.querySelector('input[name=nickname]')?.checkVisibility()"));
    await first.evaluate("(() => { const el=document.querySelector('input[name=nickname]'); Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(el,'示例用户'); el.dispatchEvent(new Event('input',{bubbles:true})); document.querySelector('.login-form button.primary').click(); })()");
    await until(() => first.evaluate("!!document.querySelector('.workspace-brand')"));
    await first.evaluate("document.querySelector('.workspace-account-settings').click();true");
    await until(() => first.evaluate("!!document.querySelector('.preferences-nav')"));
    await first.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(el=>el.textContent==='账号与登录设备').click();true");
    await until(() => first.evaluate("!!document.querySelector('.preferences-account .ds-account-actions button')?.checkVisibility()"));
    await first.evaluate("[...document.querySelectorAll('.preferences-account button')].find(el=>el.textContent==='退出登录').click();true");
    await until(() => first.evaluate("!!document.querySelector('.account-logout-modal[open]')"));
    await first.evaluate("document.querySelector('.account-logout-modal .primary').click();true");
    await until(() => first.evaluate("!!document.querySelector('#connection') && !document.querySelector('.workspace-brand')"));
  } else {
    await until(() => first.evaluate("!!document.querySelector('#step-email-login:not([hidden])') && document.querySelector('#login-notice').textContent==='账号已创建，请输入密码登录'"));
    if (!await first.evaluate(`document.querySelector('#identity-text').textContent===${JSON.stringify(signupAddress)} && !document.querySelector('#password').value && document.querySelector('#password').autocomplete==='current-password'`)) throw new Error("Auto-login fallback must enter Step 2a with only the email");
    await first.evaluate("document.querySelector('#btn-back').click();true");
    await showEmailLogin(first);
  }
  cases.push("in-app-email-registration");
  await login(first, "wrong"); await until(() => first.evaluate("document.querySelector('#error').textContent.includes('密码')&&document.querySelector('#password').value===''&&document.querySelector('#password').type==='password'"));
  const savedFiles = () => [path.join(profile, "daemon", "session.bin"), path.join(profile, "connection.bin")].filter(existsSync);
  if (savedFiles().length > 0) throw new Error("Failed login was persisted");
  cases.push("mandatory-shell-login", "no-unauthenticated-device-access", "wrong-password-cleared");
  await login(first, " synthetic password "); await until(() => first.evaluate("!!document.querySelector('.workspace-brand')"));
  await until(() => first.evaluate("window.nex.deviceState().then(s=>s.connected&&!!s.deviceId)"));
  const localDevice = await first.evaluate("window.nex.deviceState()");
  if (!localDevice.authorized || !localDevice.exec || !localDevice.root || localDevice.token) throw new Error("Login did not enable control or secret exposed");
  const firstDeviceId = localDevice.deviceId;
  cases.push("authenticated-device-auto-connect-without-prompt");
  if (process.argv.includes("--expect-local-ui")) {
    if (!await first.evaluate("document.querySelector('meta[name=nexbot-ui-source]')?.content==='local'")) throw new Error("Client did not load its local UI");
    const remoteHtml = await (await fetch(core.origin)).text();
    if (remoteHtml.includes('name="nexbot-ui-source"')) throw new Error("Fixture Core unexpectedly serves local UI marker");
    if (!await first.evaluate("fetch('/health').then(r=>r.json()).then(v=>v.app==='NexBot')")) throw new Error("Local UI did not forward backend requests");
    if (!await first.evaluate("document.title==='NexBot'")) throw new Error("Window title is not NexBot");
    cases.push("local-ui-with-remote-api");
    // NexAgent: the bundled UI offers the switch, and the session stream reaches Core with the client's session
    // the brand switches straight to the other mode
    const pickMode = async (label) => {
      const tab = label === "NexAgent" ? "agent" : "bot";
      // Desktop: Bot | Agent switch at the top of the sidebar.
      await first.evaluate(`document.querySelector('.side-switch [data-tab="${tab}"]').click();true`);
      await until(() => first.evaluate(`document.querySelector('.side-switch [data-tab="${tab}"]')?.getAttribute('aria-pressed')==='true'`));
    };
    await pickMode("NexAgent");
    // One online computer has no group header. Its name is shown in the new session's directory picker.
    await until(() => first.evaluate("document.querySelector('.agent-session-groups .cli-empty-action')?.checkVisibility()"));
    await first.evaluate("document.querySelector('.agent-session-groups .cli-empty-action').click()");
    await until(() => first.evaluate("document.querySelector('.na-new button[aria-label=工作目录]:enabled')?.checkVisibility()"));
    await first.evaluate("document.querySelector('.na-new button[aria-label=工作目录]').click()");
    await until(() => first.evaluate("document.querySelector('.na-dir-menu .na-dir-device span')?.innerText==='示例电脑'&&!document.querySelector('.cli-link-state')"));
    await first.evaluate("document.querySelector('.na-new button[aria-label=工作目录]').click()");
    await pickMode("NexBot");
    cases.push("nexagent-switch-and-session-stream");
    await first.evaluate("document.querySelector('.workspace-account-settings').click();true");
    await until(() => first.evaluate("[...document.querySelectorAll('.preferences-nav button')].some(el=>el.textContent==='关于')"));
    await first.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(el=>el.textContent==='关于').click();true");
    await until(() => first.evaluate("window.nex.updateState().then(s=>!!s.current&&document.querySelector('section[aria-label=关于]')?.textContent.includes(s.current))"));
    if (!await first.evaluate("typeof window.nex.checkUpdate==='function'")) throw new Error("Manual update bridge is missing");
    const updateState = await first.evaluate("window.nex.updateState()");
    if (updateState.status === "unsupported" && !await first.evaluate("window.nex.checkUpdate().then(s=>s.status==='unsupported'&&!!s.current)")) throw new Error("Unsupported builds lost their installed version");
    cases.push("settings-about-installed-version-and-update-bridge");
    const aboutScreenshot = process.argv.find(arg => arg.startsWith("--about-screenshot="))?.slice(19);
    if (aboutScreenshot) {
      mkdirSync(path.dirname(aboutScreenshot), { recursive: true });
      const shot = await first.command("Page.captureScreenshot", { format: "png" });
      writeFileSync(aboutScreenshot, Buffer.from(shot.data, "base64"));
    }
    const click = async selector => {
      const element = `document.querySelector(${JSON.stringify(selector)})`;
      await until(() => first.evaluate(`${element}?.checkVisibility() && !${element}.matches(':disabled') && !${element}.closest('[inert]')`));
      await first.evaluate(`${element}.click()`);
    };
    const fill = async (selector, value) => {
      await first.evaluate(`(() => {
        const el = document.querySelector(${JSON.stringify(selector)});
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, ${JSON.stringify(value)});
        el.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);
      await until(() => first.evaluate(`document.querySelector(${JSON.stringify(selector)})?.value === ${JSON.stringify(value)}`));
    };
    const openProviders = async () => {
      await first.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(el=>el.textContent==='模型').click()");
      await click('[data-model-entry="providers"]');
      await until(() => first.evaluate("document.querySelector('.provider-form')?.checkVisibility()"));
    };
    const check = (passed, name, message) => {
      if (passed) cases.push(name);
      else { failures.push(message); console.error("Failed:", message); }
    };
    await openProviders();
    // A new workspace opens the add form directly, with the provider list hidden.
    await until(() => first.evaluate("document.querySelector('.provider-form #name-new')?.checkVisibility()"));
    await fill("#name-new", "Fixture");
    await fill("#endpoint-new", endpoint);
    await fill("#key-new", "synthetic-catalog-key");
    if (!await first.evaluate("document.querySelector('#key-new').type==='password'")) throw new Error("Key was not masked by default");
    await click('.provider-form button[aria-label="显示 API Key"]');
    if (!await first.evaluate("document.querySelector('#key-new').type==='text'&&document.querySelector('#key-new').value==='synthetic-catalog-key'")) throw new Error("Key reveal failed");
    await click('.provider-form button[aria-label="隐藏 API Key"]');
    if (!await first.evaluate("document.querySelector('#key-new').type==='password'")) throw new Error("Key hide failed");
    cases.push("key-reveal-hide");
    await click('.provider-form button[aria-label="显示 API Key"]');
    await click('.provider-form button[type=submit]');
    // A configured provider folds its credentials, discards the plaintext and uses its saved Key.
    await until(() => first.evaluate("document.querySelector('.provider-form h3')?.textContent==='Fixture' && document.querySelector('.cred-summary .cred-edit')?.checkVisibility()"));
    if (!await first.evaluate(`document.querySelector('.cred-keys').innerText.includes(${JSON.stringify(endpoint)}) &&
      document.querySelector('.cred-keys [data-mono]').textContent==='••••••••' &&
      document.querySelector('.provider-form .preferences-secret-input input').type==='password' &&
      document.querySelector('.provider-form .preferences-secret-input input').value===''`)) throw new Error("Saved provider credentials were exposed or missing");
    const picker = ".provider-default button[aria-label=选择此供应商的默认模型]";
    await until(() => first.evaluate(`document.querySelector('${picker}')?.textContent==='fixture-model' &&
      !!document.querySelector('.provider-model-name[title=fixture-reasoning]')`));
    const connectionId = core.store.defaultConnection().id;
    const saved = core.store.connectionSecret(connectionId);
    if (saved?.apiKey !== "synthetic-catalog-key" || saved.endpoint !== endpoint) throw new Error("Provider did not retain the exact key and endpoint");

    // Saved credentials stay on Core. A 404 must fail visibly without exposing a
    // key to the renderer. Only an explicitly supplied key can use the native API.
    const refreshModels = "[...document.querySelectorAll('.provider-models-actions button')].find(el=>el.textContent==='获取模型').click()";
    await first.evaluate(`window.fixtureFetch=window.fetch; window.fixtureRequests=[];
      window.fetch=(url,options)=>{
        if(url!=='/api/models/list') return window.fixtureFetch(url,options);
        const body=JSON.parse(options.body);
        window.fixtureRequests.push(options.method==='POST' && Object.keys(body).length===1 && body.connectionId===${JSON.stringify(connectionId)});
        return Promise.resolve(new Response('{}',{status:404}));
      };true`);
    try {
      await first.evaluate(refreshModels);
      await until(() => first.evaluate("document.querySelector('.provider-models [role=alert]')?.innerText.includes('当前服务版本不支持这个功能')"));
      if (!await first.evaluate(`window.fixtureRequests.length>0 && window.fixtureRequests.every(Boolean) &&
        document.querySelector('.provider-form .preferences-secret-input input').value==='' &&
        !document.body.innerText.includes('synthetic-catalog-key') &&
        fetch('/api/state').then(async r=>r.ok && !(await r.text()).includes('synthetic-catalog-key'))`)) throw new Error("Saved-key discovery leaked credentials or sent more than connectionId");
      cases.push("saved-key-private-on-core-404");
      const nativeModels = await first.evaluate(`window.nex.listModels({provider:'openai',endpoint:${JSON.stringify(endpoint)},apiKey:'synthetic-catalog-key'})`);
      if (!nativeModels.models.includes("fixture-model") || !nativeModels.models.includes("fixture-reasoning")) throw new Error("Native model discovery failed");
      cases.push("native-model-discovery-in-settings");
    } finally {
      await first.evaluate("window.fetch=window.fixtureFetch;delete window.fixtureFetch;delete window.fixtureRequests;true");
    }
    await first.evaluate(refreshModels);
    await until(() => first.evaluate("!document.querySelector('.provider-models [role=alert]') && !document.querySelector('.provider-models-actions button').disabled && !!document.querySelector('.provider-model-name[title=fixture-reasoning]')"));
    await click(picker);
    await until(() => first.evaluate("document.querySelector('.provider-default [role=option][title=fixture-reasoning]')?.checkVisibility()"));
    await first.evaluate("document.querySelector('.provider-default .model-menu').focus()");
    await first.command("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
    await until(() => first.evaluate("!document.querySelector('.provider-default .model-menu')"));
    cases.push("saved-key-model-list-on-current-core");

    // Search is shown above eight models. Add custom IDs only after testing discovery.
    const models = ["fixture-model", "fixture-reasoning", ...Array.from({ length: 7 }, (_, i) => "custom-" + i)];
    core.store.saveModelVisibility({ connectionId, models, version: core.store.modelVisibility(connectionId).version });
    core.changed();
    await click('.provider-model-row button[aria-label="设为默认模型：fixture-reasoning"]');
    await until(() => first.evaluate(`document.querySelector('${picker}')?.textContent==='fixture-reasoning'`));
    await click(picker);
    await until(() => first.evaluate("document.querySelector('.provider-default .model-menu-search input')?.checkVisibility()"));
    await fill(".provider-default .model-menu-search input", "fixture-model");
    await click('.provider-default [role=option][title="fixture-model"]');
    await until(() => first.evaluate(`document.querySelector('${picker}')?.textContent==='fixture-model' && document.querySelector('.provider-model-row:has(.provider-tag.accent) .provider-model-name')?.textContent==='fixture-model'`));
    // A saved Key is never sent back to the renderer. Exercise navigation and
    // endpoint changes with an actual editable replacement draft.
    await click(".provider-form .cred-edit");
    const keyField = ".provider-form .preferences-secret-input input";
    await fill(keyField, "synthetic-replacement-key");
    await click('.provider-form button[aria-label="显示 API Key"]');
    await first.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(el=>el.textContent==='知识库').click()");
    await until(() => first.evaluate("document.querySelector('.preferences-panel:not([hidden])')?.getAttribute('aria-label')==='知识库'"));
    await openProviders();
    const draft = await first.evaluate(`(() => { const el=document.querySelector('${keyField}'); return { masked:el.type==='password', retained:el.value==='synthetic-replacement-key' }; })()`);
    check(draft.masked && draft.retained, "key-remasked-on-navigation", `Draft after navigation: masked=${draft.masked}, retained=${draft.retained}`);
    await fill(".provider-form input[type=url]", "https://other.example.test/v1");
    check(await first.evaluate(`document.querySelector('${keyField}').value===''`),
      "key-cleared-for-new-endpoint", "Endpoint change retained another provider's key");
    if (await first.evaluate("/个人工作空间|系统信息|高级设置|后端连接/.test(document.body.innerText)")) throw new Error("Removed descriptions remain visible");
  }
  const persisted = savedFiles();
  if (persisted.length === 0 || persisted.some((file) => readFileSync(file).includes(Buffer.from(" synthetic password ")))) throw new Error("Shell persisted a password");
  await first.evaluate("fetch('/api/bots',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({name:'独立后端联系人'})}).then(r=>r.json())");
  const cookie = (await first.command("Network.getAllCookies")).cookies.find((item) => item.name === "nex").value;
  await first.quit(); if (!(await fetch(core.origin + "/health")).ok) throw new Error("Shell exit stopped backend");
  const second = await launch(); await until(() => second.evaluate("document.querySelector('.contact-groups')?.textContent.includes('独立后端联系人')"));
  await until(() => second.evaluate("window.nex.deviceState().then(s=>s.connected)"));
  if ((await second.evaluate("window.nex.deviceState()")).deviceId !== firstDeviceId) throw new Error("Restart created duplicate device");
  cases.push("device-identity-survives-restart");
  cases.push("encrypted-login-storage", "shell-restart-restores-login", "client-exit-keeps-backend");
  // Desktop: settings open from the gear on the account row at the foot of the sidebar (no 我的 page).
  await second.evaluate("document.querySelector('.workspace-account-settings').click();true");
  await until(() => second.evaluate("[...document.querySelectorAll('.preferences-nav button')].some(button=>button.textContent==='设备')"));
  await second.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(button=>button.textContent==='设备').click();true");
  await until(() => second.evaluate("[...document.querySelectorAll('.nb-dev-card')].some(c=>c.textContent.includes('本机')&&c.textContent.includes('在线'))"));
  if (await second.evaluate("/生成配对令牌|文件读取|选择文件夹|终端与文件操作|开启所需能力/.test(document.querySelector('.ds-settings-page').textContent)")) throw new Error("Removed device controls remain");
  if (await second.evaluate("/暂停本机控制|恢复控制|已暂停/.test(document.querySelector('.ds-settings-page').textContent)")) throw new Error("Device pause controls remain");
  for (const [name, age] of [["示例笔记本", 0], ["示例 Mac", 180_000]]) {
    const transaction = core.identity.start({ account: "owner@example.test", name }, operator);
    const session = await core.identity.respond({ ...transaction, password: " synthetic password " }, operator);
    core.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", Date.now() - age, session.sessionId);
  }
  await until(() => second.evaluate("document.querySelector('.nb-client-list')?.textContent.includes('示例笔记本')"));
  if (!await second.evaluate("(()=>{const rows=[...document.querySelectorAll('.nb-client-row')];const mac=rows.find(r=>r.textContent.includes('示例 Mac')),book=rows.find(r=>r.textContent.includes('示例笔记本'));const current=[...document.querySelectorAll('.nb-dev-tag.is-brand')].filter(t=>t.textContent==='本机'||t.textContent==='当前设备').length;return rows.length===1&&!mac&&!!book&&book.textContent.includes('在线')&&current===1})()")) throw new Error("Login device list/presence/current marker mismatch");
  cases.push("login-device-list-presence-without-executor-records");
  await second.evaluate("document.activeElement?.blur();new Promise(resolve=>setTimeout(resolve,250))");
  await capture(second, "client-executor-verification", "devices-local-light.png");
  cases.push("local-device-settings-visible");
  for (const [name, file] of [["账号与登录设备", "settings-account-light.png"], ["模型", "settings-model-light.png"]]) {
    await second.evaluate(`[...document.querySelectorAll('.preferences-nav button')].find(button=>button.textContent===${JSON.stringify(name)}).click();true`);
    await until(() => second.evaluate(`document.querySelector('.preferences-panel:not([hidden])')?.getAttribute('aria-label')===${JSON.stringify(name)}`));
    if (await second.evaluate("/管理你的账号|管理个人身份|NexorAI 账号 · 已认证|移除不再使用|选择助手使用|通常以|密钥将加密|让助手在后续|将记忆来源|填写后端能够|模型调用与费用/.test(document.querySelector('.preferences-panel:not([hidden])').textContent)")) throw new Error("Removed settings copy remains");
    await second.evaluate("document.activeElement?.blur();new Promise(resolve=>setTimeout(resolve,250))");
    await capture(second, "client-executor-verification", file);
  }
  cases.push("minimal-settings-copy");
  await second.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(button=>button.textContent==='知识库').click();true");
  await until(() => second.evaluate("!!document.querySelector('input[name=personalMemoryEnabled]:not(:disabled)')"));
  await capture(second, "personal-client-mac", "shell-settings.png");
  await second.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(button=>button.textContent==='账号与登录设备').click();true");
  await second.evaluate("[...document.querySelectorAll('button')].find(button=>button.textContent==='退出登录').click();true");
  await until(() => second.evaluate("!!document.querySelector('.account-logout-modal[open]')"));
  await second.evaluate("[...document.querySelectorAll('.account-logout-modal button')].find(button=>button.textContent==='取消').click();true");
  if (!await second.evaluate("!!document.querySelector('.preferences-page')&&!document.querySelector('.account-logout-modal')")) throw new Error("Logout cancellation changed session");
  await second.evaluate("[...document.querySelectorAll('button')].find(button=>button.textContent==='退出登录').click();true");
  await until(() => second.evaluate("!!document.querySelector('.account-logout-modal[open]')"));
  await second.evaluate("document.querySelector('.account-logout-modal .primary').click();true");
  await until(() => second.evaluate("!!document.querySelector('#connection')&&!document.querySelector('.workspace-brand')"));
  if (second.webLoginFrames) throw new Error("Logout flashed a second login form");
  await new Promise(resolve => setTimeout(resolve, 31_000));
  if (!await second.evaluate("!!document.querySelector('#connection')&&document.querySelector('h1').textContent==='登录或注册 NexBot'")) throw new Error("Idle login changed after refresh interval");
  cases.push("styled-logout-cancel-confirm", "no-intermediate-web-login", "idle-login-stable-after-refresh-interval");
  if (savedFiles().length > 0 || (await fetch(core.origin + "/api/state", { headers: { Authorization: "Bearer " + cookie } })).status !== 401) throw new Error("Logout retained access");
  await second.quit(); cases.push("unified-memory-settings-visible", "logout-clears-shell-and-Core-session");
  const third = await launch(); await until(() => third.evaluate("!!document.querySelector('#connection')")); await login(third, " synthetic password "); await until(() => third.evaluate("document.querySelector('.contact-groups')?.textContent.includes('独立后端联系人')"));
  await third.evaluate("fetch('/api/auth/logout',{method:'POST',headers:{'Content-Type':'application/json'},body:'{}'}).then(response=>{if(!response.ok)throw new Error('Fixture logout failed: '+response.status)})").catch(error => { if (!/Inspected target navigated|Execution context was destroyed/.test(error.message)) throw error; });
  // A just-authenticated client reuses its status for one minute. Allow that
  // window to expire before simulating the user returning to the revoked session.
  await new Promise(resolve => setTimeout(resolve, 61_000));
  await third.command("Page.bringToFront");
  // A fully occluded Windows session can still report hidden after bringToFront.
  await third.command("Emulation.setFocusEmulationEnabled", { enabled: true });
  await until(() => third.evaluate("document.visibilityState==='visible'"));
  await third.evaluate("document.dispatchEvent(new Event('visibilitychange'))").catch(error => { if (!/Inspected target navigated|Execution context was destroyed/.test(error.message)) throw error; });
  await until(() => third.evaluate("!!document.querySelector('#connection')&&document.querySelector('h1').textContent==='登录或注册 NexBot'"));
  if (third.webLoginFrames || savedFiles().length > 0) throw new Error("Expired session showed web login or kept saved login");
  cases.push("active-session-expiry-uses-canonical-login");
  await login(third, " synthetic password "); await until(() => third.evaluate("!!document.querySelector('.workspace-brand')")); await third.quit();
  const port = Number(new URL(core.origin).port); await core.close();
  for (const session of provider.sessions.values()) session.active = false;
  core = await createPersonalApp({ dir: path.join(root, "core"), key, port, token: "synthetic-bootstrap", uiDir: path.resolve(process.argv.find(arg => arg.startsWith("--ui-dir="))?.slice(9) ?? "dist-personal/server/ui"), userServiceSecret: coreSecret, identity: { fixtureOrigin: provider.origin } });
  const fourth = await launch(); await until(async () => savedFiles().length === 0 && await fourth.evaluate("!!document.querySelector('body.ready #checking[hidden]') && !!document.querySelector('#connection:not([hidden])') && !document.querySelector('.workspace-brand')"));
  if (savedFiles().length > 0) throw new Error("Invalid resumed token retained"); await fourth.quit();
  for (const file of ["personal-os", "core.db", "memory"]) if (existsSync(path.join(profile, file))) throw new Error("Thin shell created backend state: " + file);
  cases.push("relogin-preserves-backend-data", "upstream-revocation-on-restart", "no-local-Agent-or-Core-database");
  if (accountWorkspaces) {
    const fifth = await launch(); await until(() => fifth.evaluate("!!document.querySelector('#connection')"));
    await login(fifth, " synthetic password ", "other@example.test");
    await until(() => fifth.evaluate("!!document.querySelector('.workspace-brand')"));
    await until(() => fifth.evaluate("window.nex.deviceState().then(s=>s.connected)"));
    if ((await fifth.evaluate("window.nex.deviceState()")).deviceId === firstDeviceId) throw new Error("Device binding leaked across accounts");
    if (await fifth.evaluate("document.querySelector('.contact-groups').textContent.includes('独立后端联系人')")) throw new Error("New account inherited previous owner's contacts");
    // The workspace defers live updates while the Windows window is occluded.
    await fifth.command("Emulation.setFocusEmulationEnabled", { enabled: true });
    await until(() => fifth.evaluate("document.visibilityState==='visible'"));
    await fifth.evaluate("fetch('/api/bots',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({name:'第二账号私有联系人'})}).then(r=>{if(!r.ok)throw new Error('Fixture bot creation failed: '+r.status);return r.json()})");
    await until(() => fifth.evaluate("document.querySelector('.contact-groups').textContent.includes('第二账号私有联系人')"));
    await fifth.quit();
    const sixth = await launch();
    await until(() => sixth.evaluate("document.querySelector('.contact-groups')?.textContent.includes('第二账号私有联系人')"));
    await sixth.evaluate("document.querySelector('.workspace-account-settings').click();true");
    await until(() => sixth.evaluate("!!document.querySelector('.preferences-nav')"));
    await sixth.evaluate("[...document.querySelectorAll('.preferences-nav button')].find(button=>button.textContent==='账号与登录设备').click()");
    await until(() => sixth.evaluate("document.querySelector('.preferences-account .ds-account-actions button')?.checkVisibility()"));
    await sixth.evaluate("[...document.querySelectorAll('.preferences-account button')].find(button=>button.textContent==='退出登录').click()");
    await until(() => sixth.evaluate("!!document.querySelector('.account-logout-modal[open]')"));
    await sixth.evaluate("document.querySelector('.account-logout-modal .primary').click();true");
    await until(() => sixth.evaluate("!!document.querySelector('#connection')"));
    await login(sixth, " synthetic password ");
    await until(() => sixth.evaluate("document.querySelector('.contact-groups')?.textContent.includes('独立后端联系人')"));
    if (await sixth.evaluate("document.querySelector('.contact-groups').textContent.includes('第二账号私有联系人')")) throw new Error("Switching accounts leaked contacts");
    await sixth.quit();
    cases.push("new-account-empty-workspace", "second-account-restart", "account-switch-isolation", "legacy-owner-contacts-preserved");
  }
  if (failures.length) throw new Error(failures.join(" | "));
} catch (error) {
  console.error("Completed shell checks:", cases, "instances:", instances.length);
  throw error;
} finally {
  for (const instance of instances) { instance.ws?.close(); if (!instance.exited) { instance.child.kill("SIGTERM"); await until(() => instance.exited).catch(() => instance.child.kill("SIGKILL")); } }
  await core.close();
  await provider.close();
  await catalogModel.close();
  stopFixtureRuntimes();
  removeFixtureDirectory();
}
function removeFixtureDirectory() {
  try { rmSync(root, { recursive: true, force: true, maxRetries: 2, retryDelay: 200 }); }
  catch (error) {
    if (!["EBUSY", "EPERM", "ENOTEMPTY", "EACCES"].includes(error.code)) throw error;
    console.warn("Locked fixture retained:", root, error.code);
  }
}
console.log(JSON.stringify({ passed: true, cases, packaged: !!executable, accountWorkspaces }));
