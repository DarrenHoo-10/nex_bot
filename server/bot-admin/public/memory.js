import { adminRequest } from "./api.js";

const el = id => document.getElementById(id);
const write = (id, value) => { el(id).textContent = value; };
const fmt = new Intl.NumberFormat("zh-CN");
const numeric = ["calls", "inputTokens", "outputTokens", "cacheReadTokens",
  "cacheWriteTokens", "unknownCalls", "failedCalls", "pendingCalls"];
const pageSize = 20;
let request;
let timer;
let current = null;
let page = 0;
let generation = 0;
let busy = false;

function notify(message, error = false) {
  write("notice", message);
  el("notice").dataset.error = String(error);
  el("notice").hidden = !message;
}

export function clearMemory() {
  generation++;
  clearTimeout(timer);
  request?.abort();
  current = null;
  page = 0;
  el("memoryData").hidden = true;
  el("entries").replaceChildren();
  el("profile").replaceChildren();
  el("memorySearch").value = "";
  write("usage-title","平台记忆用量");
  el("meter").value = 0;
  el("enabled").checked = false;
  for (const id of ["tokens","input","output","calls","unknown","pending","failed","updated","count","partial","state"]) write(id, "");
  setBusy(false);
}

function accountName(item) {
  return item.name || (item.handle ? "@" + item.handle : "未匹配用户 " + item.account);
}

function dirty() {
  return current && (el("enabled").checked !== current.config.enabled ||
    el("profile").value !== (current.config.profileId || ""));
}

function setBusy(on) {
  busy = on;
  const empty = !current?.profiles.length;
  el("days").disabled = on || !!dirty();
  el("refresh").disabled = on || !!dirty();
  el("reset").disabled = on || !dirty();
  el("profile").disabled = on || empty;
  el("enabled").disabled = on || (empty && !current?.config.enabled);
  el("save").disabled = on || !dirty() || (el("enabled").checked && !current?.profiles.some(p => p.id === el("profile").value));
}

function filtered() {
  const needle = el("memorySearch").value.trim().toLowerCase();
  if (needle.startsWith("@")) return current.rows.filter(r => r.handle && r.handle.toLowerCase() === needle.slice(1));
  return current.rows.filter(r => [accountName(r), r.handle, r.model, r.profileId].some(k => k.toLowerCase().includes(needle)));
}

function renderTable() {
  if (!current) return;
  const rows = filtered();
  const filter = el("memorySearch").value.trim();
  write("usage-title", filter ? "记忆用量 · " + filter : "平台记忆用量");
  el("clearFilter").hidden = !filter;
  const sums = Object.fromEntries(numeric.map(k => [k, rows.reduce((s, r) => s + r[k], 0)]));
  const total = sums.inputTokens + sums.outputTokens;
  if (!Number.isSafeInteger(total)) throw new Error("用量超出显示范围，请缩小时间范围");
  write("tokens", fmt.format(total));
  write("input", fmt.format(sums.inputTokens));
  write("output", fmt.format(sums.outputTokens));
  el("meter").hidden = !total;
  el("meter").value = total ? sums.inputTokens / total : 0;
  for (const id of ["calls", "failed", "unknown", "pending"]) {
    write(id, fmt.format(sums[id === "calls" ? id : id + "Calls"]));
  }
  el("unknown").dataset.active = String(sums.unknownCalls > 0);
  const pages = Math.max(1, Math.ceil(rows.length / pageSize));
  page = Math.max(0, Math.min(page, pages - 1));
  const body = el("entries");
  body.replaceChildren();
  for (const item of rows.slice(page * pageSize, (page + 1) * pageSize)) {
    const tr = body.insertRow();
    const user = tr.insertCell();
    user.textContent = accountName(item);
    if (item.name && item.handle) {
      const handle = document.createElement("span");
      handle.className = "sub";
      handle.textContent = "@" + item.handle;
      user.append(handle);
    }
    const model = tr.insertCell();
    model.textContent = item.model;
    const detail = document.createElement("span");
    detail.className = "sub";
    detail.textContent = item.profileId + " · v" + item.profileVersion;
    model.append(detail);
    for (const field of numeric) tr.insertCell().textContent = fmt.format(item[field]);
  }
  el("empty").hidden = rows.length > 0;
  write("empty", current.rows.length ? "没有匹配的用户或模型" : "该时段暂无平台用量");
  el("download").disabled = !rows.length;
  el("prev").disabled = !page;
  el("next").disabled = page >= pages - 1;
  write("page", (page + 1) + " / " + pages);
  write("count", new Set(rows.map(r => r.account)).size + " 个用户 · " + rows.length + " 条记录");
}

function render(data, preservePage) {
  const { config, profiles, rows, incompleteWorkspaces } = data;
  if (!Array.isArray(rows) || !Array.isArray(profiles) ||
      !Number.isSafeInteger(incompleteWorkspaces) || incompleteWorkspaces < 0 ||
      typeof config.enabled !== "boolean" || !Number.isSafeInteger(config.version) ||
      !Number.isSafeInteger(data.start) || !Number.isSafeInteger(data.end) ||
      rows.some(r => typeof r.model !== "string" || !Number.isSafeInteger(r.account) || typeof r.handle !== "string" || typeof r.name !== "string" ||
        typeof r.profileId !== "string" || !Number.isSafeInteger(r.profileVersion) ||
        numeric.some(k => !Number.isSafeInteger(r[k]) || r[k] < 0))) {
    throw new Error("管理数据格式异常，请核对服务版本");
  }
  rows.sort((a,b) => (b.inputTokens+b.outputTokens) - (a.inputTokens+a.outputTokens));
  current = data;
  if (!preservePage) page = 0;
  const select = el("profile");
  select.replaceChildren();
  const available = profiles.some(p => p.id === config.profileId);
  select.add(new Option(profiles.length ? "选择可用模型" : "未配置可用模型", ""));
  for (const p of profiles) select.add(new Option([p.label, p.provider, p.model].filter(Boolean).join(" · "), p.id));
  select.value = available ? config.profileId : "";
  el("enabled").checked = config.enabled;
  if (!available && config.profileId) {
    select.add(new Option("当前模型已移除", config.profileId));
    select.value = config.profileId;
  }
  write("state", !profiles.length ? "未配置" : !config.enabled ? "已停用" : available ? "使用中" : "配置不可用");
  el("state").dataset.active = String(config.enabled && available);
  write("updated", "统计至 " + new Date(data.end).toLocaleString("zh-CN",{hour12:false,timeZone:"Asia/Shanghai"})+" 北京时间");
  const warnings = [];
  if (incompleteWorkspaces) warnings.push(incompleteWorkspaces+" 个工作区数据暂缺，合计和导出只包含已返回的记录。");
  if (data.unmatchedAccounts) warnings.push(data.unmatchedAccounts+" 个工作区未匹配到账号，已保留用量。");
  el("partial").hidden = !warnings.length;
  write("partial", warnings.join(" "));
  el("memoryData").hidden = false;
  renderTable();
}

function failureMessage(e, saving) {
  if (e.status === 409) return "管理员已更新配置，请刷新后重试";
  if (e.status === 400 || e.status === 422) return "模型配置无效，请刷新后重新选择";
  if (e.status === 429) return "当前查询较多，请稍后刷新";
  return saving ? "未确认保存结果，请刷新核对" : "记忆模型服务暂不可用，请稍后刷新";
}

async function load(choice, automatic = false) {
  if (busy || document.hidden || el("memory").hidden) return;
  clearTimeout(timer);
  const seq = ++generation;
  request = new AbortController();
  const signal = request.signal;
  const days = el("days").value;
  let saved = false;
  if (!automatic) {
    setBusy(true);
    notify(choice ? "正在保存…" : "正在读取…");
  }
  try {
    if (choice) {
      // Do not replay writes on navigation, a stale version or a timeout.
      await adminRequest("memory/config",{choice});
      if (generation!==seq) return;
      saved = true;
    }
    const data = await adminRequest("memory/overview?days="+days,{signal});
    if (generation!==seq) return;
    if (automatic && dirty()) {
      if (data.config.version!==current.config.version) notify("配置已变化，请撤销未保存的修改后刷新",true);
      return;
    }
    render(data,automatic);
    current.days=days;
    notify(saved ? "设置已保存" : "");
  } catch (e) {
    if (generation!==seq) return;
    if (current) el("days").value=current.days;
    if (saved || choice || !current) {
      current=null;
      el("memoryData").hidden=true;
    }
    notify((saved ? "已保存，暂时无法读取最新用量。" : "") + failureMessage(e,!!choice && !saved),true);
  } finally {
    if (seq===generation) {
      setBusy(false);
      timer=setTimeout(()=>{ void load(undefined,true); },60_000);
    }
  }
}

export function showMemory(account) {
  if (account) {
    el("memorySearch").value="@"+account.handle;
    el("days").value=account.days;
  }
  return load();
}
el("clearFilter").onclick = () => {
  el("memorySearch").value="";
  page=0;
  renderTable();
};

el("reset").onclick = () => {
  if (busy || !current) return;
  render(current,true);
  setBusy(false);
  void load();
};
el("config").addEventListener("submit", event => {
  event.preventDefault();
  if (!current || !dirty() || busy) return;
  const profileId = current.profiles.find(p => p.id === el("profile").value)?.id ?? null;
  if (el("enabled").checked && !profileId) return;
  void load({enabled:el("enabled").checked, profileId, version:current.config.version});
});
for (const id of ["profile", "enabled"]) el(id).addEventListener("change", () => setBusy(busy));
el("days").addEventListener("change", () => { void load(); });
el("refresh").addEventListener("click", () => { void load(); });
el("memorySearch").addEventListener("input", () => { page = 0; renderTable(); });
el("prev").addEventListener("click", () => { page--; renderTable(); });
el("next").addEventListener("click", () => { page++; renderTable(); });
el("download").addEventListener("click", () => {
  if (!current || busy) return;
  const quote = value => {
    const s = String(value);
    return '"' + (/^\s*[=+@-]/.test(s) ? "'" : "") + s.replaceAll('"','""') + '"';
  };
  const fields = ["name", "handle", "model", "profileId", "profileVersion", ...numeric];
  const coverage = [new Date(current.start).toISOString(), new Date(current.end).toISOString(), current.incompleteWorkspaces, current.unmatchedAccounts];
  const lines = [
    [...fields, "startUtc", "endUtcExclusive", "incompleteWorkspaces", "unmatchedAccounts"].join(","),
    ...filtered().map(r => [...fields.map(f => f==="name" ? accountName(r) : r[f]), ...coverage].map(quote).join(",")),
  ];
  const url = URL.createObjectURL(new Blob(["\uFEFF" + lines.join("\r\n")],{type:"text/csv;charset=utf-8"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = "nexbot-memory-" + current.days + "d" + (current.incompleteWorkspaces ? "-partial" : "") + ".csv";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
});
