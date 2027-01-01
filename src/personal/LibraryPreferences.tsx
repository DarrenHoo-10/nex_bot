import { useEffect, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { LibraryRequests, MemoryShelf } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api, modelName, str, type State } from "./api";
import { FeltLibraryMark } from "./components/FeltLibraryMark";
import { ModelMenu } from "./components/ModelMenu";
import { KnowledgeReminders } from "./KnowledgeReminders";
import { postLibrary, shortDate, statusOf, useLibrarySettings } from "./library-ui";
import { RetrievalSettings } from "./RetrievalSettings";
import { ConfirmDialog, Select, type SelectOption, Switch } from "./ui";
import { Fold } from "./ui/fold";
import { SegmentedControl } from "./ui/motion";
import { useMemorySettings } from "./useMemorySettings";

const SIZES = [{ value: "15", label: "小" }, { value: "16", label: "标准" }, { value: "18", label: "大" }] as const;

export function LibraryFontSize() {
  const { prefs, change } = useLibrarySettings();
  return <div className="pref-row">
    <div className="pref-copy"><strong>知识库字号</strong></div>
    <SegmentedControl label="知识库字号" value={String(prefs.size) as typeof SIZES[number]["value"]} options={SIZES}
      onChange={value => change({ size: Number(value) as 15 | 16 | 18 })}/>
  </div>;
}

function ChapterComposition({ active = true }: { active?: boolean }) {
  // undefined while loading; null when this Core has no bookshelf (then composing has no switch)
  const [shelf, setShelf] = useState<Pick<MemoryShelf, "composeEnabled"> | null>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    void api<MemoryShelf>("memory/library/shelf", undefined, controller.signal)
      .then(value => { if (!controller.signal.aborted) setShelf({ composeEnabled: value.composeEnabled }); })
      .catch(() => { if (!controller.signal.aborted) setShelf(null); });
    return () => controller.abort();
  }, [active]);

  const compose = (composeEnabled: boolean) => {
    setSaving(true);
    setError("");
    void postLibrary("options", { composeEnabled })
      .then(() => setShelf(value => value && { ...value, composeEnabled }))
      .catch((failure: unknown) => setError(userErrorText(failure, "设置保存失败")))
      .finally(() => setSaving(false));
  };

  if (shelf === null) return null;
  return <>
    <div className="ms-row">
      <span className="ms-row-title">后台整理章节</span>
      <Switch aria-label="后台整理章节" checked={!!shelf?.composeEnabled} disabled={!shelf || saving}
        onChange={event => compose(event.target.checked)}/>
    </div>
    {error && <p role="alert" className="model-error">{error}</p>}
  </>;
}

type OpenMemories = (id?: string) => void;

function RecentMemories({ open }: { open: OpenMemories }) {
  const [recent, setRecent] = useState<LibraryRequests["collected"]["response"]>();
  const [error, setError] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    void api<LibraryRequests["collected"]["response"]>("memory/library/collected", undefined, controller.signal)
      .then(value => { if (!controller.signal.aborted) setRecent(value); })
      .catch(failure => {
        if (!controller.signal.aborted && statusOf(failure) !== 404) setError(userErrorText(failure, "读取失败"));
      });
    return () => controller.abort();
  }, []);
  if (error) return <p role="alert" className="model-error">{error}</p>;
  if (!recent || !recent.total) return null;
  return <div className="library-recent">
    <div className="library-recent-head"><strong>最近记下</strong>
      <button type="button" className="ms-link" onClick={() => open()}>全部 {recent.total} 条<ChevronRight size={14}/></button>
    </div>
    {recent.items.map(item => <button key={item.id} type="button" className="ms-row" onClick={() => open(item.id)}>
      <span className="ms-row-title">{item.title}</span>
      <span className="ms-row-val">{item.source}</span>
      <time className="ms-row-sub">{shortDate.format(item.updatedAt)}</time>
    </button>)}
  </div>;
}

export function LibraryPreferences({ state, openMemories }: { state: State; openMemories: OpenMemories }) {
  const { summary, busy, error, save } = useMemorySettings(state, true);
  const [confirm, setConfirm] = useState(false);
  const [advanced, setAdvanced] = useState(false);
  const enabled = !!summary?.enabled;
  const platform = summary?.memoryModelSource === "platform";
  const offered = summary?.platformMemory?.available === true;
  const source = platform ? "platform" : "custom";
  const organizer = summary?.organizerBotId;
  const processor = organizer ? `bot:${organizer}` : source;
  const modelTitle = organizer ? "兜底模型" : "记忆模型";
  const sources: SelectOption[] = [{ value: "custom", label: "自定义模型" }];
  if (offered || platform) sources.unshift({ value: "platform", label: "平台模型", disabled: !offered });
  const processors: SelectOption[] = [...sources, ...(summary?.organizers ?? []).map(bot => ({
    value: `bot:${bot.id}`, label: `外部助手 · ${bot.name}`,
  }))];
  if (organizer && !processors.some(item => item.value === processor)) {
    processors.push({ value: processor, label: "外部助手不可用", disabled: true });
  }
  const connections = state.connections ?? [];
  const defaultProvider = connections.find(item => item.isDefault);
  const defaultModel = defaultProvider?.defaultModel || str(state.config?.default_model);
  const usable = connections.some(item => item.enabled && item.configured);

  function chooseProcessor(value: string) {
    if (value === "platform" || value === "custom") {
      // Clear the assistant in the same versioned write, even if the model source stays the same.
      void save({ memoryModelSource: value, ...(organizer ? { organizerBotId: null } : {}) });
    } else if (value.startsWith("bot:")) {
      void save({ organizerBotId: value.slice(4) });
    }
  }

  function field(backup: boolean) {
    const title = backup ? "备用模型" : modelTitle;
    const model = (backup ? summary?.fallbackModel : summary?.model) ?? "";
    const id = (backup ? summary?.fallbackConnectionId : summary?.modelConnectionId) ?? defaultProvider?.id ?? "";
    const provider = connections.find(item => item.id === id);
    const unavailable = !!model && (!provider?.enabled || !provider.configured || provider.models?.includes(model) === false);
    const empty = backup ? "不使用" : "默认 · " + (modelName(defaultProvider, defaultModel) || "未配置");
    const resetLabel = backup ? "不使用备用模型" : "恢复默认" + title;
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

  return <div className="model-settings ms-subpage library-preferences">
    <div className="ms-group" data-memory-models>
      <div className="ms-card">
        <div className="ms-row">
          <div className="ms-row-left">
            <FeltLibraryMark size={44}/>
            <div className="ms-row-title-wrap">
              <span className="ms-row-title">自动收集</span>
              <span className="ms-row-sub">从 Bot 对话和编程会话里记下重要内容</span>
            </div>
          </div>
          <Switch name="personalMemoryEnabled" aria-label="自动收集" checked={enabled} disabled={!summary || busy}
            onChange={event => event.target.checked ? void save({ enabled: true }) : setConfirm(true)}/>
        </div>
        <Fold open={enabled}>
          {enabled && <>
            <RecentMemories key={state.sync.privacyEpoch} open={openMemories}/>
            {processors.length > 1 && <div className="ms-row">
              <span className="ms-row-title">记忆处理</span>
              <Select aria-label="记忆处理" value={processor} disabled={busy} options={processors} onChange={chooseProcessor}/>
            </div>}
            {organizer && sources.length > 1 && <div className="ms-row">
              <span className="ms-row-title">兜底来源</span>
              <Select aria-label="兜底来源" value={source} disabled={busy} options={sources}
                onChange={value => { if (value === "custom" || value === "platform") void save({ memoryModelSource: value }); }}/>
            </div>}
            {platform ? <div className="ms-row">
              <span className="ms-row-title">{modelTitle}</span>
              <span className={offered ? "ms-row-val" : "ms-row-val is-error"}>
                {offered ? summary.platformMemory?.label || summary.platformMemory?.model || "平台模型" : "平台模型暂不可用"}
              </span>
            </div> : field(false)}
            {platform && (summary.platformMemory?.muse || summary.allowPlatformMuse) && <div className="ms-row">
              <span className="ms-row-title">允许平台 Muse 整理脱敏资料</span>
              <Switch name="allowPlatformMuse" aria-label="允许平台 Muse 整理脱敏资料" checked={!!summary.allowPlatformMuse}
                disabled={busy || (!summary.allowPlatformMuse && !summary.platformMemory?.muse)}
                onChange={event => void save({ allowPlatformMuse: event.target.checked })}/>
            </div>}
            {summary.knowledgeQueue && <div className="ms-row">
              <span className="ms-row-title">整理进度</span>
              <span className="ms-row-val">待处理 {summary.knowledgeQueue.pending} · 处理中 {summary.knowledgeQueue.running + summary.knowledgeQueue.received} · 待核对 {summary.knowledgeQueue.unknown}</span>
            </div>}
            {!!summary.knowledgeQueue?.lastFinished && <div className="ms-row">
              <span className="ms-row-title">最近整理</span>
              <span className="ms-row-val">{new Date(summary.knowledgeQueue.lastFinished).toLocaleString()}</span>
            </div>}
            {organizer && <div className="ms-row-sub memory-fallback-note">用于对话归档、删除复核和助手未接手的任务</div>}
            <div className="ms-row">
              <span className="ms-row-title">已用 Token</span>
              <span className="ms-row-val" data-memory-total>{summary.incomplete ? "≥ " : ""}{summary.totalTokens.toLocaleString()}</span>
            </div>
          </>}
        </Fold>
      </div>
      {error && <p role="alert" className="model-error">{error}</p>}
      <ConfirmDialog open={confirm} title="关闭自动收集？" description="已记下的内容会保留，但助手不再使用。"
        confirmLabel="关闭" onClose={() => setConfirm(false)} onConfirm={() => { setConfirm(false); void save({ enabled: false }); }}/>
    </div>
    <KnowledgeReminders/>
    <div className="ms-group">
      <div className="ms-card">
        <button type="button" className="ms-row" aria-expanded={advanced} onClick={() => setAdvanced(!advanced)}>
          <span className="ms-row-title">高级</span>
          {advanced ? <ChevronDown size={16}/> : <ChevronRight size={16}/>}
        </button>
        <Fold open={advanced}>
          {enabled && <>
            {!platform && field(true)}
            <ChapterComposition active={advanced}/>
          </>}
          <RetrievalSettings active={advanced} compact/>
        </Fold>
      </div>
    </div>
  </div>;
}
