import { useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight, ShieldCheck } from "lucide-react";
import { APPROVAL_SCRIPT_LIMIT, type ApprovalConfig, type ApprovalReview, type ApprovalSettings } from "../../../shared/auto-approval";
import { userErrorText } from "../../lib/http-errors";
import type { Connection } from "../api";
import { SettingsModelRow } from "../components/ModelMenu";
import { fetchApprovalHistory, fetchAutoApproval, saveAutoApproval } from "./api";

const labels = { allow: "自动允许", deny: "自动拒绝", ask: "转人工" };

function ApprovalHistory() {
  const [open, setOpen] = useState(false);
  const [rows, setRows] = useState<ApprovalReview[]>();
  const [error, setError] = useState("");
  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    setError(""); setRows(undefined);
    void fetchApprovalHistory(controller.signal).then(list => {
      if (!controller.signal.aborted) setRows(list);
    }).catch(reason => {
      if (!controller.signal.aborted) setError(userErrorText(reason, "读取失败"));
    });
    return () => controller.abort();
  }, [open]);
  return <div className="ms-card ms-approval-log">
    <button type="button" className="ms-row" aria-expanded={open} onClick={() => setOpen(!open)}>
      <span className="ms-row-title">审批记录</span>{open ? <ChevronDown size={15}/> : <ChevronRight size={15}/>}
    </button>
    {open && (error ? <p role="alert" className="model-error">{error}</p> : !rows?.length
      ? <div className="ms-row ms-row-val">{rows ? "暂无记录" : "读取中…"}</div>
      : rows.map(row => <details key={row.id}>
        <summary><span>{row.source} · {row.tool}</span><strong data-decision={row.decision}>{labels[row.decision]}</strong></summary>
        <small>{new Date(row.createdAt).toLocaleString()}</small>
        <p>{row.summary}</p><p>{row.reason}</p>
        <small>{row.model} · v{row.version} · {row.elapsedMs} ms</small>
      </details>))}
  </div>;
}

export function AutoApprovalSettings({ connections }: { connections: Connection[] }) {
  const [config, setConfig] = useState<ApprovalConfig>();
  const [draft, setDraft] = useState("");
  const [loading, reload] = useState(0);
  const [saving, setSaving] = useState(false);
  const lock = useRef(false);
  const [error, setError] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    setConfig(undefined); setError("");
    void fetchAutoApproval(controller.signal).then(data => {
      if (controller.signal.aborted) return;
      setConfig(data); setDraft(data.script || data.defaultScript);
    }).catch(reason => {
      if (!controller.signal.aborted) setError(userErrorText(reason, "读取失败"));
    });
    return () => controller.abort();
  }, [loading]);

  async function save(patch: Partial<Omit<ApprovalSettings, "version">>) {
    if (!config || lock.current) return;
    lock.current = true; setSaving(true); setError("");
    try {
      const saved = await saveAutoApproval({ ...config, ...patch });
      setConfig(saved);
      if (patch.script !== undefined) setDraft(saved.script || saved.defaultScript);
    } catch (reason) {
      setError(userErrorText(reason, "保存失败"));
    } finally { lock.current = false; setSaving(false); }
  }

  const failure = error && <p role="alert" className="model-error">{error} <button type="button" onClick={() => reload(n => n + 1)}>重新加载</button></p>;
  if (!config) return failure || <span className="ms-row-val">读取中…</span>;
  const { enabled, selection, available, defaultScript } = config;
  const rules = config.script || defaultScript;
  const dirty = draft !== rules;
  return <div className="ms-subpage" data-approval-settings>
    <div className="ms-card">
      <label className="ms-row has-icon ms-row-toggle preferences-toggle">
        <span className="ms-row-left">
          <span className="ms-row-ico" aria-hidden="true"><ShieldCheck size={15}/></span>
          <span className="ms-row-title">自动审批</span>
        </span>
        <input type="checkbox" role="switch" checked={enabled} disabled={saving || (!enabled && !available)}
          onChange={event => void save(event.target.checked ? { enabled: true, script: draft } : { enabled: false })}/>
      </label>
      <SettingsModelRow connections={connections} title="审批模型" label="选择审批模型" disabled={saving}
        connectionId={selection?.connectionId} model={selection?.model}
        onFollowDefault={() => void save({ selection: null })}
        onChange={({ connectionId, model }) => void save({ selection: { connectionId, model } })}/>
    </div>
    {!available && <p className="model-error">审批模型不可用</p>}
    {failure}
    <section className="preferences-section ms-approval-editor">
      <div className="preferences-section-heading"><h3>审批规则</h3><span className="preferences-status">{draft.length} / {APPROVAL_SCRIPT_LIMIT}</span></div>
      <textarea className="team-script-input" spellCheck={false} aria-label="审批规则" maxLength={APPROVAL_SCRIPT_LIMIT}
        value={draft} disabled={saving} onChange={event => setDraft(event.target.value)}/>
      <div className="preferences-actions">
        <button type="button" disabled={saving || draft === defaultScript} onClick={() => setDraft(defaultScript)}>恢复默认</button>
        {dirty && <button type="button" disabled={saving} onClick={() => setDraft(rules)}>撤销修改</button>}
        <button type="button" className="primary" disabled={saving || !dirty} onClick={() => void save({ script: draft })}>保存规则</button>
      </div>
    </section>
    <ApprovalHistory/>
  </div>;
}
