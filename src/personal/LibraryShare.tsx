import { useEffect, useState } from "react";
import { Dialog } from "./ui/Dialog";
import { Button } from "./ui/Button";
import type { DocumentAccessLevel, LibraryShares } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { LibraryStatus, postLibrary } from "./library-ui";

const LEVELS: ReadonlyArray<{ level: DocumentAccessLevel; label: string; detail: string; rank: number }> = [
  { level: "L1", label: "L1 公开", detail: "对所有人开放", rank: 2 },
  { level: "L2", label: "L2 内部", detail: "对内部与群聊开放", rank: 1 },
  { level: "L3", label: "L3 仅自己", detail: "仅对自己开放", rank: 0 },
];

const rankOf = (level: DocumentAccessLevel) => LEVELS.find(item => item.level === level)?.rank ?? 0;

/** Document access tier selector (L1 public / L2 internal & group chats / L3 owner-only). Changes take effect at once. */
export function LibraryShare({ documentId, close, checkAccess }: {
  documentId: string; close(): void; checkAccess(error: unknown): boolean;
}) {
  const [shares, setShares] = useState<LibraryShares>();
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [saving, setSaving] = useState<DocumentAccessLevel | "">("");
  const [confirming, setConfirming] = useState<DocumentAccessLevel | "">("");
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setError("");
    void api<LibraryShares>(`memory/library/shares?documentId=${encodeURIComponent(documentId)}`, undefined, signal)
      .then(value => { if (!signal.aborted) setShares(value); })
      .catch((failure: unknown) => {
        if (!signal.aborted && !checkAccess(failure)) setError(userErrorText(failure, "读取失败"));
      });
    return () => controller.abort();
  }, [documentId, attempt, checkAccess]);

  const save = async (accessLevel: DocumentAccessLevel, confirmed = false) => {
    setSaving(accessLevel);
    setError("");
    try {
      setShares(await postLibrary("shares", { documentId, accessLevel, ...(confirmed ? { confirmed } : {}) }));
      setConfirming("");
    } catch (failure) {
      if (!checkAccess(failure)) setError(userErrorText(failure, "保存失败"));
    } finally { setSaving(""); }
  };
  const words = shares?.sensitiveWords.slice(0, 3).map(word => `「${word}」`).join("") ?? "";
  const currentMeta = LEVELS.find(item => item.level === shares?.accessLevel);

  return <Dialog open title="权限级别" className="lib-share" onClose={close} busy={!!saving}>
    {!shares ? <LibraryStatus error={error} retry={() => setAttempt(value => value + 1)}/> : <div className="lib-share-body">
      <div className="lib-share-document">
        <strong translate="no">{shares.title}</strong>
        <span role="status">{currentMeta?.label ?? shares.accessLevel}</span>
      </div>
      <ul role="radiogroup" aria-label="文档权限级别">{LEVELS.map(option => {
        const selected = shares.accessLevel === option.level;
        const asked = confirming === option.level;
        const broadening = rankOf(option.level) > rankOf(shares.accessLevel);
        return <li key={option.level} className={selected ? "is-selected" : undefined}>
          <div>
            <span>{option.label}</span>
            <small>{asked ? `文档提到${words}` : option.detail}</small>
          </div>
          {asked ? <>
            <Button size="sm" disabled={!!saving} onClick={() => setConfirming("")}>取消</Button>
            <Button variant="primary" size="sm" disabled={!!saving} onClick={() => void save(option.level, true)}>确认开放</Button>
          </> : selected ? (
            <span className="lib-share-active">当前</span>
          ) : (
            <Button size="sm" disabled={!!saving} aria-label={`设为 ${option.label}`}
              onClick={() => { if (broadening && words) setConfirming(option.level); else void save(option.level); }}>
              选择
            </Button>
          )}
        </li>;
      })}</ul>
      {error && <p className="lib-editor-error" role="alert">{error}</p>}
    </div>}
  </Dialog>;
}
