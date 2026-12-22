import { FailureNotice } from "./FailureNotice";
import { userErrorText } from "../../lib/http-errors";
import { useEffect, useState, type ReactNode } from "react";
import { X } from "lucide-react";
import { api, statuses, str, toolLabel, type PreviewItem, type RecordRow, type RoutineOccurrenceDetail as Detail, type ToolStep } from "../api";
import { ToolStepDetail } from "./ToolStepDetail";

export const routineStatusLabel = (status: string) => ({ pending: "等待开始", queued: "等待开始", running: "正在处理", retrying: "等待重试", succeeded: "已完成", failed: "未完成", rejected: "未获同意", skipped: "已跳过", cancelled: "已取消", paused: "已暂停", awaiting_approval: "等待你的确认", needs_reconciliation: "需要确认结果", cancelling: "正在停止" }[status] ?? statuses[status] ?? status);

const active = new Set(["pending", "queued", "running", "retrying", "awaiting_approval", "paused", "needs_reconciliation", "cancelling"]);
export const occurrenceStatus = (row: RecordRow) => row.status === "skipped" || row.status === "retrying" ? str(row.status) : str(row.task_status || row.status);
const time = (value: RecordRow[string] | undefined) => value ? new Date(Number(value)).toLocaleString("zh-CN") : "";
const reasons: Record<string, string> = { expired: "已过期", coalesced: "已合并到后续执行" };

/** The collapsed execution record of a background run (a routine occurrence or a job): its output and tool steps, each step opening its preview. */
export function RunTranscript({ messages, steps, renderContent }: { messages: RecordRow[]; steps: ToolStep[]; renderContent: (content: string, pending?: boolean) => ReactNode }) {
  const [step, setStep] = useState<ToolStep>();
  const [preview, setPreview] = useState<PreviewItem>();
  const [previewError, setPreviewError] = useState("");
  useEffect(() => {
    setPreview(undefined); setPreviewError("");
    if (!step) return;
    const controller = new AbortController();
    void api<PreviewItem>(`preview?callId=${encodeURIComponent(step.id)}`, undefined, controller.signal).then((item) => {
      if (!controller.signal.aborted) setPreview(item);
    }).catch((failure: unknown) => { if (!controller.signal.aborted) setPreviewError(userErrorText(failure, "加载失败")); });
    return () => controller.abort();
  }, [step]);
  return <>
    <details className="routine-disclosure routine-process"><summary>查看过程{steps.length ? <span>{steps.length} 个步骤</span> : null}</summary>
      {messages.map((message) => <div key={str(message.id)} className="routine-detail-message">{message.role === "system" ? <FailureNotice text={str(message.content)}/> : renderContent(str(message.content))}</div>)}
      {steps.length ? <div className="step-list">{steps.map((item) => <div className="step-item" key={item.id}>
        <button type="button" className="step-row" aria-expanded={step?.id === item.id ? "true" : undefined} onClick={() => setStep(step?.id === item.id ? undefined : item)} title={step?.id === item.id ? "点击收起" : "点击展开详情"}><span className={`step-dot ${item.status}`}/><strong>{toolLabel(item.tool_name)}</strong><small>{routineStatusLabel(item.status)}</small></button>
        {step?.id === item.id ? <div className="step-detail"><ToolStepDetail tool={item.tool_name} item={preview} loading={!preview && !previewError} error={previewError || undefined} fallback={step.preview}/></div> : null}
      </div>)}</div> : null}
      {!messages.length && !steps.length ? <p className="muted">还没有处理记录</p> : null}
    </details>
  </>;
}

export function RoutineOccurrenceDetail({ id, close, renderContent }: { id: string; close: () => void; renderContent: (content: string, pending?: boolean) => ReactNode }) {
  const [detail, setDetail] = useState<Detail>();
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [loading, setLoading] = useState(true);
  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const load = async () => {
      setLoading(true);
      let poll = true;
      try {
        const next = await api<Detail>(`routines/occurrence?id=${encodeURIComponent(id)}`, undefined, controller.signal);
        if (controller.signal.aborted) return;
        setDetail(next); setError("");
        poll = active.has(occurrenceStatus(next.occurrence));
      } catch (failure) {
        if (!controller.signal.aborted) setError(userErrorText(failure, "加载失败"));
      } finally {
        if (!controller.signal.aborted) {
          setLoading(false);
          if (poll) timer = setTimeout(() => void load(), 3000);
        }
      }
    };
    void load();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [id, refresh]);
  const occurrence = detail?.occurrence;
  const status = occurrence ? occurrenceStatus(occurrence) : "";
  const output = detail?.messages.filter((message) => message.role !== "user" && !!message.content) ?? [];
  const result = str(detail?.task?.result_summary);
  const latest = output.filter((message) => message.role === "assistant").at(-1);
  const hasResult = !!result || !!latest || !!detail?.streaming;
  const attempt = Number(occurrence?.attempt ?? 0);
  const maxAttempts = Number(occurrence?.max_attempts ?? 0);
  const retryAt = occurrence?.retry_at;
  const retryLine = status === "retrying" && retryAt
    ? `${attempt > 0 && maxAttempts > 0 ? `第 ${attempt}/${maxAttempts} 次未完成，` : ""}将于 ${time(retryAt)} 自动重试`
    : "";
  return <div className="routine-detail">
    <div className="modal-heading"><h2>{occurrence?.name || "执行详情"}</h2><button type="button" aria-label="关闭执行详情" onClick={close}><X size={18}/></button></div>
    <div className="routine-detail-toolbar"><span role="status" className={`routine-status ${status}`}>{routineStatusLabel(status)}</span><span className="routine-detail-date">{time(occurrence?.scheduled_at)}</span><button type="button" aria-label="刷新结果" disabled={loading} onClick={() => setRefresh((value) => value + 1)}>{loading ? "加载中…" : "刷新"}</button></div>
    {error ? <p role="alert">{error}</p> : null}
    {occurrence ? <>
      <section className="routine-result" aria-label="本次结果">
        <h3>{status === "running" ? "最新进展" : status === "retrying" ? "等待重试" : "本次结果"}</h3>
        {status === "failed" || status === "retrying"
          ? <FailureNotice text={status === "retrying" ? (str(occurrence.reason) || result) : (result || str(occurrence.reason))}/>
          : result ? renderContent(result) : detail?.streaming ? renderContent(detail.streaming, true) : latest ? renderContent(str(latest.content)) : null}
        {retryLine ? <p className="routine-detail-reason">{retryLine}</p> : null}
        {status !== "failed" && status !== "retrying" && occurrence.reason ? <p className="routine-detail-reason">{reasons[str(occurrence.reason)] ?? occurrence.reason}</p> : null}
        {status !== "failed" && status !== "retrying" && !hasResult && !occurrence.reason ? <p className="muted">{status === "skipped" || status === "cancelled" ? "本次未执行" : active.has(status) ? "有新进展会显示在这里" : "暂无结果"}</p> : null}
      </section>
      <RunTranscript messages={output} steps={detail?.steps ?? []} renderContent={renderContent}/>
      <details className="routine-disclosure"><summary>任务安排</summary>
        <p className="routine-detail-prompt">{occurrence.prompt}</p>
        <dl className="routine-detail-meta">
          {[["原定时间", occurrence.scheduled_at], ["开始时间", occurrence.started_at], ["下次重试", retryAt], ["完成时间", occurrence.finished_at]].map(([label, value]) => value ? <div key={String(label)}><dt>{label}</dt><dd>{time(value)}</dd></div> : null)}
          {attempt > 1 || status === "retrying" ? <div><dt>尝试次数</dt><dd>{maxAttempts > 0 ? `${attempt} / ${maxAttempts}` : String(attempt)}</dd></div> : null}
        </dl>
      </details>
    </> : null}
  </div>;
}
