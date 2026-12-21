import { userErrorText } from "../../lib/http-errors";
import { useEffect, useRef, useState, type CSSProperties, type KeyboardEvent } from "react";
import { Check, Upload, X } from "lucide-react";
import { plushArt } from "../../../shared/plush-art";
import { api, type RecordRow } from "../api";
import { appearanceOf, plushIds, companionLabels, CUSTOM_AVATAR_MAX_BYTES, customAvatarMime, type Appearance, type CompanionState } from "../avatars/appearance";
import { AgentAvatar } from "./AgentAvatar";
import { UserAvatar, UserAvatarPreview } from "./UserAvatar";
import { Button, Dialog } from "../ui";
import { userPortraits, type UserAppearance, type UserAvatarPreference } from "../../../shared/personal-appearance";

const previewStates = [
  ["idle", "待命"], ["thinking", "思考"], ["working", "执行"], ["approval", "待确认"],
  ["done", "完成"], ["failed", "失败"], ["paused", "暂停"], ["offline", "离线"],
] as const;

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

export async function uploadCustomAvatar(file: File): Promise<string> {
  if (!file.size) throw new Error("图片内容为空");
  if (file.size > CUSTOM_AVATAR_MAX_BYTES) throw new Error("图片不能超过 10 MB");
  const head = new Uint8Array(await file.slice(0, 12).arrayBuffer());
  if (!customAvatarMime(head)) throw new Error("仅支持 PNG、JPG、WebP 或 GIF 图片");
  const data = await readFileAsBase64(file);
  const uploaded = await api<{ id: string }>("bots/avatars", { data });
  return uploaded.id;
}

function pickerKeys(event: KeyboardEvent<HTMLDivElement>, busy: boolean) {
  if (event.key === "Escape" && busy) { event.stopPropagation(); return; }
  if (event.key !== "Tab") return;
  const controls = [...event.currentTarget.querySelectorAll<HTMLElement>("button:not(:disabled), input[type=checkbox]:not(:disabled)")];
  if (event.shiftKey && document.activeElement === controls[0]) { event.preventDefault(); controls.at(-1)?.focus(); }
  else if (!event.shiftKey && document.activeElement === controls.at(-1)) { event.preventDefault(); controls[0]?.focus(); }
}

export function UserAvatarPicker({ current, onChange, close }: {
  current: UserAvatarPreference; onChange(): Promise<void>; close(): void;
}) {
  // Hold the version that the picker opened with, even if another session updates the account.
  const [version] = useState(current.version);
  const [selected, setSelected] = useState(current.appearance);
  const selectedIndex = selected.kind === "preset" ? userPortraits.findIndex(item => item.id === selected.id) : -1;
  const activeIndex = Math.max(0, selectedIndex);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const [uploading, setUploading] = useState(false);
  const busy = saving || uploading;
  function choose(value: UserAppearance) {
    setError("");
    setSelected(value);
  }
  function moveSelection(event: KeyboardEvent<HTMLDivElement>) {
    const count = userPortraits.length;
    const next: Record<string, number> = {
      ArrowLeft: activeIndex - 1, ArrowRight: activeIndex + 1, ArrowUp: activeIndex - 3, ArrowDown: activeIndex + 3,
      Home: 0, End: count - 1,
    };
    if (busy || !Object.hasOwn(next, event.key)) return;
    event.preventDefault();
    const index = (next[event.key] + count) % count;
    event.currentTarget.querySelectorAll<HTMLButtonElement>("button")[index]?.focus();
    choose({ kind: "preset", id: userPortraits[index].id });
  }
  const apply = async () => {
    if (busy) return;
    setSaving(true);
    setError("");
    try {
      await api("user/avatar", { appearance: selected, version });
      await onChange();
      close();
    } catch (cause) {
      setError(userErrorText(cause, "保存失败，请重试"));
    } finally { setSaving(false); }
  };
  return <Dialog open variant="sheet" className="user-avatar-picker" title="我的头像" onClose={close}
    headerClassName="portrait-header" bodyClassName="portrait-form" busy={busy}>
    <div className="portrait-body" inert={busy}>
      <div className="portrait-preview">
        <UserAvatarPreview appearance={selected}/>
      </div>
      <div className="portrait-options">
        <div className="portrait-choices" role="radiogroup" aria-label="人物头像" onKeyDown={moveSelection}>
          {userPortraits.map(({ id, name }, index) => {
            const active = selectedIndex === index;
            return <button type="button" key={id} role="radio" aria-label={name} aria-checked={active} data-user-preset={id}
              tabIndex={index === activeIndex ? 0 : -1} className="portrait-choice" onClick={() => choose({ kind: "preset", id })}>
              <span className="portrait-face">
                <UserAvatar appearance={{ kind: "preset", id }} size={64} animated={false}/>
                {active && <Check size={19} aria-hidden="true"/>}
              </span>
            </button>;
          })}
        </div>
        <CustomAvatarOptions user selected={selected} setSelected={choose} onUploadingChange={setUploading}/>
      </div>
    </div>
    {error && <p role="alert" className="identity-error">{error}</p>}
    <div className="portrait-footer">
      <Button variant="ghost" disabled={busy} onClick={close}>取消</Button>
      <Button variant="primary" disabled={busy} onClick={() => void apply()}>{saving ? "保存中…" : "保存头像"}</Button>
    </div>
  </Dialog>;
}

export function AvatarPicker({ bot, firstId, onChange, close }: { bot: RecordRow; firstId: string; onChange(): Promise<void>; close(): void }) {
  const [selected, setSelected] = useState<Appearance>(() => appearanceOf(bot, firstId));
  const [previewState, setPreviewState] = useState<CompanionState>("idle");
  const [error, setError] = useState(""), [saving, setSaving] = useState(false), [uploading, setUploading] = useState(false);
  const [playback, setPlayback] = useState(0);
  const [jumping, setJumping] = useState(false);
  useEffect(() => {
    if (!jumping) return;
    const timer = window.setTimeout(() => setJumping(false), 920);
    return () => window.clearTimeout(timer);
  }, [jumping, playback]);
  const busy = saving || uploading;
  const apply = async () => {
    if (busy) return;
    setSaving(true); setError("");
    try {
      await api("bots/appearance", { id: bot.id, appearance: selected, version: Number(bot.appearance_version ?? 0) }); await onChange(); close();
    }
    catch (e) { setError(userErrorText(e, "保存失败，请重试")); }
    finally { setSaving(false); }
  };
  return <div className="avatar-picker identity-picker" onKeyDown={event => pickerKeys(event, busy)}>
    <div className="modal-heading"><div><h2>属于 {bot.name} 的形象</h2></div><button autoFocus className="icon-button" aria-label="关闭头像选择" disabled={busy} onClick={close}><X size={18}/></button></div>
    <div className="identity-editor-body" inert={saving}>
      <section className="identity-preview">
        {selected.kind !== "plush" ? <AgentAvatar appearance={selected} state={previewState} size={104}/> :
          <button type="button" className="plush-preview" aria-label="让角色跳一下" onClick={() => { setJumping(true); setPlayback(n => n + 1); }}
            onPointerMove={event => {
              if (event.pointerType === "touch" || previewState !== "idle") return;
              const rect = event.currentTarget.getBoundingClientRect();
              const x = event.clientX - rect.left - rect.width * .48, y = event.clientY - rect.top - rect.height * .39;
              const distance = Math.max(rect.width * .3, Math.hypot(x, y));
              event.currentTarget.style.setProperty("--gaze", `${12 * x / distance}% ${14 * y / distance}%`);
            }} onPointerLeave={event => event.currentTarget.style.removeProperty("--gaze")}>
            <AgentAvatar key={`${selected.id}-${previewState}-${playback}`} appearance={selected} size={208}
              state={jumping ? "done" : previewState} animate podium/>
          </button>}
        <strong>{selected.kind === "plush" ? plushArt[selected.id].name : selected.kind === "custom" ? "自定义头像" : "官方头像"}</strong>
        <span aria-live="polite">{companionLabels[previewState]}</span>
        <div className="identity-state-picker" role="group" aria-label="预览状态">
          {previewStates.map(([state, label]) => <button type="button" key={state} aria-pressed={previewState === state}
            onClick={() => { setJumping(false); setPreviewState(state); setPlayback(n => n + 1); }}>{label}</button>)}
        </div>
      </section>
      <AvatarOptions selected={selected} setSelected={value => { setJumping(false); setSelected(value); }} onUploadingChange={setUploading}/>
    </div>
    {error && <p role="alert" className="identity-error">{error}</p>}
    <div className="avatar-picker-footer"><span>应用后同步到此账号的其他设备</span><div><button type="button" disabled={busy} onClick={close}>取消</button><button type="button" className="primary" disabled={busy} onClick={() => void apply()}>{saving ? "保存中…" : "应用形象"}</button></div></div>
  </div>;
}

export function AvatarOptions({ selected, setSelected, onUploadingChange }: { selected: Appearance; setSelected(value: Appearance): void; onUploadingChange?(uploading: boolean): void }) {
  return <section className="identity-options" aria-label="角色">
    <div className="plush-options">
      {plushIds.map(id => {
        const active = selected.kind === "plush" && selected.id === id;
        return <button key={id} type="button" className="plush-option" data-plush-option={id}
          style={{ "--tint": plushArt[id].tint } as CSSProperties} aria-pressed={active}
          onClick={() => setSelected({ kind: "plush", id })}>
          <AgentAvatar appearance={{ kind: "plush", id }} size={84}/>
          {plushArt[id].name}
          {active && <Check size={15} aria-hidden="true"/>}
        </button>;
      })}
    </div>
    <CustomAvatarOptions selected={selected} setSelected={setSelected} onUploadingChange={onUploadingChange}/>
  </section>;
}

function CustomAvatarOptions({ selected, setSelected, onUploadingChange, user }: {
  selected: Appearance | UserAppearance;
  setSelected(value: { kind: "custom"; id: string }): void;
  onUploadingChange?(uploading: boolean): void;
  user?: boolean;
}) {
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

  useEffect(() => {
    if (user) setUploadError("");
  }, [user, selected]);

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

  const UploadButton = user ? Button : "button";
  return <section className="custom-avatar-section" aria-label="自定义头像">
      {!user && <h3 className="identity-section-title">自定义头像</h3>}
      <div className="custom-avatar-controls">
        {shownCustomId && <button
          type="button"
          className="custom-avatar-option"
          aria-label="选择自定义头像"
          aria-pressed={selected.kind === "custom" && selected.id === shownCustomId}
          disabled={uploading}
          onClick={() => setSelected({ kind: "custom", id: shownCustomId })}
        >
          {user ? <UserAvatar appearance={{ kind: "custom", id: shownCustomId }} animated={false} size={34}/> : <AgentAvatar appearance={{ kind: "custom", id: shownCustomId }} size={48}/>}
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
          <UploadButton type="button" className="custom-avatar-upload-btn" disabled={uploading} onClick={() => fileInput.current?.click()}>
            <Upload size={14} aria-hidden="true"/>
            <span>{uploading ? "上传中…" : shownCustomId ? "更换图片" : "上传图片"}</span>
          </UploadButton>
          {!user && <span className="custom-avatar-hint">PNG / JPG / WebP / GIF，不超过 10 MB</span>}
        </div>
      </div>
      {uploadError && <p role="alert" className="identity-error custom-avatar-error">{uploadError}</p>}
  </section>;
}
