import { useEffect, useRef, useState } from "react";
import { Brain, ChevronLeft, ChevronRight, Image, Server, ShieldCheck, Sparkles } from "lucide-react";
import { userErrorText } from "../lib/http-errors";
import { api, modelName, str, type Connection, type State } from "./api";
import { fetchNextStepSettings, saveNextStepSettings } from "./cli-agents/api";
import { ModelMenu, SettingsModelRow, type ModelChoice } from "./components/ModelMenu";
import { LibraryPreferences } from "./LibraryPreferences";
import { ImageModelSettings } from "./ImageModelSettings";
import { AutoApprovalSettings } from "./cli-agents/AutoApprovalSettings";
import { GlobalDispatchDefaults } from "./cli-agents/DispatchDefaultsSettings";
import { useMemorySettings, type MemorySettings } from "./MemoryDashboard";
import { ProviderSettings } from "./ProviderSettings";
import { RetrievalSettings } from "./RetrievalSettings";
import { Fold } from "./ui/fold";
import { Select } from "./ui/Select";

type ModelRoute = "root" | "providers" | "memory" | "images" | "approval";

const ROUTE_TITLES: Record<Exclude<ModelRoute, "root">, string> = {
  providers: "供应商设置",
  approval: "自动审批",
  memory: "记忆与压缩",
  images: "生图模型",
};

interface Props {
  state: State;
  memory: MemorySettings;
  active: boolean;
  route: ModelRoute;
  onRoute: (route: ModelRoute) => void;
  refresh: () => Promise<void>;
}

export function ModelSettingsPanels({ state, refresh, sectionId, category }: Pick<Props, "state" | "refresh"> & {
  sectionId: string; category: string;
}) {
  const [route, setRoute] = useState<ModelRoute>("root");
  const active = category === "model";
  useEffect(() => { if (!active) setRoute("root"); }, [active]);
  const memory = useMemorySettings(state, active && (route === "root" || route === "memory"));
  return <>
    <section id={`${sectionId}-model`} hidden={!active} aria-label="模型" className="preferences-panel">
      <ModelSettings state={state} refresh={refresh} active={active} route={route} onRoute={setRoute} memory={memory}/>
    </section>
  </>;
}

function canSelect(provider: Connection) {
  return provider.enabled && provider.configured;
}

function isModelUnavailable(connections: Connection[], connectionId: string, model: string): boolean {
  if (!model) return false;
  const provider = connections.find(item => item.id === connectionId);
  return !provider || !canSelect(provider) || provider.models?.includes(model) === false;
}

function ModelSettings({ state, memory, active, route, onRoute, refresh }: Props) {
  const connections = state.connections ?? [];
  const usable = connections.filter(canSelect);
  const defaultProvider = connections.find(item => item.isDefault);
  const defaultModelId = defaultProvider?.defaultModel || str(state.config?.default_model);
  const imageProviders = usable.filter(item => item.provider === "openai");
  const imageTotal = imageProviders.reduce((count, item) => count + (item.imageModels?.models.length ?? 0), 0);

  const [savingDefault, setSavingDefault] = useState(false);
  const [defaultError, setDefaultError] = useState("");
  const [nextStepEnabled, setNextStepEnabled] = useState(false);
  const [nextStepLoaded, setNextStepLoaded] = useState(false);
  const [savingNextStep, setSavingNextStep] = useState(false);
  const [nextStepError, setNextStepError] = useState("");
  const nextStepReqSeq = useRef(0);
  const nextStepFetchAbort = useRef<AbortController | null>(null);
  const nextStepSavingRef = useRef(false);

  useEffect(() => {
    if (!active || route !== "root" || nextStepSavingRef.current) return;
    const controller = new AbortController();
    nextStepFetchAbort.current?.abort();
    nextStepFetchAbort.current = controller;
    const seq = ++nextStepReqSeq.current;
    void fetchNextStepSettings(controller.signal)
      .then((res) => {
        if (controller.signal.aborted || nextStepReqSeq.current !== seq || nextStepSavingRef.current) return;
        setNextStepEnabled(res.enabled);
        setNextStepLoaded(true);
        setNextStepError("");
      })
      .catch((failure) => {
        if (controller.signal.aborted || nextStepReqSeq.current !== seq || nextStepSavingRef.current) return;
        setNextStepError(userErrorText(failure, "读取失败"));
      });
    return () => {
      controller.abort();
      if (nextStepFetchAbort.current === controller) nextStepFetchAbort.current = null;
    };
  }, [active, route]);

  const toggleNextStep = async (enabled: boolean) => {
    if (savingNextStep || nextStepSavingRef.current) return;
    const prev = nextStepEnabled;
    nextStepFetchAbort.current?.abort();
    const seq = ++nextStepReqSeq.current;
    nextStepSavingRef.current = true;
    setNextStepEnabled(enabled);
    setSavingNextStep(true);
    setNextStepError("");
    try {
      const saved = await saveNextStepSettings(enabled);
      if (nextStepReqSeq.current !== seq) return;
      setNextStepEnabled(saved.enabled);
      setNextStepLoaded(true);
    } catch (failure) {
      if (nextStepReqSeq.current !== seq) return;
      setNextStepEnabled(prev);
      setNextStepError(userErrorText(failure, "保存失败"));
    } finally {
      nextStepSavingRef.current = false;
      setSavingNextStep(false);
    }
  };
  const selectDefault = async ({ connectionId, model }: ModelChoice) => {
    const target = connections.find(item => item.id === connectionId);
    if (!target || savingDefault) return;
    setSavingDefault(true); setDefaultError("");
    try {
      await api("connections/default", { id: target.id, model, version: target.version });
      await refresh();
    } catch (failure) {
      setDefaultError(userErrorText(failure, "保存失败"));
    } finally { setSavingDefault(false); }
  };

  const memPrimaryId = memory.summary?.modelConnectionId ?? defaultProvider?.id ?? "";
  const memFallbackId = memory.summary?.fallbackConnectionId ?? defaultProvider?.id ?? "";
  const memPrimaryBad = !!memory.summary?.model && isModelUnavailable(connections, memPrimaryId, memory.summary.model);
  const memFallbackBad = !!memory.summary?.fallbackModel && isModelUnavailable(connections, memFallbackId, memory.summary.fallbackModel);
  const memStatus = !usable.length && !memory.summary?.organizerBotId
    ? { text: "未配置", cls: "is-empty" }
    : !memory.summary
      ? { text: memory.error ? "未加载" : "读取中…", cls: "is-empty" }
      : !memory.summary.enabled
        ? { text: "已关闭", cls: "is-empty" }
        : memPrimaryBad || memFallbackBad
          ? { text: "模型不可用", cls: "is-error" }
          : { text: "已开启", cls: "" };

  const imageStatus = !imageProviders.length
    ? { text: connections.length ? "无可用供应商" : "未启用", cls: "is-empty" }
    : imageTotal > 0
      ? { text: `已选 ${imageTotal} 个`, cls: "" }
      : { text: "未启用", cls: "is-empty" };

  return <div className="model-settings" data-model-settings data-route={route}>
    {route === "root" ? (
      <div className="preferences-panel-heading"><h2>模型</h2></div>
    ) : (
      <div className="ms-subhead">
        <button type="button" className="ms-back" onClick={() => onRoute("root")} aria-label="返回模型">
          <ChevronLeft size={16} aria-hidden="true"/><span>模型</span>
        </button>
        <ChevronRight size={14} className="ms-crumb-sep" aria-hidden="true"/>
        <h2>{ROUTE_TITLES[route]}</h2>
      </div>
    )}

    {route === "root" && <div className="ms-root">
      <div className="ms-group">
        <div className="ms-group-head"><span className="ms-group-label">基础</span></div>
        <div className="ms-card">
          <button type="button" className="ms-row has-icon" data-model-entry="providers" onClick={() => onRoute("providers")}>
            <span className="ms-row-left">
              <span className="ms-row-ico" aria-hidden="true"><Server size={15}/></span>
              <span className="ms-row-title">供应商设置</span>
            </span>
            <span className="ms-row-right">
              <span className={`ms-row-val${!connections.length ? " is-accent" : !usable.length ? " is-empty" : ""}`}>
                {!connections.length ? "去添加" : `${usable.length} 个已启用`}
              </span>
              <ChevronRight size={15} className="ms-row-chev" aria-hidden="true"/>
            </span>
          </button>

          <SettingsModelRow connections={connections} title="默认模型" label="选择默认供应商与模型"
            connectionId={defaultProvider?.id} model={defaultModelId} disabled={savingDefault}
            onChange={choice => void selectDefault(choice)}/>

          <GlobalDispatchDefaults active={active && route === "root"} variant="row"/>
          <button type="button" className="ms-row has-icon" data-model-entry="approval" onClick={() => onRoute("approval")}>
            <span className="ms-row-left"><span className="ms-row-ico" aria-hidden="true"><ShieldCheck size={15}/></span>
              <span className="ms-row-title">自动审批</span></span>
            <ChevronRight size={15} className="ms-row-chev"/>
          </button>
        </div>
        {defaultError && <p role="alert" className="model-error">{defaultError}</p>}
      </div>

      <div className="ms-group">
        <div className="ms-group-head"><span className="ms-group-label">记忆与扩展</span></div>
        <div className="ms-card">
          <button type="button" className="ms-row has-icon" data-model-entry="memory" onClick={() => onRoute("memory")}>
            <span className="ms-row-left">
              <span className="ms-row-ico" aria-hidden="true"><Brain size={15}/></span>
              <span className="ms-row-title">记忆与压缩</span>
            </span>
            <span className="ms-row-right">
              <span className={`ms-row-val ${memStatus.cls}`}>{memStatus.text}</span>
              <ChevronRight size={15} className="ms-row-chev" aria-hidden="true"/>
            </span>
          </button>

          <button type="button" className="ms-row has-icon" data-model-entry="images" disabled={!imageProviders.length} onClick={() => onRoute("images")}>
            <span className="ms-row-left">
              <span className="ms-row-ico" aria-hidden="true"><Image size={15}/></span>
              <span className="ms-row-title">生图模型</span>
            </span>
            <span className="ms-row-right">
              <span className={`ms-row-val ${imageStatus.cls}`}>{imageStatus.text}</span>
              <ChevronRight size={15} className="ms-row-chev" aria-hidden="true"/>
            </span>
          </button>

          <label className="ms-row has-icon ms-row-toggle preferences-toggle" data-model-entry="next-step">
            <span className="ms-row-left">
              <span className="ms-row-ico" aria-hidden="true"><Sparkles size={15}/></span>
              <span className="ms-row-title">下一步指令提示</span>
            </span>
            <input
              type="checkbox"
              role="switch"
              name="cliNextStepEnabled"
              checked={nextStepEnabled}
              disabled={!nextStepLoaded || savingNextStep}
              onChange={event => void toggleNextStep(event.target.checked)}
            />
          </label>
        </div>
        {nextStepError && <p role="alert" className="model-error">{nextStepError}</p>}
      </div>
    </div>}

    {/* Keep unsaved provider credentials draft intact when navigating back and forth. */}
    <div hidden={route !== "providers"}>
      <ProviderSettings state={state} refresh={refresh} active={active && route === "providers"}/>
    </div>

    {route === "approval" && <AutoApprovalSettings connections={connections}/>}

    {route === "memory" && <div className="ms-subpage">
      <MemoryModelSettings state={state} memory={memory}/>
      <RetrievalSettings active={active && route === "memory"} compact/>
      <LibraryPreferences active={active}/>
    </div>}

    {route === "images" && <div className="ms-subpage">
      <ImageModelSettings state={state} refresh={refresh} active={active && route === "images"}/>
    </div>}
  </div>;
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
    const unavailable = !!model && isModelUnavailable(connections, id, model);
    const empty = backup ? "不使用" : "默认 · " + (modelName(defaultProvider, defaultModel) || "未配置");
    const resetLabel = backup ? "不使用备用模型" : "恢复默认记忆模型";
    const change = (nextModel: string, connectionId: string | null) => void save(backup
      ? { fallbackModel: nextModel, fallbackConnectionId: connectionId } : { model: nextModel, modelConnectionId: connectionId });
    const display = model ? [modelName(provider, model), provider?.name ?? "供应商已删除"].join(" · ") : empty;
    return <ModelMenu
      connections={connections}
      selectionOnly
      allowCustom
      disabled={!summary || busy || !usable}
      choice={{ connectionId: id, model, reasoning: null }}
      label={"选择" + title}
      displayValue={display}
      clearAction={model ? { label: backup ? "不使用" : "恢复默认", ariaLabel: resetLabel, onClear: () => change("", null) } : undefined}
      triggerClassName="ms-row"
      triggerContent={<>
        <span className="ms-row-left">
          <span className="ms-row-title-wrap">
            <span className="ms-row-title">{title}</span>
            {unavailable ? <span className="ms-row-sub is-error" role="alert">所选模型不可用，请重新选择</span> : null}
          </span>
        </span>
        <span className="ms-row-right">
          <span className={`ms-row-val${unavailable ? " is-error" : !model && backup ? " is-empty" : ""}`}>
            {unavailable ? "不可用" : model ? <><strong>{modelName(provider, model)}</strong>{provider?.name ? ` · ${provider.name}` : " · 供应商已删除"}</> : empty}
          </span>
          <ChevronRight size={15} className="ms-row-chev" aria-hidden="true"/>
        </span>
      </>}
      onChange={choice => change(choice.model, choice.connectionId)}
    />;
  }

  const statusText = busy ? "保存中…" : !summary && !error ? "读取中…" : !usable ? "请先连接模型" : "";
  return <div className="ms-group" aria-label="记忆与压缩" data-memory-models>
    <div className="ms-group-head">
      <span className="ms-group-label">长期记忆</span>
      {statusText ? <span className="ms-group-status" role="status">{statusText}</span> : null}
    </div>
    <div className="ms-card">
      <label className="ms-row ms-row-toggle preferences-toggle">
        <span className="ms-row-left"><span className="ms-row-title">开启长期记忆</span></span>
        <input type="checkbox" role="switch" name="personalMemoryEnabled" checked={!!summary?.enabled} disabled={!summary || busy} onChange={event => void save({ enabled: event.target.checked })}/>
      </label>
      <Fold open={!!summary?.enabled} className="ms-row-fold">
        {summary?.organizers?.length ? <div className="ms-row">
          <span className="ms-row-left"><span className="ms-row-title">整理 Bot</span></span>
          <Select aria-label="选择整理 Bot" value={summary.organizerBotId ?? ""} disabled={busy}
            options={[{ value: "", label: "不使用" }, ...summary.organizers.map(bot => ({ value: bot.id, label: bot.name }))]}
            onChange={value => void save({ organizerBotId: value || null })}/>
        </div> : null}
        {field(false)}
        {field(true)}
      </Fold>
    </div>
    {error && <p role="alert" className="model-error">{error}</p>}
  </div>;
}
