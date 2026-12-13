import { useId, useRef, useState, type KeyboardEvent } from "react";
import { Brain, ChevronRight, Cpu, Search, Server, SlidersHorizontal } from "lucide-react";
import { listConnectionModels, listModels, modelName, str, type State } from "./api";
import { ModelPicker } from "./components/ModelPicker";
import { ImageModelSettings } from "./ImageModelSettings";
import { MemoryDashboard, useMemorySettings, type MemorySettings } from "./MemoryDashboard";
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
    </section>
  </>;
}

function ModelSettings({ state, memory, active, tab, onTab, refresh }: Props) {
  const id = useId();
  const nav = useRef<HTMLDivElement>(null);
  const connections = state.connections ?? [];
  const provider = connections.find(item => item.isDefault);
  const defaultModel = provider?.defaultModel || str(state.config?.default_model);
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
      <button type="button" className="model-default" onClick={() => onTab("providers")}>
        <Cpu size={20} aria-hidden="true"/>
        <span><small>默认模型{provider ? ` · ${provider.name}` : ""}</small>
          <strong title={defaultModel}>{modelName(provider, defaultModel) || "未配置"}</strong></span>
        <span>{connections.length ? "管理供应商" : "添加供应商"}<ChevronRight size={16} aria-hidden="true"/></span>
      </button>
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

function MemoryModelSettings({ state, memory }: Pick<Props, "state" | "memory">) {
  const { summary, busy, error, save } = memory;
  const provider = state.connections?.find(item => item.isDefault);
  const defaultModel = provider?.defaultModel || str(state.config?.default_model);
  const picker = {
    models: provider ? provider.models : state.modelVisibility?.models,
    names: provider?.names,
    disabled: !summary || busy || (!provider && !state.config),
    loadModels: () => provider ? listConnectionModels(provider.id)
      : listModels({ provider: str(state.config?.provider_id), endpoint: str(state.config?.endpoint), apiKey: "" }),
  };
  return <section className="preferences-section memory-models" aria-label="记忆与压缩" data-memory-models>
    <div className="preferences-section-heading">
      <h3><Brain size={17} aria-hidden="true"/>记忆与压缩</h3>
      <span role="status">{busy ? "保存中…" : !summary && !error ? "读取中…" : provider?.name ?? "请先连接模型"}</span>
    </div>
    <div className="memory-model-fields" key={JSON.stringify([provider?.id, state.config?.provider_id, state.config?.endpoint])}>
      <div className="field"><span>记忆模型</span>
        <ModelPicker {...picker} name="personalMemoryModel" label="选择记忆模型" value={summary?.model ?? ""}
          emptyLabel={`默认模型 · ${modelName(provider, defaultModel) || "未配置"}`}
          onChange={model => void save({ model })}/>
      </div>
      <div className="field"><span>备用模型</span>
        <ModelPicker {...picker} name="personalMemoryFallbackModel" label="选择备用模型" value={summary?.fallbackModel ?? ""}
          emptyLabel="不使用"
          onChange={fallbackModel => void save({ fallbackModel })}/>
      </div>
    </div>
    {error && <p role="alert" className="model-error">{error}</p>}
  </section>;
}
