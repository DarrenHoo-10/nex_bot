import { userErrorText } from "../lib/http-errors";
import { useEffect, useState } from "react";
import { Languages, NotebookText, X } from "lucide-react";
import { api, modelName, type Connection } from "./api";
import { ModelMenu, type ModelChoice } from "./components/ModelMenu";

interface Selection { connectionId: string; model: string }
interface Settings { selection: Selection | null; available: boolean; version: number; auto?: boolean }
const emptyChoice: ModelChoice = { connectionId: "", model: "", reasoning: null };

export function TranslationSettings({ connections, summary = false }: { connections: Connection[]; summary?: boolean }) {
  const route = summary ? "cli-agents/summary-settings" : "cli-agents/translation-settings";
  const label = summary ? "会话摘要模型" : "翻译服务";
  const Icon = summary ? NotebookText : Languages;
  const clearLabel = summary ? "不使用" : "关闭翻译";
  const [settings, setSettings] = useState<Settings>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [attempt, retry] = useState(0);
  const selected = settings?.selection;
  const provider = connections.find(connection => connection.id === selected?.connectionId);
  const available = !!(selected && (!summary || settings?.available) && provider?.enabled && provider.configured &&
    (provider.models === null || provider.models.includes(selected.model)));
  const usable = connections.some(connection => connection.enabled && connection.configured);

  useEffect(() => {
    const controller = new AbortController();
    void api<Settings>(route, undefined, controller.signal).then(setSettings, (failure: Error) => {
      if (!controller.signal.aborted) setError(userErrorText(failure));
    });
    return () => controller.abort();
  }, [attempt,route]);

  async function save(selection: Selection | null) {
    if (!settings || busy) return;
    setBusy(true);
    setError("");
    try {
      const saved = await api<Settings>(route, { selection, version: settings.version }, undefined, summary ? "PUT" : "POST");
      setSettings(saved);
      window.dispatchEvent(new CustomEvent(summary ? "nex-summary-settings" : "nex-translation-settings", {
        detail: summary
          ? (saved.version > 0 ? saved.available : null)
          : { enabled: saved.version > 0 ? saved.available : null, auto: saved.auto === true },
      }));
    } catch (failure) {
      setError(userErrorText(failure, "保存失败"));
      try { setSettings(await api<Settings>(route)); } catch { /* keep the original error */ }
    } finally {
      setBusy(false);
    }
  }

  return <section className="preferences-section" aria-label={label}>
    <div className="preferences-section-heading">
      <h3><Icon size={17} aria-hidden="true"/>{label}</h3>
      <span className="preferences-status" role="status" data-status={selected ? available ? "on" : "error" : "off"}>{busy ? "保存中…" : selected ? (available ? "已启用" : "所选模型不可用") : settings ? "未启用" : error ? "未加载" : "读取中…"}</span>
    </div>
    {settings ? <div className="model-service-actions">
      <ModelMenu connections={connections} choice={selected ? { ...selected, reasoning: null } : emptyChoice} label={summary ? "选择会话摘要模型" : "选择翻译模型"}
        displayValue={selected ? `${modelName(provider, selected.model)}${provider ? ` · ${provider.name}` : ""}` : "选择模型"}
        selectionOnly disabled={!usable || busy}
        onChange={({ connectionId, model }) => void save({ connectionId, model })}/>
      {selected && <button type="button" className="model-clear" title={clearLabel} aria-label={clearLabel} disabled={busy} onClick={() => void save(null)}><X size={16}/></button>}
    </div> : null}
    {settings && !usable && <span className="preferences-status">请先连接模型</span>}
    {error && <p role="alert" className="model-error">{error} {!settings && <button type="button" onClick={() => { setError(""); retry(value => value + 1); }}>重试</button>}</p>}
  </section>;
}
