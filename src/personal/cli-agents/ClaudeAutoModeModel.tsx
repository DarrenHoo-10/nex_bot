import { useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight, ShieldCheck } from "lucide-react";
import { userErrorText } from "../../lib/http-errors";
import { fetchTeamSettings, saveTeamSettings } from "./api";

export function ClaudeAutoModeModel({ active }: { active: boolean }) {
  const [model, setModel] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [open, setOpen] = useState(false);
  const inFlight = useRef(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!active) { setOpen(false); return; }
    if (inFlight.current) return;
    let current = true;
    setModel(null);
    setError("");
    void fetchTeamSettings().then(settings => {
      if (current) setModel(settings.claudeAutoModeModel);
    }).catch(failure => {
      if (current) setError(userErrorText(failure, "读取失败"));
    });
    return () => { current = false; };
  }, [active]);

  async function save(id: string) {
    if (inFlight.current || model === null || id === model) return;
    inFlight.current = true;
    setSaving(true);
    setError("");
    try {
      const saved = await saveTeamSettings({ claudeAutoModeModel: id });
      if (saved.claudeAutoModeModel !== id) { setError("请更新 Core 后重试"); return; }
      setModel(id);
      setOpen(false);
    } catch (failure) {
      setError(userErrorText(failure, "保存失败"));
    } finally {
      inFlight.current = false;
      setSaving(false);
    }
  }

  const Chevron = open ? ChevronDown : ChevronRight;
  return <>
    <button type="button" className="ms-row has-icon" data-model-entry="claude-auto-mode" aria-expanded={open}
      disabled={model === null || saving} onClick={() => { setDraft(model ?? ""); setError(""); setOpen(!open); }}>
      <span className="ms-row-left">
        <span className="ms-row-ico" aria-hidden="true"><ShieldCheck size={15}/></span>
        <span className="ms-row-title">自动审批模型</span>
      </span>
      <span className="ms-row-right">
        <span className="ms-row-val">{model === null ? (error ? "未加载" : "读取中…") : model || "Claude Code 默认"}</span>
        <Chevron size={15} className="ms-row-chev" aria-hidden="true"/>
      </span>
    </button>
    {open && <form className="ms-approval-editor" onSubmit={event => { event.preventDefault(); void save(draft.trim()); }}>
      <input aria-label="Claude Code 自动审批模型 ID" placeholder="Claude Code 模型 ID" autoComplete="off" autoCapitalize="none"
        spellCheck={false} value={draft} disabled={saving} onChange={event => { setDraft(event.target.value); setError(""); }}/>
      <div className="preferences-actions">
        <button type="button" disabled={saving || !model} onClick={() => void save("")}>恢复默认</button>
        <button type="submit" className="primary" disabled={saving || draft.trim() === model}>{saving ? "保存中…" : "保存"}</button>
      </div>
    </form>}
    {error && <p role="alert" className="model-error">{error}</p>}
  </>;
}
