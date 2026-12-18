import { useEffect, useState } from "react";
import { Select } from "./ui";
import { MessagesSquare, Plus } from "lucide-react";
import { userErrorText } from "../lib/http-errors";
import { wecomApi, type State, type WecomAppView } from "./api";

export const wecomStatus = { idle: "未连接", connected: "已连接", disabled: "已停用", error: "连接异常" };
export function WecomIcon() { return <span className="connector-icon" aria-hidden="true"><MessagesSquare size={24}/></span>; }

function WecomEditor({ base, latest, bots, busy, cancel, reload, save }: {
  base?: WecomAppView; latest?: WecomAppView; bots: State['bots']; busy: boolean; cancel?: () => void;
  reload(app: WecomAppView): void; save(data: Parameters<typeof wecomApi.save>[0]): void;
}) {
  const [draft, setDraft] = useState(() => ({ wecomBotId: base?.wecomBotId ?? '', name: base?.name ?? '', secret: '', botId: base?.botId ?? '' }));
  const set = (key: keyof typeof draft, value: string) => setDraft(current => ({ ...current, [key]: value }));
  const baseVersion = base?.version;
  return <form onSubmit={event => { event.preventDefault(); save({ ...draft, id: base?.id, version: baseVersion }); }}>
    {latest && latest.version !== baseVersion && <div role="status">配置已在其他位置更新 <button type="button" disabled={busy} onClick={() => reload(latest)}>重新加载</button></div>}
    <label className="field">BotID<input name="wecomBotId" value={draft.wecomBotId} onChange={event => set('wecomBotId', event.target.value)} readOnly={!!base} maxLength={128} required/></label>
    <label className="field">Secret<input name="secret" value={draft.secret} onChange={event => set('secret', event.target.value)} type="password" autoComplete="new-password" maxLength={512} placeholder={base ? '留空保留原 Secret' : undefined} required={!base}/></label>
    <label className="field">名称（选填）<input name="name" value={draft.name} onChange={event => set('name', event.target.value)} maxLength={80}/></label>
    <label className="field">接收助手<Select name="botId" value={draft.botId} onChange={value => set('botId', value)} required options={[
      { value: "", label: "请选择助手" },
      ...bots.map(bot => ({ value: String(bot.id), label: String(bot.name) })),
      ...(draft.botId && !bots.some(bot => bot.id === draft.botId) ? [{ value: draft.botId, label: "助手不可用", disabled: true }] : []),
    ]}/></label>
    <div className="actions"><button className="primary" disabled={busy}>{base ? '保存' : '保存并连接'}</button>
      {cancel && <button type="button" disabled={busy} onClick={cancel}>取消</button>}</div>
  </form>;
}

function BindCode({ app }: { app: WecomAppView }) {
  const [clock, setClock] = useState(Date.now);
  useEffect(() => {
    if (!app.bindExpiresAt) return;
    const timer = setTimeout(() => setClock(Date.now()), Math.max(0, app.bindExpiresAt - Date.now()));
    return () => clearTimeout(timer);
  }, [app.bindExpiresAt]);
  if (!app.bindCode || !app.bindExpiresAt || app.bindExpiresAt <= Math.max(clock, Date.now())) return <span>绑定码已失效</span>;
  return <span>私聊绑定码 <strong>{app.bindCode}</strong></span>;
}

export function WecomCard({ state, refresh }: { state: Pick<State, 'wecom' | 'bots'>; refresh(): Promise<void> }) {
  const apps = state.wecom?.apps ?? [];
  const [editing, setEditing] = useState<WecomAppView | 'new' | null>(null);
  const [removing, setRemoving] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const run = async (action: () => Promise<unknown>) => {
    setBusy(true); setError("");
    try { await action(); setEditing(null); setRemoving(""); await refresh(); }
    catch (cause) { setError(userErrorText(cause, "操作失败")); await refresh().catch(() => {}); }
    finally { setBusy(false); }
  };
  function form(base?: WecomAppView, latest?: WecomAppView) {
    return <WecomEditor key={base ? base.id + ':' + base.version : 'new'} base={base} latest={latest} bots={state.bots} busy={busy}
      cancel={apps.length ? () => setEditing(null) : undefined} reload={app => { setError(''); setEditing(app); }} save={data => void run(() => wecomApi.save(data))}/>;
  }
  return <section className="connector-detail connector-profile" aria-label="企业微信">
    <div className="connector-profile-heading"><WecomIcon/><h2 className="connector-profile-title" tabIndex={-1}>企业微信</h2>
      {!!apps.length && <button disabled={busy} onClick={() => { setEditing("new"); setRemoving(""); }}><Plus size={16}/>添加机器人</button>}</div>
    {error && <p className="connector-feedback is-error" role="alert">{error}</p>}
    {(!apps.length || editing === "new") && form()}
    {apps.map(app => <section className="connector-profile-section" key={app.id}>
      <div className="connector-account-heading"><strong>{app.name || app.wecomBotId}</strong>
        <span className={`connection-status ${app.connection === "connected" ? "is-ready" : ""}`}>{wecomStatus[app.connection]}</span></div>
      {app.error && <p className="connector-feedback is-error" role="alert">{app.error}</p>}
      {editing && editing !== 'new' && editing.id === app.id ? form(editing, app) : <>
        <dl className="connection-meta"><div><dt>BotID</dt><dd>{app.wecomBotId}</dd></div><div><dt>接收助手</dt><dd>{app.botName}</dd></div>
          <div><dt>主人</dt><dd>{app.ownerBound ? "已绑定" : app.enabled ? <BindCode app={app}/> : "未绑定"}</dd></div></dl>
        <div className="actions">
          <button disabled={busy} onClick={() => { setEditing(app); setRemoving(""); }}>编辑</button>
          {!app.ownerBound && app.enabled && <button disabled={busy} onClick={() => void run(() => wecomApi.bind(app))}>刷新绑定码</button>}
          <button disabled={busy} onClick={() => void run(() => wecomApi.toggle(app))}>{app.enabled ? "停用" : "启用"}</button>
          {removing === app.id ? <><button className="danger-link" disabled={busy} onClick={() => void run(() => wecomApi.remove(app))}>确认移除</button><button onClick={() => setRemoving("")}>取消</button></>
            : <button className="danger-link" disabled={busy} onClick={() => setRemoving(app.id)}>移除</button>}
        </div></>}
    </section>)}
  </section>;
}
