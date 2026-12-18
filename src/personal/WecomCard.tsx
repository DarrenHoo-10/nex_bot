import { useEffect, useState, type ClipboardEvent } from "react";
import { ArrowUpRight, Check, Copy, Plus, RefreshCw } from "lucide-react";
import { Select } from "./ui";
import { userErrorText } from "../lib/http-errors";
import wecomLogo from "./assets/wecom-logo.svg";
import { wecomApi, type State, type WecomAppView } from "./api";

const WECOM_CONSOLE_URL = "https://work.weixin.qq.com/wework_admin/frame#apps";

export const wecomStatus = { idle: "未连接", connected: "已连接", disabled: "已停用", error: "连接异常" };
export function WecomIcon() {
  return <span className="connector-icon is-wecom" aria-hidden="true"><img src={wecomLogo} alt="" width="48" height="48"/></span>;
}

function parseWecomPaste(raw: string): { wecomBotId: string; secret: string } | null {
  const botMatch = raw.match(/bot[\s_-]*id\s*[:=：]\s*([^\s,;]+)/i);
  const secretMatch = raw.match(/(?:bot[\s_-]*)?secret\s*[:=：]\s*([^\s,;]+)/i);
  if (!botMatch?.[1] || !secretMatch?.[1]) return null;
  return { wecomBotId: botMatch[1].trim(), secret: secretMatch[1].trim() };
}

function WecomEditor({ base, latest, bots, busy, cancel, reload, save }: {
  base?: WecomAppView; latest?: WecomAppView; bots: State['bots']; busy: boolean; cancel?: () => void;
  reload(app: WecomAppView): void; save(data: Parameters<typeof wecomApi.save>[0]): void;
}) {
  const [draft, setDraft] = useState(() => ({ wecomBotId: base?.wecomBotId ?? '', name: base?.name ?? '', secret: '', botId: base?.botId ?? '' }));
  const set = (key: keyof typeof draft, value: string) => setDraft(current => ({ ...current, [key]: value }));
  const baseVersion = base?.version;
  const onCredentialPaste = (event: ClipboardEvent<HTMLInputElement>) => {
    if (base) return;
    const parsed = parseWecomPaste(event.clipboardData.getData("text"));
    if (!parsed) return;
    event.preventDefault();
    setDraft(current => ({ ...current, ...parsed }));
  };
  return <form className="wecom-form" onSubmit={event => { event.preventDefault(); save({ ...draft, id: base?.id, version: baseVersion }); }}>
    {latest && latest.version !== baseVersion && <div className="wecom-stale" role="status">
      <span>配置已在其他位置更新</span>
      <button type="button" disabled={busy} onClick={() => reload(latest)}>重新加载</button>
    </div>}
    {!base && <p className="wecom-guide">在企业微信「工作台 → 智能机器人」新建，选 API 模式 → 使用长连接，填入 BotID 与 Secret。</p>}
    <label className="field">
      <span className="field-head"><span>BotID</span>{!base && <small>智能机器人 → API 模式</small>}</span>
      <input name="wecomBotId" value={draft.wecomBotId} onChange={event => set('wecomBotId', event.target.value)} onPaste={onCredentialPaste}
        readOnly={!!base} autoComplete="off" spellCheck={false} placeholder="输入 BotID" maxLength={128} required/>
    </label>
    <label className="field">
      <span>Secret</span>
      <input name="secret" value={draft.secret} onChange={event => set('secret', event.target.value)} onPaste={onCredentialPaste}
        type="password" autoComplete="new-password" spellCheck={false} placeholder={base ? '留空保留原 Secret' : '输入 Secret'} maxLength={512} required={!base}/>
    </label>
    <label className="field">
      <span>名称（选填）</span>
      <input name="name" value={draft.name} onChange={event => set('name', event.target.value)} placeholder="如：研发助手" maxLength={80}/>
    </label>
    <label className="field">
      <span>接收助手</span>
      <Select name="botId" value={draft.botId} onChange={value => set('botId', value)} required options={[
        { value: "", label: "请选择助手" },
        ...bots.map(bot => ({ value: String(bot.id), label: String(bot.name) })),
        ...(draft.botId && !bots.some(bot => bot.id === draft.botId) ? [{ value: draft.botId, label: "助手不可用", disabled: true }] : []),
      ]}/>
    </label>
    <div className="actions">
      {!base && <a className="feishu-console" href={WECOM_CONSOLE_URL} target="_blank" rel="noreferrer">打开企微后台<ArrowUpRight size={13} aria-hidden="true"/></a>}
      {cancel && <button type="button" disabled={busy} onClick={cancel}>取消</button>}
      <button className="primary" disabled={busy}>{base ? '保存' : '保存并连接'}</button>
    </div>
  </form>;
}

function BindCode({ app, busy, onRefresh }: { app: WecomAppView; busy: boolean; onRefresh(): void }) {
  const [clock, setClock] = useState(Date.now);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!app.bindExpiresAt) return;
    const timer = setTimeout(() => setClock(Date.now()), Math.max(0, app.bindExpiresAt - Date.now()));
    return () => clearTimeout(timer);
  }, [app.bindExpiresAt]);
  const valid = !!app.bindCode && !!app.bindExpiresAt && app.bindExpiresAt > Math.max(clock, Date.now());
  const copy = () => {
    if (!app.bindCode || !navigator.clipboard?.writeText) return;
    void navigator.clipboard.writeText(app.bindCode).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    }, () => {});
  };
  return <div className="wecom-bind">
    {valid ? <>
      <span>私聊机器人发送 <code>{app.bindCode}</code> 绑定主人（15 分钟内有效）</span>
      <button type="button" className="wecom-bind-btn" onClick={copy}>{copied ? <><Check size={13}/>已复制</> : <><Copy size={13}/>复制</>}</button>
    </> : <span>绑定码已失效</span>}
    <button type="button" className="wecom-bind-btn" disabled={busy} onClick={onRefresh}><RefreshCw size={13}/>刷新绑定码</button>
  </div>;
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
  const showAdd = !apps.length || editing === "new";
  return <section className="connector-detail connector-profile wecom-page" aria-label="企业微信">
    <div className="connector-profile-heading">
      <WecomIcon/>
      <div>
        <h2 className="connector-profile-title" tabIndex={-1}>企业微信</h2>
        <span>{apps.length ? `${apps.length} 个机器人` : "未连接"}</span>
      </div>
      {!!apps.length && !showAdd && <button type="button" className="feishu-add" disabled={busy} onClick={() => { setEditing("new"); setRemoving(""); }}>
        <Plus size={16} aria-hidden="true"/>添加机器人
      </button>}
    </div>
    {error && <p className="connector-feedback is-error" role="alert">{error}</p>}
    {showAdd && <div className="connector-surface wecom-add-form">{form()}</div>}
    {apps.length > 0 && <section className="connector-profile-section">
      <h3>我的机器人</h3>
      <div className="connector-surface wecom-apps">
        {apps.map(app => <div className="wecom-app" key={app.id}>
          <div className="wecom-app-head">
            <div className="wecom-app-title">
              <strong>{app.name || app.wecomBotId}</strong>
              <span className={`feishu-status is-${app.connection}`}><i/>{wecomStatus[app.connection]}</span>
            </div>
            {editing && editing !== 'new' && editing.id === app.id ? null : <div className="wecom-app-actions">
              <button type="button" disabled={busy} onClick={() => { setEditing(app); setRemoving(""); }}>编辑</button>
              <button type="button" disabled={busy} onClick={() => void run(() => wecomApi.toggle(app))}>{app.enabled ? "停用" : "启用"}</button>
              {removing === app.id ? <>
                <button type="button" className="danger-link" disabled={busy} onClick={() => void run(() => wecomApi.remove(app))}>确认移除</button>
                <button type="button" onClick={() => setRemoving("")}>取消</button>
              </> : <button type="button" className="danger-link" disabled={busy} onClick={() => setRemoving(app.id)}>移除</button>}
            </div>}
          </div>
          {app.error && <p className="connector-feedback is-error wecom-app-error" role="alert">{app.error}</p>}
          {editing && editing !== 'new' && editing.id === app.id ? <div className="wecom-app-edit">{form(editing, app)}</div> : <>
            <dl className="wecom-meta">
              <div><dt>BotID</dt><dd><code>{app.wecomBotId}</code></dd></div>
              <div><dt>接收助手</dt><dd>{app.botName}</dd></div>
              <div><dt>主人</dt><dd>{app.ownerBound ? "已绑定" : "未绑定"}</dd></div>
            </dl>
            {!app.ownerBound && app.enabled && <BindCode app={app} busy={busy} onRefresh={() => void run(() => wecomApi.bind(app))}/>}
          </>}
        </div>)}
      </div>
    </section>}
  </section>;
}
