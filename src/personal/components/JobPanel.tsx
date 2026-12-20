import { useEffect, useRef, useState } from "react";
import { Ellipsis } from "lucide-react";
import { api, jobStageLabels, type Job } from "../api";
import { userErrorText } from "../../lib/http-errors";
import type { JobCardActions } from "./JobReportCard";

type Page = { jobs: Job[]; nextOffset: number | null };
type Receipt = { batchId: string; changed: { id: string }[]; skipped: { id: string; reason: string }[] };
type Notice = { text: string; undo?: string };
type Controls = { actions: JobCardActions; reload: () => void };

function useJobManagement(botId: string, reload: () => void) {
  const [notice, setNotice] = useState<Notice>();
  const [busy, setBusy] = useState(false);
  const lock = useRef(false);
  const [selected, setSelected] = useState<Job>();
  const [confirmStop, setConfirmStop] = useState(false);
  const toggle = (job?: Job) => {
    setSelected(previous => previous?.id === job?.id && previous?.taskId === job?.taskId && previous?.version === job?.version ? undefined : job);
    setConfirmStop(false);
  };
  const run = async (operation: () => Promise<Notice>) => {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    try {
      setNotice(await operation());
      toggle();
      reload();
    } catch (error) {
      setNotice({ text: userErrorText(error, "操作失败，请刷新后重试") });
    } finally { lock.current = false; setBusy(false); }
  };
  const change = (action: "archive" | "restore", jobs?: Job[], batchId?: string, success?: () => void) =>
    run(async () => {
      const targets = jobs?.map(({ id, taskId, version }) => ({ id, taskId, version }));
      const result = await api<Receipt>("jobs/" + action, { botId, targets, batchId, clientId: crypto.randomUUID() });
      success?.();
      const count = result.changed.length;
      const skipped = result.skipped.length ? `，跳过 ${result.skipped.length} 项（${result.skipped[0].reason}）` : "";
      return { text: `${action === "archive" ? "已归档" : "已移回"} ${count} 项${skipped}`,
        undo: action === "archive" && count ? result.batchId : undefined };
    });
  const more = (job: Job) => (job.canArchive || job.canRestore || job.canStop || job.stage === "review") &&
    <button type="button" className="job-more" aria-label={`更多操作：${job.title}`} aria-expanded={selected?.id === job.id && selected.taskId === job.taskId && selected.version === job.version}
      disabled={busy} onClick={() => toggle(job)}><Ellipsis size={17}/></button>;
  const options = (job: Job, actions: JobCardActions, reply: () => void) => {
    if (selected?.id !== job.id || selected.taskId !== job.taskId || selected.version !== job.version) return null;
    const target = { jobId: job.id, taskId: job.taskId, version: job.version };
    return <fieldset className="job-actions" disabled={busy} aria-label="任务操作">
      {confirmStop && job.canStop ? <>
        <span>停止后无法继续此任务。</span>
        <button type="button" onClick={() => setConfirmStop(false)}>取消</button>
        <button type="button" className="danger" onClick={() => void run(async () => {
          await api("jobs/stop", target); return { text: "已停止" };
        })}>确认停止</button>
      </> : <>
        {job.stage === "failed" && <button type="button" onClick={() => void run(async () => {
          await api("jobs/input", { ...target, text: "再试一次", clientId: crypto.randomUUID() }); return { text: "已提交重试" };
        })}>重试</button>}
        {(job.stage === "question" || (job.stage === "blocked" && (job.canArchive || job.canRestore))) &&
          <button type="button" onClick={() => { toggle(); reply(); }}>{job.stage === "question" ? "回复" : "继续"}</button>}
        {job.stage === "review" && <>
          <button type="button" onClick={() => { toggle(); actions.accept(job); }}>验收</button>
          <button type="button" onClick={() => { toggle(); actions.revise(job); }}>修改</button>
        </>}
        {job.canArchive && <button type="button" onClick={() => void change("archive", [job])}>归档</button>}
        {job.canRestore && <button type="button" onClick={() => void change("restore", [job])}>移回工作</button>}
        {job.canStop && <button type="button" className="danger" onClick={() => setConfirmStop(true)}>停止</button>}
      </>}
    </fieldset>;
  };
  const feedback = notice && <div className="job-actions job-feedback" role="status">
    <span>{notice.text}</span>
    {notice.undo && <button type="button" disabled={busy} onClick={() => void change("restore", undefined, notice.undo)}>撤销</button>}
    <button type="button" disabled={busy} onClick={() => setNotice(undefined)}>关闭</button>
  </div>;
  return { toggle, change, more, options, feedback, busy };
}

export function JobPanel({ botId, jobs, current, hasHistory, actions, reload }: Controls & {
  botId: string; jobs: Job[]; current?: string; hasHistory: boolean;
}) {
  const [offset, setOffset] = useState<number>();
  const history = offset !== undefined;
  const [page, setPage] = useState<Page>();
  const [failure, setFailure] = useState("");
  const [revision, refresh] = useState(0);
  const [selection, select] = useState<Job[]>();
  const control = useJobManagement(botId, () => { refresh(n => n + 1); reload(); });
  useEffect(() => {
    if (offset === undefined) return;
    const request = new AbortController();
    setFailure(""); setPage(undefined);
    void api<Page>(`jobs/history?botId=${encodeURIComponent(botId)}&offset=${offset}`, undefined, request.signal)
      .then(next => {
        if (request.signal.aborted) return;
        if (offset && !next.jobs.length) setOffset(Math.max(0,offset-25));
        else setPage(next);
      }).catch(error => { if (!request.signal.aborted) setFailure(userErrorText(error, "加载失败")); });
    return () => request.abort();
  }, [botId, offset, revision]);

  const candidates = jobs.filter(job => job.canArchive);
  const visible = history ? page?.jobs ?? [] : jobs;
  if (!jobs.length && !hasHistory && !history && !control.feedback) return null;
  return <section className="job-panel">
    <div className="job-panel-heading">
      <h2>{history ? "任务历史" : "后台任务"}</h2>
      {!history && candidates.length > 0 && !selection && <button type="button" onClick={() => {
        control.toggle(); select(candidates.filter(job => job.stage !== "question").slice(0,100));
      }}>批量归档</button>}
      {selection ? <button type="button" onClick={() => select(undefined)}>取消</button>
        : (history || hasHistory) && <button type="button" onClick={() => { control.toggle(); setPage(undefined); setOffset(history ? undefined : 0); }}>{history ? "返回" : "历史"}</button>}
    </div>
    {control.feedback}
    {history && (failure ? <button type="button" onClick={() => refresh(n => n+1)}>{failure} · 重试</button>
      : !page ? <p>加载中…</p> : !visible.length && <p>暂无历史任务</p>)}
    {selection && <div className="job-actions">
      <button type="button" disabled={control.busy || !selection.length} onClick={() => void control.change("archive", selection, undefined, () => select(undefined))}>归档所选（{selection.length}）</button>
    </div>}
    <div className="job-list" aria-label={history ? "任务历史" : "后台任务列表"}>
      {visible.map(job => {
        const checked = selection?.some(item => item.id === job.id);
        return <div className="job-item" key={job.id}>
          <div className="job-item-line">
            {selection && <input type="checkbox" aria-label={`选择${job.title}`} checked={checked}
              disabled={control.busy || (!checked && (!job.canArchive || selection.length >= 100))}
              onChange={() => select(checked ? selection.filter(item => item.id !== job.id) : [...selection, job])}/>}
            <button type="button" className={`job-row ${current === job.id ? "is-active" : ""}`} aria-current={current === job.id ? "true" : undefined}
              onClick={() => actions.open(job.id)}>
              <span className="job-row-main">
                <strong className="job-entry-title">{job.title}</strong>
                {history ? <span className="job-row-progress">{job.archivedAt ? "已归档 · " : ""}{new Date(job.archivedAt ?? job.endedAt ?? job.createdAt).toLocaleDateString()}</span>
                  : job.progress && <span className="job-row-progress">{job.progress}</span>}
              </span>
              <span className={`job-stage ${job.stage}`}>{jobStageLabels[job.stage]}</span>
            </button>
            {!selection && control.more(job)}
          </div>
          {!selection && control.options(job, actions, () => actions.open(job.id))}
        </div>;
      })}
    </div>
    {history && page && <div className="job-actions">
      {offset > 0 && <button type="button" onClick={() => setOffset(Math.max(0,offset-25))}>上一页</button>}
      {page.nextOffset != null && <button type="button" onClick={() => setOffset(page.nextOffset!)}>下一页</button>}
    </div>}
  </section>;
}

export { useJobManagement };
