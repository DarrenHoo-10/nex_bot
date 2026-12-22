import { useEffect, useState, type Ref } from "react";
import { X } from "lucide-react";
import type { LibraryShareGroup, LibraryShares } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { LibraryStatus, postLibrary } from "./library-ui";
import { Switch } from "./ui/Switch";

const keyOf = (group: LibraryShareGroup) => `${group.appId}:${group.chatId}`;

/** Where a document may be used: always the private chats, and each group the owner opens it to. A change counts at once. */
export function LibraryShare({ documentId, close, checkAccess, closeRef }: {
  documentId: string; close(): void; checkAccess(error: unknown): boolean; closeRef: Ref<HTMLButtonElement>;
}) {
  const [shares, setShares] = useState<LibraryShares>();
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [saving, setSaving] = useState("");
  const [confirming, setConfirming] = useState("");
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

  const save = async (group: LibraryShareGroup, shared: boolean, confirmed = false) => {
    setSaving(keyOf(group));
    setError("");
    try {
      setShares(await postLibrary("shares", { documentId, appId: group.appId, chatId: group.chatId, shared, ...(confirmed ? { confirmed } : {}) }));
      setConfirming("");
    } catch (failure) {
      if (!checkAccess(failure)) setError(userErrorText(failure, "保存失败"));
    } finally { setSaving(""); }
  };
  const words = shares?.sensitiveWords.slice(0, 3).map(word => `「${word}」`).join("") ?? "";
  const open = shares?.groups.filter(group => group.shared).length ?? 0;

  return <section className="lib-editor-modal lib-share" role="dialog" aria-modal="true" aria-label="可用范围">
    <div className="lib-panel-heading">
      <h2>可用范围</h2>
      <button className="lib-icon" type="button" aria-label="关闭" onClick={close} ref={closeRef}><X size={18}/></button>
    </div>
    {!shares ? <LibraryStatus error={error} retry={() => setAttempt(value => value + 1)}/> : <div className="lib-editor-body">
      <div className="lib-share-document"><strong translate="no">{shares.title}</strong><span role="status">{open ? `私聊和 ${open} 个群` : "仅私聊"}</span></div>
      {shares.groups.length ? <ul>{shares.groups.map(group => {
        const key = keyOf(group), asked = confirming === key;
        return <li key={key}>
          <div>
            <span translate="no">{group.name}</span>
            <small>{asked ? `文档提到${words}` : group.assistant}</small>
          </div>
          {asked ? <>
            <button type="button" disabled={!!saving} onClick={() => setConfirming("")}>取消</button>
            <button type="button" disabled={!!saving} onClick={() => void save(group, true, true)}>确认开放</button>
          </> : <Switch size="sm" aria-label={`允许群「${group.name}」使用`} checked={group.shared} disabled={!!saving}
            onChange={() => { if (!group.shared && words) setConfirming(key); else void save(group, !group.shared); }}/>}
        </li>;
      })}</ul> : <p>助手还没有加入飞书群</p>}
      {error && <p className="lib-editor-error" role="alert">{error}</p>}
    </div>}
  </section>;
}
