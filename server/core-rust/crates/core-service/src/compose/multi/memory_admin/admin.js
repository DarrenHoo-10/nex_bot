// Served from the private operator listener. Nothing is stored in browser storage.
const el = id => document.getElementById(id);
const write = (id, value) => { el(id).textContent = value; };
const fmt = new Intl.NumberFormat("zh-CN");
const numeric = ["calls", "inputTokens", "outputTokens", "cacheReadTokens",
  "cacheWriteTokens", "unknownCalls", "failedCalls", "pendingCalls"];
const pageSize = 20;
let access = "";
let current = null;
let page = 0;
let generation = 0;
let busy = false;

function notify(message, error = false) {
  write("notice", message);
  el("notice").dataset.error = String(error);
  el("notice").hidden = !message;
}

function logout() {
  generation++;
  access = "";
  current = null;
  page = 0;
  el("workspace").hidden = true;
  el("logout").hidden = true;
  el("login").hidden = false;
  el("access").value = "";
  el("entries").replaceChildren();
  el("profile").replaceChildren();
  el("search").value = "";
  el("meter").value = 0;
  el("enabled").checked = false;
  for (const id of ["tokens","input","output","calls","unknown","pending","failed","updated","count","partial","state"]) write(id, "");
  notify("");
  setBusy(false);
  el("access").focus();
}

function dirty() {
  return current && (el("enabled").checked !== current.config.enabled ||
    el("profile").value !== (current.config.profileId || ""));
}

function setBusy(on) {
  busy = on;
  const empty = !current?.profiles.length;
  el("days").disabled = on || !!dirty();
  el("refresh").disabled = on;
  el("login").querySelector("button").disabled = on;
  el("profile").disabled = on || empty;
  el("enabled").disabled = on || (empty && !current?.config.enabled);
  el("save").disabled = on || !dirty() || (el("enabled").checked && !el("profile").value);
}

function filtered() {
  const needle = el("search").value.trim().toLowerCase();
  return current.rows.filter(r => [r.workspaceId, r.model, r.profileId].some(k => k.toLowerCase().includes(needle)));
}

function renderTable() {
  const rows = filtered();
  const pages = Math.max(1, Math.ceil(rows.length / pageSize));
  page = Math.max(0, Math.min(page, pages - 1));
  const body = el("entries");
  body.replaceChildren();
  for (const item of rows.slice(page * pageSize, (page + 1) * pageSize)) {
    const tr = body.insertRow();
    tr.insertCell().textContent = item.workspaceId;
    const model = tr.insertCell();
    model.textContent = item.model;
    const detail = document.createElement("span");
    detail.className = "sub";
    detail.textContent = item.profileId + " · v" + item.profileVersion;
    model.append(detail);
    for (const field of numeric) tr.insertCell().textContent = fmt.format(item[field]);
  }
  el("empty").hidden = rows.length > 0;
  write("empty", current.rows.length ? "没有匹配的工作区或模型" : "该时段暂无平台用量");
  el("download").disabled = !rows.length;
  el("prev").disabled = !page;
  el("next").disabled = page >= pages - 1;
  write("page", (page + 1) + " / " + pages);
  write("count", new Set(rows.map(r => r.workspaceId)).size + " 个工作区 · " + rows.length + " 条记录");
}

function render(data) {
  const { config, profiles, rows, incompleteWorkspaces } = data;
  if (!Array.isArray(rows) || !Array.isArray(profiles) ||
      !Number.isSafeInteger(incompleteWorkspaces) || incompleteWorkspaces < 0 ||
      typeof config.enabled !== "boolean" || !Number.isSafeInteger(config.version) ||
      !Number.isSafeInteger(data.start) || !Number.isSafeInteger(data.end) ||
      rows.some(r => typeof r.model !== "string" || typeof r.workspaceId !== "string" ||
        typeof r.profileId !== "string" || !Number.isSafeInteger(r.profileVersion) ||
        numeric.some(k => !Number.isSafeInteger(r[k]) || r[k] < 0))) {
    throw new Error("管理数据格式异常，请核对服务版本");
  }
  const sums = Object.fromEntries(numeric.map(k => [k, rows.reduce((s, r) => s + r[k], 0)]));
  const total = sums.inputTokens + sums.outputTokens;
  if (!Number.isSafeInteger(total)) throw new Error("用量超出显示范围，请缩小时间范围");
  rows.sort((a,b) => (b.inputTokens+b.outputTokens) - (a.inputTokens+a.outputTokens));
  current = data;
  page = 0;
  const select = el("profile");
  select.replaceChildren();
  const available = profiles.some(p => p.id === config.profileId);
  if (!available) select.add(new Option(profiles.length ? "选择可用模型" : "未配置可用模型", ""));
  for (const p of profiles) select.add(new Option([p.label, p.model].filter(Boolean).join(" · "), p.id));
  select.value = available ? config.profileId : "";
  el("enabled").checked = config.enabled;
  write("state", !config.enabled ? "已停用" : available ? "使用中" : "配置不可用");
  el("state").dataset.active = String(config.enabled && available);
  write("updated", "统计至 " + new Date(data.end).toLocaleString("zh-CN",{hour12:false}));
  write("tokens", fmt.format(total));
  write("input", fmt.format(sums.inputTokens));
  write("output", fmt.format(sums.outputTokens));
  el("meter").hidden = !total;
  el("meter").value = total ? sums.inputTokens / total : 0;
  for (const id of ["calls", "failed", "unknown", "pending"]) {
    write(id, fmt.format(sums[id === "calls" ? id : id + "Calls"]));
  }
  el("unknown").dataset.active = String(sums.unknownCalls > 0);
  el("partial").hidden = !incompleteWorkspaces;
  write("partial", incompleteWorkspaces + " 个工作区的用量暂时无法获取，当前合计和导出仅含已返回的数据。");
  el("workspace").hidden = false;
  el("logout").hidden = false;
  el("login").hidden = true;
  renderTable();
}

async function request(path, body) {
  const res = await fetch("/memory-admin/api/" + path, {
    method: body ? "PUT" : "GET",
    credentials: "omit", cache: "no-store", redirect: "error",
    headers: { "Authorization": "Bearer " + access, ...(body ? { "Content-Type": "application/json" } : {}) },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(20000),
  });
  if (res.status === 403 || res.status === 401) throw new Error("拒绝访问，请检查管理员令牌");
  if (res.status === 409) throw new Error("配置已变化，请刷新后再保存");
  if (!res.ok) throw new Error("管理请求失败（" + res.status + "）");
  if (!body) return res.json();
}

async function load(settings) {
  if (busy || !access) return;
  const seq = ++generation;
  let saved = false;
  setBusy(true);
  notify(settings ? "正在保存…" : "正在读取…");
  try {
    if (settings) {
      await request("config", settings);
      saved = true;
      if (seq !== generation) return;
    }
    const data = await request("overview?days=" + el("days").value);
    if (seq !== generation) return;
    render(data);
    current.days = el("days").value;
    notify(saved ? "设置已保存" : "");
  } catch (e) {
    if (seq !== generation) return;
    if (current) el("days").value = current.days;
    if (!current || e.message?.includes("拒绝访问")) logout();
    const reason = e.name === "Error" ? e.message : "连接失败，请刷新核对";
    notify((saved ? "设置已保存，用量未刷新。" : "") + reason, true);
  } finally {
    if (seq === generation) setBusy(false);
  }
}

el("login").addEventListener("submit", event => {
  event.preventDefault();
  if (busy) return;
  access = el("access").value.trim();
  el("access").value = "";
  if (access) void load();
  else notify("请输入管理员令牌", true);
});
el("config").addEventListener("submit", event => {
  event.preventDefault();
  if (!current || !dirty() || busy) return;
  void load({ enabled: el("enabled").checked, profileId: el("profile").value || null, version: current.config.version });
});
for (const id of ["profile", "enabled"]) el(id).addEventListener("change", () => setBusy(busy));
el("days").addEventListener("change", () => { void load(); });
el("refresh").addEventListener("click", () => { void load(); });
el("search").addEventListener("input", () => { page = 0; renderTable(); });
el("prev").addEventListener("click", () => { page--; renderTable(); });
el("next").addEventListener("click", () => { page++; renderTable(); });
el("logout").addEventListener("click", logout);
window.addEventListener("pagehide", logout);
el("download").addEventListener("click", () => {
  if (!current) return;
  const quote = value => {
    const s = String(value);
    return '"' + (/^\s*[=+@-]/.test(s) ? "'" : "") + s.replaceAll('"','""') + '"';
  };
  const fields = ["workspaceId", "model", "profileId", "profileVersion", ...numeric];
  const coverage = [new Date(current.start).toISOString(), new Date(current.end).toISOString(), current.incompleteWorkspaces];
  const lines = [
    [...fields, "startUtc", "endUtcExclusive", "incompleteWorkspaces"].join(","),
    ...filtered().map(r => [...fields.map(f => r[f]), ...coverage].map(quote).join(",")),
  ];
  const url = URL.createObjectURL(new Blob(["\uFEFF" + lines.join("\r\n")],{type:"text/csv;charset=utf-8"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = "nexbot-memory-" + current.days + "d" + (current.incompleteWorkspaces ? "-partial" : "") + ".csv";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
});
