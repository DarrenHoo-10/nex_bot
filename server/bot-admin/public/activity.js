import { adminRequest } from "./api.js";

const byId = id => document.getElementById(id);
const show = (id, v) => { byId(id).textContent = String(v); };
const fmt = n => n.toLocaleString("zh-CN");
const perUser = d => d.active ? (d.sessions / d.active).toFixed(1) : "—";
const chinaTime = n => new Date(n + 28800000).toISOString();
const labels = {active:"日活用户", sessions:"活跃会话", messages:"用户消息"};
const dayMs = 86400000;
const palette = ["#0a7967", "#658bc3", "#dfad55"];
let report = null;
let audience = "all";
let period = 29;
let metric = "active";
let expanded = false;
const fullDate = i => chinaTime(report.start + i * dayMs).slice(0,10);
const shortDate = i => fullDate(i).slice(5).replace("-","/");
const rows = () => report[audience][byId("includeInferred").checked ? "inclusive" : "confirmed"];
const svgNode = (parent, name, attributes, text) => {
  const n = document.createElementNS("http://www.w3.org/2000/svg", name);
  for (const [k,v] of Object.entries(attributes)) n.setAttribute(k, String(v));
  if (text !== undefined) n.textContent = String(text);
  parent.appendChild(n);
  return n;
};

function breakdown(day) {
  const bar = byId("channelBar");
  const legend = byId("channelLegend");
  bar.replaceChildren();
  legend.replaceChildren();
  let x = 0;
  [day.agent, day.bot, day.group].forEach((n,i) => {
    const width = day.sessions ? n * 100 / day.sessions : 0;
    if (width > 0) svgNode(bar, "rect", { x, y:0, width, height:3, fill:palette[i] });
    x += width;
    const item = document.createElement("span");
    const dot = svgNode(item, "svg", { width:9, height:9, "aria-hidden":true });
    svgNode(dot,"circle",{ cx:4.5,cy:4.5,r:4.5,fill:palette[i] });
    item.append(["Agent", "Bot", "群聊"][i] + "  " + fmt(n));
    legend.append(item);
  });
}

const plot = byId("trendPlot");
let focusDay = 29;
let highlight = () => {};
function chart() {
  if (!report || !plot.clientWidth) return;
  const values = rows().slice(0,30).map(d => d[metric]);
  const W = plot.clientWidth;
  const H = plot.clientHeight;
  const left = W < 500 ? 31 : 42;
  const right = W - 20;
  const bottom = H - 28;
  const top = 15;
  const peak = Math.max(...values);
  const step = Math.max(1, Math.ceil(peak / 4));
  const x = i => left + (right - left) * i / 29;
  const y = v => bottom - (bottom - top) * v / (4 * step);
  plot.setAttribute("viewBox", "0 0 " + W + " " + H);
  plot.replaceChildren();
  const gradient = svgNode(svgNode(plot,"defs",{}), "linearGradient", {id:"trendArea",x1:0,y1:0,x2:0,y2:1});
  for (const [offset,alpha] of [[0,.18],[1,.015]]) {
    svgNode(gradient,"stop",{offset,"stop-color":"#09806c","stop-opacity":alpha});
  }
  const font = {fill:"#60767a","font-size":11};
  for (let i=0; i<=4; i++) {
    const height = y(i*step);
    svgNode(plot,"line",{x1:left, x2:right,y1:height,y2:height,stroke:"#dce6e7","stroke-dasharray":i?"3 4":"none"});
    svgNode(plot,"text",{...font,x:left-9,y:height+4,"text-anchor":"end"},fmt(i*step));
  }
  for (const i of (W < 500 ? [0,10,20,29] : [0,5,10,15,20,25,29])) {
    svgNode(plot,"text",{...font,x:x(i),y:H-6,"text-anchor":"middle"},shortDate(i));
  }
  const points = values.map((v,i) => x(i) + "," + y(v)).join(" ");
  svgNode(plot,"polygon",{points:left+","+bottom+" "+points+" "+right+","+bottom, fill:"url(#trendArea)"});
  svgNode(plot,"polyline",{points,stroke:"#087666","stroke-width":2.5,"stroke-linejoin":"round",fill:"none"});
  const cursor = svgNode(plot,"line",{y1:top,y2:bottom,stroke:"#628c86","stroke-dasharray":"4 3"});
  const dot = svgNode(plot,"circle",{r:5.5,fill:"#087666",stroke:"white","stroke-width":2});
  show("peak", "峰值 " + fmt(peak) + (peak ? " · " + shortDate(values.indexOf(peak)) : ""));
  highlight = i => {
    focusDay = Math.min(29,Math.max(0,i));
    cursor.setAttribute("x1",x(focusDay));
    cursor.setAttribute("x2",x(focusDay));
    dot.setAttribute("cx",x(focusDay));
    dot.setAttribute("cy",y(values[focusDay]));
    show("detail",shortDate(focusDay) + (focusDay===29 ? " 今天" : "") + "   ·   " + labels[metric] + "  " + fmt(values[focusDay]));
  };
  highlight(focusDay);
  plot.onpointermove = plot.onpointerdown = event => {
    const px = event.clientX - plot.getBoundingClientRect().left;
    highlight(Math.round((px-left)*29/(right-left)));
  };
}
plot.onkeydown = e => {
  if (e.key==="ArrowLeft" || e.key==="ArrowRight") {
    e.preventDefault();
    highlight(focusDay + (e.key==="ArrowLeft" ? -1 : 1));
  }
};
plot.onpointerleave = e => { if (e.pointerType==="mouse") highlight(29); };
new ResizeObserver(chart).observe(plot);

function tableData() {
  return rows().slice(0,30).map((d,i) => [fullDate(i),d.active,d.firstLogin,d.sessions,d.agent,d.bot,d.group,d.messages,perUser(d)]).reverse();
}
function table() {
  const body = byId("dailyRows");
  body.replaceChildren();
  for (const cells of tableData().slice(0,expanded?30:7)) {
    const tr = body.insertRow();
    for (const value of cells) tr.insertCell().textContent = typeof value==="number" ? fmt(value) : value;
  }
  show("rangeText",fullDate(expanded?0:23)+" 至 "+fullDate(29));
  show("moreDays",expanded?"收起":"展开 30 天");
}

function render() {
  if (!report) return;
  const scope = report[audience];
  directory();
  const data = rows();
  const day = data[period];
  const alerts = [];
  if (scope.missing) alerts.push("有 " + scope.missing + " 个账号缺少工作区数据，活跃指标可能偏低。");
  if (Date.now()-report.asOf>15*60_000) alerts.push("数据已超过 15 分钟未更新。");
  if (byId("includeInferred").checked) alerts.push("已计入推算消息。活跃用户与会话数可能包含估算值。");
  byId("coverage").hidden = !alerts.length;
  show("coverage", alerts.join(" "));
  show("reportTime", "截至 " + chinaTime(report.asOf).slice(0,16).replace("T"," ") + " 北京时间");
  show("accounts",fmt(scope.accounts));
  show("composition",audience==="all" ? "外部 "+fmt(report.external.accounts)+" · 内部 "+fmt(report.internal.accounts) :
    (audience==="external"?"外部":"内部")+"账号");
  for (const [i,id,shareId] of [[29,"dau","dauShare"],[30,"wau","weekShare"],[31,"mau","monthShare"]]) {
    show(id,fmt(data[i].active));
    show(shareId,scope.accounts ? "占有效账号 " + (100*data[i].active/scope.accounts).toFixed(1)+"%" : "—");
  }
  for (const name of ["sessions","messages","firstLogin"]) show(name,fmt(day[name]));
  show("perUser",perUser(day));
  const inferred = byId("includeInferred").checked;
  show("inferenceNote",fmt(day.active)+" 位活跃用户" + (day.inferred ? " · "+(inferred?"已含":"未含")+"推算消息 "+fmt(day.inferred)+" 条" : " · 会话按所选周期去重"));
  show("inferenceCount","近 30 天有 " + fmt(data[31].inferred) + " 条历史消息缺少操作回执");
  breakdown(day);
  chart();
  table();
}

function segment(id, update) {
  const root = byId(id);
  for (const btn of root.querySelectorAll("button")) {
    btn.onclick = () => {
      for (const b of root.querySelectorAll("button")) b.setAttribute("aria-pressed",String(b===btn));
      update(btn.dataset.key);
      render();
    };
  }
}
segment("audience", value => { audience = value; userPage = 0; });
segment("period", value => { period = Number(value); userPage = 0; });
segment("trendMetric", value => { metric = value; });
byId("includeInferred").onchange = render;
byId("moreDays").onclick = () => { if (report) { expanded=!expanded; table(); } };
byId("activityCSV").onclick = () => {
  if (!report) return;
  const head = ["日期","日活用户","首次登录","活跃会话","Agent","Bot","群聊","用户消息","人均会话","推算候选消息","含推算","缺失账号","北京时间快照"];
  const inc = byId("includeInferred").checked;
  const lines = tableData().map((r,i)=>[...r, rows()[29-i].inferred, Number(inc),report[audience].missing,chinaTime(report.asOf).slice(0,19)]);
  const url = URL.createObjectURL(new Blob(["\uFEFF"+[head,...lines].map(r=>r.join(",")).join("\r\n")], {type:"text/csv;charset=utf-8"}));
  const a = document.createElement("a");
  a.href=url;
  a.download="nexbot-activity-"+audience+"-"+fullDate(29)+(inc?"-estimated":"")+".csv";
  a.click();
  setTimeout(()=>URL.revokeObjectURL(url),1000);
};
function setReport(data) {
  if (!data) {
    report = null;
    highlight = () => {};
    plot.onpointermove = plot.onpointerdown = null;
    byId("analytics").hidden = true;
    byId("coverage").hidden = true;
    byId("dailyRows").replaceChildren();
    byId("userRows").replaceChildren();
    show("userCount","");
    byId("search").value="";
    byId("userFilter").value="any";
    plot.replaceChildren();
    byId("channelLegend").replaceChildren();
    byId("channelBar").replaceChildren();
    for (const n of byId("activity").querySelectorAll("strong,small,#detail,#peak,#inferenceNote,#inferenceCount,#coverage,#rangeText,#reportTime")) n.textContent="";
    byId("includeInferred").checked = false;
    return;
  }
  report=data;
  focusDay = 29;
  byId("analytics").hidden = false;
  render();
}

let userPage = 0;
const pageSize = 20;
const moment = n => n ? chinaTime(n).slice(0,16).replace("T"," ") : "—";
function directory() {
  if (!report) return;
  const key = byId("includeInferred").checked ? "inclusive" : "confirmed";
  const q = byId("search").value.trim().toLowerCase();
  const filter = byId("userFilter").value;
  const active = u => u[key].periods[period-29][1] > 0;
  const people = report.users.filter(u => {
    if (audience!=="all" && u.internal !== (audience==="internal")) return false;
    if (filter!=="any" && (u.missing || active(u)!==(filter==="active"))) return false;
    return !q || (u.name+" @"+u.handle).toLowerCase().includes(q);
  }).sort((a,b) => b[key].last-a[key].last || (b.firstLogin || 0)-(a.firstLogin || 0));
  const pages = Math.max(1,Math.ceil(people.length/pageSize));
  userPage = Math.min(pages-1,Math.max(0,userPage));
  const body = byId("userRows");
  body.replaceChildren();
  for (const u of people.slice(userPage*pageSize,(userPage+1)*pageSize)) {
    const tr = body.insertRow();
    const stats = u[key];
    if (u.internal) tr.className="internal";
    const item = document.createElement("div");
    item.className="person";
    const initial = document.createElement("span");
    initial.className="initial";
    initial.setAttribute("aria-hidden","true");
    initial.textContent = Array.from(u.name || u.handle || "?")[0].toUpperCase();
    const info = document.createElement("div");
    const name = document.createElement("bdi");
    name.textContent = u.name || u.handle || "—";
    const handle = document.createElement("small");
    const role = u.status==="disabled" ? "已停用" : u.role==="admin" ? "管理员" : "";
    handle.textContent = [u.handle ? "@"+u.handle : "", role].filter(Boolean).join(" · ");
    info.append(name,handle);
    item.append(initial,info);
    tr.insertCell().appendChild(item);
    tr.insertCell().textContent = u.internal?"内部":"外部";
    tr.insertCell().textContent = moment(u.firstLogin);
    tr.insertCell().textContent = u.missing?"数据缺失":moment(stats.last);
    for (const v of [stats.days, ...stats.periods[period-29]]) tr.insertCell().textContent = u.missing?"—":fmt(v);
    const usage = tr.insertCell();
    if (u.handle && !u.missing) {
      const link = document.createElement("button");
      link.type = "button";
      link.className = "view-memory";
      link.dataset.memoryHandle = u.handle;
      link.dataset.days = ["1", "7", "30"][period-29];
      link.setAttribute("aria-label","查看 @"+u.handle+" 的记忆用量");
      link.textContent = "查看";
      usage.append(link);
    } else usage.textContent = "—";
  }
  byId("noUsers").hidden = !!people.length;
  show("userCount",fmt(people.length)+" 个账号 · "+fmt(people.filter(active).length)+" 个活跃");
  show("userRange",["今天","近 7 天","近 30 天"][period-29]+"的会话与消息 · 最近活跃优先");
  show("userPage",(userPage+1)+" / "+pages);
  byId("previousUsers").disabled=!userPage;
  byId("nextUsers").disabled=userPage>=pages-1;
}
byId("userFilter").onchange = byId("search").oninput = () => { userPage=0; directory(); };
byId("previousUsers").onclick = () => { userPage--; directory(); };
byId("nextUsers").onclick = () => { userPage++; directory(); };

let generation = 0;
let timer;
let request;
export function clearActivity() {
  generation++;
  request?.abort();
  clearTimeout(timer);
  setReport(null);
}
export async function showActivity() {
  if (document.hidden || byId("activity").hidden) return;
  clearTimeout(timer);
  const seq = ++generation;
  request?.abort();
  request=new AbortController();
  byId("reloadReport").disabled = true;
  try {
    const data=await adminRequest("activity", {signal:request.signal});
    if (seq!==generation) return;
    if (data.version!==1 || !Array.isArray(data.users) || data.users.length!==data.all?.accounts) throw new Error();
    setReport(data);
    byId("notice").hidden=true;
  } catch {
    if (seq!==generation) return;
    setReport(null);
    show("notice","平台数据暂不可用，请稍后刷新");
    byId("notice").dataset.error = "true";
    byId("notice").hidden=false;
  } finally {
    if (seq===generation) {
      byId("reloadReport").disabled=false;
      timer=setTimeout(showActivity,60_000);
    }
  }
}
byId("reloadReport").onclick = showActivity;
