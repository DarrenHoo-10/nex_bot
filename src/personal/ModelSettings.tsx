import { useEffect, useRef, useState } from "react";
import { ChevronLeft, ChevronRight, Image, Server, ShieldCheck, Sparkles } from "lucide-react";
import { userErrorText } from "../lib/http-errors";
import { api, str, type Connection, type State } from "./api";
import { fetchNextStepSettings, saveNextStepSettings } from "./cli-agents/api";
import { SettingsModelRow, type ModelChoice } from "./components/ModelMenu";
import { ImageModelSettings } from "./ImageModelSettings";
import { AutoApprovalSettings } from "./cli-agents/AutoApprovalSettings";
import { GlobalDispatchDefaults } from "./cli-agents/DispatchDefaultsSettings";
import { ProviderSettings } from "./ProviderSettings";

type ModelRoute = "root" | "providers" | "images" | "approval";

const ROUTE_TITLES: Record<Exclude<ModelRoute, "root">, string> = {
  providers: "供应商设置",
  approval: "自动审批",
  images: "生图模型",
};

interface Props {
  state: State;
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
  return <>
    <section id={`${sectionId}-model`} hidden={!active} aria-label="模型" className="preferences-panel">
      <ModelSettings state={state} refresh={refresh} active={active} route={route} onRoute={setRoute}/>
    </section>
  </>;
}

function canSelect(provider: Connection) {
  return provider.enabled && provider.configured;
}

function ModelSettings({ state, active, route, onRoute, refresh }: Props) {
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
        <div className="ms-group-head"><span className="ms-group-label">扩展</span></div>
        <div className="ms-card">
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

    {route === "images" && <div className="ms-subpage">
      <ImageModelSettings state={state} refresh={refresh} active={active && route === "images"}/>
    </div>}
  </div>;
}
