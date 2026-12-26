import { useEffect, useLayoutEffect, useId, useRef, useState, type ComponentProps, type KeyboardEvent, type ReactNode } from "react";
import { shouldPreserveKeyboard } from "../ui/keep-keyboard";
import { AlarmClock, BookOpen, Check, Download, Image as ImageIcon, MessageSquarePlus, Paperclip, Plus, Shield, ShieldAlert, ShieldCheck } from "lucide-react";

import { SkillPicker } from "./SkillPicker";
import type { SkillOption } from "../../../shared/cli-agents";
import type { Connection } from "../api";
import { ModelMenu, type ModelChoice } from "./ModelMenu";
import { ComposerContext } from "./ComposerContext";
import { useCompactComposer } from "./use-compact-composer";
import { RoutineSentence, type RoutineDraft } from "./RoutineSentence";

type Props = {
  external?: boolean; mode: string; disabled: boolean; uploading: boolean; canExport: boolean;
  onMode: (mode: string) => void; onFile: () => void; onPhoto?: () => void; photoActive?: boolean; onModel: (choice: ModelChoice) => void;
  connections: Connection[]; choice: ModelChoice; modelLabel: string;
  onExport: () => void; onNewTopic?: () => void; children: ReactNode;
  loadSkills: (signal: AbortSignal) => Promise<SkillOption[]>; onSkill: (skill: SkillOption) => void;
  approvalRules?: Array<{ id: string; label: string; active?: boolean }>; onRevokeRule?: (id: string) => void;
  context: Omit<ComponentProps<typeof ComposerContext>, "open" | "onOpenChange">; onToolPolicy?: () => void;
  /** 定时任务 from one sentence (§11.10); absent where the chat cannot schedule. */
  onRoutine?: (draft: RoutineDraft) => Promise<void>;
};

export function ComposerControls({ external, mode, disabled, uploading, canExport, onMode, onFile, onPhoto, photoActive = false, onModel, onExport, onNewTopic, children, connections, choice, modelLabel, loadSkills, onSkill, approvalRules = [], onRevokeRule, context, onToolPolicy, onRoutine }: Props) {
  const compact = useCompactComposer();
  const [menu, setMenu] = useState<"add" | "permissions" | "models" | "context" | "skills" | "routine" | null>(null);
  const popover = menu === "add" || menu === "skills" || menu === "permissions" || menu === "routine";
  const root = useRef<HTMLDivElement>(null), add = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null), id = useId();
  const full = mode === "full", ModeIcon = full ? ShieldAlert : ShieldCheck;
  const close = () => { if (!shouldPreserveKeyboard()) add.current?.focus(); setMenu(null); };
  useLayoutEffect(() => {
    const panel = menuRef.current;
    if (!popover || !panel) return;
    panel.showPopover();
    const position = () => {
      const anchor = (menu === "permissions" ? add.current : root.current?.closest("form"))?.getBoundingClientRect();
      if (!anchor) return;
      panel.style.width = `${Math.min(menu === "add" ? Math.min(232, anchor.width) : menu === "skills" || menu === "routine" ? Math.min(380, anchor.width) : 216, window.innerWidth - 24)}px`;
      panel.style.maxHeight = `${Math.max(80, Math.min(360, anchor.top - 20))}px`;
      panel.style.left = `${Math.max(12, Math.min(anchor.left, window.innerWidth - panel.offsetWidth - 12))}px`;
      panel.style.top = `${Math.max(10, anchor.top - panel.offsetHeight - 10)}px`;
    };
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(position);
    observer?.observe(panel);
    position(); window.addEventListener("resize", position); window.addEventListener("scroll", position, true);
    return () => { observer?.disconnect(); window.removeEventListener("resize", position); window.removeEventListener("scroll", position, true); if (panel.isConnected) panel.hidePopover(); };
  }, [menu, popover]);
  useEffect(() => {
    if (!popover) return;
    const outside = (event: PointerEvent) => { if (!root.current?.contains(event.target as Node)) setMenu(null); };
    document.addEventListener("pointerdown", outside);
    const frame = requestAnimationFrame(() => {
      const input = menuRef.current?.querySelector<HTMLInputElement>("input");
      if (input) { input.focus(); return; }
      if (shouldPreserveKeyboard()) return;
      (menuRef.current?.querySelector<HTMLButtonElement>("[aria-checked=true]") ?? menuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)"))?.focus();
    });
    return () => { document.removeEventListener("pointerdown", outside); cancelAnimationFrame(frame); };
  }, [menu, popover]);
  const navigate = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape" || event.key === "Tab") { event.preventDefault(); event.stopPropagation(); close(); return; }
    if (event.target instanceof HTMLInputElement && event.key !== "ArrowDown") return;
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const items = [...(menuRef.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])];
    const current = items.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : (current + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
    items[next]?.focus();
  };
  return <div className="composer-toolbar" ref={root}>
    <div className="composer-actions">
      <button ref={add} type="button" className="composer-add" aria-label="添加文件或指令" aria-haspopup="menu" aria-expanded={menu === "add"} aria-controls={menu === "add" ? `${id}-add` : undefined} disabled={disabled || uploading} onClick={() => setMenu(menu === "add" ? null : "add")}><Plus size={20} aria-hidden="true"/></button>
        {menu === "permissions" && <div ref={menuRef} id={`${id}-permissions`} className="composer-popover permission-popover" popover="manual" role="menu" aria-label="选择操作权限" onKeyDown={navigate}>
          {[{ value: "standard", label: "标准权限", Icon: ShieldCheck }, { value: "full", label: "完全权限", Icon: ShieldAlert }].map(({ value, label, Icon }) => <button type="button" key={value} role="menuitemradio" aria-checked={mode === value} disabled={disabled} onClick={() => { close(); if (mode !== value) onMode(value); }}><Icon size={18}/><span>{label}</span>{mode === value && <Check size={17} className="menu-check"/>}</button>)}
          {onToolPolicy && <button type="button" role="menuitem" disabled={disabled} onClick={() => { close(); onToolPolicy(); }}><Shield size={18}/><span>工具权限</span></button>}
          {approvalRules.length > 0 && <div className="composer-menu-heading" role="presentation">始终允许</div>}
          {approvalRules.map((rule) => <button type="button" role="menuitem" key={rule.id} disabled={disabled} aria-label={`撤销授权：${rule.label}`} onClick={() => { close(); onRevokeRule?.(rule.id); }}><span className="approval-rule-label">{rule.label}{rule.active === false && <small> · 已失效</small>}</span><small className="menu-value">撤销</small></button>)}
        </div>}
    </div>
    {menu === "skills" && <div ref={menuRef} className="composer-popover" popover="manual" role="dialog" aria-label="技能" onKeyDown={event => { if (event.key === "Escape") close(); }}>
      <SkillPicker load={loadSkills} select={row => { close(); onSkill(row); }}/>
    </div>}
    {menu === "routine" && onRoutine && <div ref={menuRef} className="composer-popover routine-popover" popover="manual" role="dialog" aria-label="定时任务" onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); close(); } }}>
      <RoutineSentence onSave={onRoutine} onDone={() => setMenu(current => current === "routine" ? null : current)}/>
    </div>}
    {menu === "add" && <div ref={menuRef} id={`${id}-add`} className="composer-popover composer-command-menu" popover="manual" role="menu" aria-label="添加与指令" onKeyDown={navigate}>
      <button type="button" role="menuitem" disabled={disabled || uploading} onClick={() => { close(); onFile(); }}><Paperclip size={18}/><span>添加附件</span></button>
      {!external && <>
      <button type="button" role="menuitem" onClick={() => setMenu("skills")}><BookOpen size={18}/><span>技能</span></button>
      {onRoutine && <button type="button" role="menuitem" disabled={disabled} onClick={() => setMenu("routine")}><AlarmClock size={18}/><span>定时任务</span></button>}
      <button type="button" role="menuitem" disabled={disabled} onClick={() => setMenu("permissions")}><ModeIcon size={18}/><span>权限</span><span className="menu-value">{full ? "完全权限" : "标准权限"}</span></button>
      {onNewTopic && <button type="button" role="menuitem" disabled={disabled || !canExport} onClick={() => { close(); onNewTopic(); }}><MessageSquarePlus size={18}/><span>新话题</span></button>}
      </>}
      <button type="button" role="menuitem" disabled={disabled || !canExport} onClick={() => { close(); onExport(); }}><Download size={18}/><span>导出对话</span><span className="menu-value">Markdown</span></button>
    </div>}
    {!external ? (
      <ModelMenu composer label="选择模型" triggerClassName={compact ? "composer-model-trigger is-compact" : "composer-model-trigger"} displayValue={modelLabel} connections={connections} choice={choice}
        onChange={onModel} disabled={disabled} open={menu === "models"} onOpenChange={open => setMenu(current => open ? "models" : current === "models" ? null : current)}/>
    ) : null}
    <span className="composer-toolbar-spacer" aria-hidden="true"/>
    {onPhoto ? (
      <button
        type="button"
        className="composer-photo-trigger"
        aria-label="选择图片"
        title="选择图片"
        aria-pressed={photoActive || undefined}
        disabled={disabled || uploading}
        onClick={() => { setMenu(null); onPhoto(); }}
      >
        <ImageIcon size={18} aria-hidden="true"/>
      </button>
    ) : null}
    {!external ? (
      <ComposerContext {...context} open={menu === "context"} onOpenChange={open => setMenu(current => open ? "context" : current === "context" ? null : current)}/>
    ) : null}
    {children}
  </div>;
}
