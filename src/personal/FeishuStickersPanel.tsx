import { useCallback, useEffect, useRef, useState } from "react";
import { Plus, Trash2, Pencil, Check, X, Image as ImageIcon } from "lucide-react";
import { userErrorText } from "../lib/http-errors";
import { api, type FeishuStickerView } from "./api";

function fileToDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ""));
    reader.onerror = () => reject(new Error("读取图片失败"));
    reader.readAsDataURL(file);
  });
}

function parseTags(raw: string): string[] {
  return raw.split(/[,，、\n\r]+/).map(s => s.trim()).filter(Boolean);
}

/** Global shared Feishu sticker library manager. */
export function FeishuStickersPanel() {
  const [stickers, setStickers] = useState<FeishuStickerView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [adding, setAdding] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draft, setDraft] = useState({ name: "", tags: "", usageHint: "", data: "", preview: "" });
  const [editDraft, setEditDraft] = useState({ name: "", tags: "", usageHint: "" });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const fileInput = useRef<HTMLInputElement>(null);

  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      const res = await api<{ stickers: FeishuStickerView[] }>("feishu/stickers", undefined, signal);
      if (!signal?.aborted) setStickers(res.stickers ?? []);
    } catch (e) {
      if (!signal?.aborted) setError(userErrorText(e, "读取表情包库失败"));
    } finally {
      if (!signal?.aborted) setLoaded(true);
    }
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    void load(controller.signal);
    return () => controller.abort();
  }, [load]);

  const onFile = async (file: File | undefined) => {
    if (!file) return;
    if (file.size > 10 * 1024 * 1024) { setError("图片不能超过 10 MB"); return; }
    setError("");
    try {
      const dataUrl = await fileToDataUrl(file);
      const baseName = file.name.replace(/\.[^.]+$/, "").slice(0, 80);
      setDraft(prev => ({ ...prev, data: dataUrl, preview: dataUrl, name: prev.name || baseName }));
    } catch (e) {
      setError(userErrorText(e, "读取图片失败"));
    }
  };

  const create = async () => {
    if (!draft.name.trim() || !draft.data) return;
    setBusy(true); setError("");
    try {
      await api("feishu/stickers/create", {
        name: draft.name.trim(),
        tags: parseTags(draft.tags),
        usageHint: draft.usageHint.trim(),
        data: draft.data,
      });
      setDraft({ name: "", tags: "", usageHint: "", data: "", preview: "" });
      setAdding(false);
      await load();
    } catch (e) {
      setError(userErrorText(e, "添加失败"));
    } finally {
      setBusy(false);
    }
  };

  const startEdit = (sticker: FeishuStickerView) => {
    setEditingId(sticker.id);
    setEditDraft({ name: sticker.name, tags: sticker.tags.join(", "), usageHint: sticker.usageHint });
    setError("");
  };

  const saveEdit = async (id: string) => {
    if (!editDraft.name.trim()) return;
    setBusy(true); setError("");
    try {
      await api("feishu/stickers/update", {
        id,
        name: editDraft.name.trim(),
        tags: parseTags(editDraft.tags),
        usageHint: editDraft.usageHint.trim(),
      });
      setEditingId(null);
      await load();
    } catch (e) {
      setError(userErrorText(e, "保存失败"));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (id: string) => {
    setBusy(true); setError("");
    try {
      await api("feishu/stickers/delete", { id });
      if (editingId === id) setEditingId(null);
      await load();
    } catch (e) {
      setError(userErrorText(e, "删除失败"));
    } finally {
      setBusy(false);
    }
  };

  return <div className="connector-profile-section feishu-stickers-section">
    <div className="feishu-group-list-title">
      <h3>全局表情包库</h3>
      <div className="feishu-stickers-head-actions">
        <span>{stickers.length} 张</span>
        <button type="button" className="feishu-add" disabled={busy} onClick={() => { setAdding(!adding); setError(""); }}>
          <Plus size={14}/>{adding ? "收起" : "添加"}
        </button>
      </div>
    </div>
    {error && <p className="connector-feedback is-error" role="alert">{error}</p>}
    {adding && <form className="connector-surface feishu-sticker-form" onSubmit={event => { event.preventDefault(); void create(); }}>
      <div className="feishu-sticker-upload">
        <input ref={fileInput} type="file" accept="image/png,image/jpeg,image/webp,image/gif" hidden
          onChange={e => { void onFile(e.target.files?.[0]); e.target.value = ""; }}/>
        <button type="button" className="feishu-sticker-pick" disabled={busy} onClick={() => fileInput.current?.click()}>
          {draft.preview ? <img src={draft.preview} alt=""/> : <><ImageIcon size={18}/><span>选择图片</span></>}
        </button>
        <div className="feishu-sticker-fields">
          <input type="text" className="feishu-setting-input" placeholder="名称，例如：小土豆叹气" maxLength={80}
            value={draft.name} disabled={busy} onChange={e => setDraft({ ...draft, name: e.target.value })}/>
          <input type="text" className="feishu-setting-input" placeholder="标签（逗号分隔），例如：叹气, 无语, 摆烂"
            value={draft.tags} disabled={busy} onChange={e => setDraft({ ...draft, tags: e.target.value })}/>
          <input type="text" className="feishu-setting-input" placeholder="适用场景，例如：无语、累了、摆烂" maxLength={200}
            value={draft.usageHint} disabled={busy} onChange={e => setDraft({ ...draft, usageHint: e.target.value })}/>
        </div>
      </div>
      <div className="actions feishu-group-actions">
        <button type="button" disabled={busy} onClick={() => { setAdding(false); setDraft({ name: "", tags: "", usageHint: "", data: "", preview: "" }); }}>取消</button>
        <button type="submit" className="primary" disabled={busy || !draft.name.trim() || !draft.data}>{busy ? "保存中…" : "保存"}</button>
      </div>
    </form>}
    <div className="connector-surface feishu-stickers-list">
      {!loaded ? <p className="feishu-empty muted">正在读取表情包…</p>
        : stickers.length === 0 ? <p className="feishu-empty muted">暂无表情包</p>
        : stickers.map(sticker => <div key={sticker.id} className="feishu-sticker-row">
          <div className="feishu-sticker-thumb">
            {sticker.imageUrl ? <img src={sticker.imageUrl} alt={sticker.name} loading="lazy"/> : <ImageIcon size={18}/>}
          </div>
          {editingId === sticker.id ? <div className="feishu-sticker-edit">
            <input type="text" className="feishu-setting-input" maxLength={80} value={editDraft.name} disabled={busy}
              onChange={e => setEditDraft({ ...editDraft, name: e.target.value })}/>
            <input type="text" className="feishu-setting-input" placeholder="标签（逗号分隔）" value={editDraft.tags} disabled={busy}
              onChange={e => setEditDraft({ ...editDraft, tags: e.target.value })}/>
            <input type="text" className="feishu-setting-input" placeholder="适用场景" maxLength={200} value={editDraft.usageHint} disabled={busy}
              onChange={e => setEditDraft({ ...editDraft, usageHint: e.target.value })}/>
            <div className="feishu-sticker-row-actions">
              <button type="button" aria-label="保存" disabled={busy || !editDraft.name.trim()} onClick={() => void saveEdit(sticker.id)}><Check size={14}/></button>
              <button type="button" aria-label="取消" disabled={busy} onClick={() => setEditingId(null)}><X size={14}/></button>
            </div>
          </div> : <>
            <div className="feishu-sticker-meta">
              <strong>{sticker.name}</strong>
              <small>{[sticker.tags.join(" · "), sticker.usageHint].filter(Boolean).join(" — ") || "未设标签"}</small>
            </div>
            <div className="feishu-sticker-row-actions">
              <span className="feishu-sticker-count">{sticker.useCount}</span>
              <button type="button" aria-label={`编辑 ${sticker.name}`} disabled={busy} onClick={() => startEdit(sticker)}><Pencil size={14}/></button>
              <button type="button" aria-label={`删除 ${sticker.name}`} disabled={busy} onClick={() => void remove(sticker.id)}><Trash2 size={14}/></button>
            </div>
          </>}
        </div>)}
    </div>
  </div>;
}
