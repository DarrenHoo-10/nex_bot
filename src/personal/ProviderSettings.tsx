import { useEscape } from "./ui/overlay";
import { userErrorText } from "../lib/http-errors";
import { useEffect, useMemo, useRef, useState, type ClipboardEvent, type FormEvent } from "react";
import { Box, Check, ChevronLeft, Eye, EyeOff, MoreHorizontal, Pencil, Plus, Search, Star } from "lucide-react";
import { api, listConnectionModels, modelName, type Connection, type State } from "./api";
import { useModelSelection } from "./useModelSelection";
import { ConfirmDialog } from "./ui/Dialog";
import { Switch } from "./ui/Switch";
import { SegmentedControl } from "./ui/motion";
import { ModelMenu } from "./components/ModelMenu";
import { Fold, FieldNote, type FieldNoteValue } from "./ui/fold";
import { providerErrorField, providerKind, providerProblem, tidyEndpoint } from "./credential-shapes";

const formats: readonly { value: string; label: string; title: string }[] = [
  { value: "openai", label: "OpenAI 兼容", title: "/chat/completions" },
  { value: "anthropic", label: "Anthropic", title: "/v1/messages" },
];
const errorText = (error: unknown) => userErrorText(error, "操作失败");

/**
 * 设置 → 模型: providers ("供应商") on the left, the chosen one on the right with its address, key, default model and
 * models. Each model has 启用, image input, context limits and the reasoning levels the chat menu offers for it.
 */
export function ProviderSettings({ state, refresh, active }: { state: State; refresh: () => Promise<void>; active: boolean }) {
  const connections = state.connections ?? [];
  const [selected, setSelected] = useState<string>(() => connections.find(item => item.isDefault)?.id ?? connections[0]?.id ?? "new");
  const [autoPickId, setAutoPickId] = useState<string | null>(null);
  const [mobileDetail, setMobileDetail] = useState(() => connections.length === 0);
  const connection = connections.find((item) => item.id === selected);
  useEffect(() => {
    if (selected !== "new" && !connection) {
      setSelected(connections[0]?.id ?? "new");
      if (connections.length === 0) setMobileDetail(true);
    }
  }, [selected, connection, connections]);
  return <section className="preferences-section provider-settings" data-provider-settings>
    <div className="provider-layout" data-mobile-view={mobileDetail ? "detail" : "list"}>
      <nav className="provider-list" aria-label="供应商">
        {connections.map((item) => <button type="button" key={item.id} aria-current={item.id === selected ? "true" : undefined} onClick={() => { setSelected(item.id); setMobileDetail(true); }}>
          <Box size={16} aria-hidden="true"/><span className="provider-list-name">{item.name}</span>{item.isDefault ? <small>默认</small> : null}
          <span className={`provider-dot ${item.enabled && item.configured ? "on" : "off"}`} aria-label={item.enabled ? item.configured ? "已启用" : "未配置 Key" : "已停用"}/>
        </button>)}
        <button type="button" className="provider-add" aria-current={selected === "new" ? "true" : undefined} onClick={() => { setSelected("new"); setMobileDetail(true); }}><Plus size={16}/>添加供应商</button>
      </nav>
      <div className="provider-detail">
        {connections.length > 0 ? <button type="button" className="provider-mobile-back" onClick={() => setMobileDetail(false)}><ChevronLeft size={16} aria-hidden="true"/><span>供应商列表</span></button> : null}
        {connection ? <ProviderDetail key={connection.id} connection={connection} refresh={refresh} active={active} autoPickDefault={autoPickId === connection.id} onAutoPicked={() => setAutoPickId(null)} onConfigured={(id) => { setSelected(id); setAutoPickId(id); setMobileDetail(true); }}/>
          : <ProviderForm key="new" active={active} refresh={refresh} onCreated={(id) => { setSelected(id); setAutoPickId(id); setMobileDetail(true); }}/>}
      </div>
    </div>
  </section>;
}

type CredentialField = "name" | "endpoint" | "apiKey";
const formatName = (provider: string) => formats.find((format) => format.value === provider)?.label ?? provider;

/** The saved provider’s default is immediately editable, independently of the credentials draft. A provider
 * with a saved key shows its connection folded to a summary until 修改; a value pasted into the wrong field
 * moves to its own, and problems show beside the field (docs/plans/2026-12-16-tone-ui-redesign.md §11.7). */
function ProviderForm({ connection, active, refresh, onCreated }: { connection?: Connection; active: boolean; refresh: () => Promise<void>; onCreated?: (id: string) => void }) {
  const [name, setName] = useState(connection?.name ?? ""), [provider, setProvider] = useState(connection?.provider ?? "openai");
  const [endpoint, setEndpoint] = useState(connection?.endpoint ?? ""), [apiKey, setApiKey] = useState(""), [showKey, setShowKey] = useState(false);
  const [pending, setPending] = useState(false), [error, setError] = useState(""), [saved, setSaved] = useState(false), [menu, setMenu] = useState(false), [confirmDelete, setConfirmDelete] = useState(false);
  const [notes, setNotes] = useState<Partial<Record<CredentialField, FieldNoteValue>>>({});
  const [editing, setEditing] = useState(!connection?.configured);
  const folded = Boolean(connection?.configured) && !editing;
  useEffect(() => { if (!active) setShowKey(false); }, [active]);
  const address = (value: string) => tidyEndpoint(value, provider).endpoint.replace(/\/+$/, "");
  const canKeepKey = !!connection?.configured && address(endpoint) === address(connection.endpoint);
  const changeEndpoint = (next: string) => {
    if (apiKey && address(endpoint) && address(next) !== address(endpoint)) {
      setApiKey("");
      setShowKey(false);
    }
    setEndpoint(next);
  };
  const menuRoot = useRef<HTMLDivElement>(null);
  const inputs = { name: useRef<HTMLInputElement>(null), endpoint: useRef<HTMLInputElement>(null), apiKey: useRef<HTMLInputElement>(null) };
  const fieldId = (field: CredentialField) => `${field === "apiKey" ? "key" : field}-${connection?.id ?? "new"}`;
  useEffect(() => {
    if (!menu) return;
    const outside = (event: PointerEvent) => { if (!menuRoot.current?.contains(event.target as Node)) setMenu(false); };
    document.addEventListener("pointerdown", outside); return () => document.removeEventListener("pointerdown", outside);
  }, [menu]);
  useEscape(menu, () => setMenu(false));
  const changed = !connection || name !== connection.name || provider !== connection.provider || endpoint.replace(/\/+$/, "") !== connection.endpoint || !!apiKey.trim();
  const act = async (fn: () => Promise<unknown>) => {
    setPending(true); setError(""); setSaved(false);
    try { await fn(); await refresh(); return true; } catch (failure) { setError(errorText(failure)); return false; } finally { setPending(false); }
  };
  const edited = (field: CredentialField) => { setSaved(false); setNotes((current) => current[field] ? { ...current, [field]: undefined } : current); };
  const takeEndpoint = (raw: string) => {
    const tidy = tidyEndpoint(raw, provider);
    if (tidy.endpoint !== endpoint) { changeEndpoint(tidy.endpoint); setSaved(false); }
    if (tidy.provider !== provider) setProvider(tidy.provider);
    return tidy.note;
  };
  // A key pasted as the address, or an address pasted as the key, goes to its own field.
  const paste = (field: "endpoint" | "apiKey") => (event: ClipboardEvent<HTMLInputElement>) => {
    const text = event.clipboardData.getData("text"), kind = providerKind(text), input = event.currentTarget;
    const whole = !input.value || (input.selectionStart === 0 && input.selectionEnd === input.value.length);
    if (field === "endpoint" && kind === "apiKey") {
      event.preventDefault();
      setApiKey(text.trim()); setSaved(false);
      setNotes((current) => ({ ...current, endpoint: undefined, apiKey: { text: "这是 API Key，已移到这里" } }));
      inputs.apiKey.current?.focus({ preventScroll: true });
    } else if (kind === "endpoint" && (field === "apiKey" || whole)) {
      event.preventDefault();
      const moved = field === "apiKey", tidied = takeEndpoint(text);
      const said = [moved ? "这是地址，已移到这里" : "", tidied ?? ""].filter(Boolean).join("；");
      setNotes((current) => ({ ...current, apiKey: moved ? undefined : current.apiKey, endpoint: said ? { text: said } : undefined }));
      if (moved) inputs.endpoint.current?.focus({ preventScroll: true });
    }
  };
  const save = (event: FormEvent) => {
    event.preventDefault();
    if (pending) return;
    const tidy = tidyEndpoint(endpoint, provider);
    const found: Partial<Record<CredentialField, FieldNoteValue>> = {};
    for (const [field, value] of [["name", name], ["endpoint", tidy.endpoint], ["apiKey", apiKey]] as const) {
      const problem = providerProblem(field, value, canKeepKey);
      if (problem) found[field] = { text: problem, error: true };
    }
    const first = (["name", "endpoint", "apiKey"] as const).find((field) => found[field]);
    setNotes(first ? found : tidy.note ? { endpoint: { text: tidy.note } } : {});
    if (first) { inputs[first].current?.focus({ preventScroll: true }); return; }
    if (tidy.endpoint !== endpoint) setEndpoint(tidy.endpoint);
    if (tidy.provider !== provider) setProvider(tidy.provider);
    setPending(true); setError(""); setSaved(false);
    void (async () => {
      try {
        const result = await api<{ id: string }>("connections/save", { ...(connection ? { id: connection.id, version: connection.version, enabled: connection.enabled } : {}), name, provider: tidy.provider, endpoint: tidy.endpoint, ...(apiKey.trim() ? { apiKey } : {}) });
        await refresh();
        setApiKey(""); setShowKey(false); setSaved(true); setEditing(false);
        if (!connection || !connection.configured) onCreated?.(result.id);
      } catch (failure) {
        const text = errorText(failure), field = providerErrorField(text);
        if (field) { setNotes({ [field]: { text, error: true } }); inputs[field].current?.focus({ preventScroll: true }); } else setError(text);
      } finally { setPending(false); }
    })();
  };
  const cancel = () => {
    if (!connection) return;
    setName(connection.name); setProvider(connection.provider); setEndpoint(connection.endpoint); setApiKey(""); setShowKey(false);
    setNotes({}); setError(""); setEditing(false);
  };
  const invalid = (field: CredentialField) => ({ "aria-invalid": notes[field]?.error || undefined, "aria-describedby": `${fieldId(field)}-note` });
  const toggle = (enabled: boolean) => connection && void act(() => api("connections/save", { id: connection.id, version: connection.version, name: connection.name, provider: connection.provider, endpoint: connection.endpoint, enabled }));
  return <form className="provider-form" onSubmit={save} noValidate>
    <div className="provider-heading">
      <Box size={20} aria-hidden="true"/>
      <h3>{connection ? connection.name : "添加供应商"}</h3>
      {connection ? <>
        <Switch aria-label="启用供应商" title={connection.isDefault ? "默认供应商不能停用" : undefined} checked={connection.enabled} disabled={pending || connection.isDefault} onChange={(event) => toggle(event.target.checked)}/>
        <div className="provider-menu" ref={menuRoot}>
          <button type="button" aria-label="更多操作" aria-haspopup="menu" aria-expanded={menu} onClick={() => setMenu(!menu)}><MoreHorizontal size={18}/></button>
          {menu ? <div role="menu" className="provider-menu-list">
            <button type="button" role="menuitem" className="danger-link" disabled={pending || connection.isDefault} onClick={() => { setMenu(false); setConfirmDelete(true); }}>删除供应商</button>
          </div> : null}
        </div>
      </> : null}
    </div>
    {connection?.configured && <div className="provider-default">
      <div className="provider-default-heading">
        <span>默认模型</span>
        {connection.isDefault ? <span className="provider-tag accent">默认供应商</span> :
          <button type="button" disabled={pending || !connection.enabled || !connection.defaultModel}
            onClick={() => void act(() => api("connections/default", { id: connection.id, version: connection.version }))}>设为默认供应商</button>}
      </div>
      <ModelMenu connections={[connection]} label="选择此供应商的默认模型" selectionOnly
        choice={{ connectionId: connection.id, model: connection.defaultModel, reasoning: null }}
        displayValue={modelName(connection, connection.defaultModel) || "请选择默认模型"}
        disabled={pending || !connection.enabled}
        onChange={({ model }) => void act(() => api("connections/save", {
          id: connection.id, version: connection.version, name: connection.name, provider: connection.provider,
          endpoint: connection.endpoint, enabled: connection.enabled, defaultModel: model,
        }))}/>
    </div>}
    {connection?.configured ? <div className="cred-summary">
      <div className="cred-summary-head">
        <span>连接</span>
        {saved ? <span className="preferences-saved" role="status"><Check size={15}/>已保存</span> : null}
        {folded ? <button type="button" className="cred-edit" onClick={() => { setEditing(true); setSaved(false); requestAnimationFrame(() => inputs.name.current?.focus({ preventScroll: true })); }}>修改</button> : null}
      </div>
      <Fold open={folded}><dl className="cred-keys">
        <div><dt>Base URL</dt><dd title={connection.endpoint}>{connection.endpoint}</dd></div>
        <div><dt>API 格式</dt><dd>{formatName(connection.provider)}</dd></div>
        <div><dt>API Key</dt><dd data-mono>••••••••</dd></div>
      </dl></Fold>
    </div> : null}
    <Fold open={!folded}><fieldset disabled={pending}>
      <div className="field"><label htmlFor={fieldId("name")}>名称</label><div className="field-control">
        <input ref={inputs.name} id={fieldId("name")} required maxLength={60} value={name} {...invalid("name")} onChange={(event) => { setName(event.target.value); edited("name"); }} placeholder="例如：公司 API"/>
        <FieldNote id={`${fieldId("name")}-note`} note={notes.name}/>
      </div></div>
      <div className="field"><label htmlFor={fieldId("endpoint")}>Base URL</label><div className="field-control">
        <input ref={inputs.endpoint} id={fieldId("endpoint")} required type="url" spellCheck={false} value={endpoint} {...invalid("endpoint")}
          onChange={(event) => { changeEndpoint(event.target.value); edited("endpoint"); }} onPaste={paste("endpoint")}
          onBlur={() => { const note = takeEndpoint(endpoint); if (note) setNotes((current) => ({ ...current, endpoint: { text: note } })); }}
          placeholder="https://api.example.com/v1"/>
        <FieldNote id={`${fieldId("endpoint")}-note`} note={notes.endpoint}/>
      </div></div>
      <div className="field"><span>API 格式</span><div className="field-control">
        <SegmentedControl className="field-seg" label="API 格式" options={formats} value={provider}
          onChange={(next) => { setProvider(next); setSaved(false); }}/>
      </div></div>
      <div className="field"><label htmlFor={fieldId("apiKey")}>API Key</label><div className="field-control"><div className="preferences-secret-input">
        <input ref={inputs.apiKey} id={fieldId("apiKey")} type={active && showKey ? "text" : "password"} autoComplete="off" spellCheck={false} required={!canKeepKey} value={apiKey} {...invalid("apiKey")}
          onChange={(event) => { setApiKey(event.target.value); edited("apiKey"); }} onPaste={paste("apiKey")}
          placeholder={canKeepKey ? "留空保留已保存的 Key" : "输入 API Key"}/>
        <button type="button" aria-label={showKey ? "隐藏 API Key" : "显示 API Key"} onClick={() => setShowKey(!showKey)}>{showKey ? <EyeOff size={16}/> : <Eye size={16}/>}</button>
      </div><FieldNote id={`${fieldId("apiKey")}-note`} note={notes.apiKey}/></div></div>
      <div className="preferences-actions">
        <button className="primary" type="submit" disabled={!changed} aria-disabled={pending || undefined}>{pending ? "保存中…" : connection ? "保存" : "添加"}</button>
        {connection?.configured ? <button type="button" onClick={cancel}>取消</button> : saved ? <span className="preferences-saved" role="status"><Check size={15}/>已保存</span> : null}
      </div>
      {error ? <p role="alert" className="model-error">{error}</p> : null}
    </fieldset></Fold>
    {connection ? (
      <ConfirmDialog
        open={confirmDelete}
        title={`删除供应商「${connection.name}」？`}
        description="它的 API Key 会被清除，正在用它的助手会改用默认供应商。"
        confirmLabel="删除供应商"
        busy={pending}
        onClose={() => setConfirmDelete(false)}
        onConfirm={async () => {
          const ok = await act(() => api("connections/remove", { id: connection.id, version: connection.version }));
          if (ok) setConfirmDelete(false);
        }}
      />
    ) : null}
  </form>;
}

function ProviderDetail({ connection, refresh, active, autoPickDefault, onAutoPicked, onConfigured }: { connection: Connection; refresh: () => Promise<void>; active: boolean; autoPickDefault?: boolean; onAutoPicked?: () => void; onConfigured?: (id: string) => void }) {
  return <>
    <ProviderForm connection={connection} active={active} refresh={refresh} onCreated={onConfigured}/>
    {connection.configured ? <ProviderModels connection={connection} refresh={refresh} active={active} autoPickDefault={autoPickDefault} onAutoPicked={onAutoPicked}/> : null}
  </>;
}

/** The provider's models: 启用 toggles (全选 / 全不选), the default model, and per-model settings. */
function ProviderModels({ connection, refresh, active, autoPickDefault, onAutoPicked }: { connection: Connection; refresh: () => Promise<void>; active: boolean; autoPickDefault?: boolean; onAutoPicked?: () => void }) {
  const [fetchedNames, setFetchedNames] = useState<Record<string, string>>({});
  const [fetched, setFetched] = useState<string[]>([]), [loading, setLoading] = useState(false), [notice, setNotice] = useState(""), [error, setError] = useState("");
  const [query, setQuery] = useState(""), [custom, setCustom] = useState(""), [adding, setAdding] = useState(false), [editing, setEditing] = useState(""), [defaultError, setDefaultError] = useState("");
  const loaded = useRef(false), alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const autosave = useModelSelection("models/visibility", { connectionId: connection.id }, { models: connection.models, version: connection.modelsVersion }, refresh);
  const load = async () => {
    setLoading(true); setError("");
    try {
      const result = await listConnectionModels(connection.id);
      if (alive.current) {
        setFetched(result.models);
        setFetchedNames(result.names ?? {});
        setNotice(result.hasMore ? "服务仍有未返回的模型，可手动添加。" : "");
        if (autoPickDefault && !connection.defaultModel && connection.enabled && result.models.length) {
          const allowed = connection.models ? new Set(connection.models) : null;
          const first = result.models.find((model) => model && (!allowed || allowed.has(model))) ?? result.models.find(Boolean);
          onAutoPicked?.();
          if (first) void setDefault(first);
        } else if (autoPickDefault) {
          onAutoPicked?.();
        }
      }
    }
    catch (failure) { if (alive.current) setError(errorText(failure)); }
    finally { if (alive.current) setLoading(false); }
  };
  useEffect(() => { if (active && !loaded.current) { loaded.current = true; void load(); } }, [active]); // eslint-disable-line react-hooks/exhaustive-deps
  const selection = autosave.selection;
  const all = useMemo(() => [...new Set([...fetched, ...(selection ?? []), ...(connection.defaultModel ? [connection.defaultModel] : []), ...Object.keys(connection.options)])].sort(), [fetched, selection, connection.defaultModel, connection.options]);
  const enabled = useMemo(() => new Set(selection ?? all), [selection, all]);
  const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  // A freshly fetched list's names win over the stored ones until the state catches up.
  const nameOf = (model: string) => fetchedNames[model] || modelName(connection, model);
  const rows = all.filter((model) => terms.every((term) => model.toLowerCase().includes(term) || nameOf(model).toLowerCase().includes(term)));
  const bulk = (checked: boolean) => {
    const next = new Set(enabled);
    for (const model of rows) if (checked) next.add(model); else next.delete(model);
    autosave.replace(checked && !terms.length ? null : [...next].sort());
  };
  const setDefault = async (model: string) => {
    setDefaultError("");
    try { await api("connections/save", { id: connection.id, version: connection.version, name: connection.name, provider: connection.provider, endpoint: connection.endpoint, enabled: connection.enabled, defaultModel: model }); await refresh(); }
    catch (failure) { setDefaultError(errorText(failure)); }
  };
  const addCustom = (event: FormEvent) => {
    event.preventDefault();
    const model = custom.trim(); if (!model || model.length > 200) return;
    if (!enabled.has(model)) autosave.replace([...new Set([...(selection ?? all), model])].sort());
    if (!connection.defaultModel && connection.enabled) void setDefault(model);
    setCustom(""); setAdding(false);
  };
  return <div className="provider-models">
    <div className="provider-models-heading">
      <h4>模型列表</h4>
      <div className="provider-models-actions">
        <button type="button" disabled={loading} onClick={() => void load()}>{loading ? "获取中…" : "获取模型"}</button>
        <button type="button" onClick={() => setAdding(!adding)}><Plus size={14}/>添加模型</button>
      </div>
    </div>
    {adding ? <form className="provider-model-add" onSubmit={addCustom}><input autoFocus aria-label="模型 ID" placeholder="输入模型 ID" maxLength={200} value={custom} onChange={(event) => setCustom(event.target.value)}/><button type="submit" disabled={!custom.trim()}>添加</button></form> : null}
    {error ? <p role="alert" className="model-error">{error} <button type="button" onClick={() => void load()}>重试获取</button></p> : null}
    {notice ? <p className="preferences-status">{notice}</p> : null}
    {autosave.error || defaultError ? <p role="alert" className="model-error">{autosave.error || defaultError}</p> : null}
    <div className="provider-models-bar">
      <span>{all.length} 个模型 · 已启用 {enabled.size}{autosave.busy ? " · 保存中…" : ""}</span>
      {all.length > 12 || query ? <label className="provider-models-search"><Search size={13}/><input aria-label="搜索模型" placeholder="搜索" value={query} onChange={(event) => setQuery(event.target.value)}/></label> : null}
      <span className="model-list-bulk">
        <button type="button" disabled={!rows.length || rows.every((model) => enabled.has(model))} onClick={() => bulk(true)}>全选</button>
        <button type="button" disabled={!rows.some((model) => enabled.has(model))} onClick={() => bulk(false)}>全不选</button>
      </span>
    </div>
    <ul className="provider-model-rows" aria-label="模型">
      {rows.map((model) => {
        const options = connection.options[model], on = enabled.has(model), isDefault = model === connection.defaultModel;
        const name = nameOf(model);
        return <li key={model} className={on ? "" : "off"}>
          <div className="provider-model-row">
            <div className="provider-model-info">
              <div className="provider-model-label">
                <span className="provider-model-name" title={name}>{name}</span>
                {name !== model ? <small className="provider-model-id" title={model}>{model}</small> : null}
              </div>
              {isDefault || options?.imageInput !== false ? <div className="provider-model-tags">
                {isDefault ? <span className="provider-tag accent">默认</span> : null}
                {options?.imageInput !== false ? <span className="provider-tag">视觉</span> : null}
              </div> : null}
            </div>
            <span className="provider-model-tools">
              {!isDefault ? <button type="button" aria-label={`设为默认模型：${model}`} title="设为默认模型" onClick={() => void setDefault(model)}><Star size={15}/></button> : null}
              <button type="button" aria-label={`编辑 ${model}`} aria-expanded={editing === model} title="编辑" onClick={() => setEditing(editing === model ? "" : model)}><Pencil size={15}/></button>
              <Switch size="sm" aria-label={`启用 ${model}`} checked={on} onChange={() => autosave.toggle(model, all)} className="ml-1.5"/>
            </span>
          </div>
          {editing === model ? <ModelEditor connection={connection} model={model} refresh={refresh} close={() => setEditing("")}/> : null}
        </li>;
      })}
      {!rows.length ? <li className="provider-model-empty">{loading ? "正在获取模型…" : terms.length ? "没有匹配的模型" : "没有模型，可点「获取模型」或手动添加"}</li> : null}
    </ul>
  </div>;
}

/** One model's context window, output ceiling and image input settings. */
function ModelEditor({ connection, model, refresh, close }: { connection: Connection; model: string; refresh: () => Promise<void>; close: () => void }) {
  const stored = connection.options[model];
  const [limits, setLimits] = useState<{ contextWindow: number; maxOutputTokens: number; manual: { contextWindow: number | null; maxOutputTokens: number | null }; automatic: { contextWindow: number; maxOutputTokens: number }; capabilities: { reasoning: boolean; imageInput: boolean } | null }>();
  const [contextWindow, setContextWindow] = useState(""), [maxOutput, setMaxOutput] = useState("");
  const [imageInput, setImageInput] = useState<boolean>(stored?.imageInput ?? true);
  const [pending, setPending] = useState(false), [error, setError] = useState("");
  useEffect(() => {
    let current = true;
    api<NonNullable<typeof limits>>("models/limits", { provider: connection.provider, endpoint: connection.endpoint, model }).then((result) => {
      if (!current) return;
      setLimits(result);
      setContextWindow(result.manual.contextWindow == null ? "" : String(result.manual.contextWindow));
      setMaxOutput(result.manual.maxOutputTokens == null ? "" : String(result.manual.maxOutputTokens));
    }).catch((failure: unknown) => { if (current) setError(errorText(failure)); });
    return () => { current = false; };
  }, [connection.provider, connection.endpoint, model]); // eslint-disable-line react-hooks/exhaustive-deps
  const save = async (event: FormEvent) => {
    event.preventDefault(); setPending(true); setError("");
    try {
      await api("connections/model", { connectionId: connection.id, model, version: stored?.version ?? 0, imageInput, contextWindow: contextWindow.trim() || null, maxOutputTokens: maxOutput.trim() || null });
      await refresh(); close();
    } catch (failure) { setError(errorText(failure)); } finally { setPending(false); }
  };
  return <form className="provider-model-editor" onSubmit={(event) => void save(event)}>
    <fieldset disabled={pending}>
      <div className="provider-model-limits">
        <label>上下文窗口<input inputMode="numeric" value={contextWindow} onChange={(event) => setContextWindow(event.target.value)} placeholder={limits ? `自动 · ${limits.automatic.contextWindow.toLocaleString()}` : "自动"}/></label>
        <label>最大输出<input inputMode="numeric" value={maxOutput} onChange={(event) => setMaxOutput(event.target.value)} placeholder={limits ? `自动 · ${limits.automatic.maxOutputTokens.toLocaleString()}` : "自动"}/></label>
      </div>
      <div className="provider-model-checks">
        <label><input type="checkbox" checked={imageInput} onChange={(event) => setImageInput(event.target.checked)}/>支持图片输入</label>
      </div>
      {error ? <p role="alert" className="model-error">{error}</p> : null}
      <div className="provider-model-editor-actions"><button type="button" onClick={close}>取消</button><button type="submit" className="primary">{pending ? "保存中…" : "保存"}</button></div>
    </fieldset>
  </form>;
}
