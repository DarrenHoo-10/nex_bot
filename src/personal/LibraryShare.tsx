import { useEffect, useState } from "react";
import { Dialog } from "./ui/Dialog";
import { Button } from "./ui/Button";
import type { LibraryShareGroup, LibraryShares, LibraryShareUsage } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { LibraryStatus, postLibrary } from "./library-ui";
import { Select } from "./ui/Select";
import { Switch } from "./ui/Switch";

const usages: { value: LibraryShareUsage; label: string }[] = [{ value: "full", label: "整篇" }, { value: "phrases", label: "语录" }];

const keyOf = (group: LibraryShareGroup) => `${group.appId}:${group.chatId}`;

/** Where a document may be used: always the private chats, and each group the owner opens it to. A change counts at once. */
export function LibraryShare({ documentId, close, checkAccess }: {
  documentId: string; close(): void; checkAccess(error: unknown): boolean;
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

  const save = async (group: LibraryShareGroup, shared: boolean, options: { confirmed?: boolean; usage?: LibraryShareUsage } = {}) => {
    setSaving(keyOf(group));
    setError("");
    try {
      setShares(await postLibrary("shares", { documentId, appId: group.appId, chatId: group.chatId, shared, ...options }));
      setConfirming("");
    } catch (failure) {
      if (!checkAccess(failure)) setError(userErrorText(failure, "保存失败"));
    } finally { setSaving(""); }
  };
  const words = shares?.sensitiveWords.slice(0, 3).map(word => `「${word}」`).join("") ?? "";
  const open = shares?.groups.filter(group => group.shared).length ?? 0;

  return <Dialog open title="可用范围" className="lib-share" onClose={close} busy={!!saving}>
    {!shares ? <LibraryStatus error={error} retry={() => setAttempt(value => value + 1)}/> : <div className="lib-share-body">
      <div className="lib-share-document"><strong translate="no">{shares.title}</strong><span role="status">{open ? `私聊和 ${open} 个群` : "仅私聊"}</span></div>
      {shares.groups.length ? <ul>{shares.groups.map(group => {
        const key = keyOf(group), asked = confirming === key;
        return <li key={key}>
          <div>
            <span translate="no">{group.name}</span>
            <small>{asked ? `文档提到${words}` : group.assistant}</small>
          </div>
          {asked ? <>
            <Button size="sm" disabled={!!saving} onClick={() => setConfirming("")}>取消</Button>
            <Button variant="primary" size="sm" disabled={!!saving} onClick={() => void save(group, true, { confirmed: true })}>确认开放</Button>
          </> : <>
            {group.shared && <Select className="lib-share-usage" aria-label={`群「${group.name}」的用法`} options={usages} value={group.usage} disabled={!!saving}
              onChange={value => { if (value !== group.usage) void save(group, true, { usage: value as LibraryShareUsage }); }}/>}
            <Switch size="sm" aria-label={`允许群「${group.name}」使用`} checked={group.shared} disabled={!!saving}
            onChange={() => { if (!group.shared && words) setConfirming(key); else void save(group, !group.shared); }}/>
          </>}
        </li>;
      })}</ul> : <p>助手还没有加入飞书群</p>}
      {error && <p className="lib-editor-error" role="alert">{error}</p>}
    </div>}
  </Dialog>;
}
