import { useState } from "react";
import { Check, ChevronRight, Code2, Copy, Sparkles, X } from "lucide-react";
import type { CliRecalledMemoryContext, CliRecalledMemoryItem } from "../../../shared/cli-agents";
import { useCopyFeedback } from "../../lib/copy-text";
import "./recalled-memory-strip.css";

function RecalledMemoryRow({ item }: { item: CliRecalledMemoryItem }) {
  const copySource = item.snippet ? `${item.title}：${item.snippet}` : item.title;
  const { state, copy } = useCopyFeedback(copySource);
  const CopyIcon = state === "copied" ? Check : state === "failed" ? X : Copy;
  const copyLabel = state === "copied" ? "已复制" : state === "failed" ? "复制失败" : "复制该条记忆";
  const badgeText = item.kbSlug ? `知识库 · ${item.kbSlug}` : item.kindLabel;

  return (
    <div className="na-memory-recall-row" role="listitem">
      <div className="na-memory-recall-row-top">
        <span className="na-memory-kind" data-kind={item.kind}>{badgeText}</span>
      </div>
      <div className="na-memory-recall-title">{item.title}</div>
      {item.snippet ? <div className="na-memory-recall-snippet">{item.snippet}</div> : null}
      <button
        type="button"
        className="na-memory-recall-copy"
        data-copied={state === "copied" ? "1" : undefined}
        aria-label={copyLabel}
        title={copyLabel}
        onClick={copy}
      >
        <CopyIcon size={13} strokeWidth={1.85} aria-hidden="true" />
      </button>
    </div>
  );
}

export function RecalledMemoryStrip({ memory }: { memory: CliRecalledMemoryContext }) {
  const [open, setOpen] = useState(false);
  const [showRaw, setShowRaw] = useState(false);
  const count = memory.items.length;
  const triggerText = memory.mode === "index"
    ? `项目记忆摘要 · ${count} 条${memory.project ? ` · ${memory.project}` : ""}`
    : `已召回 ${count} 条记忆${memory.project ? ` · ${memory.project}` : ""}`;
  const singlePreview = count === 1 && !open ? memory.items[0]?.title : "";

  return (
    <div className="na-memory-recall" data-testid="cli-recalled-memory" data-open={open ? "1" : undefined}>
      <button
        type="button"
        className="na-memory-recall-toggle"
        aria-expanded={open}
        onClick={() => setOpen((current) => !current)}
      >
        <Sparkles size={13} strokeWidth={1.85} className="na-memory-recall-icon" aria-hidden="true" />
        <span className="na-memory-recall-label">{triggerText}</span>
        {singlePreview ? <span className="na-memory-recall-preview">· {singlePreview}</span> : null}
        <ChevronRight size={13} strokeWidth={1.9} className="na-memory-recall-chev" aria-hidden="true" />
      </button>

      {open ? (
        <div className="na-memory-recall-card" role="region" aria-label={memory.heading}>
          <div className="na-memory-recall-head">
            <Sparkles size={13} strokeWidth={1.85} aria-hidden="true" />
            <span className="na-memory-recall-heading">{memory.heading}</span>
            {memory.project ? <span className="na-memory-recall-scope">{memory.project}</span> : null}
            <button
              type="button"
              className="na-memory-recall-raw-btn"
              aria-pressed={showRaw}
              title={showRaw ? "查看结构化列表" : "查看原始注入内容"}
              onClick={() => setShowRaw((current) => !current)}
            >
              <Code2 size={12} strokeWidth={1.85} aria-hidden="true" />
              <span>{showRaw ? "结构化" : "原文"}</span>
            </button>
          </div>

          {showRaw ? (
            <pre className="na-memory-recall-raw">{memory.raw}</pre>
          ) : (
            <div className="na-memory-recall-list" role="list">
              {memory.items.map((item, index) => (
                <RecalledMemoryRow key={`${index}-${item.kind}-${item.title.slice(0, 24)}`} item={item} />
              ))}
            </div>
          )}
        </div>
      ) : null}
    </div>
  );
}
