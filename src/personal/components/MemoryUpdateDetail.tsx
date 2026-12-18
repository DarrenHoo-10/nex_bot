import { useEffect, useMemo, useState } from "react";
import { Pencil, X } from "lucide-react";
import { userErrorText } from "../../lib/http-errors";
import { api } from "../api";
import { DiffBlock } from "../ui/code-block";
import { diffFile } from "../ui/text-diff";
import { FailureNotice } from "./FailureNotice";

export interface MemoryUpdateNotice {
  id: string;
  title: string;
  fromVersion: number;
  toVersion: number;
}

export interface MemoryDocumentDetail {
  id: string;
  title: string;
  scope: "bot" | "workspace";
  botId: string | null;
  version: number;
  updatedAt: number;
  content: string;
  previous: { version: number; title: string; content: string } | null;
}

function formatUpdatedAt(ms: number): string {
  if (!ms) return "";
  return new Date(ms).toLocaleString("zh-CN", {
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function MemoryUpdateDetail({
  notice,
  onClose,
  onEdit,
}: {
  notice: MemoryUpdateNotice;
  onClose: () => void;
  onEdit?: (detail: MemoryDocumentDetail) => void;
}) {
  const [detail, setDetail] = useState<MemoryDocumentDetail | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
  const [mode, setMode] = useState<"diff" | "full">("diff");

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError("");
    const query = `memory/document?id=${encodeURIComponent(notice.id)}&fromVersion=${encodeURIComponent(String(notice.fromVersion))}`;
    void api<MemoryDocumentDetail>(query, undefined, controller.signal)
      .then((next) => {
        if (controller.signal.aborted) return;
        setDetail(next);
        setMode(next.previous ? "diff" : "full");
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) setError(userErrorText(cause, "加载记忆详情失败"));
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [notice.id, notice.fromVersion, notice.toVersion]);

  const diff = useMemo(() => {
    if (!detail?.previous || detail.previous.content === detail.content) return null;
    return diffFile(detail.title || notice.title, detail.previous.content, detail.content);
  }, [detail, notice.title]);

  const hasPrevious = !!detail?.previous;
  const isNew = !!detail && !hasPrevious && (detail.version === 1 || notice.fromVersion === 0);
  const versionLabel = detail
    ? detail.previous
      ? `v${detail.previous.version} → v${detail.version}`
      : isNew
        ? `新增 · v${detail.version}`
        : `v${detail.version}`
    : "";
  const titleChanged = !!detail?.previous && detail.previous.title !== detail.title;

  return (
    <div className="memory-update-detail">
      <div className="modal-heading">
        <h2 title={detail?.title || notice.title}>{detail?.title || notice.title}</h2>
        <button type="button" aria-label="关闭记忆详情" onClick={onClose}>
          <X size={18} />
        </button>
      </div>

      {loading && !detail ? <p className="muted memory-update-state">加载中…</p> : null}
      {error ? <FailureNotice text={error} /> : null}

      {detail ? (
        <>
          <div className="memory-update-meta">
            <div className="memory-update-tags">
              <span className="memory-update-badge">{detail.scope === "workspace" ? "所有 Agent 共享" : "仅当前 Agent"}</span>
              <span className="memory-update-version">{versionLabel}</span>
              {detail.updatedAt ? <span className="memory-update-time">{formatUpdatedAt(detail.updatedAt)}</span> : null}
            </div>
            {hasPrevious ? (
              <div className="memory-update-tabs" role="tablist" aria-label="查看方式">
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode === "diff"}
                  onClick={() => setMode("diff")}
                >
                  变更
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode === "full"}
                  onClick={() => setMode("full")}
                >
                  全文
                </button>
              </div>
            ) : null}
          </div>

          {titleChanged && detail.previous ? (
            <div className="memory-update-title-change">
              <span className="memory-update-title-label">标题</span>
              <del>{detail.previous.title}</del>
              <span aria-hidden="true">→</span>
              <ins>{detail.title}</ins>
            </div>
          ) : null}

          <div className="memory-update-body">
            {mode === "diff" && hasPrevious ? (
              diff ? (
                <div className="memory-update-diff">
                  <DiffBlock file={diff} />
                </div>
              ) : (
                <p className="muted memory-update-state">正文无变动</p>
              )
            ) : (
              <pre className="memory-update-content">{detail.content || "（空）"}</pre>
            )}
          </div>
        </>
      ) : null}

      <div className="memory-update-actions">
        {detail && onEdit ? (
          <button type="button" className="secondary" onClick={() => onEdit(detail)}>
            <Pencil size={13} aria-hidden="true" />
            编辑
          </button>
        ) : (
          <span />
        )}
        <button type="button" className="primary" onClick={onClose}>
          关闭
        </button>
      </div>
    </div>
  );
}
