import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type FormEvent } from "react";
import { Check, ChevronLeft, Plus, Shield, Upload, Users, X } from "lucide-react";
import { plushArt } from "../../../shared/plush-art";
import { userErrorText } from "../../lib/http-errors";
import { api, str, type RecordRow } from "../api";
import { plushIds, type Appearance } from "../avatars/appearance";
import { AgentAvatar } from "./AgentAvatar";
import { uploadCustomAvatar } from "./AvatarPicker";
import { MemberAngleField } from "./MemberAngleField";
import { EXTERNAL_BOT_PLATFORMS, type ExternalBotPlatform } from "../../../shared/external-bots";
import { EXTERNAL_BOT_AVATARS } from "./external-bot-avatars";
import { diffAngles } from "../group-discuss";

export type CreateHubMode = "menu" | "bot" | "group";

export interface CreateHubDialogProps {
  initialMode?: CreateHubMode;
  bots: RecordRow[];
  onClose(): void;
  onBotCreated(bot: { id: string; name: string; instructions: string; appearance_json: string }): void;
  onGroupCreated(id: string): void;
  onConnectExternal?(platform?: ExternalBotPlatform): void;
}

function hexRgba(hex: string, alpha: number): string {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${alpha})`;
}

export function CreateHubDialog({
  initialMode = "menu",
  bots,
  onClose,
  onBotCreated,
  onGroupCreated,
  onConnectExternal,
}: CreateHubDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const groupOpKey = useRef<{ digest: string; key: string } | null>(null);
  const mountedRef = useRef(true);

  const [mode, setMode] = useState<CreateHubMode>(initialMode);
  // Bot form state
  const [appearance, setAppearance] = useState<Appearance>({ kind: "plush", id: "blue" });
  const [uploadedCustomId, setUploadedCustomId] = useState<string | null>(null);
  const [jumping, setJumping] = useState(false);
  const [jumpTick, setJumpTick] = useState(0);
  const [botName, setBotName] = useState("");
  const [botInstructions, setBotInstructions] = useState("");
  const [uploading, setUploading] = useState(false);
  // Group form state
  const [groupName, setGroupName] = useState("");
  const [members, setMembers] = useState<string[]>([]);
  const [managers, setManagers] = useState<string[]>([]);
  const [angles, setAngles] = useState<Record<string, string>>({});
  // Shared submission state
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");

  const busy = saving || uploading;
  const canGoBack = initialMode === "menu" && mode !== "menu";

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    dialog.dataset.dark =
      document.documentElement.dataset.dark ??
      dialog.closest<HTMLElement>("[data-dark]")?.dataset.dark ??
      "0";
    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    return () => {
      if (dialog.open) {
        if (typeof dialog.close === "function") dialog.close();
        else dialog.removeAttribute("open");
      }
    };
  }, []);

  useEffect(() => {
    if (!jumping) return;
    const timer = window.setTimeout(() => setJumping(false), 920);
    return () => window.clearTimeout(timer);
  }, [jumping, jumpTick]);

  const switchMode = (next: CreateHubMode) => {
    if (busy) return;
    setError("");
    setMode(next);
  };

  const handleUpload = async (file: File) => {
    if (busy) return;
    setUploading(true);
    setError("");
    try {
      const id = await uploadCustomAvatar(file);
      if (!mountedRef.current) return;
      setUploadedCustomId(id);
      setAppearance({ kind: "custom", id });
      setJumping(false);
    } catch (cause) {
      if (mountedRef.current) setError(userErrorText(cause, "上传失败，请重试"));
    } finally {
      if (mountedRef.current) setUploading(false);
    }
  };

  const submitBot = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = botName.trim();
    if (busy || !trimmed) return;
    setSaving(true);
    setError("");
    try {
      const { id } = await api<{ id: string }>("bots", {
        name: trimmed,
        instructions: botInstructions,
        appearance,
      });
      if (!mountedRef.current) return;
      onBotCreated({ id, name: trimmed, instructions: botInstructions.trim(), appearance_json: JSON.stringify(appearance) });
    } catch (cause) {
      if (mountedRef.current) {
        setError(userErrorText(cause, "创建失败，请重试"));
        setSaving(false);
      }
    }
  };

  const submitGroup = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = groupName.trim();
    if (busy || !trimmed) return;
    const changedAngles = diffAngles(undefined, angles, members);
    const body = {
      name: trimmed,
      memberIds: members,
      managerIds: managers.filter((m) => members.includes(m)),
      rules: changedAngles ? { angles: changedAngles } : null,
    };
    const digest = JSON.stringify(body);
    if (groupOpKey.current?.digest !== digest) {
      groupOpKey.current = { digest, key: crypto.randomUUID() };
    }
    setSaving(true);
    setError("");
    try {
      const result = await api<{ id: string }>("groups/create", {
        ...body,
        clientId: groupOpKey.current.key,
      });
      groupOpKey.current = null;
      window.dispatchEvent(new Event("nex-group-change"));
      if (!mountedRef.current) return;
      onGroupCreated(result.id);
    } catch (cause) {
      if (mountedRef.current) {
        setError(userErrorText(cause, "创建群组失败，请重试"));
        setSaving(false);
      }
    }
  };

  const toggleMember = (id: string) => {
    if (busy) return;
    setMembers((prev) => {
      if (prev.includes(id)) {
        setManagers((mgrs) => mgrs.filter((m) => m !== id));
        return prev.filter((item) => item !== id);
      }
      return [...prev, id];
    });
  };

  const toggleManager = (id: string) => {
    if (busy) return;
    setManagers((prev) => (prev.includes(id) ? prev.filter((m) => m !== id) : [...prev, id]));
  };

  const botTint = appearance.kind === "plush" ? plushArt[appearance.id].tint : "#4579ff";
  const auraStyle: CSSProperties =
    mode === "menu"
      ? ({
          "--hub-aura-1": "transparent",
          "--hub-aura-2": "transparent",
        } as CSSProperties)
      : mode === "bot"
        ? ({
            "--hub-aura-1": hexRgba(botTint, 0.22),
            "--hub-aura-2": "transparent",
          } as CSSProperties)
        : ({
            "--hub-aura-1": "rgba(35, 197, 144, 0.20)",
            "--hub-aura-2": "rgba(69, 121, 255, 0.12)",
          } as CSSProperties);

  const pickedBots = bots.filter((b) => members.includes(str(b.id)));
  const shownCustomId = appearance.kind === "custom" ? appearance.id : uploadedCustomId;
  const stageLabel = appearance.kind === "plush" ? plushArt[appearance.id].name : "自定义头像";

  return (
    <dialog
      ref={dialogRef}
      className={`create-hub-dialog${mode === "menu" ? " is-entry" : ""}`}
      aria-label={mode === "menu" ? "新建" : mode === "bot" ? "创建助手" : "新建群组"}
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onClose();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div className="create-hub-vessel" style={auraStyle}>
        <div className="create-hub-aura" aria-hidden="true" />
        <header className="create-hub-head">
          {canGoBack ? (
            <button
              type="button"
              className="create-hub-nav-btn"
              aria-label="返回"
              disabled={busy}
              onClick={() => switchMode("menu")}
            >
              <ChevronLeft size={18} />
            </button>
          ) : (
            <span aria-hidden="true" />
          )}
          {mode === "menu" ? (
            <span aria-hidden="true" />
          ) : (
            <h2>{mode === "bot" ? "创建助手" : "新建群组"}</h2>
          )}
          <button
            type="button"
            className="create-hub-nav-btn"
            aria-label="关闭"
            disabled={busy}
            onClick={onClose}
          >
            <X size={17} />
          </button>
        </header>

        {mode === "menu" ? (
          <div className="create-hub-body" key="menu">
            <div className="create-hub-bento">
              <button type="button" className="create-hub-tile is-bot" onClick={() => switchMode("bot")}>
                <div className="create-hub-art" aria-hidden="true">
                  <div className="create-hub-solo">
                    <AgentAvatar appearance={{ kind: "plush", id: "blue" }} size={84} animate podium />
                  </div>
                </div>
                <strong>创建助手</strong>
                <span className="create-hub-sub">独立对话与记忆</span>
              </button>
              <button type="button" className="create-hub-tile is-group" onClick={() => switchMode("group")}>
                <div className="create-hub-art" aria-hidden="true">
                  <div className="create-hub-constellation">
                    <span className="orb o1">
                      <AgentAvatar appearance={{ kind: "plush", id: "apricot" }} size={56} />
                    </span>
                    <span className="orb o2">
                      <AgentAvatar appearance={{ kind: "plush", id: "iris" }} size={56} />
                    </span>
                    <span className="orb o3">
                      <AgentAvatar appearance={{ kind: "plush", id: "green" }} size={66} animate />
                    </span>
                  </div>
                </div>
                <strong>新建群组</strong>
                <span className="create-hub-sub">多助手协作</span>
              </button>
            </div>
            {onConnectExternal ? (
              <div className="create-hub-external" role="group" aria-label="外部 Bot">
                <div className="create-hub-external-marks">
                  {EXTERNAL_BOT_PLATFORMS.map((item) => (
                    <button
                      key={item.id}
                      type="button"
                      className={`create-hub-external-avatar is-${item.id}`}
                      aria-label={`接入 ${item.name}`}
                      title={`接入 ${item.name}`}
                      onClick={() => onConnectExternal(item.id)}
                    >
                      <img src={EXTERNAL_BOT_AVATARS[item.id]} alt="" draggable={false} />
                    </button>
                  ))}
                </div>
              </div>
            ) : null}
          </div>
        ) : mode === "bot" ? (
          <form className="create-hub-form" key="bot" onSubmit={(event) => void submitBot(event)}>
            <div className="create-hub-body">
              <div className="create-hub-portrait">
                <button
                  type="button"
                  className="create-hub-stage-btn"
                  style={{ "--stage-glow": hexRgba(botTint, 0.34) } as CSSProperties}
                  aria-label={appearance.kind === "plush" ? `让${stageLabel}跳一下` : "更换自定义头像"}
                  disabled={busy}
                  onPointerMove={(event) => {
                    if (event.pointerType === "touch" || appearance.kind !== "plush" || jumping) return;
                    const rect = event.currentTarget.getBoundingClientRect();
                    const x = event.clientX - rect.left - rect.width * 0.48;
                    const y = event.clientY - rect.top - rect.height * 0.39;
                    const dist = Math.max(rect.width * 0.3, Math.hypot(x, y));
                    event.currentTarget.style.setProperty("--gaze", `${(12 * x) / dist}% ${(14 * y) / dist}%`);
                  }}
                  onPointerLeave={(event) => event.currentTarget.style.removeProperty("--gaze")}
                  onClick={() => {
                    if (appearance.kind === "custom") {
                      fileInputRef.current?.click();
                      return;
                    }
                    setJumping(true);
                    setJumpTick((n) => n + 1);
                  }}
                >
                  {appearance.kind === "plush" ? (
                    <AgentAvatar
                      key={`${appearance.id}-${jumpTick}`}
                      appearance={appearance}
                      size={122}
                      state={jumping ? "done" : "idle"}
                      animate
                      podium
                    />
                  ) : (
                    <AgentAvatar appearance={appearance} size={92} />
                  )}
                </button>
                <span className="create-hub-stage-name">{uploading ? "上传中…" : stageLabel}</span>

                <div className="create-hub-dock" role="radiogroup" aria-label="选择头像">
                  {plushIds.map((id) => {
                    const active = appearance.kind === "plush" && appearance.id === id;
                    return (
                      <button
                        key={id}
                        type="button"
                        className={`create-hub-chip${active ? " is-active" : ""}`}
                        style={{ "--chip-tint": plushArt[id].tint } as CSSProperties}
                        role="radio"
                        aria-checked={active}
                        aria-label={plushArt[id].name}
                        title={plushArt[id].name}
                        disabled={busy}
                        onClick={() => {
                          setJumping(false);
                          setAppearance({ kind: "plush", id });
                        }}
                      >
                        <AgentAvatar appearance={{ kind: "plush", id }} size={34} />
                      </button>
                    );
                  })}
                  {shownCustomId ? (
                    <button
                      type="button"
                      className={`create-hub-chip${appearance.kind === "custom" ? " is-active" : ""}`}
                      style={{ "--chip-tint": "var(--brand)" } as CSSProperties}
                      role="radio"
                      aria-checked={appearance.kind === "custom"}
                      aria-label="自定义头像，再次点击可更换"
                      title="自定义头像，再次点击可更换"
                      disabled={busy}
                      onClick={() => {
                        if (appearance.kind === "custom") {
                          fileInputRef.current?.click();
                        } else {
                          setJumping(false);
                          setAppearance({ kind: "custom", id: shownCustomId });
                        }
                      }}
                    >
                      <AgentAvatar appearance={{ kind: "custom", id: shownCustomId }} size={32} />
                      <span className="create-hub-chip-badge" aria-hidden="true">
                        <Plus size={8} strokeWidth={3} />
                      </span>
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="create-hub-upload-chip"
                      aria-label="上传自定义头像"
                      title="上传自定义头像"
                      disabled={busy}
                      onClick={() => fileInputRef.current?.click()}
                    >
                      <Upload size={15} />
                    </button>
                  )}
                </div>
                <input
                  ref={fileInputRef}
                  type="file"
                  accept="image/png,image/jpeg,image/webp,image/gif"
                  hidden
                  onChange={(event) => {
                    const file = event.currentTarget.files?.[0];
                    event.currentTarget.value = "";
                    if (file) void handleUpload(file);
                  }}
                />
              </div>

              <div className="create-hub-fields">
                <label className="create-hub-field">
                  <span className="create-hub-cap">
                    <span>名字</span>
                    <small>{botName.length ? `${botName.length}/80` : ""}</small>
                  </span>
                  <input
                    className="create-hub-input is-hero"
                    name="name"
                    required
                    maxLength={80}
                    placeholder="给新助手起个名字"
                    value={botName}
                    disabled={saving}
                    onChange={(event) => setBotName(event.target.value)}
                  />
                </label>
                <label className="create-hub-field">
                  <span className="create-hub-cap">
                    <span>身份与职责</span>
                    <small>选填</small>
                  </span>
                  <textarea
                    className="create-hub-textarea"
                    name="instructions"
                    rows={3}
                    placeholder="角色、职责或偏好的沟通方式"
                    value={botInstructions}
                    disabled={saving}
                    onChange={(event) => setBotInstructions(event.target.value)}
                  />
                </label>
              </div>
              {error ? (
                <p className="create-hub-error" role="alert">
                  {error}
                </p>
              ) : null}
            </div>

            <footer className="create-hub-foot">
              <button type="button" className="create-hub-btn" disabled={busy} onClick={onClose}>
                取消
              </button>
              <button
                type="submit"
                className="create-hub-btn is-primary"
                disabled={busy || !botName.trim()}
              >
                {saving ? "创建中…" : "创建助手"}
              </button>
            </footer>
          </form>
        ) : (
          <form className="create-hub-form" key="group" onSubmit={(event) => void submitGroup(event)}>
            <div className="create-hub-body">
              <div className="create-hub-group-stage">
                <div className="create-hub-orbit" aria-hidden="true">
                  {pickedBots.length ? (
                    pickedBots.slice(0, 5).map((bot) => (
                      <span className="create-hub-orbit-av" key={str(bot.id)}>
                        <AgentAvatar bot={bot} allBots={bots} size={42} />
                      </span>
                    ))
                  ) : (
                    <span className="create-hub-orbit-empty">
                      <Users size={20} />
                    </span>
                  )}
                </div>
                <input
                  className="create-hub-input is-hero is-centered"
                  required
                  maxLength={100}
                  placeholder="输入群组名称"
                  aria-label="群组名称"
                  value={groupName}
                  disabled={saving}
                  onChange={(event) => setGroupName(event.target.value)}
                />
              </div>

              <div className="create-hub-field">
                <span className="create-hub-cap">
                  <span>群成员</span>
                  <small>已选 {members.length}</small>
                </span>
                <div className="create-hub-roster">
                  {bots.map((bot) => {
                    const id = str(bot.id);
                    const selected = members.includes(id);
                    const isManager = selected && managers.includes(id);
                    return (
                      <div key={id} className={`create-hub-roster-item${selected ? " is-selected" : ""}`}>
                        <div
                          className={`create-hub-roster-row${selected ? " is-selected" : ""}`}
                          role="checkbox"
                          aria-checked={selected}
                          tabIndex={0}
                          onClick={() => toggleMember(id)}
                          onKeyDown={(event) => {
                            if (event.target !== event.currentTarget) return;
                            if (event.key === " " || event.key === "Enter") {
                              event.preventDefault();
                              toggleMember(id);
                            }
                          }}
                        >
                          <span className="create-hub-check" aria-hidden="true">
                            {selected ? <Check size={12} strokeWidth={3} /> : null}
                          </span>
                          <AgentAvatar bot={bot} allBots={bots} size={34} />
                          <span className="create-hub-roster-name">{str(bot.name)}</span>
                          {selected ? (
                            <button
                              type="button"
                              className={`create-hub-mgr-chip${isManager ? " is-on" : ""}`}
                              aria-pressed={isManager}
                              onClick={(event) => {
                                event.stopPropagation();
                                toggleManager(id);
                              }}
                            >
                              <Shield size={11} />
                              <span>{isManager ? "管理员" : "管理"}</span>
                            </button>
                          ) : null}
                        </div>
                        {selected ? (
                          <MemberAngleField
                            bot={bot}
                            value={angles[id] ?? ""}
                            disabled={saving}
                            variant="hub"
                            onChange={(next) => setAngles((current) => ({ ...current, [id]: next }))}
                          />
                        ) : null}
                      </div>
                    );
                  })}
                  {!bots.length ? <p className="create-hub-empty-roster">暂无可用助手</p> : null}
                </div>
              </div>

              {error ? (
                <p className="create-hub-error" role="alert">
                  {error}
                </p>
              ) : null}
            </div>

            <footer className="create-hub-foot">
              <button type="button" className="create-hub-btn" disabled={busy} onClick={onClose}>
                取消
              </button>
              <button
                type="submit"
                className="create-hub-btn is-primary"
                disabled={busy || !groupName.trim()}
              >
                {saving ? "创建中…" : "创建群组"}
              </button>
            </footer>
          </form>
        )}
      </div>
    </dialog>
  );
}
