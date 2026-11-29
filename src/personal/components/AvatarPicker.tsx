import { userErrorText } from "../../lib/http-errors";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { Check, Upload, X } from "lucide-react";
import { GRAPHIC_AVATARS } from "../avatars/graphic";
import { api, type RecordRow } from "../api";
import { appearanceOf, colors, shapes, companionColors, companionShapes, companionLabels, CUSTOM_AVATAR_MAX_BYTES, customAvatarMime, type Appearance, type CompanionState } from "../avatars/appearance";
import { AgentAvatar } from "./AgentAvatar";
import { characterCatalog, characterIds } from "../avatars/character-catalog";
import { localAvatarPreview, localAppearanceOf, saveLocalAppearance, type PreviewAppearance } from '../avatars/local-preview';

function readFileAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === "string" ? reader.result : "";
      const comma = result.indexOf(",");
      if (comma < 0) reject(new Error("无法读取所选图片"));
      else resolve(result.slice(comma + 1));
    };
    reader.onerror = () => reject(new Error("无法读取所选图片"));
    reader.readAsDataURL(file);
  });
}

async function uploadCustomAvatar(file: File): Promise<string> {
  if (!file.size) throw new Error("图片内容为空");
  if (file.size > CUSTOM_AVATAR_MAX_BYTES) throw new Error("图片不能超过 10 MB");
  const head = new Uint8Array(await file.slice(0, 12).arrayBuffer());
  if (!customAvatarMime(head)) throw new Error("仅支持 PNG、JPG、WebP 或 GIF 图片");
  const data = await readFileAsBase64(file);
  const uploaded = await api<{ id: string }>("bots/avatars", { data });
  return uploaded.id;
}

export function AvatarPicker({ bot, firstId, onChange, close }: { bot: RecordRow; firstId: string; onChange(): Promise<void>; close(): void }) {
  const [selected, setSelected] = useState<PreviewAppearance>(() => localAvatarPreview ? localAppearanceOf(bot,firstId) : appearanceOf(bot, firstId));
  const [previewState, setPreviewState] = useState<CompanionState>("idle");
  const [error, setError] = useState(""), [saving, setSaving] = useState(false), [uploading, setUploading] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const busy = saving || uploading;
  const apply = async () => {
    if (busy) return;
    setSaving(true); setError("");
    try {
      if (localAvatarPreview) {saveLocalAppearance(bot,selected);close();return;}
      await api("bots/appearance", { id: bot.id, appearance: selected, version: Number(bot.appearance_version ?? 0) }); await onChange(); close();
    }
    catch (e) { setError(userErrorText(e, "保存失败，请重试")); }
    finally { setSaving(false); }
  };
  return <div className="avatar-picker identity-picker" ref={root} onKeyDown={(event) => {
    if (event.key === "Escape" && busy) { event.stopPropagation(); return; }
    if (event.key !== "Tab") return;
    const buttons = [...root.current!.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
    if (event.shiftKey && document.activeElement === buttons[0]) { event.preventDefault(); buttons.at(-1)?.focus(); }
    else if (!event.shiftKey && document.activeElement === buttons.at(-1)) { event.preventDefault(); buttons[0]?.focus(); }
  }}>
    <div className="modal-heading"><div><span className="avatar-picker-eyebrow">NEXBOT COMPANIONS</span><h2>属于 {bot.name} 的形象</h2></div><button autoFocus className="icon-button" aria-label="关闭头像选择" disabled={busy} onClick={close}><X size={18}/></button></div>
    <div className="identity-editor-body" inert={saving}>
      <section className="identity-preview">
        <AgentAvatar appearance={selected} size={selected.kind === 'q' ? 180 : 104} state={previewState} animate/>
        <strong>{bot.name}</strong><span aria-live="polite">{companionLabels[previewState]}</span>
        <div className="identity-state-picker" aria-label="预览状态">{(["idle", "thinking", "working", "approval", "done", "offline"] as CompanionState[]).map((state) => <button type="button" key={state} aria-pressed={previewState === state} onClick={() => setPreviewState(state)}>{({ idle: "待命", thinking: "思考", working: "执行", approval: "待确认", done: "完成", offline: "断线" } as Record<string, string>)[state]}</button>)}</div>
        <small>{selected.kind === "portrait" || selected.kind === "custom" ? "预览状态" : "预览动效"}，不会启动任务</small>
      </section>
      <AvatarOptions selected={selected} setSelected={setSelected} onUploadingChange={setUploading}/>
    </div>
    {error && <p role="alert" className="identity-error">{error}</p>}
    <div className="avatar-picker-footer"><span>{localAvatarPreview ? '本地预览 · 仅此浏览器' : '应用后同步到此账号的其他设备'}</span><div><button type="button" disabled={busy} onClick={close}>取消</button><button type="button" className="primary" disabled={busy} onClick={() => void apply()}>{saving ? "保存中…" : "应用形象"}</button></div></div>
  </div>;
}

export function AvatarOptions({ selected, setSelected, onUploadingChange }: { selected: Appearance; setSelected(value: Appearance): void; onUploadingChange?(uploading: boolean): void }) {
  const color = selected.kind === "companion" ? selected.color : "teal";
  const shape = selected.kind === "companion" ? selected.shape : "soft";
  const fileInput = useRef<HTMLInputElement>(null);
  const mounted = useRef(true);
  const [uploadedCustomId, setUploadedCustomId] = useState<string | null>(() => selected.kind === "custom" ? selected.id : null);
  const [uploading, setUploading] = useState(false);
  const [uploadError, setUploadError] = useState("");
  const shownCustomId = selected.kind === "custom" ? selected.id : uploadedCustomId;

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; onUploadingChange?.(false); };
  }, [onUploadingChange]);

  const handleUpload = async (file: File) => {
    setUploading(true);
    onUploadingChange?.(true);
    setUploadError("");
    try {
      const id = await uploadCustomAvatar(file);
      if (!mounted.current) return;
      setUploadedCustomId(id);
      setSelected({ kind: "custom", id });
    } catch (e) {
      if (mounted.current) setUploadError(userErrorText(e, "上传失败，请重试"));
    } finally {
      if (mounted.current) {
        setUploading(false);
        onUploadingChange?.(false);
      }
    }
  };

  return <section className="identity-options" aria-label="角色">
        {!localAvatarPreview && <section className="custom-avatar-section" aria-label="自定义头像">
          <h3 className="identity-section-title">自定义头像</h3>
          <div className="custom-avatar-controls">
            {shownCustomId && <button
              type="button"
              className="custom-avatar-option"
              aria-label="选择自定义头像"
              aria-pressed={selected.kind === "custom" && selected.id === shownCustomId}
              disabled={uploading}
              onClick={() => setSelected({ kind: "custom", id: shownCustomId })}
            >
              <AgentAvatar appearance={{ kind: "custom", id: shownCustomId }} size={48}/>
              {selected.kind === "custom" && selected.id === shownCustomId && <Check size={14}/>}
            </button>}
            <div className="custom-avatar-upload">
              <input
                ref={fileInput}
                type="file"
                accept="image/png,image/jpeg,image/webp,image/gif"
                hidden
                onChange={(event) => {
                  const file = event.currentTarget.files?.[0];
                  event.currentTarget.value = "";
                  if (file) void handleUpload(file);
                }}
              />
              <button type="button" className="custom-avatar-upload-btn" disabled={uploading} onClick={() => fileInput.current?.click()}>
                <Upload size={14} aria-hidden="true"/>
                <span>{uploading ? "上传中…" : shownCustomId ? "更换图片" : "上传图片"}</span>
              </button>
              <span className="custom-avatar-hint">PNG / JPG / WebP / GIF，不超过 10 MB</span>
            </div>
          </div>
          {uploadError && <p role="alert" className="identity-error custom-avatar-error">{uploadError}</p>}
        </section>}
        <h3 className="identity-section-title">角色</h3>
        <div className="q-character-grid">{characterIds.map(id=><button key={id} type="button" className="q-avatar-option" aria-label={`选择${characterCatalog[id].name}`} aria-pressed={selected.kind === 'q' && selected.id === id} onClick={()=>setSelected({kind:'q',id})}><AgentAvatar appearance={{kind:'q',id}} size={88}/><span><strong>{characterCatalog[id].name}</strong></span>{selected.kind === 'q' && selected.id === id && <Check size={15}/>}</button>)}</div>
        <GraphicAvatarOptions selected={selected} select={setSelected}/>
        <section className="identity-originals" aria-label="基础角色">
          <h3 className="identity-section-title">基础角色</h3>
          <h3>轮廓</h3>
          <div className="identity-shapes">{companionShapes.map((id) => <button type="button" key={id} data-shape={id} aria-label={`选择${shapes[id].name}轮廓`} aria-pressed={selected.kind === "companion" && selected.shape === id} onClick={() => setSelected({ kind: "companion", shape: id, color })}><AgentAvatar appearance={{ kind: "companion", shape: id, color }} size={36}/></button>)}</div>
          <h3>专属颜色</h3>
          <div className="identity-colors">{companionColors.map((id) => <button type="button" key={id} data-color={id} aria-label={colors[id].name} aria-pressed={selected.kind === "companion" && selected.color === id} style={{ "--swatch": colors[id].value } as CSSProperties} onClick={() => setSelected({ kind: "companion", shape, color: id })}><span/>{selected.kind === "companion" && selected.color === id && <Check size={13}/>}</button>)}</div>
          <h3>搭配</h3>
          <div className="identity-presets">{companionShapes.flatMap((s) => companionColors.map((c) => <button type="button" key={s + c} data-preset={`${s}-${c}`} aria-label={`${colors[c].name}${shapes[s].name}`} aria-pressed={selected.kind === "companion" && selected.shape === s && selected.color === c} onClick={() => setSelected({ kind: "companion", shape: s, color: c })}><AgentAvatar appearance={{ kind: "companion", shape: s, color: c }} size={30}/></button>))}</div>
        </section>
  </section>;
}

function GraphicAvatarOptions({ selected, select }: { selected: PreviewAppearance; select(appearance: Appearance): void }) {
  return <div className="graphic-picker-grid">
    {GRAPHIC_AVATARS.map((avatar) => <button
      type="button"
      key={avatar.id}
      className="graphic-avatar-option"
      data-graphic-option={avatar.id}
      aria-label={`选择${avatar.description}的角色`}
      aria-pressed={selected.kind === "graphic" && selected.id === avatar.id}
      onClick={() => select({ kind: "graphic", id: avatar.id })}
    >
      <AgentAvatar appearance={{ kind: "graphic", id: avatar.id }} size={52}/>
    </button>)}
  </div>;
}
