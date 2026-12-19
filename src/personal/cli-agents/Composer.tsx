import { DictationButton } from "../dictation/DictationButton";
import { Select } from "../ui";
import { shouldPreserveKeyboard } from "../ui/keep-keyboard";
// The composer always accepts drafts. The session's capabilities govern queueing and interrupting.
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowUp, BookOpen, Square, Plus, LoaderCircle, ChevronDown, CircleDashed, MessageSquareText, Paperclip, Target, X, Check, Pencil, ImagePlus, Film, Play, Trash2, Shield, ChevronRight, GitBranch } from "lucide-react";
import { MAX_SEND_TEXT, cliModelDisplayLabel, cliPermissionLabel, isCliKey, utf8ByteLength, type CliContextUsage, type CliPermissionMode, type CliSessionKey, type CliSessionView } from "../../../shared/cli-agents";
import { CLI_VIDEO_MAX_BYTES } from "../../../shared/cli-images";
import { cliErrorText, fetchSkills, reportDraft, uploadAttachment, type SendResult } from "./api";
import { isLaunchKey } from "./launch-key";
import type { CliStream } from "./stream";
import { desktop } from "../api";
import { mediaFilesFromClipboard } from "../transcript-session";
import {attachmentPreview,attachmentReferences,getExtras,isPickedImage,isPickedMedia,isPickedVideo,saveExtras,saveLaunch,savePermission,transferGoal,type AttachmentPreview,type ComposerExtras} from "./composer-additions";
import { useLocalImageURL } from "../use-persistent-preview";
import { composerMode } from "./session-model";
import { SkillPicker } from "../components/SkillPicker";
import { useAnchoredPopover } from "../components/anchored-popover";
import { CliModelMenu, useModelCatalog, type LaunchChoice } from "./CliModelMenu";
import { useCompactComposer } from "../components/use-compact-composer";
import { formatCompactTokens } from "../../lib/token-count";
import { ImageLightbox, type LightboxImageItem } from "../components/ImageLightbox";
import { PixelCompanions } from "../components/PixelCompanions";
import { ComposerTelemetryPills, ContextTelemetryPopover } from "./ComposerTelemetry";
import type { ComposerTelemetryData } from "./composer-telemetry";
import {
  combineTextAndPasteCards,
  createPastedTextCard,
  exceedsPasteBodyLimit,
  hasClipboardFiles,
  insertPasteCardIntoText,
  isLongTextPaste,
  trimmedBounds,
  type PastedTextCard,
} from "../paste-cards";
import { PastedTextCards } from "../components/PastedTextCards";
import { useComposerAutosize } from "./composer-autosize";

const drafts = new Map<string, { text: string; editedAt: number }>();

const DRAFT_RENEW_MS = 10_000;
/** Only keep reporting draft presence while the user edited within this window and the page is visible. */
export const DRAFT_ACTIVE_EDIT_MS = 30_000;
// Switching away and back remounts the composer. Keep the throttle per
// workspace stream and session, including across short empty drafts.
const nextDraftReport = new WeakMap<CliStream, Map<CliSessionKey, number>>();
function useDraftPresence(stream: CliStream | undefined, key: CliSessionKey, nonempty: boolean, editedAt: number) {
  const editedAtRef = useRef(editedAt);
  editedAtRef.current = editedAt;
  const kickRef = useRef<(() => void) | null>(null);
  useLayoutEffect(() => {
    if (!stream?.isOpen || !nonempty || !isCliKey(key) || isLaunchKey(key)) {
      kickRef.current = null;
      return;
    }
    const next = nextDraftReport.get(stream) ?? new Map<CliSessionKey, number>();
    nextDraftReport.set(stream, next);
    const now = Date.now();
    for (const [id, at] of next) if (at <= now) next.delete(id);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let reported = false;
    const clear = () => {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
    };
    const isVisible = () => typeof document === "undefined" || document.visibilityState === "visible";
    const stopReporting = (clearThrottle = false) => {
      clear();
      if (reported && stream.isOpen) {
        reported = false;
        if (clearThrottle) next.delete(key);
        void reportDraft(key, false).catch(() => undefined);
      }
    };
    const renew = () => {
      clear();
      if (!stream.isOpen || !isVisible()) {
        stopReporting(true);
        return;
      }
      const remaining = editedAtRef.current + DRAFT_ACTIVE_EDIT_MS - Date.now();
      if (remaining <= 0) {
        stopReporting(true);
        return;
      }
      const delay = (next.get(key) ?? 0) - Date.now();
      if (delay > 0) {
        timer = setTimeout(renew, Math.min(delay, remaining));
        return;
      }
      reported = true;
      next.set(key, Date.now() + DRAFT_RENEW_MS);
      void reportDraft(key, true).catch(() => undefined);
      timer = setTimeout(renew, Math.min(DRAFT_RENEW_MS, remaining));
    };
    const onVisibility = () => {
      if (isVisible()) renew();
      else stopReporting(true);
    };
    kickRef.current = () => {
      if (timer === undefined) renew();
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibility);
    }
    renew();
    return () => {
      kickRef.current = null;
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibility);
      }
      stopReporting();
    };
  }, [stream, key, nonempty]);
  useLayoutEffect(() => {
    if (editedAt > 0) kickRef.current?.();
  }, [editedAt]);
}

// A send can finish while the composer is collapsed, unmounted, or switched to another session.
// Keep its outcome keyed by session draft id in this renderer until that session can consume it.
type FloatFailure = { message: string; text: string; extra: ComposerExtras; skill: string; notes?: Note[] };
const floatFailures = new Map<string, FloatFailure>();
const floatPending = new Set<string>();
const floatListeners = new Map<string, Set<(reload?: boolean) => void>>();
const lockedPasteIds = new Map<string, ReadonlySet<string>>();
const isPasteCardLocked = (id: string, cardId: string): boolean => lockedPasteIds.get(id)?.has(cardId) ?? false;

function mediaLimitError(saved: Pick<ComposerExtras, "files" | "restored">): string | null {
  const picked = saved.files.filter((entry) => isPickedMedia(entry.file)).length;
  const restored = saved.restored.filter((entry) => entry.kind === "image" || entry.kind === "video").length;
  return picked + restored > 5 ? "最多添加 5 个图片或视频，请先移除多余项" : null;
}

function notifyListeners(id: string, reload = false) {
  const listeners = floatListeners.get(id);
  if (!listeners) return;
  for (const listener of listeners) listener(reload);
}

function hasStoredDraft(id: string): boolean {
  if (drafts.has(id) || readNotes(id).length > 0) return true;
  const saved = getExtras(id);
  return saved.files.length > 0 || saved.restored.length > 0 || saved.pastes.length > 0;
}

function mergeById<T extends { id: string }>(older: readonly T[], newer: readonly T[]): T[] {
  if (!older.length && !newer.length) return [];
  const seen = new Set<string>();
  const out: T[] = [];
  for (const item of [...older, ...newer]) {
    if (seen.has(item.id)) continue;
    seen.add(item.id);
    out.push(item);
  }
  return out;
}

export function discardComposerDraft(id:string){ drafts.delete(id);floatFailures.delete(id);floatPending.delete(id);lockedPasteIds.delete(id);saveExtras(id,{files:[],goal:null});storeNotes(id,[]);notifyListeners(id); }

/** What was typed while a session was being started follows it to the session it became. */
export function transferComposerDraft(from:string,to:string, keepSettings = false){
  if(from===to)return;
  const draft=drafts.get(from);
  if(draft && !drafts.has(to))drafts.set(to,draft);
  const extra=getExtras(from), current=getExtras(to);
  if((extra.files.length||extra.restored.length||extra.pastes.length) && !current.files.length && !current.restored.length && !current.pastes.length)saveExtras(to,{...current,files:extra.files,restored:extra.restored,pastes:extra.pastes});
  const pendingNotes=readNotes(from);
  if(pendingNotes.length && !readNotes(to).length)storeNotes(to,pendingNotes);
  const pendingFailure = floatFailures.get(from);
  if (pendingFailure && !floatFailures.has(to)) floatFailures.set(to, pendingFailure);
  transferGoal(from,to);
  discardComposerDraft(from);
  if (pendingFailure) notifyListeners(to);
  if (!keepSettings) { saveLaunch(from,{model:"",effort:""});savePermission(from,null); }
}

export const OUTSIDE_NOTE = "发送到电脑上的会话";
export const UNCONFIRMED_NOTE = "已发送，未确认";
/** An idle Claude session on the computer did not take the message in: Claude holds it for approval there. */
export const HELD_NOTE = "Claude 尚未收下，可能需在电脑上批准";
export const WAITING_NOTE = "将在电脑上回答问题后读取";

/** What a send to a session outside nex_bot's terminals adds to the status line; a confirmed one says nothing more. */
export function deliveryNote(result: unknown): string {
  const sent = (result && typeof result === "object" ? result : {}) as Partial<SendResult>;
  if (sent.held) return HELD_NOTE;
  return [sent.delivery === "unconfirmed" ? UNCONFIRMED_NOTE : "", sent.waiting ? WAITING_NOTE : ""].filter(Boolean).join("，");
}

import { readNotes, storeNotes, useReview, type Note } from "./WorkbenchReview";

const NO_NOTES: Note[] = [];
const EMPTY_CHOICE: LaunchChoice = { model: "", effort: "" };
const MemoPixelCompanions = memo(PixelCompanions);

export interface SideDraftOptions {
  id:string; quote:string; message?:string; model:string; effort:string;
  busy?:boolean;
  configure(model:string,effort:string):void;
}
export type { LaunchChoice } from "./CliModelMenu";

/** The message box of a session that does not exist yet: sending starts it with this message (and the picked files). */
export interface ComposerStarter {
  /** the folder, CLI and computer are set */
  ready: boolean;
  /** `text` already carries the goal, skill and notes; files go up once the session runs */
  onStart(text: string, files: File[], preserveWhitespace?: boolean): void;
}

/** Biggest attachment the computer accepts. */
export const ATTACH_MAX = 8 * 1024 * 1024;

export interface ComposerSuggestion {
  text: string;
  turnId?: string;
  nonce?: number;
}

export interface ComposerProps {
  /** Supplied by connected session panes (main and pinned). */
  draftStream?: CliStream;
  draft?: SideDraftOptions;
  inputRef?: React.RefObject<HTMLTextAreaElement | null>;
  /** a new session: same box, sending starts it */
  starter?: ComposerStarter;
  /** what the session's computer supports (Core's device view); absent for older executors */
  features?: readonly string[];
  /** the model and effort chosen for this session, and where the choice goes */
  launch?: LaunchChoice;
  onLaunch?(next: LaunchChoice): void;
  notes?:Note[];
  onNotes?(notes:Note[]):void;
  session: CliSessionView;
  onSend(text: string, delivery?: "send"|"queue"|"steer"): Promise<unknown>;
  /** Present only in the Windows floating conversation. */
  onFloatSent?(): void;
  /** Only an existing session with native compaction support supplies this action. */
  onCompact?(instructions?: string): Promise<boolean>;
  compactOutstanding?: boolean;
  /** True while a prior send is awaiting reply, tail turn is projected running, or the outbox already holds entries. */
  queueBusy?: boolean;
  /** fork an externally opened session into a managed terminal, optionally delivering the current draft */
  onTakeover?(prepare: (nextKey: CliSessionKey) => Promise<string | null>): Promise<void>;
  onUploadPreview?(preview: AttachmentPreview | null): void;
  onInterrupt(): Promise<unknown>;
  steerQuestionId?: string;
  interruptWaiting?: boolean;
  /** an open session's permission modes (its CLI's own), chosen from the + menu; `pending` until the CLI took the choice */
  permissions?: { modes: readonly CliPermissionMode[]; value?: CliPermissionMode; pending?: string; onChange(mode: CliPermissionMode): void };
  /** live & historical quota / TPS / TTFT / cache metrics for the composer bar and popover */
  telemetry?: ComposerTelemetryData;
  /** show pixel companions perched on the composer top border (default true) */
  companionsEnabled?: boolean;
  /** focus the textarea when mounted (e.g. continuing straight from the new-session composer) */
  autoFocus?: boolean;
  /** bumped on turn completion to play a celebration sparkle on companions */
  celebrateNonce?: number;
  /** Opens a pasted long-text card in the right-side preview window. */
  onInspectPaste?(card: PastedTextCard, onExpand: () => void, onRemove: () => void): void;
  accounts?: readonly import("../../../shared/cli-agents").CliAccountView[];
  activeAccountId?: string;
  onSwitchAccount?(accountId: string): void;
  onManageAccounts?(): void;
  modelMenuSignal?: number;
  /** Auto-suggested next-step prompt shown as ghost text when the draft is empty. */
  suggestion?: ComposerSuggestion;
  /** Called when the user adopts or dismisses the current suggestion. */
  onDismissSuggestion?(): void;
}

export function Composer({ session, draftStream, inputRef, onSend, onFloatSent, onCompact, compactOutstanding, queueBusy, onTakeover, onUploadPreview, onInterrupt, notes=NO_NOTES, onNotes, draft, starter, features, launch, onLaunch, steerQuestionId, interruptWaiting, permissions, telemetry, companionsEnabled, autoFocus, celebrateNonce, onInspectPaste, accounts, activeAccountId, onSwitchAccount, onManageAccounts, modelMenuSignal, suggestion, onDismissSuggestion }: ComposerProps) {
  const mode = draft || starter ? {kind:"send",running:false,outside:false} as const : composerMode(session);
  const review=useReview(), details=draft?undefined:review?.records[session.key];
  const model=draft?.model || details?.model || review?.models[session.engine]?.[0] || session.model?.trim() || "";
  const effort=draft?.effort || details?.effort || "标准";
  // the context popover names the model like the chip does: display label, not the raw catalog id
  const liveModels = !onFloatSent && session.online && !!features?.includes("models");
  const { catalog } = useModelCatalog(session.deviceId, session.engine, liveModels, true, activeAccountId ?? session.accountId);
  const modelName = launch?.model || model || "";
  const modelLabel = modelName ? cliModelDisplayLabel(catalog.models, modelName) : "";
  const [panel,setPanel]=useState<"add"|"skill"|"model"|"notes"|"context"|"permissions"|null>(null);
  useEffect(() => {
    if (modelMenuSignal) setPanel("model");
  }, [modelMenuSignal]);
  const compact = useCompactComposer();
  const modelTrigger = compact ? "na-model-button na-model-chip" : "na-model-button";
  const [slashSearch, setSlashSearch] = useState(false);
  const skillKey = starter ? undefined : session.key;
  const previewSkills = review?.skills;
  const canListSkills = !!previewSkills || (features?.includes("skills") && (session.engine !== "agy" || session.sendVia === "acp"));
  const commands = starter || draft || review ? undefined : session.commands;
  const loadSkills = useCallback(async (signal: AbortSignal) => {
    if (previewSkills) return previewSkills.map(name => ({ name: name.replace(/^[/\u0024]/, ""), description: "" }));
    if (!canListSkills && slashSearch) return [];
    if (!canListSkills) throw new Error("请更新会话所在电脑的客户端后使用技能");
    const rows = await fetchSkills(session.deviceId, session.engine, session.cwd, skillKey, signal);
    return slashSearch ? rows : rows.filter(row => !("kind" in row));
  }, [previewSkills, canListSkills, slashSearch, session.deviceId, session.engine, session.cwd, skillKey]);
  const [skill,setSkill]=useState("");
  const [editingNote,setEditingNote]=useState<{id:string;body:string}|null>(null);
  const editingNoteRef=useRef(editingNote);
  editingNoteRef.current=editingNote;
  const running=session.online&&session.state==="running"&&!draft;
  const context=draft||starter?undefined:session.context;
  const [sentAt,setSentAt]=useState(0);
  const active=!draft && (running||!!steerQuestionId||interruptWaiting||(!!review&&sentAt>Date.now()-9000));
  const [dictating, setDictating] = useState(false);
  const localInput = useRef<HTMLTextAreaElement>(null);
  const draftRef = inputRef ?? localInput;
  const formRef=useRef<HTMLFormElement>(null);
  const contextPanel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(
    panel === "context", contextPanel, () => formRef.current,
    () => Array.from(formRef.current?.querySelectorAll('[data-panel-trigger="context"]') ?? []),
    () => setPanel(null), "content", "end", true, "full-content",
  );
  useEffect(()=>{
    if(!panel)return;
    if(panel==="add" && !shouldPreserveKeyboard())formRef.current?.querySelector<HTMLButtonElement>(".na-add-menu button")?.focus();
    // A press anywhere but the open panel and the button that opened it closes the panel, the
    // message field included. The CLI model menu is its own popover and closes itself.
    const dismiss=(e:Event)=>{
      if(panel==="context"||(panel==="model"&&!review))return;
      const form=formRef.current,target=e.target as Node;
      const triggers=form?Array.from(form.querySelectorAll(`[data-panel-trigger="${panel}"]`)):[];
      const inside=[form?.querySelector(".na-compose-pop"),...triggers,panel==="skill"?draftRef.current:null];
      if(!inside.some(node=>node?.contains(target)))setPanel(null);
    };
    const escape=(e:KeyboardEvent)=>{
      if(e.key==="Escape"){
        if(panel==="notes"&&editingNoteRef.current){setEditingNote(null);return}
        setPanel(null);
        if(panel==="add")formRef.current?.querySelector<HTMLButtonElement>(".na-add-trigger")?.focus();
        else draftRef.current?.focus();
      }
    };
    document.addEventListener("pointerdown",dismiss,true);
    document.addEventListener("click",dismiss,true);
    document.addEventListener("keydown",escape);
    return ()=>{document.removeEventListener("pointerdown",dismiss,true);document.removeEventListener("click",dismiss,true);document.removeEventListener("keydown",escape)};
  },[panel,review,draftRef]);
  const key = draft?.id ?? session.key;
  const keyRef = useRef(key);
  keyRef.current = key;
  const syncedKeyRef = useRef(key);
  const [quotaChoice, setQuotaChoice] = useState<{ key: string; id: string }>();
  const selectedQuotaId = quotaChoice?.key === key ? quotaChoice.id : undefined;
  const [extra,setExtra]=useState(()=>getExtras(key));
  const picker=useRef<HTMLInputElement>(null),goalField=useRef<HTMLInputElement>(null);
  const editVersion = useRef(0);
  const changeExtra = useCallback((next: ComposerExtras) => {
    editVersion.current++;
    saveExtras(keyRef.current, next);
    setExtra(next);
    setError((current) => (current ? "" : current));
  }, []);
  function addFiles(files:File[]){
    if(!files.length)return;
    if(files.some(file=>!file.size)){setError("空文件无法上传");return}
    if(files.some(file=>isPickedVideo(file) && file.size>CLI_VIDEO_MAX_BYTES)){setError("视频不能超过 25 MB");return}
    if(files.some(file=>isPickedImage(file) && file.size>5*1024*1024)){setError("图片不能超过 5 MB");return}
    if(files.some(file=>!isPickedMedia(file) && file.size>ATTACH_MAX)){setError("单个附件不能超过 8 MB");return}
    const current=getExtras(key);
    const combined=[...current.files.map(entry=>entry.file), ...files];
    const media=combined.filter(isPickedMedia);
    if(media.length>5){setError(media.some(isPickedVideo) ? "最多添加 5 个图片或视频" : "最多添加 5 张图片");return}
    changeExtra({...current,files:[...current.files,...files.map(file=>({id:crypto.randomUUID(),file}))]});
  }
  const [text, setText] = useState(() => drafts.get(key)?.text ?? draft?.message ?? "");
  // On a key promotion the textarea state may still belong to the old key
  // until its restore effect runs. Consult the same per-key draft as restore.
  const currentDraft = drafts.get(key);
  useDraftPresence(draftStream, session.key, !!currentDraft?.text, currentDraft?.editedAt ?? 0);
  const floating = !!onFloatSent;
  const [sending,setSending]=useState(() => floatPending.has(key));
  const [, setLockedPastes] = useState<ReadonlySet<string> | undefined>(() => lockedPasteIds.get(key));
  const [failedDraft, setFailedDraft] = useState<FloatFailure>();
  const [takingOver, setTakingOver] = useState(false);
  const submitting = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [note, setNote] = useState("");
  const [composing, setComposing] = useState(false);
  const [dismissedSuggestionToken, setDismissedSuggestionToken] = useState("");
  const imeEndedAt = useRef(0);
  const mounted = useRef(true);
  // outside the review fixture: the CLI's own models and effort levels
  const hasDraftOption = Boolean(draft);
  const draftModel = draft?.model;
  const draftEffort = draft?.effort;
  const choice: LaunchChoice = useMemo(
    () => (hasDraftOption ? { model: draftModel ?? "", effort: draftEffort ?? "" } : launch ?? EMPTY_CHOICE),
    [hasDraftOption, draftModel, draftEffort, launch],
  );
  const launchOptions=!!features?.includes("launchOptions");
  /** a Claude in a NexBot terminal switches at once (/model, /effort); anything else on its next start */
  const switchesNow=!draft && !starter && mode.kind==="send" && !mode.outside && session.engine==="claude";
  const managedProtocol = !draft && (session.sendVia === "acp" || (session.sendVia === "host" && session.liveIn === "background"));
  // External idle agy/zcode sessions without a host-only route are resumed into a managed process on send.
  const takeoverProtocol = !draft && ((session.engine === "agy" && session.sendVia !== "acp") || (session.engine === "zcode" && !session.sendVia));
  const configurableProtocol = managedProtocol || takeoverProtocol;
  const protocolModelBlocked = !starter && !draft && (session.engine === "agy" || session.engine === "zcode") && session.state !== "stopped" && (!configurableProtocol || session.state !== "idle");
  const pickerOff=(!launchOptions && !switchesNow) || protocolModelBlocked;
  const pickerNote=protocolModelBlocked ? (configurableProtocol ? "会话空闲时可更改模型" : "当前无法更改模型") : pickerOff ? "电脑端版本过旧，升级后可用" : "";
  const canOpenModelMenu = true;
  const draftOptionRef = useRef(draft);
  draftOptionRef.current = draft;
  const onLaunchRef = useRef(onLaunch);
  onLaunchRef.current = onLaunch;
  const choose = useCallback((next: LaunchChoice) => {
    if (draftOptionRef.current) draftOptionRef.current.configure(next.model, next.effort);
    else onLaunchRef.current?.(next);
  }, []);
  function configure(nextModel:string,nextEffort:string) {
    if(draft)draft.configure(nextModel,nextEffort);
    else if(review)void run(()=>review.run("settings",session.key,{model:nextModel,effort:nextEffort}));
  }

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  // In the Windows Electron client, image-only Ctrl+V is intercepted in main (`nex-client-clipboard.mjs`)
  // and forwarded via `onClipboardImage` so screenshots paste directly into the NexAgent composer.
  const addFilesRef = useRef(addFiles);
  addFilesRef.current = addFiles;
  const fieldReadOnly = Boolean(draft && (busy || draft.busy));
  const pasteBlockedRef = useRef(false);
  pasteBlockedRef.current = fieldReadOnly;
  const isSideDraftRef = useRef(false);
  isSideDraftRef.current = !!draft;
  useEffect(() => {
    const bridge = (window as unknown as { nex?: typeof desktop }).nex ?? desktop;
    return bridge?.onClipboardImage?.((image) => {
      const form = formRef.current;
      if (!form || !form.isConnected || pasteBlockedRef.current || draftRef.current?.disabled) return;
      if (form.closest("[hidden], [inert], [aria-hidden='true']")) return;
      const activeEl = document.activeElement;
      if (isSideDraftRef.current && (!activeEl || !form.contains(activeEl))) return;
      if (activeEl && activeEl !== document.body && !form.contains(activeEl)) {
        if (activeEl.closest(".cli-term, input, textarea, [contenteditable='true']")) return;
      }
      const bytes = image.bytes instanceof Uint8Array ? image.bytes : new Uint8Array();
      if (!bytes.byteLength || !image.type.startsWith("image/")) return;
      const blob = new ArrayBuffer(bytes.byteLength);
      new Uint8Array(blob).set(bytes);
      addFilesRef.current([new File([blob], image.name.trim() || "截图.png", { type: image.type })]);
    });
  }, []);

  const notesRef = useRef(notes);
  notesRef.current = notes;
  const onNotesRef = useRef(onNotes);
  onNotesRef.current = onNotes;
  const lastNotesRef = useRef<{ key: string; notes: Note[] }>({ key, notes });
  if (lastNotesRef.current.key === key || lastNotesRef.current.notes !== notes) {
    lastNotesRef.current = { key, notes };
  }
  const skillRef = useRef(skill);
  skillRef.current = skill;
  const liveNotesFor = (targetKey: string): Note[] => {
    if (mounted.current && keyRef.current === targetKey && lastNotesRef.current.key === targetKey && notesRef.current.length) {
      return notesRef.current;
    }
    return readNotes(targetKey);
  };

  // another session: its own draft, no stale error
  useEffect(() => {
    const saved = drafts.get(key);
    syncedKeyRef.current = key;
    skillRef.current = "";
    setText(saved?.text ?? draft?.message ?? "");setSkill("");setPanel(null);setSlashSearch(false);setExtra(getExtras(key));
    setFailedDraft(undefined);
    setTakingOver(false);
    setError("");
    setNote("");
    setComposing(false);
    setDismissedSuggestionToken("");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  function restoreDraft(targetKey: string, failure: FloatFailure) {
    if (!mounted.current || keyRef.current !== targetKey || syncedKeyRef.current !== targetKey) return;
    if (floatFailures.get(targetKey) !== failure) return;
    floatFailures.delete(targetKey);
    setFailedDraft(undefined);
    const current = getExtras(targetKey);
    const currentSkill = skillRef.current;
    const nextSkill = currentSkill || failure.skill;
    const extraSkill = currentSkill && failure.skill && currentSkill !== failure.skill ? failure.skill : "";
    const words = [extraSkill, failure.text, drafts.get(targetKey)?.text].filter(Boolean).join("\n\n");
    const restored: ComposerExtras = {
      goal: current.goal ?? failure.extra.goal,
      files: mergeById(failure.extra.files, current.files),
      restored: mergeById(failure.extra.restored, current.restored),
      pastes: mergeById(failure.extra.pastes, current.pastes),
    };
    if (words) drafts.set(targetKey, { text: words, editedAt: Date.now() });
    saveExtras(targetKey, restored);
    if (failure.notes?.length) {
      const mergedNotes = mergeById(failure.notes, liveNotesFor(targetKey));
      notesRef.current = mergedNotes;
      onNotesRef.current?.(mergedNotes);
    }
    setExtra(restored);
    setText(words);
    skillRef.current = nextSkill;
    setSkill(nextSkill);
    setError(failure.message);
    notifyListeners(targetKey, true);
  }
  useEffect(() => {
    const sync = (reload = false) => {
      setSending(floatPending.has(key));
      setLockedPastes(lockedPasteIds.get(key));
      if (reload && mounted.current && keyRef.current === key && syncedKeyRef.current === key) {
        setText(drafts.get(key)?.text ?? draftOptionRef.current?.message ?? "");
        setExtra(getExtras(key));
        const storedNotes = readNotes(key);
        if (storedNotes.length && !notesRef.current.length) {
          notesRef.current = storedNotes;
          onNotesRef.current?.(storedNotes);
        }
      }
      const failure = floatFailures.get(key);
      if (!failure) { setFailedDraft(undefined); return; }
      const current = getExtras(key);
      const hasNewNotes = liveNotesFor(key).some((entry) => !failure.notes?.some((old) => old.id === entry.id));
      if (drafts.has(key) || current.files.length || current.restored.length || current.pastes.length || skillRef.current || hasNewNotes) {
        setFailedDraft(failure);
      } else {
        restoreDraft(key, failure);
      }
    };
    let listeners = floatListeners.get(key);
    if (!listeners) {
      listeners = new Set();
      floatListeners.set(key, listeners);
    }
    listeners.add(sync);
    sync();
    return () => {
      const activeListeners = floatListeners.get(key);
      if (!activeListeners) return;
      activeListeners.delete(sync);
      if (!activeListeners.size) floatListeners.delete(key);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  const change = useCallback((value: string) => {
    const activeKey = keyRef.current;
    editVersion.current++;
    setText(value);
    if (value) drafts.set(activeKey, { text: value, editedAt: Date.now() });
    else drafts.delete(activeKey);
    setError((current) => (current ? "" : current));
    setNote((current) => (current ? "" : current));
  }, []);

  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    setNote("");
    try {
      return { result: await action() };
    } catch (cause) {
      if (mounted.current) setError(cliErrorText(cause));
      return null;
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const goal=extra.goal?.trim();
  const invocation = skill && mode.kind === "send" && mode.outside && session.sendVia === "inbox" ? `请调用 Skill 工具使用「${skill.slice(1)}」技能。` : skill;
  const textRange = trimmedBounds(text);
  const hasText = textRange.end > textRange.start;
  const fixedParts = useMemo(
    () => [invocation, goal ? "当前目标：" + goal : "", ...notes.map((n) => "引用「" + n.quote + "」\n注释：" + n.body)].filter(Boolean),
    [invocation, goal, notes],
  );
  const hasPastes = useMemo(() => extra.pastes.some((card) => card.content.length > 0), [extra.pastes]);
  const buildBody = () => {
    const combinedText = combineTextAndPasteCards(text, extra.pastes);
    return [invocation, goal ? "当前目标：" + goal : "", combinedText, ...notes.map((n) => "引用「" + n.quote + "」\n注释：" + n.body)].filter(Boolean).join("\n\n");
  };
  // Only these transports already have a guarded native compaction operation.
  // A command advertised by another protocol (e.g. ACP) belongs to that protocol.
  const compactMatch = (session.engine === "claude" || session.engine === "codex") && hasText && text.charCodeAt(textRange.start) === 0x2f
    ? /^\/compact(?:\s+([\s\S]*))?$/i.exec(text.slice(textRange.start, textRange.end)) : null;
  const compactCommand = !!compactMatch;
  const tooLarge = exceedsPasteBodyLimit(fixedParts, text, extra.pastes, MAX_SEND_TEXT, textRange);
  const hasAttachments = extra.files.length > 0 || extra.restored.length > 0;
  const hasBody = fixedParts.length > 0 || hasText || hasPastes;
  const mixedCommand = !!skill || !!notes.length || hasAttachments || extra.pastes.length > 0 || extra.goal !== null;
  const textStateRef = useRef(text);
  textStateRef.current = text;
  const onInspectPasteRef = useRef(onInspectPaste);
  onInspectPasteRef.current = onInspectPaste;
  const pendingSelectionRef = useRef<{ caret: number; scrollEnd: boolean } | null>(null);
  const expandPasteCard = useCallback((card: PastedTextCard, expectedKey?: string) => {
    if (!mounted.current || pasteBlockedRef.current || draftRef.current?.disabled) return;
    const activeKey = keyRef.current;
    if (syncedKeyRef.current !== activeKey || (expectedKey !== undefined && expectedKey !== activeKey)) return;
    if (isPasteCardLocked(activeKey, card.id)) return;
    const currentExtras = getExtras(activeKey);
    if (!currentExtras.pastes.some((entry) => entry.id === card.id)) return;
    const el = draftRef.current;
    const currentText = drafts.get(activeKey)?.text ?? textStateRef.current;
    const selStart = el && document.activeElement === el && typeof el.selectionStart === "number" ? el.selectionStart : null;
    const selEnd = el && document.activeElement === el && typeof el.selectionEnd === "number" ? el.selectionEnd : null;
    const nextText = insertPasteCardIntoText(currentText, card.content, selStart, selEnd);
    const nextCaret = selStart !== null ? selStart + card.content.length : nextText.length;
    pendingSelectionRef.current = { caret: nextCaret, scrollEnd: nextCaret === nextText.length };
    change(nextText);
    changeExtra({ ...currentExtras, pastes: currentExtras.pastes.filter((entry) => entry.id !== card.id) });
    draftRef.current?.focus({ preventScroll: true });
  }, [change, changeExtra, draftRef]);
  const removePasteCard = useCallback((card: PastedTextCard, expectedKey?: string) => {
    if (!mounted.current || pasteBlockedRef.current || draftRef.current?.disabled) return;
    const activeKey = keyRef.current;
    if (syncedKeyRef.current !== activeKey || (expectedKey !== undefined && expectedKey !== activeKey)) return;
    if (isPasteCardLocked(activeKey, card.id)) return;
    const currentExtras = getExtras(activeKey);
    if (!currentExtras.pastes.some((entry) => entry.id === card.id)) return;
    changeExtra({ ...currentExtras, pastes: currentExtras.pastes.filter((entry) => entry.id !== card.id) });
  }, [changeExtra, draftRef]);
  const handleInspectPaste = useCallback((card: PastedTextCard) => {
    const originKey = keyRef.current;
    if (syncedKeyRef.current !== originKey) return;
    onInspectPasteRef.current?.(card, () => expandPasteCard(card, originKey), () => removePasteCard(card, originKey));
  }, [expandPasteCard, removePasteCard]);
  const normalizedSuggestion = suggestion?.text.trim() ?? "";
  const suggestionToken = normalizedSuggestion
    ? `${key}\0${suggestion?.turnId ?? ""}\0${suggestion?.nonce ?? ""}\0${normalizedSuggestion}`
    : "";
  const showSuggestion = Boolean(
    normalizedSuggestion &&
    dismissedSuggestionToken !== suggestionToken &&
    text === "" &&
    !composing &&
    !starter &&
    !draft &&
    !dictating &&
    session.online &&
    session.state !== "running" &&
    mode.kind !== "blocked" &&
    !sending &&
    !busy &&
    !takingOver &&
    !fieldReadOnly &&
    !failedDraft &&
    !hasPastes &&
    !hasAttachments &&
    !skill &&
    notes.length === 0 &&
    extra.goal === null,
  );
  const dismissSuggestion = useCallback(() => {
    if (!suggestionToken) return;
    setDismissedSuggestionToken(suggestionToken);
    onDismissSuggestion?.();
  }, [suggestionToken, onDismissSuggestion]);
  const acceptSuggestion = useCallback(() => {
    if (!showSuggestion || !normalizedSuggestion) return;
    const activeKey = keyRef.current;
    if (syncedKeyRef.current !== activeKey) return;
    if (textStateRef.current !== "" || drafts.get(activeKey)?.text) return;
    pendingSelectionRef.current = { caret: normalizedSuggestion.length, scrollEnd: true };
    change(normalizedSuggestion);
    dismissSuggestion();
    draftRef.current?.focus({ preventScroll: true });
  }, [showSuggestion, normalizedSuggestion, change, dismissSuggestion, draftRef]);
  // a new session may start without a message: it only opens the CLI in that folder
  const canSubmit = compactCommand ? !compactOutstanding : (starter ? starter.ready : (hasBody || hasAttachments)) && (extra.goal===null || !!goal);
  const stopOnly = mode.kind==="send" && mode.running && !sending && !(hasBody || hasAttachments || compactCommand);
  const managedTerminal = !draft && session.liveIn === "nexbot" && !!session.terminal;
  const claudeInbox = !draft && session.engine === "claude" && session.sendVia === "inbox";
  const queuesWhileBusy = mode.kind === "send" && (managedTerminal || managedProtocol || claudeInbox) && (running || session.state === "waiting" || Boolean(queueBusy));
  const canTakeover = !draft && !starter && !review && mode.kind === "blocked" && session.online && session.state !== "stopped" && !!onTakeover;
  const takeover = async () => {
    if (!onTakeover || syncedKeyRef.current !== key || submitting.current || floatPending.has(key) || failedDraft || floatFailures.has(key) || busy || sending || takingOver || draft?.busy) return;
    if (compactCommand) { setError("当前会话不支持压缩上下文"); return; }
    const hasDraft = hasBody || hasAttachments;
    const body = hasDraft ? buildBody() : "";
    if (hasDraft) {
      const mediaError = mediaLimitError(extra);
      if (mediaError) { setError(mediaError); return; }
      if (utf8ByteLength(body) > MAX_SEND_TEXT) { setError("内容太长"); return; }
      if (extra.goal !== null && !goal) { setError("请填写会话目标"); return; }
    }
    const sendKey = key;
    const kept = { text, files: extra.files, restored: extra.restored, pastes: extra.pastes, goal: extra.goal, skill, notes };
    const pasteIds = new Set(kept.pastes.map((entry) => entry.id));
    if (pasteIds.size) lockedPasteIds.set(sendKey, pasteIds);
    floatPending.add(sendKey);
    setSending(true);
    setTakingOver(true);
    setError("");
    setNote("");
    notifyListeners(sendKey);
    const progress: { forkedKey: CliSessionKey | null; consumed: boolean } = { forkedKey: null, consumed: false };
    const consumeSnapshot = () => {
      if (progress.consumed || !hasDraft) return;
      if ((drafts.get(sendKey)?.text ?? "") === kept.text) drafts.delete(sendKey);
      const currentExtras = getExtras(sendKey);
      const fileIds = new Set(kept.files.map((entry) => entry.id));
      const restoredIds = new Set(kept.restored.map((entry) => entry.id));
      saveExtras(sendKey, {
        ...currentExtras,
        files: currentExtras.files.filter((entry) => !fileIds.has(entry.id)),
        restored: currentExtras.restored.filter((entry) => !restoredIds.has(entry.id)),
        pastes: currentExtras.pastes.filter((entry) => !pasteIds.has(entry.id)),
      });
      const onSendKey = mounted.current && keyRef.current === sendKey && syncedKeyRef.current === sendKey;
      if (kept.notes.length) {
        const noteIds = new Set(kept.notes.map((entry) => entry.id));
        const remainingNotes = liveNotesFor(sendKey).filter((entry) => !noteIds.has(entry.id));
        storeNotes(sendKey, remainingNotes);
        if (onSendKey) {
          notesRef.current = remainingNotes;
          onNotesRef.current?.(remainingNotes);
        }
      }
      progress.consumed = true;
      if (onSendKey) {
        if (skillRef.current === kept.skill) {
          skillRef.current = "";
          setSkill("");
        }
        setPanel(null);
      }
      notifyListeners(sendKey, true);
    };
    const moveRemainingDraft = (target: CliSessionKey) => {
      if (target === sendKey || !hasStoredDraft(sendKey) || hasStoredDraft(target) || floatFailures.has(target)) return;
      const movedNotes = readNotes(sendKey);
      transferComposerDraft(sendKey, target, true);
      if (movedNotes.length && mounted.current && keyRef.current === sendKey && syncedKeyRef.current === sendKey) {
        notesRef.current = [];
        onNotesRef.current?.([]);
      }
      notifyListeners(sendKey, true);
      notifyListeners(target, true);
    };
    try {
      await onTakeover(async (nextKey) => {
        progress.forkedKey = nextKey;
        if (!hasDraft) return null;
        const upload = features?.includes("attach") ? (file: File) => uploadAttachment(nextKey, file) : false;
        const uploadedRefs = upload ? await attachmentReferences(kept.files, nextKey, upload) : [];
        const references = [...kept.restored.map((entry) => entry.reference), ...uploadedRefs];
        const value = [body, ...references].filter(Boolean).join("\n\n");
        if (utf8ByteLength(value) > MAX_SEND_TEXT) throw Error("消息和附件内容超过可发送长度");
        consumeSnapshot();
        return value;
      });
      if (progress.forkedKey) moveRemainingDraft(progress.forkedKey);
    } catch (cause) {
      const message = cliErrorText(cause);
      if (progress.forkedKey) {
        if (hasDraft) {
          const targetFailureKey = !floatFailures.has(progress.forkedKey)
            ? progress.forkedKey
            : progress.consumed && !floatFailures.has(sendKey)
              ? sendKey
              : null;
          if (targetFailureKey) {
            if (!progress.consumed) consumeSnapshot();
            moveRemainingDraft(progress.forkedKey);
            floatFailures.set(targetFailureKey, {
              message,
              text: kept.text,
              skill: kept.skill,
              notes: kept.notes,
              extra: { files: kept.files, restored: kept.restored, pastes: kept.pastes, goal: kept.goal },
            });
            notifyListeners(targetFailureKey);
          }
        } else {
          moveRemainingDraft(progress.forkedKey);
        }
      }
      if (mounted.current && keyRef.current === sendKey) setError(message);
    } finally {
      if (lockedPasteIds.get(sendKey) === pasteIds) lockedPasteIds.delete(sendKey);
      floatPending.delete(sendKey);
      notifyListeners(sendKey);
      if (mounted.current && keyRef.current === sendKey) setTakingOver(false);
    }
  };
  useEffect(() => {
    if (autoFocus) draftRef.current?.focus({ preventScroll: true });
  }, [autoFocus, draftRef]);

  const submit = async () => {
    if (dictating || syncedKeyRef.current !== key || floatPending.has(key) || failedDraft || floatFailures.has(key)) return;
    if(!canSubmit || submitting.current || busy || draft?.busy || tooLarge)return;
    const mediaError = mediaLimitError(extra);
    if (mediaError) { setError(mediaError); return; }
    if (hasText && textRange.end - textRange.start === 1 && text.charCodeAt(textRange.start) === 0x2f) return;
    if (panel === "skill" && slashSearch) {
      if (formRef.current?.querySelector('.skill-picker[aria-busy="true"]')) return;
      const first = formRef.current?.querySelector<HTMLButtonElement>("button[data-skill-result]:not(:disabled)");
      const query = text.slice(1).toLowerCase();
      // A fully typed command is ready to send. A skill may need a different
      // invocation prefix even when its full name was typed.
      const name = first?.dataset.skillResult;
      if (first && !(first.dataset.kind === "command" && name === text.slice(1))) {
        if (name?.toLowerCase().startsWith(query)) first.click();
        else setPanel(null);
        return;
      }
    }
    const keepFocus = document.activeElement === draftRef.current || Boolean(formRef.current?.contains(document.activeElement));
    // Session commands never become ordinary messages, including on an unsupported device.
    if (compactCommand) {
      setPanel(null);
      if (!onCompact) { setError("当前会话不支持压缩上下文"); return; }
      if (mixedCommand) { setError("压缩命令需单独发送"); return; }
      const instructions = compactMatch[1]?.replace(/\s+/g, " ") || undefined;
      if (instructions && session.engine === "codex") { setError("Codex 压缩不接受参数"); return; }
      if (instructions && instructions.length > 4096) { setError("压缩指令不能超过 4096 个字符"); return; }
      setError("");
      if (keepFocus) draftRef.current?.focus({ preventScroll: true });
      const submitted = drafts.get(key);
      if (await onCompact(instructions) && drafts.get(key) === submitted) {
        drafts.delete(key);
        if (mounted.current) setText("");
      }
      return;
    }
    const body = buildBody();
    if (utf8ByteLength(body) > MAX_SEND_TEXT) {
      setError("内容太长");
      return;
    }
    if(starter){
      submitting.current = true;
      try {
        const pickedFiles = extra.files.map(entry=>entry.file);
        if (hasPastes) starter.onStart(body, pickedFiles, true);
        else starter.onStart(body, pickedFiles);
        drafts.delete(key);saveExtras(key,{files:[],pastes:[],goal:null});
        if(mounted.current){skillRef.current="";setExtra(getExtras(key));change("");setSkill("");setPanel(null);onNotes?.([])}
      } catch (cause) {
        if (mounted.current) setError(cliErrorText(cause));
      } finally {
        submitting.current = false;
      }
      return;
    }
    // The box empties at once and the message shows in the conversation (SessionPane);
    // only a failure puts it back.
    const sendKey = key;
    const targetSessionKey = session.key;
    const version = editVersion.current;
    const kept={text,files:extra.files,restored:extra.restored,pastes:extra.pastes,goal:extra.goal,skill,notes};
    floatPending.add(sendKey);
    drafts.delete(sendKey);saveExtras(sendKey,{files:[],restored:[],pastes:[],goal:extra.goal});
    skillRef.current = "";
    setText("");setExtra(getExtras(sendKey));setSkill("");setPanel(null);if(notes.length)onNotes?.([]);
    setError("");setNote("");
    if (keepFocus) draftRef.current?.focus({ preventScroll: true });
    const uploads=kept.files.length>0;
    setSending(true);
    notifyListeners(sendKey);
    if (uploads && !queuesWhileBusy) onUploadPreview?.(attachmentPreview([body, ...kept.restored.map(entry => entry.reference)].filter(Boolean).join("\n\n"), kept.files.map(entry => entry.file)));
    let result:unknown;
    try {
      // Images use Core storage even when the executor cannot upload device files.
      const upload=review?.fileUpload ? true : features?.includes("attach") ? (file:File)=>uploadAttachment(targetSessionKey,file) : false;
      const uploadedRefs = uploads ? await attachmentReferences(kept.files, targetSessionKey, upload) : [];
      const references = [...kept.restored.map(entry => entry.reference), ...uploadedRefs];
      const value=[body,...references].filter(Boolean).join("\n\n");
      if(utf8ByteLength(value)>MAX_SEND_TEXT)throw Error("消息和附件内容超过可发送长度");
      result = active&&review ? await review.run("queue",targetSessionKey,{text:value})
        : queuesWhileBusy ? await onSend(value, "queue") : await onSend(value);
    } catch (cause) {
      floatFailures.set(sendKey, {
        message: cliErrorText(cause),
        text: kept.text,
        skill: kept.skill,
        notes: kept.notes,
        extra: { files: kept.files, restored: kept.restored, pastes: kept.pastes, goal: kept.goal },
      });
      return;
    } finally {
      floatPending.delete(sendKey);
      notifyListeners(sendKey);
      if (mounted.current && keyRef.current === sendKey) {
        if (uploads) onUploadPreview?.(null);
        setSending(false);
      }
    }
    if (!mounted.current || keyRef.current !== sendKey) return;
    if(!active)setSentAt(Date.now());
    const delivery = deliveryNote(result);
    if (session.engine !== "codex" || onFloatSent) setNote(delivery);
    if (onFloatSent && !delivery && editVersion.current === version && !drafts.has(sendKey)) {
      const current = getExtras(sendKey);
      if (!current.files.length && !current.restored.length && !current.pastes.length && current.goal === kept.goal) onFloatSent();
    }
  };

  useComposerAutosize(draftRef, text, key);
  useLayoutEffect(() => {
    const pending = pendingSelectionRef.current;
    if (!pending) return;
    pendingSelectionRef.current = null;
    const el = draftRef.current;
    if (!el || !el.isConnected) return;
    try {
      el.setSelectionRange(pending.caret, pending.caret);
    } catch {
      // Ignore synthetic inputs without selection support.
    }
    if (pending.scrollEnd) el.scrollTop = el.scrollHeight;
  }, [text, draftRef]);

  const toggleAdd = useCallback(() => setPanel((current) => (current === "add" ? null : "add")), []);
  const toggleModel = useCallback(() => setPanel((current) => (current === "model" ? null : "model")), []);
  const handleModelOpenChange = useCallback((open: boolean) => {
    setPanel((current) => (open ? "model" : current === "model" ? null : current));
  }, []);
  const toggleContext = useCallback(() => setPanel((current) => (current === "context" ? null : "context")), []);
  const interruptActionRef = useRef(() => { void run(onInterrupt); });
  interruptActionRef.current = () => { void run(onInterrupt); };
  const handleInterrupt = useCallback(() => interruptActionRef.current(), []);

  const [draftGalleryKey, setDraftGalleryKey] = useState<string | null>(null);
  const draftImageItems: LightboxImageItem[] = useMemo(() => [
    ...extra.restored.flatMap((entry) =>
      entry.kind === "image" && entry.previewUrl
        ? [{
            key: `restored:${entry.id}`,
            src: entry.previewUrl,
            name: entry.name,
            alt: entry.name,
          }]
        : [],
    ),
    ...extra.files
      .filter((entry) => isPickedImage(entry.file))
      .map((entry) => ({
        key: `file:${entry.id}`,
        localFile: entry.file,
        name: entry.file.name,
        alt: entry.file.name,
      })),
  ], [extra.restored, extra.files]);
  const draftGalleryIndex = draftGalleryKey ? draftImageItems.findIndex((item) => item.key === draftGalleryKey) : -1;

  return (
    <form ref={formRef} className="cli-composer na-message-box message-composer" data-testid="cli-composer" data-running={running ? "1" : undefined} onSubmit={(event) => { event.preventDefault(); void submit(); }} onDragOver={(event) => { if (event.dataTransfer?.types.includes("Files")) event.preventDefault(); }} onDrop={(event) => { if (!event.dataTransfer?.files?.length) return; event.preventDefault(); addFiles(Array.from(event.dataTransfer.files)); }}>
      {!draft && !starter && companionsEnabled !== false ? (
        <MemoPixelCompanions running={running} celebrateNonce={celebrateNonce ?? 0} />
      ) : null}
      <input type="file" hidden multiple ref={picker} aria-label="选择附件" onChange={e=>{
        const files=Array.from(e.currentTarget.files||[]);e.currentTarget.value="";addFiles(files);
      }}/>
      <PastedTextCards
        key={key}
        cards={extra.pastes}
        disabled={fieldReadOnly}
        lockedIds={lockedPasteIds.get(key)}
        onInspect={onInspectPaste ? handleInspectPaste : undefined}
        onExpand={expandPasteCard}
        onRemove={removePasteCard}
      />
      {(extra.files.length > 0 || extra.restored.length > 0) && <div className="na-file-list">{extra.restored.map(entry=>{
        const remove=()=>changeExtra({...extra,restored:extra.restored.filter(item=>item.id!==entry.id)});
        if (entry.kind === "image" && entry.previewUrl) {
          return <RestoredImageDraft key={entry.id} name={entry.name} src={entry.previewUrl} busy={busy} onOpen={()=>setDraftGalleryKey(`restored:${entry.id}`)} onRemove={remove}/>;
        }
        return <span key={entry.id} className="na-file-chip">{entry.kind === "video" ? <Film size={14}/> : <Paperclip size={14}/>}<span title={entry.name}>{entry.name}</span><button type="button" disabled={busy} aria-label={"移除 "+entry.name} onClick={remove}><X size={12}/></button></span>;
      })}{extra.files.map(entry=>{
        const remove=()=>changeExtra({...extra,files:extra.files.filter(f=>f.id!==entry.id)});
        // images and videos show only their thumbnail, which opens the lightbox; other files keep their name
        return isPickedVideo(entry.file)?<VideoDraft key={entry.id} file={entry.file} busy={busy} onRemove={remove}/>
          :isPickedImage(entry.file)?<ImageDraft key={entry.id} file={entry.file} busy={busy} onOpen={()=>setDraftGalleryKey(`file:${entry.id}`)} onRemove={remove}/>
          :<span key={entry.id} className="na-file-chip"><Paperclip size={14}/><span title={entry.file.name}>{entry.file.name}</span><button type="button" disabled={busy} aria-label={"移除 "+entry.file.name} onClick={remove}><X size={12}/></button></span>;
      })}</div>}
      {draftGalleryIndex >= 0 ? <ImageLightbox items={draftImageItems} initialIndex={draftGalleryIndex} onClose={() => setDraftGalleryKey(null)}/> : null}
      {extra.goal!==null && <div className="na-goal-field"><Target size={15}/><label>目标<input autoFocus ref={goalField} aria-label="会话目标" placeholder="想持续完成什么？" value={extra.goal} disabled={busy} onChange={e=>changeExtra({...extra,goal:e.target.value})}/></label><button type="button" disabled={busy} aria-label="退出目标模式" onClick={()=>changeExtra({...extra,goal:null})}><X size={13}/></button></div>}
      {draft?.quote && <details className="na-selected-fragment"><summary><MessageSquareText size={14}/>1 个已选文本片段</summary><blockquote>{draft.quote}</blockquote></details>}
      {canTakeover && mode.kind === "blocked" ? (
        <div className="na-takeover-bar" role="status">
          <GitBranch size={13} aria-hidden="true" />
          <span className="na-takeover-text">{mode.hint}</span>
          <button type="button" className="na-takeover-action" disabled={busy || sending || takingOver || Boolean(failedDraft)} onClick={() => void takeover()}>
            {takingOver ? "接管中…" : "分叉接管"}
          </button>
        </div>
      ) : null}
      {(skill || notes.length > 0) && (
        <div className="na-composer-chips">
          {skill ? <button className="na-skill-chip" type="button" onClick={()=>{skillRef.current="";setSkill("")}}>{skill} ×</button> : null}
          {notes.length > 0 ? (
            <span className="na-notes-chip" data-open={panel === "notes" ? "1" : undefined}>
              <button type="button" className="na-notes-chip-toggle" data-panel-trigger="notes" aria-expanded={panel === "notes"}
                title={notes.map((n, index) => `${index + 1}. ${n.quote} — ${n.body}`).join("\n")}
                onClick={() => { setEditingNote(null); setPanel(panel === "notes" ? null : "notes"); }}>
                <MessageSquareText size={14} aria-hidden="true"/><span>{notes.length} 条注释</span>
              </button>
              <button type="button" className="na-notes-chip-close" aria-label="清除待发送注释" title="清除待发送注释"
                onClick={() => { onNotes?.([]); setEditingNote(null); setPanel(null); draftRef.current?.focus(); }}>
                <X size={12} aria-hidden="true"/>
              </button>
            </span>
          ) : null}
        </div>
      )}
      <div className="na-input-wrap" data-has-suggestion={showSuggestion ? "1" : undefined}>
        <textarea ref={draftRef} autoFocus={!!draft || !!starter || !!autoFocus} readOnly={fieldReadOnly}
          aria-label="发送给 Agent 的消息"
          placeholder={showSuggestion ? "" : onFloatSent ? "发消息…" : starter ? "要做什么？" : draft ? "发消息" : "发消息，或输入 / 选择命令和技能"}
          rows={1}
          value={text}
          onChange={(event) => {
            const nextValue = event.target.value;
            change(nextValue);
            const slash = !!(canListSkills || commands?.length) && nextValue.startsWith("/") && /^\/\S{0,128}$/u.test(nextValue);
            setSlashSearch(slash);
            setPanel(slash ? "skill" : null);
          }}
          onCompositionStart={() => { setComposing(true); }}
          onCompositionEnd={() => { imeEndedAt.current = Date.now(); setComposing(false); }}
          onPaste={(event) => {
            if (event.defaultPrevented || event.currentTarget.readOnly || event.currentTarget.disabled) return;
            // a pasted screenshot or video file becomes an attachment, as in the assistant's composer
            const media = mediaFilesFromClipboard(event.clipboardData);
            if (media.length) {
              event.preventDefault();
              addFiles(media);
              return;
            }
            if (hasClipboardFiles(event.clipboardData)) return;
            const pastedText = event.clipboardData?.getData?.("text/plain") ?? "";
            if (!isLongTextPaste(pastedText)) return;
            event.preventDefault();
            const currentExtras = getExtras(key);
            changeExtra({ ...currentExtras, pastes: [...currentExtras.pastes, createPastedTextCard(pastedText)] });
          }}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing || composing || Date.now() - imeEndedAt.current < 150) return;
            if (
              event.key === "Tab" &&
              !event.shiftKey &&
              !event.ctrlKey &&
              !event.altKey &&
              !event.metaKey &&
              showSuggestion &&
              panel !== "skill"
            ) {
              event.preventDefault();
              if (!event.repeat) acceptSuggestion();
              return;
            }
            if (event.key === "Escape" && showSuggestion && !panel) {
              event.preventDefault();
              dismissSuggestion();
              return;
            }
            if ((event.key === "ArrowDown" || event.key === "ArrowUp") && panel === "skill" && slashSearch) {
              const rows = formRef.current?.querySelectorAll<HTMLButtonElement>("button[data-skill-result]:not(:disabled)");
              const target = rows?.[event.key === "ArrowDown" ? 0 : rows.length - 1];
              if (target) { event.preventDefault(); target.focus(); }
            }
            if (event.key === "Enter" && !event.shiftKey && event.nativeEvent.keyCode !== 229) {
              event.preventDefault();
              if (!event.repeat) void submit();
            }
          }}
        />
        {showSuggestion ? (
          <div className="na-suggestion-layer">
            <span className="na-suggestion-text">{normalizedSuggestion}</span>
            <button
              type="button"
              className="na-suggestion-tab"
              tabIndex={-1}
              aria-label="填入下一步建议"
              title="按 Tab 填入建议"
              onMouseDown={(event) => event.preventDefault()}
              onPointerDown={(event) => event.stopPropagation()}
              onClick={acceptSuggestion}
            >
              Tab
            </button>
          </div>
        ) : null}
      </div>
      {panel === "context" && <div ref={contextPanel} className="na-compose-pop" data-panel="context"
        popover="manual" role="dialog" aria-label="上下文窗口" tabIndex={-1}>
        <ContextTelemetryPopover usage={context} modelName={modelLabel || undefined} telemetry={telemetry}
          selectedQuotaId={selectedQuotaId} onSelectQuota={id => setQuotaChoice({ key, id })}
          heading={onCompact && session.engine === "claude" ? "压缩窗口" : undefined}
          compactOutstanding={compactOutstanding} onCompact={onCompact && (() => { setPanel(null); void onCompact(); })}/>
      </div>}
      {panel && panel !== "context" && (panel !== "model" || review) && (panel !== "notes" || notes.length > 0) ? <div className="na-compose-pop" data-panel={panel}>
        {panel==="add" && <div className="na-add-menu" role="group" onKeyDown={event=>{
          if(event.key!=="ArrowDown" && event.key!=="ArrowUp")return;
          event.preventDefault();const buttons=Array.from(event.currentTarget.querySelectorAll("button"));const at=buttons.indexOf(document.activeElement as HTMLButtonElement);buttons[(at+(event.key==="ArrowDown"?1:-1)+buttons.length)%buttons.length]?.focus();
        }} aria-label="添加到消息">
          <button type="button" onClick={()=>{setPanel(null);picker.current?.click()}}><Paperclip size={16}/><span>添加附件</span></button>
          {(session.engine === "codex" || session.engine === "claude" || session.engine === "zcode") && <button type="button" onClick={() => { setSlashSearch(false); setPanel("skill"); }}><BookOpen size={16}/><span>技能</span></button>}
          <button type="button" aria-pressed={extra.goal!==null} onClick={()=>{setPanel(null);changeExtra({...extra,goal:extra.goal===null?"":null})}}><Target size={16}/><span>目标模式</span>{extra.goal!==null && <Check size={14}/>}</button>
          {permissions?.modes.length ? <button type="button" aria-haspopup="true" onClick={()=>setPanel("permissions")}><Shield size={16}/><span>权限模式</span>{permissions.value ? <small>{cliPermissionLabel(session.engine, permissions.value)}</small> : null}<ChevronRight size={14}/></button> : null}
        </div>}
        {panel==="permissions" && permissions ? <div className="na-permission-menu" role="radiogroup" aria-label="权限模式">
          {permissions.modes.map(mode=><button key={mode} type="button" role="radio" aria-checked={permissions.value===mode} onClick={()=>{permissions.onChange(mode);setPanel(null)}}><span>{cliPermissionLabel(session.engine, mode)}</span>{permissions.value===mode ? <Check size={14}/> : null}</button>)}
          {permissions.pending ? <small className="na-permission-note">{permissions.pending}</small> : null}
        </div> : null}
        {panel === "skill" && <SkillPicker load={loadSkills} commands={commands} externalQuery={slashSearch ? text : undefined}
          select={row => {
            if (row.kind === "command") {
              change(`/${row.name} `);
              skillRef.current = "";
              setSkill("");
            } else {
              const picked = (session.engine === "codex" ? "$" : "/") + row.name;
              skillRef.current = picked;
              setSkill(picked);
              if (slashSearch) change("");
            }
            setPanel(null); draftRef.current?.focus();
          }}/>}
        {panel==="model"&&review?<><label>模型<Select aria-label="模型" value={model} onChange={value => configure(value, effort)}
          options={(review.models[session.engine] ?? []).map(value => ({ value, label: value }))}/></label><label>推理强度<Select aria-label="推理强度" value={effort} onChange={value => configure(model, value)}
          options={[{ value: "标准", label: "标准" }, { value: "高", label: "高" }]}/></label></>:null}
        {panel === "notes" ? (
          <div className="na-notes-list" role="list" aria-label="注释列表">
            {notes.map((n, index) => {
              const isEditing = editingNote?.id === n.id;
              const commitEdit = () => {
                if (!editingNote || editingNote.id !== n.id) return;
                const trimmed = editingNote.body.trim();
                if (!trimmed) return;
                onNotes?.(notes.map((v) => (v.id === n.id ? { ...v, body: trimmed } : v)));
                setEditingNote(null);
                setPanel(null);
                draftRef.current?.focus({ preventScroll: true });
              };
              const removeNote = () => {
                const next = notes.filter((v) => v.id !== n.id);
                onNotes?.(next);
                if (editingNote?.id === n.id) setEditingNote(null);
                if (!next.length) setPanel(null);
              };
              return (
                <div key={n.id} className="na-note-row" role="listitem">
                  <span className="na-note-index">{index + 1}.</span>
                  <div className="na-note-content">
                    <div className="na-note-label">所选文本:</div>
                    <div className="na-note-quote">{n.quote}</div>
                    <div className="na-note-label is-comment">用户评论:</div>
                    {isEditing ? (
                      <div className="na-note-edit-row">
                        <input
                          type="text"
                          autoFocus
                          className="na-note-edit-input"
                          aria-label="编辑注释内容"
                          value={editingNote.body}
                          onChange={(e) => setEditingNote({ id: n.id, body: e.target.value })}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                              e.preventDefault();
                              commitEdit();
                            }
                          }}
                        />
                        <button
                          type="button"
                          className="na-note-edit-save"
                          aria-label="保存注释"
                          title="保存"
                          disabled={!editingNote.body.trim()}
                          onClick={commitEdit}
                        >
                          <Check size={13} strokeWidth={2.4}/>
                        </button>
                        <button
                          type="button"
                          className="na-note-edit-cancel"
                          aria-label="取消编辑"
                          title="取消"
                          onClick={() => setEditingNote(null)}
                        >
                          <X size={13}/>
                        </button>
                      </div>
                    ) : (
                      <div className="na-note-comment">{n.body}</div>
                    )}
                  </div>
                  <div className="na-note-row-actions">
                    <button
                      type="button"
                      className="na-note-icon-btn"
                      aria-label={`编辑注释 ${index + 1}`}
                      title="编辑"
                      onClick={() => setEditingNote(isEditing ? null : { id: n.id, body: n.body })}
                    >
                      <Pencil size={14}/>
                    </button>
                    <button
                      type="button"
                      className="na-note-icon-btn is-danger"
                      aria-label={`删除注释 ${index + 1}`}
                      title="删除"
                      onClick={removeNote}
                    >
                      <Trash2 size={14}/>
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        ) : null}
      </div>:null}
      <ComposerToolbar
        sessionKey={key}
        deviceId={session.deviceId}
        engine={session.engine}
        floating={floating}
        review={Boolean(review)}
        model={model}
        effort={effort}
        modelTrigger={modelTrigger}
        liveModels={liveModels}
        canOpenModelMenu={canOpenModelMenu}
        choice={choice}
        runningModel={session.model}
        pickerOff={pickerOff}
        pickerNote={pickerNote}
        accountId={activeAccountId ?? session.accountId}
        accounts={draft || starter ? undefined : accounts}
        onSwitchAccount={draft || starter ? undefined : onSwitchAccount}
        onManageAccounts={draft || starter ? undefined : onManageAccounts}
        showSessionMeta={!draft && !starter}
        telemetry={telemetry}
        selectedQuotaId={selectedQuotaId}
        context={context}
        addOpen={panel === "add"}
        modelOpen={panel === "model"}
        contextOpen={panel === "context"}
        draftRef={draftRef}
        busy={busy}
        draftBusy={Boolean(draft?.busy)}
        sending={sending}
        dictating={dictating}
        hasFailedDraft={Boolean(failedDraft)}
        canDictationSend={!failedDraft && (!starter || starter.ready) && (extra.goal === null || Boolean(goal)) && !tooLarge}
        stopOnly={stopOnly}
        canSubmit={canSubmit}
        tooLarge={tooLarge}
        queuesWhileBusy={queuesWhileBusy}
        hasUploadPreview={Boolean(onUploadPreview)}
        onToggleAdd={toggleAdd}
        onToggleModel={toggleModel}
        onModelOpenChange={handleModelOpenChange}
        onToggleContext={toggleContext}
        onChoose={choose}
        onChangeText={change}
        onError={setError}
        onDictatingChange={setDictating}
        onInterrupt={handleInterrupt}
      />
      {failedDraft && <div className="float-restore" role="alert">
        <span>{failedDraft.message}</span>
        <button type="button" onClick={() => restoreDraft(key, failedDraft)}>合并草稿</button>
        <button type="button" onClick={() => { if (floatFailures.get(key) === failedDraft) { floatFailures.delete(key); notifyListeners(key); } setFailedDraft(undefined); }}>丢弃上一条</button>
      </div>}
      {tooLarge ? <small role="alert" className="cli-composer-error">内容太长</small> : error ? <small role="alert" className="cli-composer-error">{error}</small> : null}
      {(onFloatSent || (mode.kind==="send" && mode.outside)) && note ? <small className="cli-composer-note" role="status" data-testid="cli-composer-note">{note}</small> : null}
    </form>
  );
}

interface ComposerToolbarProps {
  sessionKey: string;
  deviceId: string;
  engine: CliSessionView["engine"];
  floating: boolean;
  review: boolean;
  model: string;
  effort: string;
  modelTrigger: string;
  liveModels: boolean;
  canOpenModelMenu: boolean;
  choice: LaunchChoice;
  runningModel?: string;
  pickerOff: boolean;
  pickerNote: string;
  accountId?: string;
  accounts?: ComposerProps["accounts"];
  onSwitchAccount?: ComposerProps["onSwitchAccount"];
  onManageAccounts?: ComposerProps["onManageAccounts"];
  showSessionMeta: boolean;
  telemetry?: ComposerTelemetryData;
  selectedQuotaId?: string;
  context?: CliContextUsage;
  addOpen: boolean;
  modelOpen: boolean;
  contextOpen: boolean;
  draftRef: React.RefObject<HTMLTextAreaElement | null>;
  busy: boolean;
  draftBusy: boolean;
  sending: boolean;
  dictating: boolean;
  hasFailedDraft: boolean;
  canDictationSend: boolean;
  stopOnly: boolean;
  canSubmit: boolean;
  tooLarge: boolean;
  queuesWhileBusy: boolean;
  hasUploadPreview: boolean;
  onToggleAdd(): void;
  onToggleModel(): void;
  onModelOpenChange(open: boolean): void;
  onToggleContext(): void;
  onChoose(next: LaunchChoice): void;
  onChangeText(value: string): void;
  onError(message: string): void;
  onDictatingChange(active: boolean): void;
  onInterrupt(): void;
}

const ComposerToolbar = memo(function ComposerToolbar({
  sessionKey, deviceId, engine, floating, review, model, effort, modelTrigger, liveModels, canOpenModelMenu,
  choice, runningModel, pickerOff, pickerNote, accountId, accounts, onSwitchAccount, onManageAccounts,
  showSessionMeta, telemetry, selectedQuotaId, context, addOpen, modelOpen, contextOpen, draftRef,
  busy, draftBusy, sending, dictating, hasFailedDraft, canDictationSend, stopOnly, canSubmit, tooLarge,
  queuesWhileBusy, hasUploadPreview, onToggleAdd, onToggleModel, onModelOpenChange, onToggleContext,
  onChoose, onChangeText, onError, onDictatingChange, onInterrupt,
}: ComposerToolbarProps) {
  return (
    <div className="cli-composer-actions">
      <>
        <button type="button" className="na-add-trigger" data-panel-trigger="add" disabled={busy || draftBusy} aria-label="添加" title="添加" aria-expanded={addOpen} onClick={onToggleAdd}><Plus size={20}/></button>
        {!floating && <>
        {/* the model sits beside +; a phone shows only its name */}
        {review ? <button type="button" className={modelTrigger} data-panel-trigger="model" aria-label="模型设置" aria-expanded={modelOpen} title={model} onClick={onToggleModel}>
          <span>{model}</span><span className="na-effort">{effort}</span><ChevronDown size={13}/>
        </button> : !canOpenModelMenu ? null : <CliModelMenu deviceId={deviceId} engine={engine} live={liveModels}
          triggerClassName={modelTrigger} open={modelOpen} onOpenChange={onModelOpenChange}
          choice={choice} onChange={onChoose} running={runningModel} disabled={pickerOff} note={pickerNote}
          accountId={accountId} accounts={accounts}
          onSwitchAccount={onSwitchAccount}
          onManageAccounts={onManageAccounts}/>}
        <span className="na-grow"/>
        {showSessionMeta ? (
          <ComposerTelemetryPills
            telemetry={telemetry} selectedQuotaId={selectedQuotaId}
            panelOpen={contextOpen}
            onTogglePanel={onToggleContext}
          />
        ) : null}
        {showSessionMeta ? <button type="button" className="na-context" data-panel-trigger="context" aria-label="上下文用量" title={contextSummary(context)} data-level={contextLevel(context)} aria-expanded={contextOpen} onClick={onToggleContext}><ContextRing usage={context}/>{contextShare(context) !== null ? <span className="na-context-pct">{Math.round(contextShare(context)! * 100)}%</span> : null}</button> : null}
        </>}
      </>
      <DictationButton key={sessionKey} field={draftRef} change={onChangeText} error={onError}
        floating={floating} holdField={!floating}
        disabled={busy || sending || draftBusy} activeChange={onDictatingChange}
        canSend={canDictationSend}/>
      {/* one button: Stop while a turn runs and the box is empty, Send once there is something to send */}
      {stopOnly ? <button type="button" className="na-stop" aria-label={review?"中断":"停止"} title={review?"中断":"停止当前运行并暂停队列"} disabled={busy} onClick={onInterrupt}><Square size={12} fill="currentColor" strokeWidth={0}/></button> : null}
      {stopOnly ? null : <button type="submit" className="primary" aria-busy={sending || draftBusy} title={sending?"正在处理…":queuesWhileBusy ? "排队发送" : "发送"} aria-label="发送" disabled={dictating || sending || hasFailedDraft || draftBusy || busy || !canSubmit || tooLarge} onMouseDown={(event) => event.preventDefault()}>{draftBusy || (sending && !hasUploadPreview) ? <LoaderCircle className="na-busy-icon" size={17}/> : <ArrowUp size={19}/>}</button>}
    </div>
  );
});

/** Tokens as the CLIs and the assistant's usage show them: 950, 47.5K, 475K, 1M. */
export const tokenText = formatCompactTokens;
export function contextShare(usage: CliContextUsage | undefined): number | null {
  return usage?.window ? usage.used / usage.window : null;
}
/** calm below 70%, a warning to 90%, then the session is about to compact */
export function contextLevel(usage: CliContextUsage | undefined): "none" | "low" | "high" | "full" {
  const share = contextShare(usage);
  return share === null ? "none" : share >= 0.9 ? "full" : share >= 0.7 ? "high" : "low";
}
export function contextSummary(usage: CliContextUsage | undefined): string {
  if (!usage) return "上下文用量：暂无记录";
  const share = contextShare(usage);
  return share === null ? `上下文已用 ${tokenText(usage.used)}` : `上下文 ${Math.round(share * 100)}% · ${tokenText(usage.used)} / ${tokenText(usage.window!)}`;
}

/** The share of the window the last request used, as a ring; dashed while nothing is known. */
function ContextRing({ usage }: { usage: CliContextUsage | undefined }) {
  const share = contextShare(usage);
  if (share === null) return <CircleDashed size={15}/>;
  const r = 6.5, length = 2 * Math.PI * r;
  return <svg className="na-context-ring" width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
    <circle cx="8" cy="8" r={r} fill="none" strokeWidth="2" className="na-context-track"/>
    <circle cx="8" cy="8" r={r} fill="none" strokeWidth="2" strokeLinecap="round" className="na-context-fill"
      strokeDasharray={`${Math.max(0.6, Math.min(1, share) * length)} ${length}`} transform="rotate(-90 8 8)"/>
  </svg>;
}

function RestoredImageDraft({name,src,busy,onOpen,onRemove}:{name:string;src:string;busy:boolean;onOpen():void;onRemove():void}) {
  return <span className="na-file-chip" data-image>
    <button type="button" className="na-file-view" aria-label={"查看图片 "+name} title={name} onClick={onOpen}><img className="na-file-thumb" src={src} alt=""/></button>
    <button type="button" className="na-file-remove" disabled={busy} aria-label={"移除 "+name} onClick={onRemove}><X size={11}/></button>
  </span>;
}

function ImageDraft({file,busy,onOpen,onRemove}:{file:File;busy:boolean;onOpen():void;onRemove():void}) {
  const url = useLocalImageURL(file);
  return <span className="na-file-chip" data-image>
    <button type="button" className="na-file-view" disabled={!url} aria-label={"查看图片 "+file.name} title={file.name} onClick={onOpen}>{url?<img className="na-file-thumb" src={url} alt=""/>:<ImagePlus size={16}/>}</button>
    <button type="button" className="na-file-remove" disabled={busy} aria-label={"移除 "+file.name} onClick={onRemove}><X size={11}/></button>
  </span>;
}

/** A video about to be sent: compact thumbnail tile matching ImageDraft, clicking opens playback lightbox. */
function VideoDraft({file,busy,onRemove}:{file:File;busy:boolean;onRemove():void}) {
  const [url,setUrl]=useState("");
  const [open,setOpen]=useState(false);
  useEffect(()=>{
    const objectUrl=URL.createObjectURL(file);
    setUrl(objectUrl);
    return ()=>{URL.revokeObjectURL(objectUrl)};
  },[file]);
  return <span className="na-file-chip" data-image data-video>
    <button type="button" className="na-file-view" disabled={!url} aria-label={"预览视频 "+file.name} title={file.name} onClick={()=>setOpen(true)}>
      {url?<><video className="na-file-thumb" src={url} muted playsInline preload="metadata"/><span className="na-file-play" aria-hidden="true"><Play size={12} fill="currentColor"/></span></>:<Film size={16}/>}
    </button>
    <button type="button" className="na-file-remove" disabled={busy} aria-label={"移除 "+file.name} onClick={onRemove}><X size={11}/></button>
    {open&&url?<ImageLightbox kind="video" src={url} alt={file.name} deleteLabel="移除视频" onClose={()=>setOpen(false)} onDelete={onRemove}/>:null}
  </span>;
}
