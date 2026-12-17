import { useId, useRef, useState, type KeyboardEvent } from "react";
import { Brain, ChevronRight, Cpu, RotateCcw, Search, Server, SlidersHorizontal, X } from "lucide-react";
import { userErrorText } from "../lib/http-errors";
import { api, modelName, str, type Connection, type State } from "./api";
import { ModelMenu, type ModelChoice } from "./components/ModelMenu";
import { ImageModelSettings } from "./ImageModelSettings";
import { MemoryDashboard, useMemorySettings, type MemorySettings } from "./MemoryDashboard";
import { LibraryPreferences } from "./LibraryPreferences";
import { ProviderSettings } from "./ProviderSettings";
import { RetrievalSettings } from "./RetrievalSettings";
import { SummarySettings } from "./SummarySettings";
import { TranslationSettings } from "./TranslationSettings";

const sections = [
  { id: "general", title: "常用模型", icon: SlidersHorizontal },
  { id: "providers", title: "供应商", icon: Server },
  { id: "retrieval", title: "记忆检索", icon: Search },
] as const;
type ModelTab = typeof sections[number]["id"];

interface Props {
  state: State;
  memory: MemorySettings;
  active: boolean;
  tab: ModelTab;
  onTab: (tab: ModelTab) => void;
  refresh: () => Promise<void>;
}

export function ModelSettingsPanels({ state, refresh, sectionId, category, openModels }: Pick<Props, "state" | "refresh"> & {
  sectionId: string; category: string; openModels: () => void;
}) {
  const [tab, setTab] = useState<ModelTab>(() => state.connections?.some(item => item.enabled && item.configured) ? "general" : "providers");
  const memory = useMemorySettings(state, category === "memory" || (category === "model" && tab === "general"));
  return <>
    <section id={`${sectionId}-model`} hidden={category !== "model"} aria-label="模型" className="preferences-panel">
      <ModelSettings state={state} refresh={refresh} active={category === "model"} tab={tab} onTab={setTab} memory={memory}/>
    </section>
    <section id={`${sectionId}-memory`} hidden={category !== "memory"} aria-label="长期记忆" className="preferences-panel">
      <div className="preferences-panel-heading"><h2>长期记忆</h2></div>
      <MemoryDashboard state={state} active={category === "memory"} memory={memory} onConfigure={() => { setTab("general"); openModels(); }}/>
      <LibraryPreferences active={category === "memory"}/>
    </section>
  </>;
}

function ModelSettings({ state, memory, active, tab, onTab, refresh }: Props) {
  const id = useId();
  const nav = useRef<HTMLDivElement>(null);
  const connections = state.connections ?? [];
  const changeWithKey = (event: KeyboardEvent, index: number) => {
    const last = sections.length - 1;
    const next = { ArrowLeft: index === 0 ? last : index - 1, ArrowRight: index === last ? 0 : index + 1, Home: 0, End: last }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    onTab(sections[next].id);
    nav.current?.querySelectorAll("button")[next]?.focus();
  };
  const panel = (name: ModelTab) => ({
    role: "tabpanel", id: `${id}-panel-${name}`, "aria-labelledby": `${id}-tab-${name}`, hidden: tab !== name,
  });
  return <div className="model-settings" data-model-settings>
    <div className="preferences-panel-heading"><h2>模型</h2></div>
    <div className="model-settings-tabs" role="tablist" aria-label="模型设置" ref={nav}>
      {sections.map(({ id: name, title, icon: Icon }, index) =>
        <button type="button" role="tab" key={name} id={`${id}-tab-${name}`} data-model-tab={name}
          aria-selected={name === tab} aria-controls={`${id}-panel-${name}`} tabIndex={name === tab ? 0 : -1}
          onClick={() => onTab(name)} onKeyDown={event => changeWithKey(event, index)}>
          <Icon size={16} aria-hidden="true"/>{title}
        </button>)}
    </div>
    <div {...panel("general")}>
      <DefaultModelSettings state={state} refresh={refresh} onManage={() => onTab("providers")}/>
      <MemoryModelSettings state={state} memory={memory}/>
      {active && tab === "general" && <div className="model-service-grid">
        <TranslationSettings connections={connections}/>
        <SummarySettings connections={connections}/>
      </div>}
      <ImageModelSettings state={state} refresh={refresh} active={active && tab === "general"}/>
    </div>
    {/* Keep unsaved provider credentials and retrieval drafts in their original forms. */}
    <div {...panel("providers")}>
      <ProviderSettings state={state} refresh={refresh} active={active && tab === "providers"}/>
    </div>
    <div {...panel("retrieval")}>
      <RetrievalSettings active={active && tab === "retrieval"}/>
    </div>
  </div>;
}

function canSelect(provider: Connection) {
  return provider.enabled && provider.configured;
}

function DefaultModelSettings({ state, refresh, onManage }: Pick<Props, "state" | "refresh"> & { onManage: () => void }) {
  const connections = state.connections ?? [];
  const provider = connections.find(item => item.isDefault);
  const model = provider?.defaultModel || str(state.config?.default_model);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const select = async ({ connectionId, model }: ModelChoice) => {
    const target = connections.find(item => item.id === connectionId);
    if (!target || saving) return;
    setSaving(true); setError("");
    try {
      await api("connections/default", { id: target.id, model, version: target.version });
      await refresh();
    } catch (failure) {
      setError(userErrorText(failure, "保存失败"));
    } finally { setSaving(false); }
  };
  return <section className="model-default" aria-label="默认供应商与模型">
    <div className="preferences-section-heading">
      <h3><Cpu size={17} aria-hidden="true"/>默认供应商与模型</h3>
      <button type="button" onClick={onManage}>{connections.length ? "管理供应商" : "添加供应商"}<ChevronRight size={16}/></button>
    </div>
    <ModelMenu connections={connections} selectionOnly disabled={saving || !connections.some(canSelect)}
      choice={{ connectionId: provider?.id ?? "", model, reasoning: null }} label="选择默认供应商与模型"
      displayValue={model ? [modelName(provider, model), provider?.name].filter(Boolean).join(" · ") : "选择默认模型"}
      onChange={choice => void select(choice)}/>
    {error && <p role="alert" className="model-error">{error}</p>}
  </section>;
}

function MemoryModelSettings({ state, memory }: Pick<Props, "state" | "memory">) {
  const { summary, busy, error, save } = memory;
  const connections = state.connections ?? [];
  const defaultProvider = connections.find(item => item.isDefault);
  const defaultModel = defaultProvider?.defaultModel || str(state.config?.default_model);
  const usable = connections.some(canSelect);

  function field(backup: boolean) {
    const title = backup ? "备用模型" : "记忆模型";
    const model = (backup ? summary?.fallbackModel : summary?.model) ?? "";
    const id = (backup ? summary?.fallbackConnectionId : summary?.modelConnectionId) ?? defaultProvider?.id ?? "";
    const provider = connections.find(item => item.id === id);
    const unavailable = !!model && (!provider || !canSelect(provider) || provider.models?.includes(model) === false);
    const empty = backup ? "不使用" : "默认模型 · " + (modelName(defaultProvider, defaultModel) || "未配置");
    const reset = backup ? "不使用备用模型" : "恢复默认记忆模型";
    const change = (model: string, connectionId: string | null) => void save(backup
      ? { fallbackModel: model, fallbackConnectionId: connectionId } : { model, modelConnectionId: connectionId });
    return <div className="field">
      <span>{title}</span>
      <div className="model-service-actions">
        <ModelMenu connections={connections} selectionOnly allowCustom disabled={!summary || busy || !usable}
          choice={{ connectionId: id, model, reasoning: null }} label={"选择" + title}
          displayValue={model ? [modelName(provider, model), provider?.name ?? "供应商已删除"].join(" · ") : empty}
          onChange={choice => change(choice.model, choice.connectionId)}/>
        {model && <button type="button" className="model-clear" title={reset} aria-label={reset} disabled={busy}
          onClick={() => change("", null)}>{backup ? <X size={16}/> : <RotateCcw size={16}/>}</button>}
      </div>
      {unavailable && <small className="model-error" role="alert">所选模型不可用，请重新选择</small>}
    </div>;
  }

  return <section className="preferences-section memory-models" aria-label="记忆与压缩" data-memory-models>
    <div className="preferences-section-heading">
      <h3><Brain size={17} aria-hidden="true"/>记忆与压缩</h3>
      <span role="status">{busy ? "保存中…" : !summary && !error ? "读取中…" : !usable ? "请先连接模型" : ""}</span>
    </div>
    <div className="memory-model-fields">{field(false)}{field(true)}</div>
    {error && <p role="alert" className="model-error">{error}</p>}
  </section>;
}
