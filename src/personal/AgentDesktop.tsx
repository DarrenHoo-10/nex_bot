import { UpdateBanner } from "./UpdateBanner";
import { startWebUpdateChecks, webUpdates } from "./web-updates";
import { BotLatencyTracker, detectClientPlatform, hasVisibleAssistantBody } from "./bot-latency";
import { useEventCallback } from "./use-event-callback";
import { canAppendHistory, expireCallDetails, isCallRetention, isExplicitRewindEvent, isOlderSync, isPrivacyUpdate, mergeHistoryMessages, PRIVACY_CHANGE, refreshHistory, reuseWorkspaceRows, sameDurableHistory, sameHistory, syncWorkspaceId, type HistoryWindow } from "./workspace-sync";
import {
  applyBotLastMessagePreview,
  applyOptimisticReadToBots,
  applyOptimisticReadToTopics,
  buildOutgoingPreviewText,
  canMarkChatRead,
  createOptimisticReadEntry,
  createRefreshCoalescer,
  extractLatestPreviewFromHistory,
  maxHistorySeq,
  reconcileOptimisticReadsOnState,
  reconcileOptimisticReadsOnTopics,
  revertBotLastMessagePreview,
  shouldClearHistoryTargetOnScrollToBottom,
  shouldRefreshOnForeground,
  type BotPreviewSnapshot,
  type OptimisticReadEntry,
} from "./unread-responsiveness";
import { userErrorText } from "../lib/http-errors";
import { dispatchOutcome, parseDispatchStatus } from "../../shared/cli-dispatch";
import { formatCompactTokens } from "../lib/token-count";
import { messageActionTarget, type MessageQuote, MessageSelectionBar, quotePrefix, SelectableMessage, useMessageActions } from "./components/MessageSelection";
import { ReminderReview } from "./KnowledgeReminders";
import { AssistantActionDialog } from "./components/AssistantActions";
import { ModalLayer } from "./ui/modal-layer";
import { MemoryUpdateDetail, type MemoryUpdateNotice } from "./components/MemoryUpdateDetail";
import { useComposerAutosize } from "./cli-agents/composer-autosize";
import { BotDispatchDefaults } from "./cli-agents/DispatchDefaultsSettings";
import { BotTeamSettings } from "./cli-agents/BotTeamSettings";
import { DictationButton } from "./dictation/DictationButton";
import "./groups.css";
import { activeMemberName, answerCollaboration, CollaborationContext, decideCollaboration, isDecisionConflict, openCollaborations, stopCollaboration, useBotCollaborations, useCollaborations, type CollaborationStore } from "./bot-collaborations";
import { BotCollaborationCard, collaborationAnchor, CollaborationDock } from "./components/BotCollaborationCard";
import { JobSplitCard, KeptBotCard } from "./components/JobSplitCard";
import { freeLook, JobSplitContext, type JobSplitStore } from "./job-splits";
import { TopicBubble, groupExternalTopics, isExternalGroupTopic, topicContextBarSubtitle, topicDisplayTitle, topicTimeline, type FinanceTopic } from './FinanceTopics';
import { universalActions } from '../../shared/personal-capabilities';
import { createContext, lazy, memo, startTransition, Suspense, useId, useMemo, useCallback, useContext, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ClipboardEvent, type DragEvent, type FocusEvent as ReactFocusEvent, type FormEvent, type KeyboardEvent as ReactKeyboardEvent, type MouseEvent as ReactMouseEvent, type ReactNode, type RefObject } from "react";
import { isTextInput } from "./ui/keep-keyboard";
import { BOTTOM_FOLLOW_THRESHOLD, useTranscriptScroll } from "../lib/bottom-follow";
import Markdown, { type ExtraProps } from "react-markdown";
import type { ComponentProps } from "react";
import { ChatChart } from "./components/ChatChart";
import { ChatFileReader } from "./components/ChatFileReader";
import { PastedTextCards, PastedTextPreviewPane } from "./components/PastedTextCards";
import { combineTextAndPasteCards, createPastedTextCard, insertPasteCardIntoText, isLongTextPaste, type PastedTextCard } from "./paste-cards";
import type { ChatPreviewTarget } from "./components/FileContent";
import { isChatFilePath } from "../../shared/chat-file-formats";
import { canPreviewFile, parseFileRef, type FileRef } from "../../shared/cli-files";
import { isCliKey, parseSentAnnotations, type CliSessionKey } from "../../shared/cli-agents";
import { syncAndroidCliNotifyPreference } from "./cli-agents/notifications";
import { fileAwareUrlTransform, remarkFileRefs, remarkWindowsPaths } from "./markdown-file-refs";
import { HtmlPreview } from "./components/HtmlPreview";
import { htmlPreviewParts } from "../../shared/html-preview";
import { CLI_IMAGE_MAX_BYTES, CLI_VIDEO_MAX_BYTES, cliImageId } from "../../shared/cli-images";
import { CHAT_ARCHIVE_MAX_BYTES, CHAT_ARCHIVE_PART_BYTES, chatArchiveMime, chatAttachmentReference } from "../../shared/chat-attachments";
import remarkGfm from "remark-gfm";
import rehypeRaw from "rehype-raw";
import { rehypeStaticHTML } from "./static-html";
import { ArrowDown, ArrowUp, AtSign, Check, ChevronDown, ChevronLeft, ChevronRight, CircleAlert, Copy, CornerUpLeft, FileText, Film, Image as ImageIcon, Loader2, Play, Plus, PanelRight, Sparkles, Square, X } from "lucide-react";
import { agentModeAvailable, api, desktop, getSessionAuthVersion, modelName, modelStatusBanner, openJob, reportSuspectedAuthFailure, resolveModelStatus, statuses, str, taskPhrase, toolLabel, type ClientUpdateState, type Job, type JobSplit, type PreviewItem, type ReasoningChoice, type RecordRow, type State, type ToolStep } from "./api";
import { useAccount } from "./auth";
import { usePersistentPreview } from "./use-persistent-preview";
import { authorizeLocalCache, clearLocalCache, localCacheScope, queueLocalCache, readLocalCache, restoreLocalCacheScope, scheduleWorkspaceSnapshot } from "./local-content-cache";
import { isEnvironmentIdle, registerBusySource, retainIdleGate, runInPrefetchSlot, sleepWithSignal } from "./idle-gate";
import { Confirm, Editor, SETTINGS_CATEGORY_LABELS, type SettingsCategory } from "./panel-controls";
import { AvatarPicker, UserAvatarPicker } from "./components/AvatarPicker";
import { UserAvatarProvider } from "./components/UserAvatar";
import { CreateHubDialog, type CreateHubMode } from "./components/CreateHubDialog";
import { ExternalDeviceMenu } from "./components/ExternalDeviceMenu";
import { isExternalBotPlatform, isExternalSignalLive, type ExternalBotPlatform } from "../../shared/external-bots";
import { appearanceOf, firstCreatedBotId } from "./avatars/appearance";
import { AgentAvatar as Avatar, ThinkingAvatar } from "./components/AgentAvatar";
import { OnboardingChecklist } from "./components/OnboardingChecklist";
import { ExternalBotDialog } from "./components/ExternalBotDialog";
import type { TodoItem } from "../../shared/personal-todos";
import { shanghaiDate, untilShanghaiMidnight } from "./todo/calendar-model";
import { todoListRevision, useTodoCache, type TodoVersion } from "./todo/todo-api";
import { StatsCacheContext, useStatsCache } from "./cli-agents/stats-cache";
import { DailyTodoPanel } from "./todo/DailyTodoPanel";
import { InspectorTodos, TodoCard, type TodoLink, type TodoNavigation } from "./todo/TodoSurfaces";
import { OPEN_GENERAL_SETTINGS_EVENT, PixelCompanions } from "./components/PixelCompanions";
import "./todo/todo-attachments.css";
import { WorkspaceFrame } from "./components/WorkspaceFrame";
import { isAndroidPhotoTraySupported, PhotoTray } from "./components/PhotoTray";
import { MePage } from "./components/MePage";
import { WorkspaceTabs, type WorkspaceTab } from "./components/WorkspaceTabs";
import { WaitingTray } from "./components/WaitingTray";
import { rememberSheetOrigin } from "./cli-agents/sheet-motion";
import { pageMove, pageMoveCount, withoutPageMove } from "./ui/page-move";
import { usePhoneChrome } from "./ui/phone-chrome";
import { releaseRow, usePhoneListMotion } from "./ui/list-motion";
import { usePhonePager } from "./ui/phone-pager";
import { usePhonePress } from "./ui/phone-press";
import type { QuickAction } from "./components/QuickMenu";
import { PhoneActivity, type PhoneActivityItem } from "./components/PhoneActivity";
import type { AgentActivity } from "./cli-agents/phone-activity";
import { submitErrorResult, useWaitingQueue, type LiveAgentWaitingFeed } from "./cli-agents/use-waiting-queue";
import { findWaitingItemForTarget, shouldFetchAgentWaiting, type WaitingQueueItem } from "./cli-agents/waiting-queue";
import { ContactSidebar, type AgentSidebarSlot } from "./components/ContactSidebar";
import { ModeSwitch } from "./components/ModeSwitch";
import { WorkspaceAccount, type ThemePreference } from "./components/WorkspaceAccount";
import { revealTheme } from "./ui/motion";
import { StreamingEdge, useStreamReveal } from "./components/StreamingEdge";
import { rehypeStreamWords } from "./streaming-words";
import { NexBotPlan } from "./components/NexBotPlan";
import { applyDocumentTheme, readThemePreference } from "./theme-sync";

function useSystemDark() {
  const query = "(prefers-color-scheme: dark)";
  const [dark, setDark] = useState(() => window.matchMedia?.(query).matches === true);
  useEffect(() => {
    const media = window.matchMedia?.(query);
    if (!media) return;
    const change = () => setDark(media.matches);
    setDark(media.matches);
    media.addEventListener?.("change", change);
    return () => media.removeEventListener?.("change", change);
  }, []);
  return dark;
}
import type { ConversationMatch } from "./components/ConversationSearch";
import { MoreContent } from "./components/MoreContent";
import { applyTranscriptHighlights, clearTranscriptHighlights, SessionFindBar, useSessionFindShortcut } from "./components/SessionFindBar";
import { searchTranscriptEntries, type SearchableEntry } from "./transcript-search";
import type { SkillCatalog } from "../../shared/cli-agents";
import { ToolStepDetail } from "./components/ToolStepDetail";
import { monoTool, StepMark, ThinkingRow, toolIcon } from "./components/ToolSteps";
import { AgentScreen } from "./components/AgentScreen";
import { AskCards, type AskActions } from "./components/AskCards";
import type { TaskAsk } from "../../shared/task-asks";
import { AnnotatedMessage } from "./cli-agents/AnnotatedMessage";
import { SentDetailsPill } from "./cli-agents/UserMessageContent";
import type { Note } from "./cli-agents/WorkbenchReview";
import { ComposerNotesControl, formatNotesForSend } from "./components/ComposerNotes";
import { CodeBlock, DiffBlock } from "./ui/code-block";
import { looksLikePatch, parsePatch } from "./ui/text-diff";
import { MessageReferences, type ReferenceActions } from "./components/MessageReferences";
import type { TaskReferences } from "../../shared/task-references";
import { companionState, companionLabels, type CompanionState } from "./avatars/appearance";
import { BrandMark, LaunchMascot } from "./components/BrandMark";
import { OPEN_SECRETS_VAULT_EVENT, SecretCard } from "./components/SecretCards";
import type { SecretCardView } from "../../shared/secrets";
import { ComposerControls } from "./components/ComposerControls";
import { DocumentCard } from "./components/DocumentCard";
import { replyLayout } from "./long-reply";
import { ImageGalleryContext, MessageImages, toLightboxImageItem, type ImageGalleryController } from "./components/MessageImages";
import { ImageLightbox, type LightboxImageItem } from "./components/ImageLightbox";
import { closeTopLayer } from "./android-back";
import { isImageFileName, isVideoFileName, parseMessageMedia, type MessageFile, type MessageImage } from "./message-media";
import { useModelChoice } from "./components/use-model-choice";
import { BotIdentity, BotName } from "./components/BotIdentity";
import { RoutineDetail, routineSchedule, routineEnded } from "./components/RoutineDetail";
import { RoutineOccurrenceDetail } from "./components/RoutineOccurrenceDetail";
import { JobChat } from "./components/JobChat";
import { JobPanel } from "./components/JobPanel";
import { GroupTopicSwitcher, InspectorGroupChats } from "./components/InspectorGroupChats";
import { AssistantSwitcher } from "./components/AssistantSwitcher";
import { ConversationActionButton } from "./components/ConversationActionButton";
import { FailureNotice } from "./components/FailureNotice";
import { publicTaskFailure } from "../../shared/public-errors";
import { JobReportCard, type JobCardActions } from "./components/JobReportCard";
import { copyText as writeCopyText } from "../lib/copy-text";
import { filesFromClipboard, findUnreadJumpTarget, optimisticOutgoing, SCROLL_TO_BOTTOM_HIDE_THRESHOLD, SCROLL_TO_BOTTOM_THRESHOLD, shouldShowScrollToBottom, transcriptMessageKey, withPendingOptimistic, withoutCommittedStreaming, type UnreadJumpTarget } from "./transcript-session";
import { ComputerPreviewEntry } from "./computer-preview/ComputerPreviewEntry";
import { findActiveComputerTask, type ActiveComputerTaskTarget } from "./computer-preview/state";
import { isComputerPreviewSupported } from "./computer-preview/stream";

// Agent mode pulls in the terminal stack, so it loads only when opened.
const agentSection = agentModeAvailable;
type AgentWorkspaceView = typeof import("./cli-agents/CliAgentsWorkspace").CliAgentsWorkspace;
let agentWorkspaceReady: AgentWorkspaceView | undefined;
const loadAgentWorkspace = () => import("./cli-agents/CliAgentsWorkspace").then((module) => { agentWorkspaceReady = module.CliAgentsWorkspace; return { default: module.CliAgentsWorkspace }; });
const CliAgentsWorkspaceLazy = lazy(loadAgentWorkspace);
/** Drawn without suspending once its code is here, so the page that slides in is never a loading screen. */
function CliAgentsWorkspace(props: ComponentProps<AgentWorkspaceView>) {
  const [View] = useState(() => agentWorkspaceReady ?? CliAgentsWorkspaceLazy);
  return <View {...props}/>;
}

const loadSettings = () => import("./panels");
const loadTodos = () => import("./todo/TodoWorkspace");
const loadLibrary = () => import("./MemoryLibrary");
const ProviderSettings = lazy(() => import("./ProviderSettings").then(module => ({ default: module.ProviderSettings })));
const SettingsPage = lazy(() => loadSettings().then(module => ({ default: module.SettingsPage })));
const TodoWorkspace = lazy(() => loadTodos().then(module => ({ default: module.TodoWorkspace })));
const MemoryLibrary = lazy(() => loadLibrary().then(module => ({ default: module.MemoryLibrary })));
const JobSplitPanel = lazy(() => import("./components/JobSplitPanel").then(module => ({ default: module.JobSplitPanel })));
const BotCollaborationPanel = lazy(() => import("./components/BotCollaborationPanel").then(module => ({ default: module.BotCollaborationPanel })));
const GroupWorkspace = lazy(() => import("./groups").then(module => ({ default: module.GroupWorkspace })));
const ComputerPreviewViewer = lazy(() => import("./computer-preview/ComputerPreviewViewer").then(module => ({ default: module.ComputerPreviewViewer })));
const loadWaitingSheet = () => import("./cli-agents/WaitingSheet").then((module) => { waitingSheetReady = module.default; return module; });
const WaitingSheetLazy = lazy(loadWaitingSheet);
// A lazy component suspends once even when its code is here, and React holds the reveal back for a moment.
let waitingSheetReady: typeof import("./cli-agents/WaitingSheet").default | undefined;

const terminal = ["succeeded", "failed", "cancelled", "rejected"];
const EMPTY_TOPICS: FinanceTopic[] = [];
const formatTime = (value: RecordRow[string]) => value ? new Date(Number(value)).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" }) : "";
const formatShortTime = (value: RecordRow[string]) => {
  if (!value) return "";
  const date = new Date(Number(value)), now = new Date();
  return date.toDateString() === now.toDateString() ? date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" }) : date.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
};
const formatDay = (value: RecordRow[string]) => {
  if (!value) return "";
  const date = new Date(Number(value)), now = new Date();
  if (date.toDateString() === now.toDateString()) return "今天";
  const yesterday = new Date(now); yesterday.setDate(now.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString()) return "昨天";
  return date.toLocaleDateString("zh-CN", { month: "long", day: "numeric" });
};

function AgentPolicyEditor({ bot, close, save }: { bot: RecordRow; close: () => void; save: (tools: string[]) => Promise<unknown> }) {
  const [tools, setTools] = useState<string[]>(JSON.parse(str(bot.policy_json) || "{}").tools ?? []);
  const labels: Record<string, string> = { "html.render": "展示交互内容", "image.models": "查看生图模型", "image.generate": "按需生成图片", "memory.search": "检索自身与共享记忆", "memory.reflect": "综合记忆并引用来源", "memory.read": "读取自身与共享记忆", "memory.write": "维护自身私有记忆", "memory.delete": "撤回自身私有记忆", "memory.forget": "彻底遗忘相关原文与副本", "tool.search": "查询工具", "todo.list": "查看待办", "todo.save": "保存待办", "todo.delete": "删除待办", "routine.list": "查看自己的计划", "routine.save": "安排或修改自己的计划", "routine.toggle": "暂停或恢复自己的计划", "routine.run": "立即运行自己的计划", "routine.delete": "删除自己的定时任务", "agent.directory": "读取助手公开目录", "agent.delegate": "联系同伴", "agent.create": "按指示招募新同伴", "agent.update": "按指示更新同伴资料", "user.avatar": "按指示更换我的头像", "device.list": "查看已授权设备目录", "device.read": "读取已授权设备文件", "device.exec": "执行设备终端命令", "device.inventory": "识别设备与在线状态", "device.info": "读取设备系统信息", "device.computer": "使用获准的电脑窗口", "connector.list": "查看可用连接器", "connector.tools": "查看连接器工具", "connector.call": "调用连接器工具", "attachment.read": "读取对话附件" };
  return <><div className="modal-heading"><h2>{bot.name} 的工具权限</h2><button aria-label="关闭" onClick={close}><X size={18}/></button></div><form onSubmit={(event) => { event.preventDefault(); void save(tools); }}><div className="policy-grid">{Object.entries(labels).map(([action, label]) => <label className="check-field" key={action}><input type="checkbox" checked={universalActions.some(tool => tool === action) || tools.includes(action)} disabled={universalActions.some(tool => tool === action)} onChange={(event) => setTools((current) => event.target.checked ? [...current, action] : current.filter((tool) => tool !== action))}/>{label}</label>)}</div><div className="actions"><button className="primary">保存</button><button type="button" onClick={close}>取消</button></div></form></>;
}

type HastNode = NonNullable<ExtraProps["node"]>["children"][number];
const hastText = (nodes: readonly HastNode[]): string =>
  nodes.map(child => child.type === 'text' ? child.value : child.type === 'element' ? hastText(child.children) : '').join('');
/** Fenced code: a chart, a diff, or a numbered listing with copy (§11). */
function MarkdownPre({ node, children, ...props }: ComponentProps<'pre'> & ExtraProps) {
  const code = node?.children.length === 1 ? node.children[0] : undefined;
  if (code?.type !== 'element' || code.tagName !== 'code') return <pre {...props}>{children}</pre>;
  const classes = Array.isArray(code.properties.className) ? code.properties.className.map(String) : [];
  const language = classes.find(name => name.startsWith('language-'))?.slice(9) ?? '';
  const source = hastText(code.children);
  if (language === 'chart') return <ChatChart source={source}/>;
  if (language === 'diff' || language === 'patch' || (!language && looksLikePatch(source))) {
    const files = parsePatch(source);
    if (files.length) return <>{files.map((file, index) => <DiffBlock key={index} file={file}/>)}</>;
  }
  return <CodeBlock code={source} language={language}/>;
}
type ChatFileHandler = (target: ChatPreviewTarget) => void;
const FilePreviewContext = createContext<ChatFileHandler | undefined>(undefined);
/** NexAgent: open a file the reply names (the second argument says whether Ctrl/⌘ was held). */
export type OpenFileHandler = (ref: FileRef, external: boolean) => void;
const FileOpenContext = createContext<OpenFileHandler | undefined>(undefined);
// Inline code inside a file link stays code: a button must not nest in a button.
const InsideFileLink = createContext(false);
function hasTextSelection(): boolean {
  const selection = window.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return false;
  return Boolean(selection.getRangeAt(0).toString().trim() || selection.toString().trim());
}
function FileRefButton({ fileRef, code = false, children }: { fileRef: FileRef; code?: boolean; children: ReactNode }) {
  const openFile = useContext(FileOpenContext), preview = useContext(FilePreviewContext);
  const label = fileRef.line ? `${fileRef.path}:${fileRef.line}` : fileRef.path;
  const activate = (event: ReactMouseEvent | ReactKeyboardEvent) => {
    if (event.type === "click" && hasTextSelection()) return;
    event.preventDefault();
    if (openFile) openFile(fileRef, event.ctrlKey || event.metaKey);
    else preview?.(fileRef);
  };
  return <span role="link" tabIndex={0} className={code ? "file-ref is-code" : "file-ref"} title={openFile && desktop?.openPath ? `打开 ${label}（Ctrl+点击用默认应用打开）` : `打开 ${label}`}
    onClick={activate}
    onKeyDown={(event) => { if (event.key === "Enter" || event.key === " ") activate(event); }}
    onContextMenu={(event) => {
      if (!desktop?.showLinkContextMenu || hasTextSelection()) return;
      event.preventDefault();
      event.stopPropagation();
      void desktop.showLinkContextMenu(label);
    }}>
    <InsideFileLink.Provider value={true}>{children}</InsideFileLink.Provider>
  </span>;
}
const imageName = /\.(?:png|jpe?g|webp|gif)$/i;
/** Images are always served by Core; clients never receive storage URLs. */
function AttachmentImage({ path, alt }: { path: string; alt: string }) {
  const image = useRef<HTMLImageElement>(null);
  const source = usePersistentPreview(path, image);
  return <img ref={image} className="generated-chat-image" src={source} alt={alt} loading="lazy"/>;
}
function MarkdownImage({ src, alt }: ComponentProps<'img'> & ExtraProps) {
  if (typeof src === "string" && cliImageId(src)) {
    if (isVideoFileName(alt ?? "")) return <video className="generated-chat-video" src={`${src}?preview=1`} controls playsInline preload="metadata" aria-label={alt ?? "视频"}/>;
    return <AttachmentImage path={src} alt={alt ?? "图片"}/>;
  }
  const id = typeof src === "string" ? /^\/api\/attachments\/([a-zA-Z0-9-]+)$/.exec(src)?.[1] : undefined;
  if (id && isVideoFileName(alt ?? "")) return <video className="generated-chat-video" src={`/api/attachments/${id}?preview=1`} controls playsInline preload="metadata" aria-label={alt ?? "视频"}/>;
  return id ? <AttachmentImage path={`/api/attachments/${id}?preview=1&compact=1`} alt={alt ?? "生成图片"}/> : <span>{alt ?? "图片"}</span>;
}
const downloadChatFile: NonNullable<ComponentProps<"a">["onClick"]> = (event) => {
  if (!desktop?.downloadAttachment) return;
  event.preventDefault();
  const link = event.currentTarget;
  void desktop.downloadAttachment(link.getAttribute("href")!, link.textContent || "附件")
    .catch(() => window.dispatchEvent(new CustomEvent("nex-download-error")));
};

function MessageFileCard({ file, pending, preview }: { file: MessageFile; pending: boolean; preview: ChatFileHandler }) {
  const attachmentId = /^\/api\/attachments\/([a-zA-Z0-9-]+)$/.exec(file.url)?.[1];
  const open = attachmentId && canPreviewFile(file.name) ? { path: file.name, attachmentId } : undefined;
  // Keep the end of the name (including its extension) visible when the leading span shrinks.
  const tail = file.name.match(/.{1,4}(?:\.[a-z0-9]{1,12})?$/iu)?.[0] ?? "";
  const label = <>
    <FileText size={16} aria-hidden="true"/>
    <span className="message-file-name">
      <span>{file.name.slice(0, file.name.length - tail.length)}</span><span>{tail}</span>
    </span>
  </>;
  return pending
    ? <span className="message-file-card" title={file.name}>{label}</span>
    : <a className="message-file-card" href={file.url} title={file.name} aria-label={`${open ? "预览" : "下载"} ${file.name}`} download onClick={event => {
      if (!open) return downloadChatFile(event);
      event.preventDefault(); preview(open);
    }}>{label}</a>;
}

function MarkdownLink({ href, children, ...props }: ComponentProps<'a'> & ExtraProps) {
  const openFile = useContext(FileOpenContext), preview = useContext(FilePreviewContext), inside = useContext(InsideFileLink);
  const fileTarget = (props as Record<string, unknown>)["data-file-ref"];
  if (typeof fileTarget === "string") {
    const fileRef = (openFile || preview) && !inside ? parseFileRef(fileTarget, { loose: true }) : undefined;
    return fileRef ? <FileRefButton fileRef={fileRef}>{children}</FileRefButton> : <a>{children}</a>;
  }
  const attachment = href ? /^\/api\/attachments\/([a-zA-Z0-9-]+)$/.exec(href)?.[1] : undefined, label = String(children ?? "");
  const media = attachment && imageName.test(label)
    ? <AttachmentImage path={`/api/attachments/${attachment}?preview=1&compact=1`} alt={label}/>
    : attachment && isVideoFileName(label)
      ? <video className="generated-chat-video" src={`/api/attachments/${attachment}?preview=1`} controls playsInline preload="metadata" aria-label={label}/>
      : undefined;
  if (preview && attachment && !media && !chatArchiveMime(label)) {
    const openAttachment = (event: ReactMouseEvent | ReactKeyboardEvent) => {
      if (event.type === "click" && hasTextSelection()) return;
      event.preventDefault();
      preview({ attachmentId: attachment, path: label });
    };
    return <span role="link" tabIndex={0} className="file-chip" onClick={openAttachment}
      onKeyDown={(event) => { if (event.key === "Enter" || event.key === " ") openAttachment(event); }}>
      <InsideFileLink.Provider value={true}>{children}</InsideFileLink.Provider>
    </span>;
  }
  return <>{media}<a href={href} target={href?.startsWith("http") ? "_blank" : undefined} rel="noopener noreferrer" className={href?.startsWith("/api/attachments/") ? "file-chip" : undefined} download={href?.startsWith("/api/attachments/") || undefined} onClick={(e) => {
    if (hasTextSelection()) {
      e.preventDefault();
      return;
    }
    if (href?.startsWith("/api/attachments/")) {
      downloadChatFile(e);
      return;
    }
    if (href && /^https?:\/\//.test(href) && desktop?.openExternal) { e.preventDefault(); void desktop.openExternal(href); }
  }}>{children}</a></>;
}
function MarkdownCode({ className, children }: ComponentProps<'code'> & ExtraProps) {
  const onPreviewFile = useContext(FilePreviewContext), openFile = useContext(FileOpenContext), inside = useContext(InsideFileLink), raw = String(children ?? "").trim();
  // inline code only: a fenced block's text ends with its newline
  const fileRef = !className && (openFile || onPreviewFile) && !inside && !String(children ?? "").endsWith("\n")
    ? parseFileRef(raw) ?? (onPreviewFile && isChatFilePath(raw) ? { path: raw } : undefined) : undefined;
  if (fileRef) return <FileRefButton fileRef={fileRef} code><code>{children}</code></FileRefButton>;
  return <code className={className}>{children}</code>;
}
// Stable component types preserve focused links/buttons across conversation
// refreshes. Context supplies the latest preview callback without remounting.
/** A table scrolls in its own bordered box, header pinned, instead of widening the reply (§9.7). */
function MarkdownTable({ node: _node, ...props }: ComponentProps<'table'> & ExtraProps) {
  return <div className="md-table"><table {...props}/></div>;
}
const markdownComponents = { pre: MarkdownPre, img: MarkdownImage, a: MarkdownLink, code: MarkdownCode, table: MarkdownTable };
const remarkPlain = [remarkGfm, remarkWindowsPaths], remarkWithFiles = [remarkGfm, remarkWindowsPaths, remarkFileRefs], rehypePlugins = [rehypeRaw, rehypeStaticHTML];
const rehypeStreaming = [rehypeRaw, rehypeStaticHTML, rehypeStreamWords];
const EMPTY_ROWS: RecordRow[] = [];

/** Splits Markdown into top-level blocks outside fenced code blocks so streaming
 * only re-parses the trailing active block instead of O(N²) full-message reparsing. */
function splitStreamingMarkdownBlocks(source: string): string[] {
  const lines = source.split("\n");
  const blocks: string[] = [];
  let current: string[] = [];
  let fence: { char: string; len: number } | null = null;
  for (const line of lines) {
    if (fence) {
      current.push(line);
      const close = new RegExp(`^ {0,3}${fence.char}{${fence.len},}[ \\t]*$`);
      if (close.test(line)) fence = null;
      continue;
    }
    const open = /^ {0,3}(`{3,}|~{3,})/.exec(line);
    if (open) {
      fence = { char: open[1]![0]!, len: open[1]!.length };
      current.push(line);
      continue;
    }
    if (line.trim() === "") {
      if (current.length) {
        blocks.push(current.join("\n"));
        current = [];
      }
      continue;
    }
    current.push(line);
  }
  if (current.length) blocks.push(current.join("\n"));
  return blocks.length ? blocks : [source];
}

const MarkdownChunk = memo(function MarkdownChunk({ source, withFiles, streaming = false }: { source: string; withFiles: boolean; streaming?: boolean }) {
  return <Markdown remarkPlugins={withFiles ? remarkWithFiles : remarkPlain} rehypePlugins={streaming ? rehypeStreaming : rehypePlugins} urlTransform={fileAwareUrlTransform} components={markdownComponents}>{source}</Markdown>;
});

/** `onOpenFile` (NexAgent) turns the files a reply names into links that open the file viewer. */
export const RichText = memo(function RichText({ value, onPreviewFile, onOpenFile, pending = false }: { value: string; onPreviewFile?: ChatFileHandler; onOpenFile?: OpenFileHandler; pending?: boolean }) {
  const withFiles = Boolean(onOpenFile || onPreviewFile);
  const parts = useMemo(() => htmlPreviewParts(value), [value]);
  return <div className="markdown"><FilePreviewContext.Provider value={onPreviewFile}><FileOpenContext.Provider value={onOpenFile}>{parts.map((part, index) => part.kind === 'preview'
    ? <HtmlPreview key={index} source={part.source} complete={part.complete} pending={pending}/>
    : pending
      ? <span key={index} className="streaming-md-blocks">{splitStreamingMarkdownBlocks(part.source).map((chunk, chunkIndex) => <MarkdownChunk key={chunkIndex} source={chunk} withFiles={withFiles} streaming/>)}</span>
      : <MarkdownChunk key={index} source={part.source} withFiles={withFiles}/>)}</FileOpenContext.Provider></FilePreviewContext.Provider></div>;
});

/** The reply as it arrives, played out at a reading pace with each new word settling in from a faint tint. */
function StreamingReply({
  text,
  active = true,
  initialLength = 0,
  onPreviewFile,
  onRenderedText,
}: {
  text: string;
  active?: boolean;
  initialLength?: number;
  onPreviewFile: ChatFileHandler;
  onRenderedText?: (shownText: string) => void;
}) {
  const shown = useStreamReveal(text, active, initialLength);
  const bubbleRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!onRenderedText || !hasVisibleAssistantBody(shown)) return;
    const el = bubbleRef.current;
    if (!el || !el.isConnected || !(el.textContent ?? "").trim()) return;
    const raf = requestAnimationFrame(() => {
      if (!bubbleRef.current?.isConnected) return;
      if (!(bubbleRef.current.textContent ?? "").trim()) return;
      onRenderedText(shown);
    });
    return () => cancelAnimationFrame(raf);
  }, [shown, onRenderedText]);
  return <div className="bubble" ref={bubbleRef}><RichText value={shown} pending onPreviewFile={onPreviewFile}/><StreamingEdge text={shown} active={active}/></div>;
}

type LiveReply = { taskId: string; text: string };
type HistoryFeed = { messages: RecordRow[]; streaming: LiveReply[]; sync: State["sync"]; hasMore: boolean; hasOlder?: boolean };
type HistoryCursor = { after: number; at: number } | { before: number; at: number } | { around: string; at: number };

function historyWindowPath(bot: string, conversation: string | undefined, cursor: HistoryCursor) {
  const params = new URLSearchParams({ bot, ...(conversation ? { conversationId: conversation } : {}), view: "window" });
  for (const [key, value] of Object.entries(cursor)) params.set(key, String(value));
  return `agents/messages?${params}`;
}
const latestCursor = (at = Date.now()): HistoryCursor => ({ before: Number.MAX_SAFE_INTEGER, at });
const afterMessage = (last: RecordRow | undefined): HistoryCursor => ({ after: Number(last?.seq ?? 0), at: Number(last?.created_at ?? 0) });

const EXTERNAL_REPLY_WAIT_MS = 3 * 60_000;

function NexBotProcessingRow({ bot, bots, phrase }: { bot?: RecordRow; bots: RecordRow[]; phrase: string }) {
  const name = str(bot?.name) || "助手";
  const appearance = appearanceOf(bot, firstCreatedBotId(bots));
  return (
    <article className="message assistant processing-message">
      <div className="nb-processing-row" role="status" aria-label={`${name} 正在处理消息`}>
        <ThinkingAvatar appearance={appearance} size={24}/>
        <span className="nb-processing-cmd-viewport" title={phrase}>
          <span key={phrase} className="processing-caption nb-processing-cmd">
            {phrase}
          </span>
        </span>
      </div>
    </article>
  );
}

interface DraftSnapshot {
  value: string;
  revision: number;
}
interface DraftStore {
  get: () => string;
  getSnapshot: () => DraftSnapshot;
  getRevision: () => number;
  hasText: () => boolean;
  set: (update: string | ((current: string) => string)) => void;
  subscribe: (listener: () => void) => () => void;
}
function createDraftStore(): DraftStore {
  let snapshot: DraftSnapshot = { value: "", revision: 0 };
  const listeners = new Set<() => void>();
  return {
    get: () => snapshot.value,
    getSnapshot: () => snapshot,
    getRevision: () => snapshot.revision,
    hasText: () => Boolean(snapshot.value.trim()),
    set: (update) => {
      const next = typeof update === "function" ? update(snapshot.value) : update;
      if (next === snapshot.value) return;
      snapshot = { value: next, revision: snapshot.revision + 1 };
      for (const listener of listeners) listener();
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
  };
}
function AgentSendAction({ store, showStop, stopDisabled, sendDisabled, hasPayload, onStop }: {
  store: DraftStore; showStop: boolean; stopDisabled: boolean; sendDisabled: boolean; hasPayload: boolean; onStop: () => void;
}) {
  const hasText = useSyncExternalStore(store.subscribe, store.hasText);
  return showStop && !hasText
    ? <button type="button" className="send stop" aria-label="停止任务" title="停止任务" disabled={stopDisabled} onClick={onStop}><Square size={12} fill="currentColor" strokeWidth={0}/></button>
    : <button className="send" aria-label="发送消息" disabled={sendDisabled || (!hasText && !hasPayload)} onMouseDown={(event) => event.preventDefault()}><ArrowUp size={19}/></button>;
}
function AgentComposerForm({ store, draftKey, composerRef, peers, allBots, layoutKey, running, placeholder, onChange, onPaste, onFocus, onSubmit, onDragOver, onDrop, fileInput, beforeField, afterField }: {
  store: DraftStore; draftKey: string; composerRef: RefObject<HTMLTextAreaElement | null>; peers: RecordRow[]; allBots: RecordRow[]; layoutKey: string;
  running: boolean; placeholder: string; onChange: (value: string) => void; onPaste: (event: ClipboardEvent<HTMLTextAreaElement>) => void; onFocus?: () => void;
  onSubmit: (event: FormEvent) => void; onDragOver: (event: DragEvent<HTMLFormElement>) => void; onDrop: (event: DragEvent<HTMLFormElement>) => void;
  fileInput: ReactNode; beforeField: ReactNode; afterField: ReactNode;
}) {
  const { value: draft, revision } = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const [atState, setAtState] = useState({ draftKey, revision, index: 0, dismissed: false });
  const atCurrent = atState.draftKey === draftKey && atState.revision === revision;
  const atDismissed = atCurrent && atState.dismissed;
  useEffect(() => {
    setAtState((current) => current.draftKey !== draftKey && (current.dismissed || current.index !== 0)
      ? { draftKey, revision: store.getRevision(), index: 0, dismissed: false }
      : current);
  }, [draftKey, store]);
  const imeEndedAt = useRef(0);
  useComposerAutosize(composerRef, draft, layoutKey, "parent");
  const atMatch = /(?:^|\s)@([^\s@]*)$/.exec(draft);
  const matchingPeers = atMatch && !atDismissed ? peers.filter((p) => str(p.name).toLowerCase().includes(atMatch[1].toLowerCase())) : [];
  const atIndex = atCurrent && atState.index < matchingPeers.length ? atState.index : 0;
  const applyMention = (name: string) => {
    const next = draft.replace(/@([^\s@]*)$/, `@${name} `);
    onChange(next);
    setAtState({ draftKey, revision: store.getRevision(), index: 0, dismissed: true });
    composerRef.current?.focus();
  };
  return <>
    {matchingPeers.length > 0 ? <div className="at-menu" role="listbox" aria-label="提及同伴助手">{matchingPeers.map((peer, index) => <button type="button" key={str(peer.id)} className={index === atIndex ? "selected" : ""} onMouseDown={(e) => { e.preventDefault(); applyMention(str(peer.name)); }}><Avatar bot={peer} allBots={allBots} size={28}/><div><strong>@{peer.name}</strong><span>{str(peer.instructions) || "同伴助手"}</span></div></button>)}</div> : null}
    {fileInput}
    <form className="composer conversation-input message-composer glass" data-running={running ? "1" : undefined} onSubmit={onSubmit} onDragOver={onDragOver} onDrop={onDrop}>
      {beforeField}
      <textarea ref={composerRef} aria-label="发送给助手的消息" placeholder={placeholder} value={draft} onChange={(e) => onChange(e.target.value)} onFocus={onFocus} onCompositionEnd={() => { imeEndedAt.current = Date.now(); }} onPaste={onPaste} onKeyDown={(e) => { if (e.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150) return; if (e.key === "Enter" && e.shiftKey) return; if (matchingPeers.length > 0) { if (e.key === "ArrowDown") { e.preventDefault(); setAtState({ draftKey, revision, index: (atIndex + 1) % matchingPeers.length, dismissed: false }); return; } if (e.key === "ArrowUp") { e.preventDefault(); setAtState({ draftKey, revision, index: (atIndex - 1 + matchingPeers.length) % matchingPeers.length, dismissed: false }); return; } if (e.key === "Tab") { e.preventDefault(); applyMention(str(matchingPeers[atIndex]?.name ?? matchingPeers[0].name)); return; } if (e.key === "Escape") { e.preventDefault(); setAtState({ draftKey, revision, index: 0, dismissed: true }); return; } } if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing && Date.now() - imeEndedAt.current >= 150) { e.preventDefault(); e.currentTarget.form?.requestSubmit(); } }} rows={1}/>
      {afterField}
    </form>
  </>;
}

export function AgentDesktop() {
  const { status: accountStatus, logout, updateNickname, syncUserProfile, openDefaultChat } = useAccount();
  const [startInChat] = useState(!!openDefaultChat);
  if (accountStatus?.sessionId && !localCacheScope()) restoreLocalCacheScope(accountStatus.sessionId);
  const [state, setState] = useState<State>();
  const [serverStateLoaded, setServerStateLoaded] = useState(false);
  const [groupSelection, setGroupSelection] = useState<{ id?: string; seq?: number }>({});
  const [page, changePage] = useState(() => {
    if (startInChat) return "agent";
    const params = new URLSearchParams(window.location.search);
    if (params.get("settings") === "feishu" || params.get("settings") === "team" || params.get("settings") === "stats" || params.get("stats") === "1") return "settings";
    if ((params.get("workspace") === "nexagent-review" || params.get("page") === "cli") && agentSection) return "cli";
    return "agent";
  });
  const libraryLeave = useRef<((leave: () => void) => void) | undefined>(undefined);
  const guardLibraryLeave = useCallback((action: () => void) => {
    if (libraryLeave.current) libraryLeave.current(action);
    else action();
  }, []);
  const setPage = useCallback<typeof changePage>(next => {
    if (next !== "library" && libraryLeave.current) libraryLeave.current(() => changePage(next));
    else changePage(next);
  }, []);
  const showComposerPets = page === "agent";
  const [settingsCategory, setSettingsCategory] = useState<SettingsCategory>(() => {
    const params = new URLSearchParams(window.location.search);
    if (params.get("stats") === "1") return "stats";
    const target = params.get("settings");
    if (target === "feishu") return "connectors";
    if (target === "team") return "team";
    if (target === "stats") return "stats";
    if (target === "account") return "account";
    return "general";
  });
  const [settingsDetailOpen, setSettingsDetailOpen] = useState(() => page === "settings");
  const [settingsDirectOpen, setSettingsDirectOpen] = useState(false);
  const [settingsReturnPage, setSettingsReturnPage] = useState<"agent" | "cli" | "groups" | "todo" | "library" | "me">("agent");
  const [settingsReturnSidebar, setSettingsReturnSidebar] = useState(false);
  const [meSheetOpen, setMeSheetOpen] = useState(false);
  const [statsDateTarget, setStatsDateTarget] = useState<{ date: string | null; nonce: number }>({ date: null, nonce: 0 });
  const [secretFocusTarget, setSecretFocusTarget] = useState<{ itemId: string | null; nonce: number }>({ itemId: null, nonce: 0 });
  const enterSettings = useEventCallback((category?: SettingsCategory, statsDate: string | null = null) => {
    // A heatmap date belongs to this navigation, not the next visit to Settings.
    setStatsDateTarget((current) => ({ date: statsDate, nonce: current.nonce + 1 }));
    const enteringFromOutside = page !== "settings";
    if (enteringFromOutside) {
      setSettingsReturnPage(page === "cli" && agentSection ? "cli" : page === "me" || page === "groups" || page === "todo" || page === "library" ? page : "agent");
      setSettingsReturnSidebar(!wide && sidebarOpen);
    }
    if (category) {
      setSettingsCategory(category);
      setSettingsDetailOpen(true);
      setSettingsDirectOpen(enteringFromOutside);
    } else {
      setSettingsDetailOpen(false);
      setSettingsDirectOpen(false);
    }
    changePage("settings");
    setSidebarOpen(false);
  });
  const openSettings = useEventCallback((category?: SettingsCategory, statsDate: string | null = null) => {
    guardLibraryLeave(() => pageMove("push", () => enterSettings(category, statsDate)));
  });
  const openLibrarySettings = useEventCallback(() => openSettings("library"));
  const openStatsDate = (date: string) => openSettings("stats", date);
  const openGeneralRef = useRef(() => {});
  openGeneralRef.current = () => openSettings("general");
  const openSecretsVaultRef = useRef<(itemId?: string | null) => void>(() => {});
  openSecretsVaultRef.current = (itemId?: string | null) => {
    guardLibraryLeave(() => {
      pageMove("push", () => {
        setSecretFocusTarget((current) => ({ itemId: itemId ?? null, nonce: current.nonce + 1 }));
        enterSettings("secrets");
      });
    });
  };
  const openSecretsVault = useCallback((itemId?: string | null) => {
    openSecretsVaultRef.current(itemId);
  }, []);
  useEffect(() => {
    const onOpenGeneral = () => openGeneralRef.current();
    const onOpenSecretsVault = (event: Event) => {
      const itemId = (event as CustomEvent<{ itemId?: string | null }>).detail?.itemId ?? null;
      openSecretsVaultRef.current(itemId);
    };
    window.addEventListener(OPEN_GENERAL_SETTINGS_EVENT, onOpenGeneral);
    window.addEventListener(OPEN_SECRETS_VAULT_EVENT, onOpenSecretsVault);
    return () => {
      window.removeEventListener(OPEN_GENERAL_SETTINGS_EVENT, onOpenGeneral);
      window.removeEventListener(OPEN_SECRETS_VAULT_EVENT, onOpenSecretsVault);
    };
  }, []);
  const closeSettings = useCallback(() => {
    const nextPage = settingsReturnPage === "cli" && !agentSection ? "agent" : settingsReturnPage;
    pageMove("pop", () => {
      setSettingsDirectOpen(false);
      setPage(nextPage);
      setSidebarOpen(nextPage === "agent" || nextPage === "groups" ? settingsReturnSidebar && !window.matchMedia("(min-width: 721px)").matches : false);
    });
  }, [settingsReturnPage, settingsReturnSidebar]);
  const exitAgentSettings = useCallback(() => {
    if (pageRef.current !== "settings") return;
    pageMove("pop", () => {
      setSettingsDirectOpen(false);
      setPage((current) => (current === "settings" ? "cli" : current));
      setSidebarOpen(false);
    });
  }, []);
  const selectSettingsCategory = (category: SettingsCategory) => {
    pageMove("push", () => {
      setStatsDateTarget((current) => current.date ? { date: null, nonce: current.nonce + 1 } : current);
      setSettingsCategory(category);
      setSettingsDetailOpen(true);
      setSettingsDirectOpen(false);
    });
  };
  const [botId, setBotId] = useState(() => startInChat ? "" : localStorage.getItem("nexbot.selectedAgent") ?? "");
  // The mounted UI belongs to this login, not to the current Core process or disk cache generation.
  const workspaceScope = JSON.stringify([accountStatus?.sessionId, syncWorkspaceId(state?.sync)]);
  const [cacheGeneration, setCacheGeneration] = useState(0);
  const viewCacheScope = `${workspaceScope}:${cacheGeneration}`;
  // A successful create returns only the ID. Preview the submitted identity until
  // the first snapshot and feed land together. Only server rows enable actions.
  const [createdBot, setCreatedBot] = useState<{ scope: string; preview: RecordRow }>();
  const previewBot = createdBot?.scope === workspaceScope && createdBot.preview.id === botId ? createdBot.preview : undefined;
  const pendingCreatedBotId = useRef<string | undefined>(undefined);
  pendingCreatedBotId.current = previewBot ? botId : undefined;
  const bot = state?.bots.find((entry) => entry.id === botId);
  const displayBot = bot ?? previewBot;
  const connections = state?.connections ?? [];
  const defaultConnection = connections.find((item) => item.isDefault);
  const selectedConnection = connections.find((item) => item.id === str(bot?.selected_connection) && item.enabled) ?? defaultConnection;
  const modelSelection = useModelChoice(botId, bot, {
    connectionId: selectedConnection?.id ?? "", model: str(bot?.selected_model), reasoning: (bot?.selected_reasoning ?? null) as ReasoningChoice | null,
  }, connections);
  const startsNewTopic = bot?.chat_mode === "topics";
  const topicMode = startsNewTopic || Boolean(botId && Number(bot?.topic_count) > 0);
  const [topicId, setTopicId] = useState<string>();
  const [topicCatalog, setTopicCatalog] = useState<{ scope: string; botId: string; syncKey: string; topics: FinanceTopic[] }>({ scope: "", botId: "", syncKey: "", topics: EMPTY_TOPICS });
  const topics = topicCatalog.scope === workspaceScope && topicCatalog.botId === botId ? topicCatalog.topics : EMPTY_TOPICS;
  const currentSyncKey = state?.sync ? JSON.stringify([state.sync.cursor, state.sync.revision ?? null]) : "";
  const [olderEnd,setOlderEnd] = useState(false);
  const replyJobDrafts = useRef(new Map<string, { id: string; title: string }>());
  const draftRevisions = useRef(new Map<string, number>());
  const bumpDraftRevision = (key: string) => {
    const next = (draftRevisions.current.get(key) ?? 0) + 1;
    draftRevisions.current.set(key, next);
    return next;
  };
  const draftRevision = (key: string) => draftRevisions.current.get(key) ?? 0;
  const conversation = topicMode ? topicId : undefined;
  const conversationRef = useRef<string | undefined>(conversation);
  conversationRef.current = conversation;
  const draftKey = conversation ? JSON.stringify([botId,conversation]) : botId;
  const [dictating, setDictating] = useState(false);
  const destination = useRef(draftKey);
  destination.current = draftKey;
  const topic = topics.find(item => item.conversationId === conversation);
  const externalGroups = useMemo(() => groupExternalTopics(topics), [topics]);
  const activeExternalGroup = useMemo(
    () => (conversation ? externalGroups.find((group) => group.topics.some((item) => item.conversationId === conversation)) : undefined),
    [conversation, externalGroups],
  );
  const [pinned] = useState<string[]>(() => { try { return JSON.parse(localStorage.getItem("nexbot.pinnedAgents") || "[]") as string[]; } catch { return []; } });
  // Appearance follows the system unless set to light or dark in the account menu.
  const [themePreference, setThemePreference] = useState(readThemePreference);
  const systemDark = useSystemDark();
  const dark = themePreference === "dark" || (themePreference === "system" && systemDark);
  const chooseTheme = useCallback((next: ThemePreference, origin?: { x: number; y: number }) => {
    if (next === themePreference) return;
    const nextDark = next === "dark" || (next === "system" && systemDark);
    if (nextDark === dark) { setThemePreference(next); return; }
    revealTheme(() => setThemePreference(next), origin);
  }, [themePreference, systemDark, dark]);
  const [sidebarOpen, setSidebarOpen] = useState(() => !startInChat && page === "agent" && !window.matchMedia("(min-width: 721px)").matches);
  const sidebarOpenRef = useRef(sidebarOpen);
  useLayoutEffect(() => { sidebarOpenRef.current = sidebarOpen; }, [sidebarOpen]);
  const botListScrollTopRef = useRef(0);
  const [rail, setRail] = useState(() => localStorage.getItem("nexbot.rail") !== "0"), [wide, setWide] = useState(() => window.matchMedia("(min-width: 721px)").matches);
  useEffect(() => { const query = window.matchMedia("(min-width: 721px)"), change = () => setWide(query.matches); query.addEventListener("change", change); return () => query.removeEventListener("change", change); }, []);
  const toggleRail = useCallback(() => setRail((open) => { localStorage.setItem("nexbot.rail", open ? "0" : "1"); return !open; }), []);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing || event.altKey || event.shiftKey || !(event.metaKey || event.ctrlKey)) return;
      if (event.key.toLowerCase() !== "b" || !wide || page === "library" || page === "me") return;
      event.preventDefault();
      toggleRail();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [wide, page]);
  // Desktop has no 我的 page: its account menu lives at the bottom of the sidebar.
  useEffect(() => { if (wide && page === "me") setPage("agent"); }, [wide, page]);
  useEffect(() => {
    if (state?.userProfile) syncUserProfile?.(state.userProfile);
  }, [state?.userProfile, syncUserProfile]);
  useEffect(() => { if (wide && meSheetOpen) setMeSheetOpen(false); }, [wide, meSheetOpen]);
  type Attachment = { id: string; name: string; size: number; mime?: string; previewUrl?: string; mediaKind?: "image" | "video" };
  type PendingUpload = { key: string; file: File; error?: string; controller: AbortController };
  const [attachments, setAttachments] = useState<Attachment[]>([]), [pending, setPending] = useState<PendingUpload[]>([]);
  const [photoTrayOpen, setPhotoTrayOpen] = useState(false);
  const [draftPreview, setDraftPreview] = useState<{ src: string; label: string; kind: "image" | "video" }>();
  const [computerPreview, setComputerPreview] = useState<ActiveComputerTaskTarget | null>(null);
  const [cliSessionTarget, setCliSessionTarget] = useState<{ key: CliSessionKey; nonce: number; fromNotification?: boolean } | null>(null);
  const attachmentDrafts = useRef(new Map<string, Attachment[]>()), pendingDrafts = useRef(new Map<string, PendingUpload[]>()), fileInput = useRef<HTMLInputElement>(null), imageInput = useRef<HTMLInputElement>(null);
  const uploadRef = useRef<(files: FileList | readonly File[] | null) => Promise<void>>(async () => {});
  const uploading = pending.length > 0;
  const isLocalVideoFile = (file: File) => file.type.startsWith("video/") || isVideoFileName(file.name);
  const setFiles = (target: string, files: Attachment[], revokeRemoved = true) => {
    const prev = attachmentDrafts.current.get(target) ?? [];
    if (revokeRemoved) {
      const kept = new Set(files.map((entry) => entry.previewUrl));
      for (const entry of prev) {
        if (entry.previewUrl?.startsWith("blob:") && !kept.has(entry.previewUrl)) URL.revokeObjectURL(entry.previewUrl);
      }
    }
    attachmentDrafts.current.set(target, files);
    if (destination.current === target) setAttachments(files);
  };
  const setPendingFiles = (target: string, files: PendingUpload[]) => {
    pendingDrafts.current.set(target, files);
    if (destination.current === target) setPending(files);
  };
  const readFile = (file: Blob) => new Promise<string>((resolve, reject) => { const reader = new FileReader(); reader.onload = () => resolve(String(reader.result).split(",")[1]); reader.onerror = () => reject(new Error("文件读取失败")); reader.readAsDataURL(file); });
  const uploadArchive = async (item: PendingUpload): Promise<Attachment> => {
    const count = Math.ceil(item.file.size / CHAT_ARCHIVE_PART_BYTES);
    const signal = item.controller.signal;
    for (let part = 0; part < count;) {
      signal.throwIfAborted();
      const offset = part * CHAT_ARCHIVE_PART_BYTES;
      const data = await readFile(item.file.slice(offset, offset + CHAT_ARCHIVE_PART_BYTES));
      const result = await api<{ attachment?: Attachment; nextPart?: number }>("attachments/archive", {
        botId, uploadId: item.key, name: item.file.name, size: item.file.size, part, data,
      }, signal);
      if (result.attachment) return result.attachment;
      const next = result.nextPart;
      if (typeof next !== "number" || !Number.isSafeInteger(next) || next <= part || next >= count) break;
      part = next;
    }
    throw new Error("压缩包上传未完成，请重试");
  };
  const uploadOne = async (target: string, item: PendingUpload) => {
    try {
      const data = chatArchiveMime(item.file.name) ? undefined : await readFile(item.file);
      if (item.controller.signal.aborted) return;
      const uploaded = data === undefined ? await uploadArchive(item) : await api<Attachment>("attachments", { botId, name: item.file.name.trim() || (item.file.type.startsWith("image/") ? "截图.png" : "粘贴的文件"), data }, item.controller.signal);
      if (item.controller.signal.aborted) return;
      setPendingFiles(target, (pendingDrafts.current.get(target) ?? []).filter((entry) => entry.key !== item.key));
      const mime = uploaded.mime || item.file.type || "";
      const isVideo = mime.startsWith("video/") || isVideoFileName(item.file.name);
      const isImage = !isVideo && (mime.startsWith("image/") || isImageFileName(item.file.name));
      const previewUrl = isVideo ? URL.createObjectURL(item.file) : isImage && data ? `data:${mime};base64,${data}` : undefined;
      const mediaKind: "image" | "video" | undefined = isVideo ? "video" : isImage ? "image" : undefined;
      setFiles(target, [...(attachmentDrafts.current.get(target) ?? []), { ...uploaded, mime, previewUrl, mediaKind }]);
    } catch (error) {
      if (item.controller.signal.aborted) return;
      setPendingFiles(target, (pendingDrafts.current.get(target) ?? []).map((entry) => entry.key === item.key ? { ...entry, error: userErrorText(error, "上传失败，请重试") } : entry));
    }
  };
  const clearFileInputs = () => {
    if (fileInput.current) fileInput.current.value = "";
    if (imageInput.current) imageInput.current.value = "";
  };
  const upload = async (files: FileList | readonly File[] | null) => {
    const list = files ? Array.from(files) : [];
    if (!list.length) return;
    const target = draftKey, current = attachmentDrafts.current.get(target) ?? [], waiting = pendingDrafts.current.get(target) ?? [];
    if (current.length + waiting.length + list.length > 5) { setError("最多添加 5 个附件"); clearFileInputs(); return; }
    if (list.some((file) => !file.size)) { setError("请选择非空文件"); clearFileInputs(); return; }
    const oversized = list.find((file) => file.size > (chatArchiveMime(file.name) ? CHAT_ARCHIVE_MAX_BYTES : isLocalVideoFile(file) ? CLI_VIDEO_MAX_BYTES : CLI_IMAGE_MAX_BYTES));
    if (oversized) {
      setError(chatArchiveMime(oversized.name) ? "压缩包不能超过 100 MB" : isLocalVideoFile(oversized) ? "视频不能超过 25 MB" : "请选择 5 MB 以内的非空文件");
      clearFileInputs();
      return;
    }
    setError("");
    const items: PendingUpload[] = list.map((file) => ({ key: crypto.randomUUID(), file, controller: new AbortController() }));
    bumpDraftRevision(target);
    setPendingFiles(target, [...waiting, ...items]);
    await Promise.all(items.map((item) => uploadOne(target, item)));
    clearFileInputs();
  };
  uploadRef.current = upload;
  const pasteDrafts = useRef(new Map<string, PastedTextCard[]>());
  const [pasteCards, setPasteCards] = useState<PastedTextCard[]>([]);
  const [pastePreview, setPastePreview] = useState<PastedTextCard | null>(null);
  const noteDrafts = useRef(new Map<string, Note[]>());
  const [notes, setNotes] = useState<Note[]>([]);
  const updateNotes = useCallback((next: Note[]) => {
    const target = destination.current;
    bumpDraftRevision(target);
    if (next.length) noteDrafts.current.set(target, next);
    else noteDrafts.current.delete(target);
    setNotes(next);
  }, []);
  const setPastes = (target: string, next: PastedTextCard[]) => {
    bumpDraftRevision(target);
    if (next.length) pasteDrafts.current.set(target, next);
    else pasteDrafts.current.delete(target);
    if (destination.current === target) setPasteCards(next);
  };
  const pasteFiles = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    const files = filesFromClipboard(event.clipboardData);
    if (files.length) {
      event.preventDefault();
      if (replyJob) {
        setError("回复后台任务时不能附带文件");
        return;
      }
      void upload(files);
      return;
    }
    const pastedText = event.clipboardData?.getData("text/plain") ?? "";
    if (!isLongTextPaste(pastedText)) return;
    event.preventDefault();
    const current = pasteDrafts.current.get(draftKey) ?? [];
    setPastes(draftKey, [...current, createPastedTextCard(pastedText)]);
  };
  const expandPasteCard = (card: PastedTextCard) => {
    const el = composerRef.current;
    const currentText = drafts.current.get(draftKey) ?? draftStore.get();
    const nextText = insertPasteCardIntoText(
      currentText,
      card.content,
      document.activeElement === el ? el?.selectionStart : null,
      document.activeElement === el ? el?.selectionEnd : null,
    );
    changeDraft(nextText);
    const remaining = (pasteDrafts.current.get(draftKey) ?? []).filter((entry) => entry.id !== card.id);
    setPastes(draftKey, remaining);
    if (pastePreview?.id === card.id) setPastePreview(null);
    composerRef.current?.focus();
  };
  const removePasteCard = (card: PastedTextCard) => {
    const remaining = (pasteDrafts.current.get(draftKey) ?? []).filter((entry) => entry.id !== card.id);
    setPastes(draftKey, remaining);
    if (pastePreview?.id === card.id) setPastePreview(null);
  };
  const retryUpload = (item: PendingUpload) => {
    const controller = new AbortController();
    bumpDraftRevision(draftKey);
    setPendingFiles(draftKey, (pendingDrafts.current.get(draftKey) ?? []).map((entry) => entry.key === item.key ? { ...entry, error: undefined, controller } : entry));
    void uploadOne(draftKey, { ...item, controller, error: undefined });
  };
  const removePending = (item: PendingUpload) => {
    item.controller.abort();
    if (chatArchiveMime(item.file.name)) {
      void api("attachments/archive", { botId, uploadId: item.key, cancel: true }).catch(() => {});
    }
    bumpDraftRevision(draftKey);
    setPendingFiles(draftKey, (pendingDrafts.current.get(draftKey) ?? []).filter((entry) => entry.key !== item.key));
  };
  const removeAttachment = (file: Attachment) => {
    bumpDraftRevision(draftKey);
    setFiles(draftKey, (attachmentDrafts.current.get(draftKey) ?? []).filter((entry) => entry.id !== file.id));
  };
  const removeDraftImage = (src: string) => {
    const uploaded = (attachmentDrafts.current.get(draftKey) ?? []).find((file) => file.previewUrl === src);
    if (uploaded) removeAttachment(uploaded);
  };
  useEffect(() => () => {
    for (const list of pendingDrafts.current.values()) for (const item of list) item.controller.abort();
    for (const list of attachmentDrafts.current.values()) for (const entry of list) {
      if (entry.previewUrl?.startsWith("blob:")) URL.revokeObjectURL(entry.previewUrl);
    }
  }, []);
  const [motion] = useState(() => localStorage.getItem("nexbot.motion") !== "0");
  const [settledState, setSettledState] = useState<CompanionState>("idle");
  const previousTask = useRef<{ botId: string; taskId: string } | undefined>(undefined);
  const [transcriptState, setTranscriptState] = useState<{ key: string; messages: RecordRow[]; loading: boolean }>({ key: draftKey, messages: EMPTY_ROWS, loading: true });
  const setMessages = useCallback((update: RecordRow[] | ((shown: RecordRow[]) => RecordRow[]), keyOverride?: string) => {
    const targetKey = keyOverride ?? destination.current;
    setTranscriptState((current) => {
      const base = current.key === targetKey ? current.messages : EMPTY_ROWS;
      const next = typeof update === "function" ? update(base) : update;
      if (current.key === targetKey && next === current.messages) return current;
      return { key: targetKey, messages: next, loading: current.key === targetKey ? current.loading : false };
    });
  }, []);
  const setHistoryLoading = useCallback((loading: boolean, keyOverride?: string) => {
    const targetKey = keyOverride ?? destination.current;
    setTranscriptState((current) => {
      if (current.key === targetKey && current.loading === loading) return current;
      const base = current.key === targetKey ? current.messages : EMPTY_ROWS;
      return { key: targetKey, messages: base, loading };
    });
  }, []);
  const [optimisticMediaById, setOptimisticMediaById] = useState<Map<string, MessageImage[]>>(() => new Map());
  const [streaming, setStreaming] = useState<Array<{ taskId: string; text: string }>>([]);
  const [sendPinNonce, setSendPinNonce] = useState(0);
  const draftStore = useMemo(createDraftStore, []), setDraft = draftStore.set;
  // null closes directory search. An empty string keeps the focused field open.
  const [search, setSearch] = useState<string | null>(null);
  const directorySearchOpen = search !== null;
  useEffect(() => {
    if (!wide && !sidebarOpen) setSearch(null);
  }, [wide, sidebarOpen]);
  const [error, setError] = useState(""), [busy, setBusy] = useState(false);
  const [sendingBotId, setSendingBotId] = useState<string>();
  const [externalWait, setExternalWait] = useState<{ botId: string; messageId?: string; at: number } | null>(null);
  const [externalWaitNow, setExternalWaitNow] = useState(() => Date.now());
  const [deviceActionBusy, setDeviceActionBusy] = useState(false);
  const [deviceActionError, setDeviceActionError] = useState<{ kind: "wake" | "sleep"; deviceId: string; message: string } | null>(null);
  const [externalDeviceMenu, setExternalDeviceMenu] = useState<{ botId: string; anchor: HTMLElement; allowAvatarEdit?: boolean } | null>(null);
  const [externalBotLaunch, setExternalBotLaunch] = useState<{ platform?: ExternalBotPlatform; botId?: string } | null>(null);
  const [connected, setConnected] = useState(true), [linkDown, setLinkDown] = useState(false), linkDownRef = useRef(false), [detail, setDetail] = useState(() => window.innerWidth > 1040), [tab, setTab] = useState("profile"), [dialog, setDialog] = useState<ReactNode>(null);
  const [modelChooserOpen, setModelChooserOpen] = useState(false);
  const currentModelStatus = state ? resolveModelStatus(state, bot ? str(bot.id) : undefined) : undefined;
  const modelReady = currentModelStatus?.ready ?? false;
  const modelBanner = currentModelStatus ? modelStatusBanner(currentModelStatus) : null;
  useEffect(() => {
    if (modelReady) setModelChooserOpen(false);
  }, [modelReady]);
  const [quote, setQuote] = useState<MessageQuote>(), [copiedId, setCopiedId] = useState(""), [exported, setExported] = useState(false);
  // A reply to a background job goes straight to that job, not to the main chat.
  const [replyJob, setReplyJob] = useState<{ id: string; title: string }>(), [jobView, setJobView] = useState<string>();
  const [showScrollPill, setShowScrollPill] = useState(false);
  const [newBelowCount, setNewBelowCount] = useState(0);
  const [unreadAnchor, setUnreadAnchor] = useState<{ key: string; kind: UnreadJumpTarget["kind"]; id: string }>();
  const [memoryNotice, setMemoryNotice] = useState<MemoryUpdateNotice | null>(null), [preview, setPreview] = useState<ChatPreviewTarget>();
  const isMobile = !wide || desktop?.platform === "android";
  const chatVisible = page === "agent" && !jobView;
  const chatVisibleRef = useRef(chatVisible);
  chatVisibleRef.current = chatVisible;
  const workPanelVisible = page === "agent" && detail && tab === "profile";
  const workPanelVisibleRef = useRef(workPanelVisible);
  workPanelVisibleRef.current = workPanelVisible;
  const botHasUnfinishedTask = !!state?.tasks.some(task => task.bot_id === botId && task.origin === "owner" && !terminal.includes(str(task.status)));
  const botHasUnfinishedTaskRef = useRef(botHasUnfinishedTask);
  botHasUnfinishedTaskRef.current = botHasUnfinishedTask;
  const hasUnfinishedReply = useRef(false);
  hasUnfinishedReply.current = chatVisible && botHasUnfinishedTask;
  const chatInView = chatVisible && (wide || !sidebarOpen);
  const directoryOnly = useRef(false);
  directoryOnly.current = chatVisible && !chatInView;
  const chatStreamingActive = chatInView && (wide || !preview);
  const chatInViewRef = useRef(chatStreamingActive);
  chatInViewRef.current = chatStreamingActive;
  const [streamRevealActive, setStreamRevealActive] = useState(chatStreamingActive);
  const revealActive = chatStreamingActive && streamRevealActive;
  const prevChatInView = useRef(false);
  const prevChatStreamingView = useRef(false);
  const prevChatVisible = useRef(false);
  const prevChatKey = useRef(draftKey);
  const reloadOnEntry = useRef<(() => void) | undefined>(undefined);
  const latestEntry = useRef<{ key: string; started: boolean } | undefined>(undefined);
  const [latestEntryRevision, setLatestEntryRevision] = useState(0);
  const [chatEntrySeq, setChatEntrySeq] = useState(0);
  const section = page === "settings" || page === "library" ? page : page === "cli" ? "sessions" : page === "todo" || jobView ? "tasks"
    : (detail && tab === "settings") || (modelChooserOpen && !modelReady) ? "chat-settings" : detail ? "work" : "chat";
  const sectionRef = useRef(section);
  sectionRef.current = section;
  const publishedSync = useRef<State["sync"] | undefined>(undefined);
  const liveOffsets = useRef(new Map<string, Map<string, number>>());
  const streamTextRef = useRef(new Map<string, Map<string, string>>());
  const revealedSeedRef = useRef(new Map<string, number>());
  const dirtyStreamRef = useRef(new Map<string, string>());
  const dirtyStreamVersionRef = useRef(0);
  const dataGenerationRef = useRef(0);
  const sessionIdRef = useRef(accountStatus?.sessionId);
  sessionIdRef.current = accountStatus?.sessionId;
  const leftChatVisibleRef = useRef(false);
  const streamEpochRef = useRef(0);
  const deltaRafRef = useRef<number | null>(null);
  const historyPageRequest = useRef<string | undefined>(undefined);
  const [focusedMessage,setFocusedMessage]=useState("");
  const loaded = useRef<HistoryWindow | undefined>(undefined);
  const localHistory = useRef(new Map<string, HistoryWindow>());
  const lastCacheWrite = useRef<string | undefined>(undefined);
  const historySync = useRef<State["sync"] | undefined>(undefined);
  const lastSavedStateSig = useRef<string | undefined>(undefined);
  const prefetchedBots = useRef(new Map<string, string>());
  const historyTarget=useRef<{botId:string;id:string} | undefined>(undefined),scrolledTarget=useRef("");
  const switchCached = transcriptState.key !== draftKey && !historyTarget.current
    ? (() => {
        const entry = localHistory.current.get(draftKey);
        return entry && historySync.current && sameDurableHistory(entry.sync, historySync.current) ? entry : undefined;
      })()
    : undefined;
  const currentMessages = transcriptState.key === draftKey ? transcriptState.messages : (switchCached?.messages ?? EMPTY_ROWS);
  // Cached histories can predate Core's error projection. Protect search, copy
  // and attachment detection as well as the visible bubble.
  const rawMessages = useMemo(() => currentMessages.map((row): RecordRow =>
    row.kind === "error" && row.role !== "user" && row.job_state !== "blocked"
      ? { ...row, content: publicTaskFailure(str(row.content)) } : row), [currentMessages]);
  const historyLoading = !previewBot && (transcriptState.key === draftKey ? transcriptState.loading : !switchCached);
  const messages = useMemo(() => topicMode && !conversation && !focusedMessage ? topicTimeline(rawMessages,topics) : rawMessages, [topicMode, conversation, focusedMessage, rawMessages, topics]);
  const summary = state?.todoSummary;
  const statsCache = useStatsCache(viewCacheScope);
  const showingAgentWorkspace = Boolean(agentSection && (page === "cli" || (page === "settings" && settingsReturnPage === "cli")));
  const hasState = Boolean(state);
  const waitingQueueScope = state?.sync.workspaceCoreId ?? state?.sync.coreId ?? workspaceScope;
  const [liveAgentFeed, setLiveAgentFeed] = useState<LiveAgentWaitingFeed | null>(null);
  const liveAgentFeedRef = useRef(liveAgentFeed);
  liveAgentFeedRef.current = liveAgentFeed;
  const collaborations = useBotCollaborations(agentSection, page === "groups" ? { groupId: groupSelection.id } : { botId }, state?.sync.revision);
  const waitingQueue = useWaitingQueue({
    enabled: !wide,
    scope: waitingQueueScope,
    account: accountStatus?.sessionId ?? "",
    serverReady: serverStateLoaded,
    agentSection,
    showingAgent: showingAgentWorkspace,
    liveAgentFeed: wide ? null : liveAgentFeed,
    cliAgents: state?.cliAgents,
    approvals: state?.approvals ?? EMPTY_ROWS,
    bots: state?.bots ?? EMPTY_ROWS,
    jobs: state?.jobs,
    collaborations: collaborations.list,
  });
  const waitingQueueRef = useRef(waitingQueue);
  waitingQueueRef.current = waitingQueue;
  const stateRef = useRef(state);
  stateRef.current = state;
  const serverStateLoadedRef = useRef(serverStateLoaded);
  serverStateLoadedRef.current = serverStateLoaded;
  const pendingAndroidBotRef = useRef<{ botId: string; seq: number; timer: number; open: () => void } | null>(null);
  const fallbackWaitingLines = useMemo(() => {
    const map = new Map<CliSessionKey, string>();
    for (const item of waitingQueue.items) {
      if (item.side === "agent" && !map.has(item.sessionKey)) {
        map.set(item.sessionKey, item.summaryLine);
      }
    }
    return map;
  }, [waitingQueue.items]);
  const androidNotifySeqRef = useRef(0);
  const cancelBotNotification = useCallback(() => {
    window.clearTimeout(pendingAndroidBotRef.current?.timer);
    pendingAndroidBotRef.current = null;
  }, []);
  useLayoutEffect(() => () => {
    ++androidNotifySeqRef.current;
    cancelBotNotification();
  }, [accountStatus?.sessionId, cancelBotNotification]);
  // Cold-start Android bot notification waits for the initial state load (never fires a duplicate state request).
  useEffect(() => {
    if (!serverStateLoaded || !pendingAndroidBotRef.current) return;
    const pending = pendingAndroidBotRef.current;
    cancelBotNotification();
    if (androidNotifySeqRef.current !== pending.seq) return;
    const match = findWaitingItemForTarget(waitingQueue.items, { kind: "bot", botId: pending.botId });
    if (match) waitingQueue.openSheet(match, null);
    else pending.open();
  }, [serverStateLoaded, waitingQueue, cancelBotNotification]);
  useEffect(() => retainIdleGate(), []);
  useEffect(() => {
    if (!serverStateLoaded) return;
    const controller = new AbortController();
    const { signal } = controller;
    const warmPages = async () => {
      for (const load of [loadSettings, loadTodos, loadLibrary]) {
        if (!await sleepWithSignal(1500, signal)) return;
        await runInPrefetchSlot(signal, async () => { await load(); }).catch(() => {});
      }
    };
    void warmPages();
    return () => controller.abort();
  }, [serverStateLoaded]);
  const [visitedCliScope, setVisitedCliScope] = useState<string>();
  useEffect(() => {
    if (showingAgentWorkspace) { setVisitedCliScope(workspaceScope); return; }
    if (isMobile || !agentSection || !hasState || visitedCliScope === workspaceScope || !localCacheScope()) return;
    // Warm up the headless NexAgent stream after startup on desktop so hot sessions prefetch even on Bot/Me tabs.
    const timer = setTimeout(() => setVisitedCliScope(workspaceScope), 1500);
    return () => clearTimeout(timer);
  }, [showingAgentWorkspace, isMobile, hasState, workspaceScope, visitedCliScope]);
  const dailyKey = JSON.stringify([workspaceScope, summary?.date]);
  const [daily, setDaily] = useState({ key: "", open: false });
  const dailyOpen = daily.key === dailyKey && daily.open;
  useEffect(() => {
    if (summary?.dailyPanel) setDaily(current => current.key === dailyKey ? current : { key: dailyKey, open: true });
  }, [summary?.dailyPanel, dailyKey]);
  const hasCards = useMemo(() => messages.some(m => m.todo || m.todos), [messages]);
  const needsTodos = !!state && (page === "todo" || (!!summary && (dailyOpen || summary.dailyPanel ||
    (page === "agent" && ((detail && tab === "profile" && !!bot) || (chatVisible && hasCards))))));
  const todoRevision = todoListRevision(state);
  const todoCache = useTodoCache(viewCacheScope, needsTodos, todoRevision);
  const [todoTarget, setTodoTarget] = useState<{ scope: string; id?: string; date?: string; sequence: number }>();
  const todoBackRef = useRef<(() => boolean) | undefined>(undefined);
  const libraryBackRef = useRef<(() => boolean) | undefined>(undefined);
  const openTodo = useCallback((item?: TodoItem) => {
    guardLibraryLeave(() => {
      pageMove("push", () => {
        setDaily(current => ({ ...current, open: false }));
        setTodoTarget(current => ({ scope: workspaceScope, id: item?.id, date: item?.date, sequence: (current?.sequence ?? 0) + 1 }));
        changePage("todo");
        setSidebarOpen(false);
      });
    });
  }, [workspaceScope, guardLibraryLeave]);
  const supportsTodos = !!summary;
  const todoNavigation = useMemo(() => supportsTodos ? { cache: todoCache, openTodo } : undefined, [supportsTodos, todoCache, openTodo]);

  const lastJobReply = useMemo(() => {
    const replies = new Map<string, number>();
    messages.forEach((message, index) => {
      if (message.role === "user" && message.job_id) replies.set(str(message.job_id), index);
    });
    return replies;
  }, [messages]);
  const selected = useRef(botId), pageRef = useRef(page), scroll = useRef<HTMLDivElement>(null), transcriptInner = useRef<HTMLDivElement>(null), composerRef = useRef<HTMLTextAreaElement>(null), serial = useRef(0);
  const requestLatestEntry = useCallback((key: string) => {
    // Reopening the same chat may not change any navigation state. Invalidate
    // reads from before the tap without dropping the visible conversation or draft.
    serial.current++;
    latestEntry.current = { key, started: false };
    setLatestEntryRevision(value => value + 1);
  }, []);
  const botsRef = useRef<RecordRow[]>([]);
  botsRef.current = state?.bots ?? [];
  const topicsRef = useRef<FinanceTopic[]>([]);
  topicsRef.current = topics;
  type UnreadEntryState = { key: string; state: "await-fresh" | "pending" | "ready" | "done"; readSeq: number; mainUnread: number; topicUnread: number; target?: UnreadJumpTarget };
  const unreadEntry = useRef<UnreadEntryState | undefined>(undefined);
  const scrolledUnreadKey = useRef("");
  const scrolledBottomKey = useRef("");
  const lastSeenTailSeq = useRef<{ key: string; seq: number }>({ key: "", seq: 0 });
  // Set once Core has accepted the send. Cleared only when a later reload publishes
  // its snapshot, so a superseded reload cannot drop the in-progress row first.
  const pendingSend = useRef<{ botId: string; acceptedAfter: number } | undefined>(undefined);
  const feedRetry = useRef(false), loadedBot = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (desktop?.platform !== "android") return;
    // NexAgent goes up its own levels, layers on top included (CliAgentsWorkspace). Both listen on `window` itself,
    // where listeners run in the order they were added whatever their phase, so this one stands aside there.
    const back = () => {
      if (page === "cli" && agentSection) return;
      if (closeTopLayer()) return;
      if (meSheetOpen) { setMeSheetOpen(false); return; }
      if (dialog) { setDialog(null); return; }
      if (preview) { setPreview(undefined); return; }
      if (page === "library") {
        if (libraryBackRef.current?.()) return;
      } else if (detail) { setDetail(false); return; }
      if (page === "todo" && todoBackRef.current?.()) return;
      if (page === "settings" && !wide && settingsDetailOpen && !settingsDirectOpen) { pageMove("pop", () => setSettingsDetailOpen(false)); return; }
      if (page === "settings") { closeSettings(); return; }
      if (!wide && sidebarOpen && directorySearchOpen) { setSearch(null); return; }
      if (page === "me") { void desktop?.minimize?.(); return; }
      if (page !== "agent") {
        if (!wide && sidebarOpen) {
          if (desktop?.platform === "android") {
            setPage("agent");
            void desktop?.minimize?.();
          } else {
            setSidebarOpen(false);
          }
          return;
        }
        pageMove("pop", () => {
          setPage("agent");
          if (!wide) setSidebarOpen(true);
        });
        return;
      }
      if (!sidebarOpen) {
        pageMove("pop", () => setSidebarOpen(true), () => releaseRow(`.contact-item[data-agent="${CSS.escape(selected.current)}"]`));
        return;
      }
      void desktop?.minimize?.();
    };
    const select = (event: Event) => {
      const targetBot = String((event as CustomEvent).detail ?? "");
      if (!targetBot) return;
      // A notification lands straight on its page; only an unfinished swipe is put away first.
      const openTargetBot = () => {
        guardLibraryLeave(() => {
          withoutPageMove(() => pageMove("push", () => {
            requestLatestEntry(targetBot);
            historyTarget.current = undefined;
            scrolledTarget.current = "";
            setFocusedMessage("");
            setJobView(undefined);
            setTopicId(undefined);
            setMeSheetOpen(false);
            setDialog(null);
            setPreview(undefined);
            setDetail(false);
            setBotId(targetBot);
            changePage("agent");
            setSidebarOpen(false);
          }));
        });
      };
      if (wide) { openTargetBot(); return; }
      const seq = ++androidNotifySeqRef.current;
      cancelBotNotification();
      waitingQueueRef.current.resetSheet();
      const existing = findWaitingItemForTarget(waitingQueueRef.current.items, { kind: "bot", botId: targetBot });
      if (serverStateLoadedRef.current && existing) {
        waitingQueueRef.current.openSheet(existing, null);
        return;
      }
      // Initial state already loaded and no matching approval exists: open chat immediately with zero network wait.
      if (serverStateLoadedRef.current) {
        openTargetBot();
        return;
      }
      // Cold start: wait for the initial workspace state fetch already in flight instead of firing another one.
      const timer = window.setTimeout(() => {
        if (pendingAndroidBotRef.current?.seq !== seq || androidNotifySeqRef.current !== seq) return;
        pendingAndroidBotRef.current = null;
        openTargetBot();
      }, 5_000);
      pendingAndroidBotRef.current = { botId: targetBot, seq, open: openTargetBot, timer };
    };
    const selectCliSession = (event: Event) => {
      const targetKey = String((event as CustomEvent).detail ?? "");
      if (!agentSection || !isCliKey(targetKey)) return;
      const openTargetCli = () => {
        guardLibraryLeave(() => {
          withoutPageMove(() => pageMove("push", () => {
            setMeSheetOpen(false);
            setDialog(null);
            setPreview(undefined);
            setDetail(false);
            setSidebarOpen(false);
            setCliSessionTarget((current) => ({ key: targetKey, nonce: (current?.nonce ?? 0) + 1, fromNotification: true }));
            changePage("cli");
          }));
        });
      };
      if (wide) { openTargetCli(); return; }
      const seq = ++androidNotifySeqRef.current;
      cancelBotNotification();
      waitingQueueRef.current.resetSheet();
      const existing = findWaitingItemForTarget(waitingQueueRef.current.items, { kind: "cli", sessionKey: targetKey });
      if (existing) {
        waitingQueueRef.current.openSheet(existing, null);
        return;
      }
      // When Core already reports 0 waiting and Agent tab is not live, open the session immediately with zero delay.
      if (serverStateLoadedRef.current && !liveAgentFeedRef.current && !shouldFetchAgentWaiting(stateRef.current?.cliAgents)) {
        openTargetCli();
        return;
      }
      // Otherwise fetch board waiting only (deduped) with a 1.5s cap; fall back to opening the session on miss/timeout.
      void waitingQueueRef.current.refreshBoardForNotification(1_500).then((outcome) => {
        if (androidNotifySeqRef.current !== seq) return;
        if (outcome.status === "ok") {
          const match = findWaitingItemForTarget(outcome.items, { kind: "cli", sessionKey: targetKey });
          if (match) {
            waitingQueueRef.current.openSheet(match, null, outcome.items);
            return;
          }
        }
        openTargetCli();
      }).catch(() => {
        if (androidNotifySeqRef.current === seq) openTargetCli();
      });
    };
    const downloadError = () => setError("附件下载失败，请重试");
    window.addEventListener("nex-android-back", back);
    window.addEventListener("nex-android-agent", select);
    window.addEventListener("nex-android-cli-session", selectCliSession);
    window.addEventListener("nex-download-error", downloadError);
    return () => {
      window.removeEventListener("nex-android-back", back);
      window.removeEventListener("nex-android-agent", select);
      window.removeEventListener("nex-android-cli-session", selectCliSession);
      window.removeEventListener("nex-download-error", downloadError);
    };
  }, [dialog, preview, detail, page, sidebarOpen, directorySearchOpen, wide, settingsDetailOpen, settingsDirectOpen, closeSettings, meSheetOpen, guardLibraryLeave, cancelBotNotification, agentSection, requestLatestEntry]);
  useEffect(() => {
    if (desktop?.platform !== "android") return;
    syncAndroidCliNotifyPreference();
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key === "nexbot.cliNotify") syncAndroidCliNotifyPreference();
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, [workspaceScope]);
  const activeAndroidBotId = !showingAgentWorkspace && chatInView && botId && !detail && !preview && !dialog && !meSheetOpen ? botId : null;
  useEffect(() => {
    if (desktop?.platform !== "android" || showingAgentWorkspace) return;
    const report = () => {
      if (document.visibilityState === "hidden") return;
      void desktop?.setActiveView?.(activeAndroidBotId ? { kind: "bot", id: activeAndroidBotId } : { kind: "none" }).catch(() => undefined);
    };
    report();
    window.addEventListener("focus", report);
    document.addEventListener("visibilitychange", report);
    return () => {
      window.removeEventListener("focus", report);
      document.removeEventListener("visibilitychange", report);
    };
  }, [showingAgentWorkspace, activeAndroidBotId]);
  const memoryVersions = useRef(new Map<string, string>()), messagesRef = useRef(messages);
  messagesRef.current = messages;
  const markReadRef = useRef<((currentBot: string, key: string, topicConversation: string | undefined, history: RecordRow[]) => void) | undefined>(undefined);
  const transcriptScroll = useTranscriptScroll({
    scrollRef: scroll,
    contentRef: transcriptInner,
    observeKey: state && chatInView ? `${draftKey}:${chatEntrySeq}` : null,
    pillShowDistance: SCROLL_TO_BOTTOM_THRESHOLD,
    pillHideDistance: SCROLL_TO_BOTTOM_HIDE_THRESHOLD,
    onFollowingChange: (next) => {
      if (!next) return;
      setNewBelowCount(0);
      const currentBot = selected.current;
      const currentKey = destination.current;
      const currentWindow = loaded.current;
      if (
        currentWindow?.key === currentKey
        && shouldClearHistoryTargetOnScrollToBottom({
          historyTarget: historyTarget.current,
          currentBotId: currentBot,
          scrolledTargetId: scrolledTarget.current,
          atLatestTail: Boolean(currentWindow.atLatestTail),
        })
      ) {
        historyTarget.current = undefined;
        scrolledTarget.current = "";
        setFocusedMessage("");
        setShowScrollPill(false);
        markReadRef.current?.(currentBot, currentKey, conversationRef.current, currentWindow.messages);
        return;
      }
      if (currentWindow?.key === currentKey && chatInViewRef.current) {
        markReadRef.current?.(currentBot, currentKey, conversationRef.current, currentWindow.messages);
      }
    },
    onPillChange: (visible) => {
      if (historyTarget.current) { setShowScrollPill(messagesRef.current.length > 0); return; }
      setShowScrollPill(visible && messagesRef.current.length > 0);
    },
  });
  const stickToBottom = transcriptScroll.followingRef;
  useEffect(() => { if (desktop?.platform !== "win32") void desktop?.workspaceReady?.(); }, []);
  const [update, setUpdate] = useState<ClientUpdateState>();
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [watchingUpdateDownload, setWatchingUpdateDownload] = useState(false);
  const installingUpdateRef = useRef(false);
  const installFallbackTimer = useRef<number | undefined>(undefined);
  const updater = desktop ?? webUpdates;
  useEffect(() => {
    let active = true, changed = false;
    const unsubscribe = updater.onUpdateState?.(state => {
      changed = true;
      if (!active) return;
      setUpdate(state);
      if (state.status === "downloading" && installingUpdateRef.current) {
        if (installFallbackTimer.current) { window.clearTimeout(installFallbackTimer.current); installFallbackTimer.current = undefined; }
        installingUpdateRef.current = false;
        setInstallingUpdate(false);
        setWatchingUpdateDownload(true);
      } else if (state.status !== "downloading") {
        setWatchingUpdateDownload(false);
        if (state.status !== "ready") {
          if (installFallbackTimer.current) { window.clearTimeout(installFallbackTimer.current); installFallbackTimer.current = undefined; }
          installingUpdateRef.current = false;
          setInstallingUpdate(false);
        }
      }
    });
    void updater.updateState?.().then(state => { if (active && !changed) setUpdate(state); }).catch(() => {});
    const stop = desktop ? undefined : startWebUpdateChecks();
    return () => {
      active = false;
      if (installFallbackTimer.current) { window.clearTimeout(installFallbackTimer.current); installFallbackTimer.current = undefined; }
      unsubscribe?.();
      stop?.();
    };
  }, [updater]);
  const triggerBannerInstall = useCallback(() => {
    if (installingUpdateRef.current) return;
    installingUpdateRef.current = true;
    setInstallingUpdate(true);
    void updater.installUpdate?.().then(() => {
      if (!desktop || desktop.platform === "android") {
        installingUpdateRef.current = false;
        setInstallingUpdate(false);
      } else if (installingUpdateRef.current) {
        installFallbackTimer.current = window.setTimeout(() => {
          installFallbackTimer.current = undefined;
          installingUpdateRef.current = false;
          setInstallingUpdate(false);
        }, 6000);
      }
    }).catch((e: Error) => {
      if (installFallbackTimer.current) { window.clearTimeout(installFallbackTimer.current); installFallbackTimer.current = undefined; }
      installingUpdateRef.current = false;
      setInstallingUpdate(false);
      setError(userErrorText(e));
    });
  }, [updater]);
  useEffect(() => desktop?.onClipboardImage?.((image) => {
    if (pageRef.current !== "agent") return;
    const bytes = image.bytes instanceof Uint8Array ? image.bytes : new Uint8Array();
    if (!bytes.byteLength || !image.type.startsWith("image/")) return;
    const blob = new ArrayBuffer(bytes.byteLength);
    new Uint8Array(blob).set(bytes);
    void uploadRef.current([new File([blob], image.name.trim() || "截图.png", { type: image.type })]);
  }), []);
  const rememberHistory = (window: HistoryWindow) => {
    const recent = localHistory.current;
    recent.delete(window.key);
    recent.set(window.key, { ...window, messages: window.messages.slice(-250), olderEnd: window.messages.length <= 250 && window.olderEnd });
    if (recent.size > 12) recent.delete(recent.keys().next().value!);
  };
  const latencyTrackerRef = useRef<BotLatencyTracker | null>(null);
  if (!latencyTrackerRef.current) latencyTrackerRef.current = new BotLatencyTracker();
  const clientPlatform = useMemo(() => detectClientPlatform(desktop?.platform), [desktop?.platform]);
  const isForegroundDocument = useCallback(
    () => typeof document === "undefined" || document.visibilityState === "visible",
    [],
  );
  const reportClientLatency = useCallback((sample: { botId: string; taskId: string; firstVisibleMs: number; platform: string } | undefined) => {
    if (!sample) return;
    void api("agents/client-timing", sample).catch(() => {});
  }, []);
  useEffect(() => {
    if (typeof document === "undefined") return;
    const onVisibilityChange = () => {
      if (document.visibilityState !== "visible") latencyTrackerRef.current?.invalidateAll();
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => document.removeEventListener("visibilitychange", onVisibilityChange);
  }, []);
  useEffect(() => {
    if (!chatVisible) {
      latencyTrackerRef.current?.invalidateAll();
    } else if (draftKey) {
      latencyTrackerRef.current?.invalidateOutside(draftKey);
    }
  }, [chatVisible, draftKey]);
  const reportRenderedStreamingBody = useCallback((taskId: string, shownText: string) => {
    const tracker = latencyTrackerRef.current;
    if (!tracker || !tracker.pendingCount()) return;
    const key = destination.current;
    const fg = chatInViewRef.current && isForegroundDocument() && Boolean(key);
    const sample = tracker.observeVisible(taskId, key, shownText, {
      role: "assistant",
      kind: "message",
      isReplay: false,
      foreground: fg,
    }, clientPlatform);
    if (sample) reportClientLatency(sample);
  }, [clientPlatform, isForegroundDocument, reportClientLatency]);
  useEffect(() => {
    const tracker = latencyTrackerRef.current;
    if (!tracker || !tracker.pendingCount() || !chatVisible || !isForegroundDocument() || !draftKey || focusedMessage) return;
    const container = transcriptInner.current;
    if (!container || !container.isConnected) return;
    const key = draftKey;
    const bodyEls = Array.from(container.querySelectorAll<HTMLElement>("[data-assistant-body-task]"));
    if (!bodyEls.length) return;
    const raf = requestAnimationFrame(() => {
      const fg = chatInViewRef.current && isForegroundDocument() && destination.current === key;
      for (const el of bodyEls) {
        if (!el.isConnected) continue;
        const taskId = el.dataset.assistantBodyTask;
        const renderedText = el.textContent ?? "";
        if (!taskId || !hasVisibleAssistantBody(renderedText)) continue;
        const sample = tracker.observeVisible(taskId, key, renderedText, {
          role: "assistant",
          kind: el.dataset.assistantBodyKind || "message",
          isReplay: false,
          foreground: fg,
        }, clientPlatform);
        if (sample) reportClientLatency(sample);
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [rawMessages, chatVisible, draftKey, focusedMessage, clientPlatform, isForegroundDocument, reportClientLatency]);
  const cancelDeltaRaf = useCallback(() => {
    if (deltaRafRef.current !== null) {
      cancelAnimationFrame(deltaRafRef.current);
      deltaRafRef.current = null;
    }
  }, []);
  useEffect(() => cancelDeltaRaf, [cancelDeltaRaf]);
  const publishStreaming = useCallback((key: string, seedRevealed = false) => {
    const texts = streamTextRef.current.get(key);
    const next: LiveReply[] = texts && texts.size
      ? Array.from(texts.entries(), ([taskId, text]) => ({ taskId, text }))
      : [];
    if (seedRevealed) {
      for (const item of next) {
        const prev = revealedSeedRef.current.get(item.taskId) ?? 0;
        if (item.text.length > prev) revealedSeedRef.current.set(item.taskId, item.text.length);
        // Replayed / pre-existing stream text must never fabricate a foreground first-visible sample.
        latencyTrackerRef.current?.invalidateTask(item.taskId);
      }
    }
    setStreaming((current) => (
      current.length === next.length && current.every((item, idx) => item.taskId === next[idx]?.taskId && item.text === next[idx]?.text)
        ? current
        : next
    ));
  }, []);
  const scheduleDeltaFlush = useCallback((key: string) => {
    if (deltaRafRef.current !== null) return;
    const epoch = streamEpochRef.current;
    deltaRafRef.current = requestAnimationFrame(() => {
      deltaRafRef.current = null;
      if (epoch !== streamEpochRef.current || destination.current !== key || !chatInViewRef.current) return;
      publishStreaming(key);
    });
  }, [publishStreaming]);
  const currentDataGeneration = useCallback(() => `${sessionIdRef.current ?? ""}:${dataGenerationRef.current}`, []);
  const isStreamDirty = useCallback((key: string) => Boolean(key) && dirtyStreamRef.current.get(key) === currentDataGeneration(), [currentDataGeneration]);
  const markStreamDirty = useCallback((key: string) => {
    if (!key) return;
    dirtyStreamRef.current.set(key, currentDataGeneration());
    dirtyStreamVersionRef.current++;
  }, [currentDataGeneration]);
  const clearStreaming = useCallback((options?: { preserveDirty?: boolean; resetGeneration?: boolean }) => {
    streamEpochRef.current++;
    cancelDeltaRaf();
    liveOffsets.current.clear();
    streamTextRef.current.clear();
    revealedSeedRef.current.clear();
    if (options?.resetGeneration) dataGenerationRef.current++;
    if (!options?.preserveDirty || options?.resetGeneration) dirtyStreamRef.current.clear();
    setStreaming((current) => (current.length ? [] : current));
  }, [cancelDeltaRaf]);
  const pendingRewind = useRef<{ workspaceId: string; bootId: string; cursor: number; privacyEpoch: number } | undefined>(undefined);
  const optimisticReads = useRef(new Map<string, OptimisticReadEntry>());
  const offline = useCallback(() => { ++serial.current; pendingRewind.current = undefined; loaded.current = undefined; localHistory.current.clear(); readPositions.current.clear(); optimisticReads.current.clear(); historySync.current = undefined; pendingSend.current = undefined; clearStreaming({ resetGeneration: true }); setConnected(false); setMessages([]); setSendingBotId(undefined); setExternalWait(null); setState(undefined); setDialog(null); setComputerPreview(null); setError("Core 连接中断，正在重新同步…"); }, [clearStreaming, setMessages]);
  const drafts = useRef(new Map<string, string>()), readPositions = useRef(new Map<string, number>()), retries = useRef(new Map<string, { botId: string; text: string; id: string }>());
  selected.current = botId; pageRef.current = page;
  const markRead = useCallback((
    currentBot: string,
    key: string,
    topicConversation: string | undefined,
    history: RecordRow[],
    options?: {
      knownServerSeq?: number;
      bots?: readonly RecordRow[];
      topics?: readonly FinanceTopic[];
      baselineCursor?: number;
      skipStateUpdate?: boolean;
    },
  ) => {
    const through = maxHistorySeq(history);
    const previousReadPos = readPositions.current.get(key);
    if (!canMarkChatRead({
      currentBotId: currentBot,
      through,
      lastReadSeq: previousReadPos ?? 0,
      historyTargetBotId: historyTarget.current?.botId,
      chatInView: chatInViewRef.current,
      documentFocused: document.hasFocus(),
      visibilityState: document.visibilityState,
    })) return;
    readPositions.current.set(key, through);
    const entry = createOptimisticReadEntry({
      key,
      botId: currentBot,
      conversationId: topicConversation,
      through,
      history,
      bots: options?.bots ?? botsRef.current,
      topics: options?.topics ?? topicsRef.current,
      knownServerSeq: options?.knownServerSeq,
      baselineCursor: options?.baselineCursor ?? latestSyncRef.current?.cursor,
    });
    optimisticReads.current.set(key, entry);
    if (!options?.skipStateUpdate) {
      if (topicConversation) {
        setTopicCatalog((catalog) => {
          if (catalog.botId !== currentBot) return catalog;
          const nextTopics = applyOptimisticReadToTopics(catalog.topics, entry, history, options?.knownServerSeq).topics;
          return nextTopics === catalog.topics ? catalog : { ...catalog, topics: nextTopics };
        });
      }
      setState((current) => {
        if (!current) return current;
        const nextBots = applyOptimisticReadToBots(current.bots, entry, {
          history,
          knownServerSeq: options?.knownServerSeq ?? (currentBot === selected.current && !topicConversation ? current.historySeq : undefined),
        }).bots;
        return nextBots === current.bots ? current : { ...current, bots: nextBots };
      });
    }
    void api("agents/read", { botId: currentBot, seq: through, conversationId: topicConversation }).catch(() => {
      if (readPositions.current.get(key) === through) {
        if (previousReadPos === undefined) readPositions.current.delete(key);
        else readPositions.current.set(key, previousReadPos);
      }
      if (optimisticReads.current.get(key)?.through === through) {
        optimisticReads.current.delete(key);
      }
    });
  }, []);
  markReadRef.current = markRead;

  // Layout effect: the theme reveal captures the new palette in the same frame.
  useLayoutEffect(() => {
    applyDocumentTheme(dark);
    try {
      localStorage.setItem("nexbot.dark", dark ? "1" : "0");
      localStorage.setItem("nexbot.theme", themePreference);
    } catch { /* Ignore storage failures in restricted contexts. */ }
  }, [dark, themePreference]);

  // Content that may have been withdrawn must not outlive a quiet reload that never succeeds.
  const refreshDeadline = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(refreshDeadline.current), []);
  const expireUnrefreshed = useCallback(() => {
    clearTimeout(refreshDeadline.current);
    refreshDeadline.current = setTimeout(() => {
      for (const [key, entry] of localHistory.current) if (entry.unverified) localHistory.current.delete(key);
      if (!loaded.current?.unverified) return;
      if (document.visibilityState === "hidden" || !chatInViewRef.current) { expireUnrefreshed(); return; }
      loaded.current = undefined;
      setMessages(shown => withPendingOptimistic([], shown));
      setHistoryLoading(true);
      reloadOnEntry.current?.();
    }, 10_000);
  }, [setMessages, setHistoryLoading]);

  const changeGeneration = useCallback((next: State["sync"], rewind = false) => {
    const previous = historySync.current;
    historySync.current = next;
    if (!rewind && (!previous || sameDurableHistory(previous, next))) return;
    lastSavedStateSig.current = undefined;
    lastCacheWrite.current = undefined;
    prefetchedBots.current.clear();
    if (!rewind && previous && isPrivacyUpdate(previous, next)) {
      authorizeLocalCache(next, sessionIdRef.current);
      const refreshed = isCallRetention(previous, next) ? undefined : refreshHistory(previous, next);
      const { update, scrub } = refreshed ?? expireCallDetails(previous, next);
      const shown = loaded.current;
      if (shown) loaded.current = update(shown);
      for (const [key, entry] of localHistory.current) localHistory.current.set(key, update(entry));
      setMessages(scrub);
      if (refreshed) {
        const gone = shown?.messages.filter(row => refreshed.removed.includes(String(row.id))) ?? [];
        setPreview(open => open?.attachmentId && gone.some(row => String(row.content).includes(open.attachmentId!)) ? undefined : open);
        expireUnrefreshed();
        window.dispatchEvent(new CustomEvent(PRIVACY_CHANGE, { detail: refreshed.removed }));
      }
      return;
    }
    clearLocalCache();
    pendingRewind.current = undefined;
    loaded.current = undefined;
    localHistory.current.clear();
    readPositions.current.clear();
    optimisticReads.current.clear();
    clearStreaming({ resetGeneration: true });
    setCacheGeneration(value => value + 1);
    setTopicCatalog({ scope: "", botId: "", syncKey: "", topics: EMPTY_TOPICS });
    setServerStateLoaded(false);
    setState(undefined); setMessages([]); setPreview(undefined);
  }, [clearStreaming, setMessages, expireUnrefreshed]);

  const reload = useCallback(async (forceHistory = false, signal?: AbortSignal) => {
    if (destination.current !== draftKey || selected.current !== botId) return;
    const request = ++serial.current, current = selected.current;
    // An accepted send still needs its post-accept feed before releasing the receipt.
    const deferChat = directoryOnly.current && pendingSend.current?.botId !== current;
    const releaseSend = () => {
      const pending = pendingSend.current;
      if (!pending || request <= pending.acceptedAfter) return;
      pendingSend.current = undefined;
      setSendingBotId((id) => id === pending.botId ? undefined : id);
    };
    const valid = () => !signal?.aborted && request === serial.current && selected.current === current && destination.current === draftKey
      && (!deferChat || directoryOnly.current);
    const target=historyTarget.current?.botId===current?historyTarget.current:undefined;
    const statePath = `state?view=workspace&page=${sectionRef.current}&bot=${encodeURIComponent(current)}`;
    const conversationQuery = conversation ? "&conversationId=" + encodeURIComponent(conversation) : "";
    const topicQuery = `bot=${encodeURIComponent(current)}&view=compact`;
    const wantsTopics = Boolean(current && !deferChat && (chatVisible || workPanelVisibleRef.current));
    const readWorkspace = async () => {
      const snapshot = await api<State>(statePath + conversationQuery, undefined, signal);
      // A stale directory immediately after creation must not select another
      // assistant or discard the new draft. Retry only the read, never the POST.
      if (valid() && pendingCreatedBotId.current === current && sameHistory(publishedSync.current, snapshot.sync)
        && !snapshot.bots.some(entry => entry.id === current)) {
        return api<State>(statePath + conversationQuery, undefined, signal);
      }
      return snapshot;
    };
    const latest = !target && !conversation && !deferChat && chatVisible && latestEntry.current?.key === draftKey
      ? latestEntry.current : undefined;
    if (latest) latest.started = true;
    // Read the tail alongside state, even if the previous read said we were up to date.
    // Only publish after validating workspace, generation and the server's latest seq.
    const [next, initialTopicList, latestPage] = await Promise.all([
      readWorkspace(),
      wantsTopics && topicMode ? api<{topics:FinanceTopic[]}>(`agents/topics?${topicQuery}`, undefined, signal).catch((error:Error)=>({topics:[],error})) : undefined,
      latest ? api<HistoryFeed>(historyWindowPath(current, undefined, latestCursor()), undefined, signal).catch(() => undefined) : undefined,
    ]);
    if (!valid()) return;
    const currentSync = historySync.current ?? publishedSync.current;
    const rewindTarget = pendingRewind.current;
    const verifiedRewind = Boolean(
      rewindTarget
      && syncWorkspaceId(next.sync) === rewindTarget.workspaceId
      && next.sync.bootId === rewindTarget.bootId
      && next.sync.privacyEpoch >= rewindTarget.privacyEpoch
      && next.sync.cursor >= rewindTarget.cursor,
    );
    if (currentSync && isOlderSync(next.sync, currentSync) && !verifiedRewind) {
      if (!deferChat) setHistoryLoading(false);
      return;
    }
    if (verifiedRewind || (currentSync && !isOlderSync(next.sync, currentSync))) {
      pendingRewind.current = undefined;
    }
    const previous = historySync.current;
    changeGeneration(next.sync, verifiedRewind || (!!previous && previous.cursor > next.sync.cursor && previous.bootId !== next.sync.bootId));
    authorizeLocalCache(next.sync, accountStatus?.sessionId);
    const persistedScope = accountStatus?.sessionId ? localCacheScope() : undefined;
    const nextScope = JSON.stringify([accountStatus?.sessionId, syncWorkspaceId(next.sync)]);
    const nextSyncKey = JSON.stringify([next.sync.cursor, next.sync.revision ?? null]);
    if (current && !next.bots.some(bot=>bot.id===current)) {
      const replacement=next.bots.find(bot=>bot.replaces_id===current);
      bumpDraftRevision(draftKey); drafts.current.delete(draftKey); replyJobDrafts.current.delete(draftKey); pasteDrafts.current.delete(draftKey); retries.current.delete(draftKey); attachmentDrafts.current.delete(draftKey); pendingDrafts.current.delete(draftKey);
      loaded.current=undefined; historyTarget.current=undefined; setDraft(""); setReplyJob(undefined); setPasteCards([]); setPastePreview(null); setPreview(undefined); setDraftPreview(undefined);
      publishedSync.current = next.sync; setState(previous => reuseWorkspaceRows(previous, next)); setServerStateLoaded(true); setTopicId(undefined); setTopicCatalog({ scope: nextScope, botId: "", syncKey: nextSyncKey, topics: EMPTY_TOPICS }); setBotId(str((replacement??next.bots[0])?.id)); setMessages([]); clearStreaming(); releaseSend(); return;
    }
    if(initialTopicList && "error" in initialTopicList)throw initialTopicList.error;
    const nextBotRow = next.bots.find((entry) => entry.id === current);
    const nextHasTopics = Boolean(nextBotRow && (nextBotRow.chat_mode === "topics" || Number(nextBotRow.topic_count ?? 0) > 0));
    let topicList: { topics: FinanceTopic[] } | undefined = initialTopicList;
    if (!topicList && wantsTopics && nextHasTopics) {
      topicList = await api<{topics:FinanceTopic[]}>(`agents/topics?${topicQuery}`, undefined, signal);
      if (!valid()) return;
    }
    if (chatVisible && !deferChat && conversation && !topicList?.topics.some(topic => topic.conversationId === conversation)) {
      localHistory.current.delete(draftKey);
      loaded.current = undefined; setMessages([]); clearStreaming();
      setTopicCatalog({ scope: nextScope, botId: current, syncKey: nextSyncKey, topics: topicList?.topics ?? EMPTY_TOPICS }); setTopicId(undefined); setError("");
      return;
    }
    if (memoryVersions.current.size > 0) {
      const updated = next.memories.find((m) => (m.scope === "workspace" || m.bot_id === current) && memoryVersions.current.get(str(m.id)) !== `${m.version}:${m.updated_at}`);
      if (updated) {
        const docId = str(updated.id);
        const toVersion = Number(updated.version ?? 1) || 1;
        const prevSig = memoryVersions.current.get(docId);
        const parsedPrev = prevSig ? Number(prevSig.split(":")[0]) : 0;
        const fromVersion = prevSig ? (parsedPrev > 0 && parsedPrev < toVersion ? parsedPrev : Math.max(0, toVersion - 1)) : 0;
        setMemoryNotice((existing) => ({
          id: docId,
          title: str(updated.title),
          fromVersion: existing?.id === docId ? existing.fromVersion : fromVersion,
          toVersion,
        }));
      }
    }
    memoryVersions.current = new Map(next.memories.map((m) => [str(m.id), `${m.version}:${m.updated_at}`]));

    let latestHistoryPreview: ReturnType<typeof extractLatestPreviewFromHistory>;
    if (chatVisible && !deferChat && current) {
      // Commit task state with its feed below, so the typing indicator cannot
      // disappear a network round trip before the final reply arrives.
      const cacheKey = `history:${draftKey}`;
      const available = !target ? (loaded.current?.key === draftKey ? loaded.current : localHistory.current.get(draftKey)) : undefined;
      const persisted = !available && !target && !latest ? await readLocalCache<HistoryWindow>(persistedScope, cacheKey, true) : undefined;
      if (!valid()) return;
      const cached = available ?? persisted;
      const same = !latest && canAppendHistory(cached, draftKey, next);
      const refreshFrom = same ? cached.refreshFrom : undefined;
      let history = !same ? [] : refreshFrom === undefined ? cached.messages : cached.messages.filter(row => Number(row.seq) < refreshFrom);
      // A reconnect can miss reply deltas even when there were no durable writes.
      const pending = pendingSend.current;
      const feedAfterAccept = !!pending && pending.botId === current && request > pending.acceptedAfter;
      const loadPage = (cursor: HistoryCursor) => api<HistoryFeed>(historyWindowPath(current, conversation, cursor), undefined, signal);
      let feed: HistoryFeed | undefined;
      const cursor = target ? { around: target.id, at: next.sync.at ?? Date.now() }
        : refreshFrom !== undefined ? { after: refreshFrom - 1, at: next.sync.at ?? Date.now() }
        : same ? afterMessage(history.at(-1)) : latestCursor(next.sync.at);
      const advanced = next.historySeq === undefined ? cached?.sync.cursor !== next.sync.cursor || next.sync.revision === undefined
        : Number(history.at(-1)?.seq ?? 0) < next.historySeq;
      const streamDirty = isStreamDirty(draftKey);
      const dirtyVersionAtStart = dirtyStreamVersionRef.current;
      const liveCatchUp = (forceHistory || (chatInViewRef.current && streamDirty))
        && (streamDirty || next.tasks.some(task => task.bot_id === current && task.origin === "owner" && !terminal.includes(str(task.status))));
      try {
        if (latestPage && sameHistory(latestPage.sync, next.sync)
          && Number(latestPage.messages.at(-1)?.seq ?? 0) >= (next.historySeq ?? 0)
          && !isOlderSync(latestPage.sync, next.sync)) feed = latestPage;
        else if (!same || cached.incomplete || refreshFrom !== undefined || cached.sync.bootId !== next.sync.bootId
          || target || feedAfterAccept || advanced || liveCatchUp) feed = await loadPage(cursor);
      }
      catch (failure) {
        if (!valid()) return;
        if (!target || !(failure instanceof Error) || failure.message !== '该消息已不存在或已遗忘') throw failure;
        historyTarget.current=undefined;scrolledTarget.current='';setFocusedMessage('');loaded.current=undefined;stickToBottom.current=true;
        feed = await loadPage(latestCursor(next.sync.at));
      }
      let olderEnd = target && historyTarget.current ? true : same ? cached.olderEnd : !(feed?.hasOlder ?? (feed?.messages.length ?? 0) >= 40);
      let lastFeedHasMore = false;
      while (feed) {
        if (!valid()) return;
        if (!sameHistory(feed.sync, next.sync)) {
          const retry = !feedRetry.current;
          feedRetry.current = true;
          const activeSync = historySync.current ?? publishedSync.current;
          const staleFeed = isOlderSync(feed.sync, next.sync) || (!!activeSync && isOlderSync(feed.sync, activeSync));
          if (!staleFeed) {
            changeGeneration(feed.sync, feed.sync.cursor < next.sync.cursor);
          }
          if (retry) setTimeout(() => { if (!signal?.aborted) void reload(true, signal).catch((error: unknown) => { setError(userErrorText(error, "操作失败")); setHistoryLoading(false); }); }, 0);
          return;
        }
        const beforeCount = history.length;
        const beforeLastSeq = Number(history.at(-1)?.seq ?? 0);
        history = mergeHistoryMessages(history, feed.messages);
        lastFeedHasMore = Boolean(feed.hasMore);
        if (!feed.hasMore) break;
        if (!feed.messages.length) break;
        const nextLastSeq = Number(history.at(-1)?.seq ?? 0);
        if (history.length === beforeCount && nextLastSeq <= beforeLastSeq) break;
        feed = await loadPage(afterMessage(history.at(-1)));
      }
      if (!valid()) return;
      if (latest && latestEntry.current === latest) latestEntry.current = undefined;
      // Resolve earliest unread jump target BEFORE markRead advances read_seq.
      let pendingJump: { key: string; kind: UnreadJumpTarget["kind"]; id: string } | undefined;
      if (!target) {
        const nextBot = next.bots.find((entry) => entry.id === current);
        const needsTopics = !conversation && Boolean(topicMode || Number(nextBot?.topic_count ?? 0) > 0);
        let entry = unreadEntry.current?.key === draftKey ? unreadEntry.current : { key: draftKey, state: "await-fresh" as const, readSeq: 0, mainUnread: 0, topicUnread: 0 };
        if (entry.state === "await-fresh") {
          if (conversation) {
            const currentTopic = topicList?.topics.find((item) => item.conversationId === conversation);
            const topicUnread = Number(currentTopic?.unread_count ?? 0);
            if (topicUnread > 0) {
              entry = { key: draftKey, state: "pending", readSeq: Number(currentTopic?.read_seq ?? 0), mainUnread: topicUnread, topicUnread: 0 };
              stickToBottom.current = false;
            } else if (topicList) {
              entry = { ...entry, state: "done" };
            }
          } else {
            const totalUnread = Number(nextBot?.unread_count ?? 0);
            const topicUnread = Number(nextBot?.topic_unread_count ?? 0);
            const mainUnread = Math.max(0, totalUnread - topicUnread);
            if (totalUnread > 0) {
              entry = { key: draftKey, state: "pending", readSeq: Number(nextBot?.read_seq ?? 0), mainUnread, topicUnread };
              stickToBottom.current = false;
            } else if (!needsTopics || topicList) {
              entry = { ...entry, state: "done" };
            }
          }
          unreadEntry.current = entry;
        }
        if (entry.state === "pending" && (!needsTopics || topicList)) {
          // If more than one page of messages is unread, backfill bounded older pages so the earliest unread message is in view.
          let backfilled = 0;
          while (backfilled < 4 && entry.mainUnread > 0 && !olderEnd && history.length > 0 && Number(history[0]?.seq ?? 0) > entry.readSeq + 1) {
            const first = history[0];
            const older = await loadPage({ before: Number(first.seq), at: Number(first.created_at ?? 0) });
            if (!valid()) return;
            if (!sameHistory(older.sync, next.sync)) break;
            olderEnd = !(older.hasOlder ?? older.messages.length >= 40);
            if (!older.messages.length) { olderEnd = true; break; }
            const seen = new Set(history.map((item) => item.id));
            const prepended = older.messages.filter((item) => !seen.has(item.id));
            if (!prepended.length) break;
            history = [...prepended, ...history];
            backfilled += 1;
          }
          const timeline = !conversation && topicList ? topicTimeline(history, topicList.topics) : history;
          const jumpTarget = findUnreadJumpTarget({
            messages: timeline,
            readSeq: entry.readSeq,
            mainUnreadCount: entry.mainUnread,
            topicUnreadCount: entry.topicUnread,
          });
          if (jumpTarget) {
            unreadEntry.current = { ...entry, state: "ready", target: jumpTarget };
            stickToBottom.current = false;
            pendingJump = { key: draftKey, ...jumpTarget };
          } else {
            unreadEntry.current = { ...entry, state: "done" };
            stickToBottom.current = true;
            scrolledBottomKey.current = "";
            setChatEntrySeq((value) => value + 1);
          }
        }
      }
      setOlderEnd(!!olderEnd);
      const atLatestTail = !target || (!lastFeedHasMore && (next.historySeq === undefined || maxHistorySeq(history) >= next.historySeq));
      loaded.current = { botId: current, key: draftKey, messages: history, sync: feed?.sync ?? next.sync, olderEnd, atLatestTail };
      if (!target) rememberHistory(loaded.current);
      const previousTail = same ? cached.messages.at(-1)?.seq : undefined;
      const cacheBookmark = persistedScope ? JSON.stringify([persistedScope, cacheKey, history.at(-1)?.seq ?? 0]) : undefined;
      if (!target && cacheBookmark && (lastCacheWrite.current !== cacheBookmark || !same || previousTail !== history.at(-1)?.seq || cached?.incomplete)) {
        lastCacheWrite.current = cacheBookmark;
        queueLocalCache(persistedScope, cacheKey, { ...loaded.current, messages: history.slice(-200), olderEnd: history.length <= 200 && olderEnd });
      }
      feedRetry.current = false;
      if (!target) {
        const activeTopicRow = conversation ? topicList?.topics.find((item) => item.conversationId === conversation) : undefined;
        if (!(activeTopicRow && isExternalGroupTopic(activeTopicRow))) {
          latestHistoryPreview = extractLatestPreviewFromHistory(history);
        }
        markRead(current, draftKey, conversation, history, {
          knownServerSeq: next.historySeq,
          bots: next.bots,
          topics: topicList?.topics,
          baselineCursor: next.sync.cursor,
          skipStateUpdate: true,
        });
      }
      const reconciledTopics = topicList?.topics
        ? reconcileOptimisticReadsOnTopics(topicList.topics, optimisticReads.current, current, {
            activeConversationId: conversation,
            history,
            knownServerSeq: next.historySeq,
          })
        : EMPTY_TOPICS;
      setMessages((shown) => withPendingOptimistic(history, shown));
      setTopicCatalog({ scope: nextScope, botId: current, syncKey: nextSyncKey, topics: reconciledTopics });
      if (pendingJump) setUnreadAnchor(pendingJump);
      const offsets = liveOffsets.current.get(draftKey);
      const texts = streamTextRef.current.get(draftKey);
      let prunedText = false;
      if (offsets) {
        for (const taskId of offsets.keys()) {
          if (next.tasks.some(task => task.id === taskId && terminal.includes(str(task.status)))) offsets.delete(taskId);
        }
      }
      if (texts) {
        for (const taskId of texts.keys()) {
          if (next.tasks.some(task => task.id === taskId && terminal.includes(str(task.status)))) {
            texts.delete(taskId);
            revealedSeedRef.current.delete(taskId);
            prunedText = true;
          }
        }
      }
      for (const taskId of revealedSeedRef.current.keys()) {
        if (next.tasks.some(task => task.id === taskId && terminal.includes(str(task.status)))) {
          revealedSeedRef.current.delete(taskId);
        }
      }
      if (feed) {
        const nextOffsets = offsets ?? new Map<string, number>();
        const nextTexts = new Map<string, string>();
        const partials = feed.streaming.filter((item) => item.text);
        for (const item of partials) {
          const existing = texts?.get(item.taskId);
          const merged = existing?.startsWith(item.text) ? existing : item.text;
          nextTexts.set(item.taskId, merged);
          nextOffsets.set(item.taskId, merged.length);
        }
        if (texts) {
          for (const [taskId, text] of texts) {
            if (!nextTexts.has(taskId) && next.tasks.some((task) => task.id === taskId && !terminal.includes(str(task.status)))) {
              nextTexts.set(taskId, text);
            } else if (!nextTexts.has(taskId)) {
              nextOffsets.delete(taskId);
              revealedSeedRef.current.delete(taskId);
            }
          }
        }
        if (nextOffsets.size) liveOffsets.current.set(draftKey, nextOffsets);
        else liveOffsets.current.delete(draftKey);
        if (nextTexts.size) streamTextRef.current.set(draftKey, nextTexts);
        else streamTextRef.current.delete(draftKey);
        if (streamDirty && dirtyStreamVersionRef.current === dirtyVersionAtStart) {
          dirtyStreamRef.current.delete(draftKey);
        }
        if (chatInViewRef.current) {
          cancelDeltaRaf();
          publishStreaming(draftKey, streamDirty || forceHistory);
        }
      } else if (prunedText && chatInViewRef.current) {
        cancelDeltaRaf();
        publishStreaming(draftKey);
      }
      setHistoryLoading(false);
    }
    if (valid()) {
      if (!chatVisible && wantsTopics) {
        const reconciledTopics = topicList?.topics
          ? reconcileOptimisticReadsOnTopics(topicList.topics, optimisticReads.current, current)
          : EMPTY_TOPICS;
        setTopicCatalog({ scope: nextScope, botId: current, syncKey: nextSyncKey, topics: reconciledTopics });
      }
      if (pendingCreatedBotId.current === current) setCreatedBot(undefined);
      let reconciledNext = reconcileOptimisticReadsOnState(next, optimisticReads.current, {
        activeBotId: current,
        activeConversationId: conversation,
        history: loaded.current?.key === draftKey ? loaded.current.messages : undefined,
      });
      if (latestHistoryPreview && current) {
        const synced = applyBotLastMessagePreview(reconciledNext.bots, current, latestHistoryPreview, { onlyIfNewer: true });
        if (synced.bots !== reconciledNext.bots) reconciledNext = { ...reconciledNext, bots: synced.bots };
      }
      publishedSync.current = reconciledNext.sync; setState(previous => reuseWorkspaceRows(previous, reconciledNext)); setServerStateLoaded(true); setConnected(true); linkDownRef.current = false; setLinkDown(false); setError("");
      if (!deferChat) { setHistoryLoading(false); releaseSend(); }
    }
  }, [chatVisible, topicMode, conversation, draftKey, botId, accountStatus?.sessionId, markRead, setMessages, setHistoryLoading, clearStreaming, cancelDeltaRaf, publishStreaming, isStreamDirty, changeGeneration]);

  // Keep the right-panel group directory fresh when the work tab opens while viewing a background job,
  // including when the panel was closed while the first group chat arrived and advanced workspace sync.
  useEffect(() => {
    if (!workPanelVisible || chatVisible || !botId || !topicMode) return;
    if (topicCatalog.scope === workspaceScope && topicCatalog.botId === botId && topicCatalog.syncKey === currentSyncKey) return;
    const controller = new AbortController();
    const targetScope = workspaceScope;
    const targetBot = botId;
    const targetSyncKey = currentSyncKey;
    void api<{ topics: FinanceTopic[] }>(`agents/topics?bot=${encodeURIComponent(targetBot)}&view=compact`, undefined, controller.signal)
      .then((res) => {
        if (!controller.signal.aborted && selected.current === targetBot) {
          setTopicCatalog({ scope: targetScope, botId: targetBot, syncKey: targetSyncKey, topics: res.topics });
        }
      })
      .catch(() => { /* ignore transient background panel fetch failure */ });
    return () => controller.abort();
  }, [workPanelVisible, chatVisible, botId, topicMode, workspaceScope, currentSyncKey, topicCatalog.scope, topicCatalog.botId, topicCatalog.syncKey]);

  // Hydrate cached workspace state (Bot list) and active bot preview on cold start before `/api/state` returns.
  useEffect(() => {
    const scope = localCacheScope();
    if (!scope || serverStateLoaded || publishedSync.current) return;
    let cancelled = false;
    void readLocalCache<State>(scope, "workspace-state").then(async (cached) => {
      if (cancelled || !cached?.bots?.length || historySync.current || publishedSync.current || localCacheScope() !== scope) return;
      historySync.current = cached.sync;
      setState(cached);
      const selected = botId && cached.bots.some((entry) => str(entry.id) === botId) ? botId : str(cached.bots[0]?.id);
      if (!selected || directoryOnly.current) return;
      const preview = await readLocalCache<HistoryWindow>(scope, `history:${selected}`);
      if (cancelled || !preview?.messages?.length || publishedSync.current || localCacheScope() !== scope
        || !sameDurableHistory(preview.sync, cached.sync)) return;
      setMessages(preview.messages, selected);
      setHistoryLoading(false, selected);
    });
    return () => { cancelled = true; };
  }, [accountStatus?.sessionId, serverStateLoaded, botId, setMessages, setHistoryLoading]);

  // Persist workspace state snapshot after authoritative server reloads for fast cold-start rendering.
  useEffect(() => {
    const scope = localCacheScope();
    if (!serverStateLoaded || !state || !scope || !sameDurableHistory(historySync.current, state.sync)) return;
    const sig = `${scope}\n${state.sync.cursor}\n${state.bots.map((entry) => `${str(entry.id)}|${str(entry.version)}|${str(entry.name)}|${str(entry.last_message_at)}|${str(entry.last_message)}|${str(entry.unread_count)}|${str(entry.read_seq)}`).join("\n")}`;
    const generation = currentDataGeneration();
    return scheduleWorkspaceSnapshot(scope, state, sig, lastSavedStateSig, () =>
      generation === currentDataGeneration() && publishedSync.current === state.sync && sameHistory(historySync.current, state.sync));
  }, [serverStateLoaded, state, currentDataGeneration]);

  // Serially prefetch the latest messages of non-topic Bots in the background while idle.
  const streamingCountRef = useRef(streaming.length);
  streamingCountRef.current = streaming.length;
  const historyLoadingRef = useRef(historyLoading);
  historyLoadingRef.current = historyLoading;
  const activeBotRef = useRef<string | undefined>(undefined);
  activeBotRef.current = chatVisible && !conversation ? botId : undefined;
  const latestSyncRef = useRef(state?.sync);
  latestSyncRef.current = state?.sync;
  const isPrefetchBusy = useCallback(() => (
    streamingCountRef.current > 0
    || hasUnfinishedReply.current
    || (!directoryOnly.current && historyLoadingRef.current)
    || (streamTextRef.current.get(destination.current)?.size ?? 0) > 0
  ), []);
  const busySourceId = useId();
  useEffect(() => {
    if (!chatStreamingActive) return;
    return registerBusySource(`bot:${busySourceId}`, isPrefetchBusy);
  }, [chatStreamingActive, busySourceId, isPrefetchBusy]);
  const stateBots = state?.bots;
  const botPrefetchScope = serverStateLoaded && connected && stateBots ? localCacheScope() : undefined;
  const botPrefetchTargets = useMemo(() => {
    if (!botPrefetchScope || !stateBots) return [] as Array<{ id: string; stamp: string }>;
    const activeBot = chatVisible && !conversation ? botId : undefined;
    const candidates = stateBots.filter((entry) => {
      const id = str(entry.id);
      return Boolean(id) && str(entry.chat_mode) !== "topics" && id !== activeBot;
    });
    const ordered = isMobile
      ? [...candidates].sort((a, b) => {
          const unreadA = Number(a.unread_count ?? 0) > 0 ? 1 : 0;
          const unreadB = Number(b.unread_count ?? 0) > 0 ? 1 : 0;
          if (unreadA !== unreadB) return unreadB - unreadA;
          const timeDiff = (Number(b.last_message_at ?? 0) || 0) - (Number(a.last_message_at ?? 0) || 0);
          return timeDiff || str(a.id).localeCompare(str(b.id));
        }).slice(0, 3)
      : candidates;
    return ordered.map((entry) => ({
      id: str(entry.id),
      stamp: `${str(entry.last_message_at)}|${str(entry.last_message)}|${str(entry.unread_count)}|${str(entry.read_seq)}`,
    }));
  }, [botPrefetchScope, stateBots, chatVisible, conversation, botId, isMobile]);
  const botPrefetchTargetsRef = useRef(botPrefetchTargets);
  botPrefetchTargetsRef.current = botPrefetchTargets;
  const botPrefetchKey = botPrefetchScope && botPrefetchTargets.length
    ? `${botPrefetchScope}\n${isMobile ? "m" : "d"}\n${botPrefetchTargets.map((target) => `${target.id}\0${target.stamp}`).join("\n")}`
    : "";
  useEffect(() => {
    if (!botPrefetchKey || !botPrefetchScope) return;
    const scope = botPrefetchScope;
    const targets = botPrefetchTargetsRef.current;
    const maxPages = isMobile ? 1 : 5;
    const intervalMs = isMobile ? 1500 : 350;
    const idleOptions = { isBusy: isPrefetchBusy };
    const controller = new AbortController();
    const stillPending = (id: string, stamp: string, stampKey: string) => {
      if (controller.signal.aborted || localCacheScope() !== scope) return false;
      if (!isEnvironmentIdle(idleOptions)) return false;
      if (activeBotRef.current === id) return false;
      const current = botPrefetchTargetsRef.current.find((item) => item.id === id);
      if (!current || current.stamp !== stamp) return false;
      return prefetchedBots.current.get(stampKey) !== stamp;
    };
    void (async () => {
      if (!await sleepWithSignal(2500, controller.signal)) return;
      for (const { id, stamp } of targets) {
        const stampKey = `${scope}\0${id}`;
        if (controller.signal.aborted || localCacheScope() !== scope) return;
        if (prefetchedBots.current.get(stampKey) === stamp) continue;
        const ran = await runInPrefetchSlot(controller.signal, async () => {
          if (!stillPending(id, stamp, stampKey)) return false;
          const expected = latestSyncRef.current;
          if (!expected) return false;
          try {
            const cached = await readLocalCache<HistoryWindow>(scope, `history:${id}`, true);
            if (!stillPending(id, stamp, stampKey)) return false;
            const currentSync = latestSyncRef.current;
            if (!currentSync || !sameDurableHistory(expected, currentSync)) return false;
            const same = cached?.key === id && sameDurableHistory(cached.sync, currentSync) && cached.sync.cursor <= currentSync.cursor;
            let history = same ? [...cached.messages] : [];
            let feedSync = same ? cached.sync : currentSync;
            let olderEnd = same ? cached.olderEnd : undefined;
            let pages = 0;
            let truncated = false;
            let durableMismatch = false;
            let feed: HistoryFeed | undefined = await api<HistoryFeed>(
              historyWindowPath(id, undefined, same ? afterMessage(history.at(-1)) : latestCursor(currentSync.at)),
              undefined,
              controller.signal,
            );
            while (feed) {
              if (controller.signal.aborted || localCacheScope() !== scope) return false;
              if (!sameDurableHistory(feed.sync, currentSync)) { durableMismatch = true; break; }
              feedSync = feed.sync;
              if (!same && pages === 0) olderEnd = !(feed.hasOlder ?? feed.messages.length >= 40);
              const last = Number(history.at(-1)?.seq ?? 0);
              const added = feed.messages.filter((row) => Number(row.seq ?? 0) > last);
              if (added.length) history = [...history, ...added];
              pages++;
              const nextLast = Number(feed.messages.at(-1)?.seq ?? 0);
              if (!feed.hasMore) break;
              if (pages >= maxPages || nextLast <= last) { truncated = true; break; }
              if (!stillPending(id, stamp, stampKey)) return false;
              feed = await api<HistoryFeed>(historyWindowPath(id, undefined, afterMessage(feed.messages.at(-1))), undefined, controller.signal);
            }
            if (durableMismatch || pages === 0) return false;
            if (!stillPending(id, stamp, stampKey)) return false;
            const savedSync = truncated && same ? cached.sync : feedSync;
            queueLocalCache(scope, `history:${id}`, {
              botId: id,
              key: id,
              messages: history.slice(-200),
              sync: savedSync,
              olderEnd: history.length <= 200 && Boolean(olderEnd),
              ...(truncated ? { incomplete: true } : {}),
            });
            if (!truncated) {
              prefetchedBots.current.set(stampKey, stamp);
            }
            return true;
          } catch {
            return false;
          }
        }, idleOptions);
        if (controller.signal.aborted || localCacheScope() !== scope) return;
        if (ran && !await sleepWithSignal(intervalMs, controller.signal)) return;
      }
    })();
    return () => {
      controller.abort();
    };
  }, [botPrefetchKey, botPrefetchScope, isMobile, isPrefetchBusy]);
  const midnightReload = useRef(reload);
  useLayoutEffect(() => { midnightReload.current = reload; }, [reload]);
  const coreDate = summary?.date;
  useEffect(() => {
    if (!coreDate) return;
    const scope = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const scheduleMidnight = () => {
      // Shifting the clock also catches a mount during the three seconds after midnight.
      timer = setTimeout(() => void refresh(0), untilShanghaiMidnight(Date.now() - 3_000));
    };
    const refresh = async (retries: number) => {
      try { await midnightReload.current(false, scope.signal); }
      catch (error) { if (!scope.signal.aborted) setError(userErrorText(error)); }
      if (scope.signal.aborted) return;
      if (coreDate < shanghaiDate() && retries < 3) {
        timer = setTimeout(() => void refresh(retries + 1), 30_000);
      } else {
        scheduleMidnight();
      }
    };
    scheduleMidnight();
    // Publishing a new Core date cancels pending retries and starts the next day's schedule.
    return () => { scope.abort(); clearTimeout(timer); };
  }, [workspaceScope, coreDate]);
  useEffect(() => {
    const buildEventsUrl = () => {
      const query = new URLSearchParams({ incremental: "1" });
      const cursor = publishedSync.current?.cursor ?? historySync.current?.cursor;
      if (cursor) query.set("after", String(cursor));
      if (chatVisible && botId) {
        query.set("bot", botId);
        if (conversation) query.set("conversationId", conversation);
      }
      return `/api/events?${query}`;
    };
    let events!: EventSource;
    const scope = new AbortController();
    let foregroundProbe: ReturnType<typeof setTimeout> | undefined;
    let reopenTimer: ReturnType<typeof setTimeout> | undefined;
    let reopenAttempt = 0;
    let running = false, stale = false, forceHistory = false, opened = false, catchUpAfterOpen = false, lastFrame = Date.now();
    let lastEvent: (State["sync"] & { reset?: boolean }) | undefined;
    const clearReopen = () => {
      if (reopenTimer !== undefined) {
        clearTimeout(reopenTimer);
        reopenTimer = undefined;
      }
    };
    const reopenEventsNow = () => {
      if (scope.signal.aborted) return;
      clearReopen();
      try { events?.close(); } catch { /* ignore */ }
      events = openEvents();
    };
    const scheduleReopen = () => {
      if (scope.signal.aborted || reopenTimer !== undefined) return;
      const delay = Math.min(15_000, 1000 * 2 ** Math.min(reopenAttempt++, 4));
      reopenTimer = setTimeout(() => {
        reopenTimer = undefined;
        if (scope.signal.aborted) return;
        if (events.readyState === 2) reopenEventsNow();
      }, delay);
    };
    const openEvents = () => {
      const next = new EventSource(buildEventsUrl());
      const capturedVersion = getSessionAuthVersion();
      next.addEventListener("change", ((event: Event) => {
        if (events !== next || scope.signal.aborted) return;
        reopenAttempt = 0;
        clearReopen();
        change(event as MessageEvent);
      }) as EventListener);
      next.addEventListener("delta", ((event: Event) => {
        if (events !== next || scope.signal.aborted) return;
        delta(event as MessageEvent);
      }) as EventListener);
      // Treat SSE `revoked` as a suspected auth signal bound to the stream's opening version; NEVER
      // tear down the workspace until Daemon confirms invalidation (S2.34).
      next.addEventListener("revoked", () => {
        if (events !== next || scope.signal.aborted) return;
        clearReopen();
        reportSuspectedAuthFailure(capturedVersion, "nex-session-expired");
      });
      next.onopen = () => {
        if (events !== next || scope.signal.aborted) return;
        lastFrame = Date.now();
        reopenAttempt = 0;
        clearReopen();
        catchUpAfterOpen = opened;
        if (opened) waitingQueueRef.current.workspaceChanged(true);
        opened = true;
      };
      next.onerror = () => {
        if (events !== next || scope.signal.aborted) return;
        if (next.readyState === 2) scheduleReopen();
        if (document.visibilityState !== "hidden") refresh(true);
      };
      return next;
    };
    const needed = () => {
      const current = publishedSync.current;
      return !lastEvent || !current || !sameHistory(current, lastEvent) || current.cursor < lastEvent.cursor
        || (current.revision ?? -1) < (lastEvent.revision ?? 0) || lastEvent.revision === undefined;
    };
    let drainGeneration = 0;
    const drain = async () => {
      // Electron can start its workspace with a hidden document. Let that
      // first snapshot unlock the shell, then pause background refreshes.
      const priority = latestEntry.current?.key === draftKey && !latestEntry.current.started && chatInViewRef.current;
      if ((running && !priority) || scope.signal.aborted || (publishedSync.current && document.visibilityState === "hidden")) return;
      const generation = ++drainGeneration;
      running = true;
      try {
        while (stale && !scope.signal.aborted) {
          stale = false;
          const force = forceHistory; forceHistory = false;
          try { await reload(force, scope.signal); }
          catch (error) { if (!scope.signal.aborted) {
            // No answer, or a gateway error: the account says it is reconnecting until a refresh succeeds.
            if (generation !== drainGeneration) return;
            const code = (error as { status?: number }).status;
            if (!code || code >= 502) { linkDownRef.current = true; setLinkDown(true); }
            setError(userErrorText(error, "操作失败")); setHistoryLoading(false); } }
          if (generation !== drainGeneration) return;
          if (!forceHistory && !needed()) stale = false;
        }
      } finally { if (generation === drainGeneration) running = false; }
    };
    const coalescer = createRefreshCoalescer({
      onFire: () => { void drain(); },
    });
    const refresh = (force = false, immediate = false) => {
      stale = true; forceHistory ||= force;
      coalescer.request({ immediate, running });
    };
    reloadOnEntry.current = () => {
      stale = forceHistory = true;
      coalescer.noteStarted();
      void drain();
    };
    const change = (event: MessageEvent) => {
      lastFrame = Date.now();
      const value = JSON.parse(event.data) as State["sync"] & { reset?: boolean };
      const previous = historySync.current ?? publishedSync.current;
      const explicitRewind = Boolean(previous && isExplicitRewindEvent(value, previous));
      if (!explicitRewind && previous && isOlderSync(value, previous)) {
        const catchUp = catchUpAfterOpen;
        catchUpAfterOpen = false;
        if (catchUp || linkDownRef.current) refresh(catchUp);
        return;
      }
      lastEvent = value;
      if (explicitRewind) {
        // Record the rewind signaled by the active SSE connection and verify it via /api/state before wiping cached history.
        pendingRewind.current = {
          workspaceId: syncWorkspaceId(value),
          bootId: value.bootId,
          cursor: value.cursor,
          privacyEpoch: value.privacyEpoch,
        };
        ++serial.current;
        catchUpAfterOpen = false;
        refresh(true);
        return;
      }
      const generationChanged = Boolean(previous && !sameHistory(previous, value));
      const cursorRewound = Boolean(previous && previous.bootId !== value.bootId && previous.cursor > value.cursor);
      if (generationChanged || cursorRewound) {
        ++serial.current;
        changeGeneration(value, cursorRewound);
      }
      const changed = needed() || Boolean(value.reset);
      if (changed) waitingQueueRef.current.workspaceChanged();
      const catchUp = catchUpAfterOpen;
      catchUpAfterOpen = false;
      // The link is back but nothing changed meanwhile: one refresh still has to succeed to say so.
      if (changed || catchUp || linkDownRef.current) refresh(Boolean(value.reset) || catchUp);
    };
    const delta = (event: MessageEvent) => {
      lastFrame = Date.now();
      if (!chatVisible || historyTarget.current) return;
      if (document.visibilityState === "hidden") {
        markStreamDirty(draftKey);
        return;
      }
      const frame = JSON.parse(event.data) as LiveReply & { offset: number };
      if (typeof frame.text !== "string" || !Number.isSafeInteger(frame.offset) || frame.offset < 0) return;
      let offsets = liveOffsets.current.get(draftKey);
      const previous = offsets?.get(frame.taskId) ?? 0;
      if (previous > frame.offset) return;
      if (previous < frame.offset) {
        markStreamDirty(draftKey);
        if (chatInViewRef.current) refresh(true);
        return;
      }
      if (!offsets) {
        offsets = new Map<string, number>();
        liveOffsets.current.set(draftKey, offsets);
      }
      let texts = streamTextRef.current.get(draftKey);
      if (!texts) {
        texts = new Map<string, string>();
        streamTextRef.current.set(draftKey, texts);
      }
      offsets.set(frame.taskId, frame.offset + frame.text.length);
      texts.set(frame.taskId, (texts.get(frame.taskId) ?? "") + frame.text);
      if (chatInViewRef.current) scheduleDeltaFlush(draftKey);
    };
    const expired = () => { clearReopen(); scope.abort(); offline(); events.close(); setComputerPreview(null); setError("此设备的登录已过期或被撤销，请重新连接。"); };
    const rotated = () => {
      if (scope.signal.aborted) return;
      clearReopen();
      reopenAttempt = 0;
      try { events.close(); } catch { /* ignore */ }
      opened = false;
      catchUpAfterOpen = false;
      events = openEvents();
      refresh(true);
    };
    const onOnline = () => {
      if (scope.signal.aborted) return;
      reopenAttempt = 0;
      if (events.readyState === 2) reopenEventsNow();
      if (document.visibilityState !== "hidden") refresh(true, true);
    };
    const checkForegroundMarkRead = () => {
      if (document.visibilityState === "hidden") return;
      if (chatInViewRef.current && botId && loaded.current?.key === draftKey) {
        markRead(botId, draftKey, conversation, loaded.current.messages);
      }
    };
    const checkConnectionHealth = (immediate: boolean) => {
      if (document.visibilityState === "hidden") return;
      if (events.readyState === 2) {
        reopenAttempt = 0;
        reopenEventsNow();
        refresh(true, immediate);
      } else if (events.readyState !== 1) {
        refresh(true, immediate);
      } else if (!foregroundProbe && Date.now() - lastFrame > 20_000) {
        // A suspended renderer may have a heartbeat waiting to be delivered when it becomes visible.
        foregroundProbe = setTimeout(() => {
          foregroundProbe = undefined;
          if (document.visibilityState !== "hidden" && Date.now() - lastFrame > 20_000) refresh(true, true);
        }, 1000);
      }
    };
    const foregroundResume = () => {
      if (document.visibilityState === "hidden") return;
      checkForegroundMarkRead();
      if (shouldRefreshOnForeground({
        stale,
        hasUnfinishedReply: hasUnfinishedReply.current,
        streamDirty: isStreamDirty(draftKey),
        eventSourceReadyState: events.readyState,
      })) {
        if (events.readyState === 2) {
          reopenAttempt = 0;
          reopenEventsNow();
        }
        refresh(hasUnfinishedReply.current || isStreamDirty(draftKey) || events.readyState !== 1, true);
        return;
      }
      checkConnectionHealth(true);
    };
    const heartbeat = () => {
      if (document.visibilityState === "hidden") return;
      checkForegroundMarkRead();
      if (stale) refresh();
      checkConnectionHealth(false);
    };
    const visibilityChanged = () => {
      if (document.visibilityState !== "visible") return;
      foregroundResume();
    };
    events = openEvents();
    window.addEventListener("nex-session-expired", expired);
    window.addEventListener("nex-session-rotated", rotated);
    window.addEventListener("online", onOnline);
    window.addEventListener("focus", foregroundResume);
    document.addEventListener("visibilitychange", visibilityChanged);
    const interval = setInterval(heartbeat, 25_000);
    const returningToChat = chatVisible && leftChatVisibleRef.current;
    if (chatVisible) leftChatVisibleRef.current = false;
    if (chatVisible && draftKey && (isStreamDirty(draftKey) || botHasUnfinishedTaskRef.current || returningToChat)) {
      forceHistory = true;
    }
    stale = true;
    coalescer.noteStarted();
    void drain();
    return () => {
      const stayingSameDraft = destination.current === draftKey;
      const leavingChat = chatVisible && !chatVisibleRef.current;
      const hadActiveStream = stayingSameDraft && (
        (streamTextRef.current.get(draftKey)?.size ?? 0) > 0
        || streamingCountRef.current > 0
        || botHasUnfinishedTaskRef.current
        || isStreamDirty(draftKey)
      );
      if (leavingChat) leftChatVisibleRef.current = true;
      clearStreaming({ preserveDirty: stayingSameDraft });
      if (leavingChat && draftKey && hadActiveStream) markStreamDirty(draftKey);
      reloadOnEntry.current = undefined;
      clearReopen();
      scope.abort(); coalescer.cancel(); clearTimeout(foregroundProbe); clearInterval(interval); events.close();
      window.removeEventListener("online", onOnline);
      window.removeEventListener("focus", foregroundResume);
      window.removeEventListener("nex-session-expired", expired);
      window.removeEventListener("nex-session-rotated", rotated);
      document.removeEventListener("visibilitychange", visibilityChanged);
    };
  }, [reload, offline, chatVisible, botId, conversation, draftKey, markRead, clearStreaming, changeGeneration, isStreamDirty, markStreamDirty, scheduleDeltaFlush]);
  useEffect(() => {
    if (createdBot && !previewBot) setCreatedBot(undefined);
    if (!state || previewBot || state.bots.some((b) => b.id === botId)) return;
    setBotId(startInChat && !botId ? firstCreatedBotId(state.bots) : str(state.bots[0]?.id));
  }, [state, botId, createdBot, previewBot, startInChat]);
  const armChatEntry = useCallback((targetBotId: string, targetConversation: string | undefined, targetKey: string) => {
    scrolledUnreadKey.current = "";
    scrolledBottomKey.current = "";
    setUnreadAnchor(undefined);
    setNewBelowCount(0);
    setShowScrollPill(false);
    if (latestEntry.current?.key === targetKey) {
      unreadEntry.current = { key: targetKey, state: "done", readSeq: 0, mainUnread: 0, topicUnread: 0 };
      stickToBottom.current = true;
    } else if (historyTarget.current) {
      unreadEntry.current = { key: targetKey, state: "done", readSeq: 0, mainUnread: 0, topicUnread: 0 };
      stickToBottom.current = false;
    } else if (targetConversation) {
      const knownTopic = topicsRef.current.find((item) => item.conversationId === targetConversation);
      const topicUnread = Number(knownTopic?.unread_count ?? 0);
      unreadEntry.current = topicUnread > 0
        ? { key: targetKey, state: "pending", readSeq: Number(knownTopic?.read_seq ?? 0), mainUnread: topicUnread, topicUnread: 0 }
        : { key: targetKey, state: "await-fresh", readSeq: 0, mainUnread: 0, topicUnread: 0 };
      stickToBottom.current = topicUnread <= 0;
    } else {
      const knownBot = botsRef.current.find((item) => item.id === targetBotId);
      const totalUnread = Number(knownBot?.unread_count ?? 0);
      const topicUnread = Number(knownBot?.topic_unread_count ?? 0);
      const mainUnread = Math.max(0, totalUnread - topicUnread);
      unreadEntry.current = totalUnread > 0
        ? { key: targetKey, state: "pending", readSeq: Number(knownBot?.read_seq ?? 0), mainUnread, topicUnread }
        : { key: targetKey, state: "await-fresh", readSeq: 0, mainUnread: 0, topicUnread: 0 };
      stickToBottom.current = totalUnread <= 0;
    }
    setChatEntrySeq((value) => value + 1);
  }, []);
  // Never paint the previous assistant's draft or live reply under a new header.
  useLayoutEffect(() => {
    const switched = loadedBot.current !== draftKey;
    loadedBot.current = draftKey;
    if (latestEntry.current?.key !== draftKey || !chatVisible || historyTarget.current) latestEntry.current = undefined;
    if (!switched && latestEntry.current && !latestEntry.current.started) armChatEntry(botId, conversation, draftKey);
    if (switched) {
      if (historyTarget.current && historyTarget.current.botId !== botId) {
        historyTarget.current = undefined;
        scrolledTarget.current = "";
        setFocusedMessage("");
      }
      const entry = historyTarget.current ? undefined : localHistory.current.get(draftKey);
      const cached = entry && historySync.current && sameDurableHistory(entry.sync, historySync.current) ? entry : undefined;
      loaded.current = cached; setOlderEnd(!!cached?.olderEnd);
      lastSeenTailSeq.current = { key: draftKey, seq: Number(cached?.messages.at(-1)?.seq ?? 0) };
      armChatEntry(botId, conversation, draftKey);
      setQuote(undefined);
      setReplyJob(replyJobDrafts.current.get(draftKey));
      setJobView(undefined);
      setMemoryNotice(null);
      setPreview(undefined);
      setMessages(cached?.messages ?? []);
      clearStreaming();
      setDraft(drafts.current.get(draftKey) ?? "");
      setPasteCards(pasteDrafts.current.get(draftKey) ?? []);
      setPastePreview(null);
      setNotes(noteDrafts.current.get(draftKey) ?? []);
      setAttachments(attachmentDrafts.current.get(draftKey) ?? []);
      setPending(pendingDrafts.current.get(draftKey) ?? []);
      setDraftPreview(undefined);
    }
    if (botId && switched) setHistoryLoading(!loaded.current);
  }, [botId, conversation, draftKey, armChatEntry, clearStreaming, latestEntryRevision, chatVisible]);
  const prevRevealActive = useRef(chatStreamingActive);
  useLayoutEffect(() => {
    const wasActive = prevRevealActive.current;
    prevRevealActive.current = chatStreamingActive;
    if (!chatStreamingActive) {
      cancelDeltaRaf();
      setStreamRevealActive(false);
      return;
    }
    if (!wasActive) {
      cancelDeltaRaf();
      publishStreaming(draftKey, true);
      setStreamRevealActive(true);
    }
  }, [chatStreamingActive, draftKey, cancelDeltaRaf, publishStreaming]);
  useEffect(() => {
    if (botId) localStorage.setItem("nexbot.selectedAgent", botId);
  }, [botId]);
  useEffect(() => {
    const entered = chatInView && !prevChatInView.current;
    const enteredView = chatStreamingActive && !prevChatStreamingView.current;
    const visibilityChanged = chatVisible && !prevChatVisible.current;
    const sameDraft = prevChatKey.current === draftKey;
    prevChatKey.current = draftKey;
    prevChatInView.current = chatInView;
    prevChatStreamingView.current = chatStreamingActive;
    prevChatVisible.current = chatVisible;
    if (!botId) return;
    if (chatInView && latestEntry.current?.key === draftKey) {
      if (!latestEntry.current.started) reloadOnEntry.current?.();
      return;
    }
    const streamDirty = isStreamDirty(draftKey);
    if (entered) {
      const currentEntry = unreadEntry.current;
      if (loadedBot.current === draftKey && currentEntry?.key === draftKey && currentEntry.state !== "await-fresh" && currentEntry.state !== "pending") {
        armChatEntry(botId, conversation, draftKey);
      }
      // A new stream already reloads on a page or draft switch. Reopening the same
      // directory entry needs a read even when no history has been loaded yet.
      if (!visibilityChanged && sameDraft) reloadOnEntry.current?.();
    } else if (enteredView && streamDirty) {
      void reload(true).catch(() => {});
    }
    if (enteredView && loaded.current?.key === draftKey && loaded.current.messages.length > 0 && unreadEntry.current?.state !== "pending") {
      markRead(botId, draftKey, conversation, loaded.current.messages);
    }
  }, [chatInView, chatStreamingActive, chatVisible, botId, conversation, draftKey, armChatEntry, reload, isStreamDirty, latestEntryRevision, markRead]);
  useEffect(() => {
    if (page !== "library" || desktop || window.matchMedia("(min-width: 721px)").matches) return;
    // One opaque history entry for mobile browsers, never the book, query or source.
    const marker = crypto.randomUUID();
    const keep = () => history.pushState({ ...history.state, library: marker }, "");
    const back = (event: PopStateEvent) => {
      if (history.state?.library === marker) return;
      const run = () => {
        if (closeTopLayer() || libraryBackRef.current?.()) keep();
        else guardLibraryLeave(() => pageMove("pop", () => { changePage("agent"); setSidebarOpen(true); }));
      };
      if ((event as PopStateEvent & { hasUAVisualTransition?: boolean }).hasUAVisualTransition) withoutPageMove(run);
      else run();
    };
    keep();
    window.addEventListener("popstate", back);
    return () => {
      window.removeEventListener("popstate", back);
      if (history.state?.library === marker) history.back();
    };
  }, [page, guardLibraryLeave]);
  const fileHistoryEntry = useRef<string | undefined>(undefined);
  const openFilePreview = useCallback((target: ChatPreviewTarget) => {
    if (!desktop && !window.matchMedia("(min-width: 721px)").matches && !fileHistoryEntry.current) {
      fileHistoryEntry.current = crypto.randomUUID();
      history.pushState({ ...history.state, fileReader: fileHistoryEntry.current }, "");
    }
    setPreview(target);
  }, []);
  // Reference cards under a reply open the memory in the knowledge library, or the attachment (§9.6).
  const [libraryTarget, setLibraryTarget] = useState<{ itemId?: string; fromReply?: boolean; selectedId?: string }>();
  const openMemories = (selectedId?: string) => {
    pageMove("push", () => {
      setLibraryTarget({ selectedId });
      setPage("library");
      setSidebarOpen(false);
    });
  };
  const referenceActions = useMemo<ReferenceActions>(() => ({
    openLibrary: (itemId) => {
      pageMove("push", () => {
        setLibraryTarget({ itemId, fromReply: true });
        setPage("library");
        setSidebarOpen(false);
      });
    },
    openAttachment: (attachmentId, name) => openFilePreview({ attachmentId, path: name }),
  }), [openFilePreview]);
  useEffect(() => { if (page !== "library") setLibraryTarget(undefined); }, [page]);
  useEffect(() => {
    const back = () => {
      if (fileHistoryEntry.current && history.state?.fileReader !== fileHistoryEntry.current) {
        fileHistoryEntry.current = undefined;
        setPreview(undefined);
      }
    };
    window.addEventListener("popstate", back);
    return () => window.removeEventListener("popstate", back);
  }, []);
  useEffect(() => {
    if (!preview && fileHistoryEntry.current) {
      if (history.state?.fileReader === fileHistoryEntry.current) history.back();
      fileHistoryEntry.current = undefined;
    }
  }, [preview]);
  useEffect(() => { setPreview(undefined); }, [page, jobView]);
  const closeFilePreview = useCallback(() => setPreview(undefined), []);
  const run = useCallback(async (operation: () => Promise<unknown>) => { setBusy(true); setError(""); try { await operation(); await reload(); } catch (e) { setError(userErrorText(e, "操作失败")); } finally { setBusy(false); } }, [reload]);
  const loadSkills = useCallback(async (signal: AbortSignal) => (await api<SkillCatalog>("agents/skills", undefined, signal)).skills, []);
  const changeDraft = useCallback((value: string) => { bumpDraftRevision(draftKey); setDraft(value); drafts.current.set(draftKey, value); }, [setDraft, draftKey]);
  const copyText = useCallback(async (id: string, value: string) => { if (await writeCopyText(value) !== "copied") return; setCopiedId(id); setTimeout(() => setCopiedId((current) => current === id ? "" : current), 1800); }, []);
  const deleteMessageImage = useCallback(async (messageId: string, image: MessageImage) => {
    await api("agents/messages/image/delete", { botId, messageId, attachmentId: image.id });
    loaded.current = undefined;
    localHistory.current.delete(draftKey);
    await reload();
  }, [botId, draftKey, reload]);
  const openTopic = useCallback((id?: string) => {
    if (id === conversation && !historyTarget.current) return;
    ++serial.current;
    historyTarget.current = undefined;
    loaded.current = undefined;
    setFocusedMessage("");
    setUnreadAnchor(undefined);
    setNewBelowCount(0);
    const nextKey = id ? JSON.stringify([selected.current, id]) : selected.current;
    const entry = localHistory.current.get(nextKey);
    const cached = entry && historySync.current && sameDurableHistory(entry.sync, historySync.current) ? entry : undefined;
    setTranscriptState({ key: nextKey, messages: cached?.messages ?? EMPTY_ROWS, loading: !cached });
    clearStreaming(); setReplyJob(replyJobDrafts.current.get(nextKey));
    setTopicId(id);
    const targetTopic = id ? topicsRef.current.find((item) => item.conversationId === id) : undefined;
    stickToBottom.current = !(targetTopic && Number(targetTopic.unread_count ?? 0) > 0);
  }, [conversation, stickToBottom, clearStreaming]);
  const openGroupTopic = useCallback((id: string) => {
    setJobView(undefined);
    openTopic(id);
    if (!wide) setDetail(false);
  }, [openTopic, wide]);
  // Cards under a reply that ask the owner (§11.11–11.12): a pick or a reply goes out as the owner's next
  // message; "去连接" opens the settings page where the tool is connected.
  const answerAsk: AskActions["answer"] = (text, card) => {
    if (!bot || busy) return;
    const target = botId;
    if (historyTarget.current) { historyTarget.current = undefined; scrolledTarget.current = ""; setFocusedMessage(""); loaded.current = undefined; }
    stickToBottom.current = true;
    setSendingBotId(target);
    const activeTopicRow = conversation ? topics.find((item) => item.conversationId === conversation) : undefined;
    const previewText = !(activeTopicRow && isExternalGroupTopic(activeTopicRow)) ? buildOutgoingPreviewText(text) : "";
    const previewAt = Date.now();
    const currentBotRow = previewText ? botsRef.current.find((entry) => str(entry.id) === target) : undefined;
    const previousPreview: BotPreviewSnapshot | undefined = currentBotRow ? {
      last_message: currentBotRow.last_message,
      last_message_kind: currentBotRow.last_message_kind,
      last_message_at: currentBotRow.last_message_at,
      last_message_is_knowledge_reminder: currentBotRow.last_message_is_knowledge_reminder,
    } : undefined;
    if (previewText) {
      setState((current) => {
        if (!current) return current;
        const result = applyBotLastMessagePreview(current.bots, target, { content: previewText, kind: "message", createdAt: previewAt });
        return result.bots === current.bots ? current : { ...current, bots: result.bots };
      });
    }
    void run(async () => {
      const askClientId = crypto.randomUUID();
      latencyTrackerRef.current?.beginSubmit(askClientId, target, draftKey, chatVisible && isForegroundDocument());
      try {
        const result = await api<{ messageId?: string; taskId?: string }>("agents/input", { botId: target, text, clientId: askClientId, attachments: [], ...card, ...(topicMode && conversation ? { conversationId: conversation } : {}) });
        latencyTrackerRef.current?.bindTask(askClientId, result.taskId);
        if (state?.bots.find((b) => b.id === target)?.external_platform) setExternalWait({ botId: target, messageId: result.messageId, at: Date.now() });
        if (card?.askAction === "discuss" && destination.current === draftKey) composerRef.current?.focus({ preventScroll: true });
        pendingSend.current = { botId: target, acceptedAfter: serial.current };
      } catch (error) {
        latencyTrackerRef.current?.cancelSubmit(askClientId);
        setSendingBotId((id) => id === target ? undefined : id);
        if (previewText && previousPreview) {
          const rollback = previousPreview;
          setState((current) => {
            if (!current) return current;
            const restored = revertBotLastMessagePreview(current.bots, target, previewAt, previewText, rollback);
            return restored === current.bots ? current : { ...current, bots: restored };
          });
        }
        throw error;
      }
    });
  };
  const connectAsk = (tool: string) => openSettings(/模型|model|api ?key/i.test(tool) ? "model" : /密钥|secret|token/i.test(tool) ? "secrets" : /设备|电脑|手机|device/i.test(tool) ? "devices" : "connectors");
  const askHandlers = useRef({ answerAsk, connectAsk });
  askHandlers.current = { answerAsk, connectAsk };
  const askActions = useMemo<AskActions>(() => ({ answer: (text, card) => askHandlers.current.answerAsk(text, card), connect: (tool) => askHandlers.current.connectAsk(tool) }), []);
  const send = (event: FormEvent) => {
    event.preventDefault();
    const currentDraft = draftStore.get(), raw = combineTextAndPasteCards(currentDraft, pasteCards), savedNotes = notes, bodyWithNotes = [raw, ...formatNotesForSend(savedNotes)].filter(Boolean).join("\n\n"), target = botId;
    if ((!bodyWithNotes && !attachments.length) || dictating || busy || uploading || modelSelection.isSaving() || !bot) return;
    const keepFocus = document.activeElement === composerRef.current || Boolean(composerRef.current?.form?.contains(document.activeElement));
    if (replyJob) {
      sendJobReply(bodyWithNotes, currentDraft, pasteCards, savedNotes, target, draftKey, replyJob);
      if (keepFocus) composerRef.current?.focus({ preventScroll: true });
      return;
    }
    const originKey = draftKey;
    const replyConversation = conversation ?? (focusedMessage ? topics.find(t => !isExternalGroupTopic(t) && t.conversationId === rawMessages.find(m => m.id === focusedMessage)?.conversation_id)?.conversationId : undefined);
    const prefix = quote ? quotePrefix(quote) : "";
    const content = prefix + bodyWithNotes, attachmentIds = attachments.map((file) => file.id), requestKey = JSON.stringify([originKey, replyConversation, content, attachmentIds]);
    const existingRetry = retries.current.get(originKey);
    const retryEntry = existingRetry && existingRetry.botId === target && existingRetry.text === requestKey
      ? existingRetry
      : { botId: target, text: requestKey, id: crypto.randomUUID() };
    retries.current.set(originKey, retryEntry);
    const clientId = retryEntry.id;
    if (historyTarget.current) { historyTarget.current = undefined; setFocusedMessage(""); loaded.current = undefined; }
    // Sending explicitly returns to the latest turn, even from scrollback.
    stickToBottom.current = true;
    setUnreadAnchor(undefined);
    setNewBelowCount(0);
    setShowScrollPill(false);
    const savedDraft = currentDraft, savedQuote = quote, savedPastes = pasteCards;
    drafts.current.delete(originKey);
    pasteDrafts.current.delete(originKey);
    noteDrafts.current.delete(originKey);
    const clearedRevision = bumpDraftRevision(originKey);
    if (destination.current === originKey) { setDraft(""); setPasteCards([]); setPastePreview(null); setNotes([]); setQuote(undefined); }
    if (keepFocus) composerRef.current?.focus({ preventScroll: true });
    setSendingBotId(target);
    const fileLinks = attachments.filter(file => !file.mediaKind).map(file => chatAttachmentReference(file.name, file.id));
    const optimisticMedia: MessageImage[] = attachments
      .filter((file): file is Attachment & { previewUrl: string; mediaKind: "image" | "video" } => Boolean(file.mediaKind && file.previewUrl))
      .map((file) => ({
        id: file.id,
        ...(file.mediaKind === "video" ? { kind: "video" as const } : {}),
        url: "",
        previewUrl: file.previewUrl,
        name: file.name,
        alt: file.name,
      }));
    const outgoing = [content, fileLinks.join("\n")].filter(Boolean).join("\n\n");
    const optKey = `optimistic:${clientId}`;
    const replyTopic = replyConversation ? topics.find((item) => item.conversationId === replyConversation) : undefined;
    const previewText = !(replyTopic && isExternalGroupTopic(replyTopic))
      ? buildOutgoingPreviewText(outgoing, optimisticMedia.map((item) => item.kind === "video" ? "video" : "image"))
      : "";
    const previewAt = Date.now();
    const currentBotRow = previewText ? botsRef.current.find((entry) => str(entry.id) === target) : undefined;
    const previousBotPreview: BotPreviewSnapshot | undefined = currentBotRow ? {
      last_message: currentBotRow.last_message,
      last_message_kind: currentBotRow.last_message_kind,
      last_message_at: currentBotRow.last_message_at,
      last_message_is_knowledge_reminder: currentBotRow.last_message_is_knowledge_reminder,
    } : undefined;
    if (previewText) {
      setState((current) => {
        if (!current) return current;
        const result = applyBotLastMessagePreview(current.bots, target, { content: previewText, kind: "message", createdAt: previewAt });
        return result.bots === current.bots ? current : { ...current, bots: result.bots };
      });
    }
    if (optimisticMedia.length) {
      setOptimisticMediaById((prev) => {
        const next = new Map(prev);
        next.set(optKey, optimisticMedia);
        return next;
      });
    }
    setMessages((shown) => shown.some((row) => row.id === optKey) ? shown : [...shown, optimisticOutgoing(clientId, outgoing)]);
    setSendPinNonce((n) => n + 1);
    void run(async () => {
      latencyTrackerRef.current?.beginSubmit(clientId, target, originKey, chatVisible && isForegroundDocument());
      try {
        const result = await api<{ conversationId?: string; messageId?: string; taskId?: string }>("agents/input", {
          botId:target, text:content, clientId, attachments:attachmentIds,
          ...(topicMode && replyConversation ? {conversationId:replyConversation} : startsNewTopic ? {newConversation:true, sourceContext:{channel:"nexbot"}} : {}),
        });
        latencyTrackerRef.current?.bindTask(clientId, result.taskId);
        if (state?.bots.find((b) => b.id === target)?.external_platform) setExternalWait({ botId: target, messageId: result.messageId, at: Date.now() });
        if (destination.current === originKey) {
          if (startsNewTopic && !conversation && result.conversationId) openTopic(result.conversationId);
        }
        pendingSend.current = { botId: target, acceptedAfter: serial.current };
        setFiles(originKey, [], false);
        if (retries.current.get(originKey)?.id === clientId) retries.current.delete(originKey);
      } catch (error) {
        latencyTrackerRef.current?.cancelSubmit(clientId);
        pendingSend.current = undefined;
        setSendingBotId((id) => id === target ? undefined : id);
        setMessages((shown) => shown.filter((row) => row.id !== optKey));
        if (previewText && previousBotPreview) {
          const rollback = previousBotPreview;
          setState((current) => {
            if (!current) return current;
            const restored = revertBotLastMessagePreview(current.bots, target, previewAt, previewText, rollback);
            return restored === current.bots ? current : { ...current, bots: restored };
          });
        }
        if (optimisticMedia.length) {
          setOptimisticMediaById((prev) => {
            if (!prev.has(optKey)) return prev;
            const next = new Map(prev);
            next.delete(optKey);
            return next;
          });
        }
        const errorStatus = error && typeof error === "object" && "status" in error && typeof (error as { status?: unknown }).status === "number"
          ? (error as { status: number }).status
          : undefined;
        const definiteRejection = errorStatus !== undefined && errorStatus >= 400 && errorStatus < 500 && errorStatus !== 408 && errorStatus !== 429;
        if (definiteRejection && retries.current.get(originKey)?.id === clientId) retries.current.delete(originKey);
        if (draftRevision(originKey) === clearedRevision) {
          if (savedDraft) drafts.current.set(originKey, savedDraft);
          if (savedPastes.length) pasteDrafts.current.set(originKey, savedPastes);
          if (savedNotes.length) noteDrafts.current.set(originKey, savedNotes);
          if (destination.current === originKey) {
            setDraft(savedDraft);
            setPasteCards(savedPastes);
            setNotes(savedNotes);
            setQuote((current) => current ?? savedQuote);
          }
        }
        throw error;
      }
    });
  };
  useEffect(() => { setPhotoTrayOpen(false); }, [draftKey, page, replyJob]);
  const openPhotoPicker = () => {
    if (replyJob) {
      setError("回复后台任务时不能附带文件");
      return;
    }
    if (isAndroidPhotoTraySupported()) {
      if (!photoTrayOpen) composerRef.current?.blur();
      setPhotoTrayOpen((prev) => !prev);
      return;
    }
    imageInput.current?.click();
  };
  const attachPhotos = (files: File[]) => {
    if (replyJob) {
      setError("回复后台任务时不能附带文件");
      return;
    }
    return upload(files);
  };
  /** A reply to a background job: no attachments, the job gets it as input; the draft comes back to the originating conversation if Core refuses it and the composer was not repurposed. */
  const sendJobReply = (
    raw: string,
    savedDraft: string,
    savedPastes: PastedTextCard[],
    savedNotes: Note[],
    target: string,
    originKey: string,
    job: { id: string; title: string },
  ) => {
    if (!raw || attachments.length || pending.length) { setError("回复后台任务时不能附带文件"); return; }
    const retryKey = `job:${originKey}:${job.id}`, requestKey = `job:${job.id}:${raw}`;
    const existingRetry = retries.current.get(retryKey);
    const retryEntry = existingRetry && existingRetry.botId === target && existingRetry.text === requestKey
      ? existingRetry
      : { botId: target, text: requestKey, id: crypto.randomUUID() };
    retries.current.set(retryKey, retryEntry);
    const clientId = retryEntry.id;
    if (historyTarget.current) { historyTarget.current = undefined; scrolledTarget.current = ""; setFocusedMessage(""); loaded.current = undefined; }
    stickToBottom.current = true;
    setUnreadAnchor(undefined);
    setNewBelowCount(0);
    setShowScrollPill(false);
    drafts.current.delete(originKey);
    pasteDrafts.current.delete(originKey);
    noteDrafts.current.delete(originKey);
    replyJobDrafts.current.delete(originKey);
    const clearedRevision = bumpDraftRevision(originKey);
    if (destination.current === originKey) { setDraft(""); setPasteCards([]); setPastePreview(null); setNotes([]); setReplyJob(undefined); }
    setMessages((shown) => shown.some((row) => row.id === `optimistic:${clientId}`) ? shown : [...shown, { ...optimisticOutgoing(clientId, raw), job_id: job.id, job_title: job.title }]);
    setSendPinNonce((n) => n + 1);
    void run(async () => {
      try { await api("jobs/input", { jobId: job.id, text: raw, clientId }); if (retries.current.get(retryKey)?.id === clientId) retries.current.delete(retryKey); }
      catch (error) {
        setMessages((shown) => shown.filter((row) => row.id !== `optimistic:${clientId}`));
        if (draftRevision(originKey) === clearedRevision) {
          if (savedDraft) drafts.current.set(originKey, savedDraft);
          if (savedPastes.length) pasteDrafts.current.set(originKey, savedPastes);
          if (savedNotes.length) noteDrafts.current.set(originKey, savedNotes);
          replyJobDrafts.current.set(originKey, job);
          if (destination.current === originKey) {
            setDraft(savedDraft);
            setPasteCards(savedPastes);
            setNotes(savedNotes);
            setReplyJob(job);
          }
        }
        throw error;
      }
    });
  };
  // The chat's working state and its stop key follow the main chat only: background jobs, routines and delegated children have their own.
  const tasks = state?.tasks.filter((t) => t.bot_id === botId && t.origin === "owner" && !terminal.includes(str(t.status)) && (conversation ? topic?.activeTask?.id === t.id : Number(t.external_group) !== 1 && (!topicMode || !topics.some(item => item.activeTask?.id === t.id)))) ?? [];
  const scopedComputerTasks = state?.tasks
    ? (conversation
        ? state.tasks.filter((t) => (str(t.root_conversation_id) || str(t.conversation_id)) === conversation)
        : state.tasks.filter((t) => Number(t.external_group) !== 1))
    : [];
  const activeComputerTask = desktop?.platform !== "android" && isComputerPreviewSupported()
    ? findActiveComputerTask(scopedComputerTasks, state?.devices, conversation ? undefined : botId)
    : undefined;
  const botJobs = state?.jobs?.filter((job) => job.botId === botId) ?? [], openJobs = botJobs.filter(openJob), badgeJobs = openJobs.filter((job) => !job.externalGroup);
  const workspaceJobs = state?.jobs;
  const jobById = useMemo(() => new Map((workspaceJobs ?? []).map((job) => [job.id, job])), [workspaceJobs]);
  useEffect(() => {
    const previous = previousTask.current;
    previousTask.current = tasks[0] ? { botId, taskId: str(tasks[0].id) } : undefined;
    setSettledState("idle");
    if (!tasks.length && previous?.botId === botId) {
      const settled = state?.tasks.find((task) => task.id === previous.taskId && task.origin === "owner");
      if (settled?.status === "succeeded" || settled?.status === "failed") {
        setSettledState(settled.status === "succeeded" ? "done" : "failed");
        const timer = setTimeout(() => setSettledState("idle"), 2400);
        return () => clearTimeout(timer);
      }
    }
  }, [botId, tasks[0]?.id]);
  const matchesApprovalScope = (approval: RecordRow) => conversation
    ? (str(approval.root_conversation_id) || str(approval.conversation_id)) === conversation
    : Number(approval.external_group) !== 1;
  const decideApproval = (approval: RecordRow, decision: { allow: boolean; remember?: boolean; action?: "discuss" }) => {
    if (Number(approval.expires_at) > 0 && Number(approval.expires_at) <= Date.now()) return;
    setError("");
    waitingQueue.hideApproval(approval);
    if (decision.action === "discuss" && destination.current === draftKey) {
      composerRef.current?.focus({ preventScroll: true });
    }
    const payload = { id: approval.id, hash: approval.argument_hash, ...decision };
    const retryDelays = [600, 1500];
    void (async () => {
      let lastError: unknown;
      for (let attempt = 0; attempt <= retryDelays.length; attempt++) {
        try {
          await api("approvals", payload);
          void reload().catch(() => {});
          return;
        } catch (cause) {
          lastError = cause;
          const result = submitErrorResult(cause, true);
          if (result === "submitGone") {
            void reload().catch(() => {});
            return;
          }
          const status = cause && typeof cause === "object" && "status" in cause
            ? (cause as { status?: unknown }).status
            : undefined;
          const transient = result !== "submitUncertain"
            && (typeof status !== "number" || status === 0 || status === 408 || status === 429 || status >= 500);
          if (!transient) break;
          const delay = retryDelays[attempt];
          if (delay !== undefined) {
            await new Promise((resolve) => window.setTimeout(resolve, delay));
          }
        }
      }
      const finalResult = submitErrorResult(lastError, true);
      if (finalResult !== "submitUncertain") waitingQueue.unhideApproval(approval);
      setError(userErrorText(lastError, "审批操作失败，请重试"));
      void reload().catch(() => {});
    })();
  };
  const visibleApprovals = waitingQueue.approvals.filter((a) => a.tool_name !== "plan.propose" && matchesApprovalScope(a) && (conversation || a.bot_id === botId));
  const hasScopedApproval = waitingQueue.approvals.some((a) => matchesApprovalScope(a) && (conversation || a.bot_id === botId));
  const completedTaskIds = useMemo(
    () => new Set((state?.tasks ?? []).filter((task) => terminal.includes(str(task.status))).map((task) => str(task.id))),
    [state?.tasks],
  );
  const liveStreaming = withoutCommittedStreaming(
    messages,
    topicMode && !conversation ? streaming.filter(s => !topics.some(item => item.activeTask?.id === s.taskId)) : streaming,
    completedTaskIds,
  );
  const isExternalBot = Boolean(bot?.external_platform);
  const linkedDeviceId = isExternalBot ? str(bot?.external_linked_device_id) : "";
  const linkedDeviceOnline = Boolean(linkedDeviceId && state?.onlineDevices?.includes(linkedDeviceId));
  const externalWakeStatus = isExternalBot ? str(bot?.external_wake_status) : "";
  const externalWakeFailed = isExternalBot && externalWakeStatus === "failed";
  const externalWakeNotice = externalWakeFailed
    ? (str(bot?.external_wake_error) ? `唤醒失败：${str(bot?.external_wake_error)}` : "唤醒已失效，请重新绑定")
    : "";
  const externalWaitUntil = (() => {
    if (!connected || !isExternalBot || conversation || externalWakeFailed || externalWakeStatus === "disabled" || tasks.length > 0 || liveStreaming.length > 0) return 0;
    let lastTurn: RecordRow | undefined;
    for (let i = messages.length - 1; i >= 0; i--) {
      const row = messages[i];
      if (row.role === "user" || row.role === "assistant" || row.kind === "error") {
        lastTurn = row;
        break;
      }
    }
    if (lastTurn?.role !== "user") return 0;
    const lastId = str(lastTurn.id);
    const isOptimistic = lastId.startsWith("optimistic:");
    const matchedLocal = externalWait?.botId === botId && (isOptimistic || (Boolean(externalWait.messageId) && externalWait.messageId === lastId));
    const anchor = matchedLocal ? externalWait.at : (isOptimistic ? Date.now() : Number(lastTurn.created_at) || 0);
    return anchor > 0 ? anchor + EXTERNAL_REPLY_WAIT_MS : 0;
  })();
  const externalWaitRemaining = externalWaitUntil > 0 ? externalWaitUntil - Math.max(Date.now(), externalWaitNow) : 0;
  const externalPending = externalWaitRemaining > 0;
  useEffect(() => {
    if (externalWaitRemaining <= 0) return;
    const timer = window.setTimeout(() => setExternalWaitNow(Date.now()), externalWaitRemaining + 50);
    return () => window.clearTimeout(timer);
  }, [externalWaitUntil, externalWaitRemaining]);
  // A dropped link keeps the session mounted, but its avatars must stop moving.
  const online = connected && !linkDown;
  const avatarState = !online ? "offline" : tasks.length ? companionState(tasks[0], hasScopedApproval) : sendingBotId === botId || externalPending ? "thinking" : externalWakeFailed ? "failed" : settledState;
  const processing = connected && !liveStreaming.length && (sendingBotId === botId || externalPending || tasks.some((task) => ["queued", "running", "cancelling"].includes(str(task.status))));
  const syncScrollPill = useCallback((followingOverride?: boolean) => {
    const el = scroll.current;
    const following = followingOverride ?? stickToBottom.current;
    const distance = el ? Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight) : 0;
    setShowScrollPill((prev) => shouldShowScrollToBottom({
      following,
      distanceFromBottom: distance,
      hasMessages: messagesRef.current.length > 0,
      focused: !!historyTarget.current,
      currentlyShowing: prev,
    }));
  }, [stickToBottom]);
  const setFollowing = useCallback((next: boolean) => {
    if (next) transcriptScroll.pinToBottom("auto");
    else transcriptScroll.detach();
    if (next) setNewBelowCount(0);
    syncScrollPill(next);
  }, [syncScrollPill, transcriptScroll.detach, transcriptScroll.pinToBottom]);
  useLayoutEffect(() => {
    if (!chatInView || focusedMessage) return;
    transcriptScroll.applyLayout();
  }, [messages, liveStreaming.length, processing, chatInView, focusedMessage, transcriptScroll.applyLayout]);
  useLayoutEffect(() => {
    if (sendPinNonce > 0) transcriptScroll.pinToBottom("auto");
  }, [sendPinNonce, transcriptScroll.pinToBottom]);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const typing = event.target instanceof HTMLTextAreaElement || event.target instanceof HTMLInputElement;
      if (event.key === "PageUp" || ((event.key === "Home" || event.key === "ArrowUp") && !typing)) setFollowing(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [setFollowing]);
  useEffect(() => {
    const tailSeq = Number(rawMessages.at(-1)?.seq ?? 0);
    if (lastSeenTailSeq.current.key === draftKey && lastSeenTailSeq.current.seq > 0 && !stickToBottom.current && !historyTarget.current) {
      const added = rawMessages.filter((item) => Number(item.seq ?? 0) > lastSeenTailSeq.current.seq && item.role !== "user" && !str(item.source_key).startsWith("stock-history:")).length;
      if (added > 0) setNewBelowCount((count) => count + added);
    }
    if (tailSeq > 0 || lastSeenTailSeq.current.key !== draftKey) lastSeenTailSeq.current = { key: draftKey, seq: tailSeq };
  }, [rawMessages, draftKey]);
  useEffect(() => { syncScrollPill(); }, [messages, focusedMessage, syncScrollPill]);
  useLayoutEffect(() => {
    if (!unreadAnchor || unreadAnchor.key !== draftKey || focusedMessage || !chatInView) return;
    const anchorKey = `${chatEntrySeq}:${unreadAnchor.key}:${unreadAnchor.kind}:${unreadAnchor.id}`;
    if (scrolledUnreadKey.current === anchorKey) return;
    const container = scroll.current;
    const targetEl = container?.querySelector<HTMLElement>('[data-unread-target="true"]');
    if (!container || !targetEl) return;
    scrolledUnreadKey.current = anchorKey;
    const positionTarget = () => {
      const scroller = scroll.current;
      const el = scroller?.querySelector<HTMLElement>('[data-unread-target="true"]');
      if (!scroller || !el) return null;
      const scrollerRect = scroller.getBoundingClientRect();
      const targetRect = el.getBoundingClientRect();
      if (scrollerRect.height > 0 && targetRect.height > 0) {
        const maxTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
        const desiredTop = Math.min(maxTop, Math.max(0, scroller.scrollTop + (targetRect.top - scrollerRect.top) - 24));
        scroller.scrollTo({ top: desiredTop, behavior: "instant" });
      } else {
        el.scrollIntoView({ block: "start" });
      }
      const distance = Math.max(0, scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight);
      const atBottomNow = distance < BOTTOM_FOLLOW_THRESHOLD;
      stickToBottom.current = atBottomNow;
      syncScrollPill(atBottomNow);
      return scroller.scrollTop;
    };
    const placedTop = positionTarget();
    const raf = requestAnimationFrame(() => {
      if (placedTop !== null && scroll.current && Math.abs(scroll.current.scrollTop - placedTop) <= 1) positionTarget();
    });
    return () => cancelAnimationFrame(raf);
  }, [unreadAnchor, messages, chatInView, chatEntrySeq, draftKey, focusedMessage, syncScrollPill]);
  // Opening or returning to a chat with no unread messages jumps directly to the latest message.
  useLayoutEffect(() => {
    if (!chatInView || focusedMessage || unreadAnchor || !messages.length) return;
    const entry = unreadEntry.current;
    if (entry?.key === draftKey && entry.state === "pending") return;
    const bottomKey = `${chatEntrySeq}:${draftKey}`;
    if (scrolledBottomKey.current === bottomKey) return;
    const container = scroll.current;
    if (!container) return;
    scrolledBottomKey.current = bottomKey;
    stickToBottom.current = true;
    const scrollToEnd = () => {
      const scroller = scroll.current;
      if (!scroller || !stickToBottom.current) return;
      transcriptScroll.pinToBottom("auto");
      syncScrollPill(true);
    };
    scrollToEnd();
    const raf = requestAnimationFrame(scrollToEnd);
    return () => cancelAnimationFrame(raf);
  }, [chatInView, chatEntrySeq, draftKey, focusedMessage, unreadAnchor, messages, syncScrollPill, transcriptScroll.pinToBottom]);
  const descendantTasks = new Set(tasks.map((task) => task.id));
  for (let depth = 0; depth < 3; depth++) for (const link of state?.delegations ?? []) if (descendantTasks.has(link.parent_task_id)) descendantTasks.add(link.child_task_id);
  const visibleApprovalIds = new Set(visibleApprovals.map((a) => str(a.id)));
  const waitingPeers = waitingQueue.approvals.filter((approval) =>
    approval.bot_id !== botId
    && !visibleApprovalIds.has(str(approval.id))
    && Number(approval.external_group) !== 1
    && descendantTasks.has(approval.task_id)
    && matchesApprovalScope(approval),
  );
  const peers = state?.bots.filter((b) => b.id !== botId) ?? [];
  useEffect(()=>{
    if(!focusedMessage||scrolledTarget.current===focusedMessage)return;
    const message=scroll.current?.querySelector<HTMLElement>('[data-search-match="true"]');
    if(message){message.scrollIntoView({block:'center'});scrolledTarget.current=focusedMessage;}
  },[focusedMessage,messages,page]);
  const latestMessages=useCallback(()=>{historyTarget.current=undefined;scrolledTarget.current='';scrolledBottomKey.current='';setFocusedMessage('');setUnreadAnchor(undefined);setNewBelowCount(0);loaded.current=undefined;stickToBottom.current=true;setShowScrollPill(false);setMessages([]);setHistoryLoading(true);setChatEntrySeq((value) => value + 1);void reload().catch((e:Error)=>{setError(userErrorText(e));setHistoryLoading(false);});}, [reload]);
  const openSearchResult = useEventCallback((match: ConversationMatch) => {
    guardLibraryLeave(() => {
      const commit = () => {
        setTopicId(undefined);
        ++serial.current;
        historyTarget.current={botId:match.botId,id:match.id};scrolledTarget.current='';setFocusedMessage(match.id);setUnreadAnchor(undefined);setNewBelowCount(0);loaded.current=undefined;stickToBottom.current=false;
        setMessages([]);clearStreaming();setHistoryLoading(true);setError('');changePage('agent');setSidebarOpen(false);
        if(selected.current===match.botId && !conversation && !directoryOnly.current)void reload().catch((e:Error)=>{setError(userErrorText(e));setHistoryLoading(false);});
        else setBotId(match.botId);
      };
      if (isMobile && (sidebarOpenRef.current || pageRef.current !== "agent")) pageMove("push", commit);
      else commit();
    });
  });
  const closeDialog = useCallback(() => { setDeviceActionError(null); setExternalDeviceMenu(null); setExternalBotLaunch(null); setDialog(null); }, []);
  useEffect(() => {
    setExternalDeviceMenu(null);
  }, [page, showingAgentWorkspace]);
  useEffect(() => {
    if (deviceActionError?.kind !== "wake") return;
    if (!state?.onlineDevices?.includes(deviceActionError.deviceId)) return;
    const staleMsg = deviceActionError.message;
    setDeviceActionError(null);
    setError((current) => current === staleMsg ? "" : current);
  }, [deviceActionError, state?.onlineDevices]);
  const wakeExternalDeviceById = useCallback(async (deviceId: string) => {
    if (!deviceId || deviceActionBusy) return;
    setDeviceActionBusy(true);
    setDeviceActionError(null);
    setError("");
    try {
      const res = await api<{ ok?: boolean; detail?: string; online?: boolean }>("external-bots/wake", {
        deviceId,
        waitOnlineMs: 60_000,
      });
      await reload();
      if (res && res.ok === false && !res.online) {
        const msg = res.detail || "唤醒失败";
        setDeviceActionError({ kind: "wake", deviceId, message: msg });
        setError(msg);
      }
    } catch (e) {
      await reload().catch(() => {});
      const msg = userErrorText(e, "唤醒失败");
      setDeviceActionError({ kind: "wake", deviceId, message: msg });
      setError(msg);
    } finally {
      setDeviceActionBusy(false);
    }
  }, [deviceActionBusy, reload]);
  const sleepExternalDeviceById = useCallback(async (deviceId: string) => {
    if (!deviceId || deviceActionBusy) return;
    setDeviceActionBusy(true);
    setDeviceActionError(null);
    setError("");
    try {
      await api("external-bots/sleep", { deviceId });
      await reload();
    } catch (e) {
      const msg = userErrorText(e, "休眠失败");
      setDeviceActionError({ kind: "sleep", deviceId, message: msg });
      setError(msg);
    } finally {
      setDeviceActionBusy(false);
    }
  }, [deviceActionBusy, reload]);
  const wakeLinkedDevice = useCallback(() => wakeExternalDeviceById(linkedDeviceId), [wakeExternalDeviceById, linkedDeviceId]);
  const sleepLinkedDevice = useCallback(() => sleepExternalDeviceById(linkedDeviceId), [sleepExternalDeviceById, linkedDeviceId]);
  const closeExternalDeviceMenu = useCallback(() => {
    setExternalDeviceMenu(null);
  }, []);
  const openExternalDeviceMenu = useCallback((targetBotId: string, anchor: HTMLElement, allowAvatarEdit = false) => {
    const target = state?.bots.find((entry) => entry.id === targetBotId);
    if (!target?.external_linked_device_id && !target?.external_platform) return;
    setDeviceActionError(null);
    setExternalDeviceMenu((current) =>
      current?.botId === targetBotId && current.anchor === anchor
        ? null
        : { botId: targetBotId, anchor, allowAvatarEdit },
    );
  }, [state?.bots]);
  const select = useCallback((target: string) => {
    guardLibraryLeave(() => {
      const hadHistoryTarget = !!historyTarget.current;
      const bot = botsRef.current.find(row => row.id === target);
      const latest = isMobile && bot && bot.chat_mode !== "topics" && !Number(bot.topic_count);
      setTopicId(undefined);
      if (latest) requestLatestEntry(target);
      else if (hadHistoryTarget && target === selected.current) latestMessages();
      historyTarget.current = undefined;
      scrolledTarget.current = "";
      setFocusedMessage("");
      if (!latest && target === selected.current && !hadHistoryTarget && !conversation && pageRef.current === "agent" && !jobView) {
        armChatEntry(target, undefined, target);
      }
      setJobView(undefined);
      setBotId(target);
      if (isMobile && (sidebarOpenRef.current || pageRef.current !== "agent")) pageMove("push", () => { changePage("agent"); setSidebarOpen(false); });
      else { changePage("agent"); setSidebarOpen(false); }
      setExternalDeviceMenu(null);
      setError("");
    });
  }, [latestMessages, conversation, jobView, armChatEntry, guardLibraryLeave, isMobile, requestLatestEntry]);
  const assistantAction = useCallback((id: string, action: "reset_memory" | "delete") => setDialog(<AssistantActionDialog botId={id} action={action} updated={reload} close={closeDialog}/>), [reload, closeDialog]);
  const editAvatar = () => { if (bot && state) setDialog(<AvatarPicker bot={bot} firstId={firstCreatedBotId(state.bots)} onChange={async () => { await reload(); }} close={closeDialog}/>); };
  const editBot = (existing?: RecordRow) => existing ? setDialog(<Editor title="助手身份" onClose={closeDialog} fields={[{ name: "name", label: "名字", value: str(existing?.name), required: true }, { name: "instructions", label: "补充身份、职责与沟通方式（选填）", value: str(existing?.instructions), multiline: true, hint: "名字也是身份的一部分，留空也可以。修改后，其他助手会自动获取最新资料。" }]} onSubmit={(data) => run(async () => { await api("bots/update", { ...data, id: existing.id, version: existing.version }); closeDialog(); })}/>)
    : setDialog("create-bot");
  const openMemoryUpdate = (notice: MemoryUpdateNotice) => {
    const dismiss = () => setMemoryNotice((current) => (current?.id === notice.id ? null : current));
    setDialog(
      <MemoryUpdateDetail
        key={`${notice.id}:${notice.fromVersion}:${notice.toVersion}`}
        notice={notice}
        onClose={() => { dismiss(); closeDialog(); }}
        onEdit={(doc) => {
          dismiss();
          editMemory({ id: doc.id, title: doc.title, content: doc.content, scope: doc.scope, bot_id: doc.botId, version: doc.version });
        }}
      />,
    );
  };
  const editMemory = (existing?: RecordRow) => setDialog(<Editor title={existing ? "编辑记忆" : "添加记忆"} onClose={closeDialog} fields={[{ name: "title", label: "标题", value: str(existing?.title), required: true }, { name: "content", label: "记忆内容", value: str(existing?.content), multiline: true, required: true }, { name: "scope", label: "可见范围", value: str(existing?.scope) || "bot", choices: [{ value: "bot", label: `仅 ${bot?.name}` }, { value: "workspace", label: "与所有助手共享" }] }]} onSubmit={(data) => run(async () => { await api("memory", { ...data, botId: existing?.bot_id ?? botId, documentId: existing?.id, expectedVersion: existing?.version ?? 0 }); closeDialog(); })}/>);
  const viewRoutine = (routine: RecordRow) => setDialog(<RoutineDetail routine={routine} latest={state?.occurrences.find((o) => o.routine_id === routine.id)} close={closeDialog} showResult={(id) => openOccurrence(id)} disable={async () => { await api("routines/toggle", { id: routine.id, version: routine.version, enabled: false }); await reload(); closeDialog(); }} remove={async () => { await api("routines/delete", { id: routine.id, version: routine.version }); await reload(); closeDialog(); }}/>);
  const openOccurrence = (id: string) => setDialog(<RoutineOccurrenceDetail key={id} id={id} close={closeDialog} renderContent={(value, pending) => <RichText value={value} pending={pending}/>}/>);
  // A job opens as its own conversation in place of the main chat; on a narrow window the profile drawer closes for it.
  const openJobDetail = useCallback((id: string) => { setJobView(id); if (!wide) setDetail(false); }, [wide]);
  const reviseTodo = useCallback((item: TodoVersion) => {
    setDialog(<Editor title="继续修改" onClose={closeDialog} fields={[{ name: "feedback", label: "告诉 AI 要调整什么", multiline: true, required: true }]}
      onSubmit={data => run(async () => {
        const feedback = data.feedback.trim();
        if (!feedback) throw new Error("请填写修改要求");
        if (supportsTodos) {
          if (!await todoCache.action(item, "start", feedback)) throw new Error(todoCache.snapshot().error || "请稍后重试");
        } else {
          await api("todos/action", { ...item, action: "start", clientId: crypto.randomUUID(), feedback });
        }
        closeDialog();
      })}/>);
  }, [todoCache, closeDialog, supportsTodos, run]);
  // The card's acceptance and revision are the todo panel's own versioned actions.
  const jobActions = useMemo<JobCardActions>(() => ({
    open: openJobDetail,
    reply: (job) => {
      const targetKey = destination.current;
      const nextReply = { id: job.id, title: job.title };
      bumpDraftRevision(targetKey);
      replyJobDrafts.current.set(targetKey, nextReply);
      setQuote(undefined);
      setReplyJob(nextReply);
      composerRef.current?.focus();
    },
    // A failed job runs a new round in its own conversation when it gets input.
    retry: (job) => void run(() => api("jobs/input", { jobId: job.id, text: "再试一次", clientId: crypto.randomUUID(), ...(job.version == null ? {} : { taskId: job.taskId, version: job.version }) })),
    accept: (job) => void run(() => api("todos/action", { id: job.todoId, version: job.todoVersion, action: "complete" })),
    revise: (job) => { if (job.todoId && job.todoVersion != null) reviseTodo({ id: job.todoId, version: job.todoVersion }); },
  }), [openJobDetail, run, reviseTodo]);
  const bots = state?.bots;
  const showingChat = page === "agent" && !!bot && !jobView;
  const [messageSelection, setMessageSelection] = useState<Set<string> | null>(null);
  const [inlineInputFocused, setInlineInputFocused] = useState(false);
  const inlineInputBlurTimer = useRef<number | undefined>(undefined);
  const [chatGallery, setChatGallery] = useState<{ items: LightboxImageItem[]; index: number } | null>(null);
  const { active: actionMessage, toggle: toggleActions } = useMessageActions(draftKey, !!messageSelection || !showingChat);
  useEffect(() => {
    setMessageSelection(null);
    setChatGallery(null);
    setInlineInputFocused(false);
    if (inlineInputBlurTimer.current !== undefined) {
      window.clearTimeout(inlineInputBlurTimer.current);
      inlineInputBlurTimer.current = undefined;
    }
  }, [draftKey, showingChat]);
  useEffect(() => () => {
    if (inlineInputBlurTimer.current !== undefined) {
      window.clearTimeout(inlineInputBlurTimer.current);
      inlineInputBlurTimer.current = undefined;
    }
  }, []);
  const keepInlineFieldVisible = useCallback(() => {
    const container = scroll.current;
    const active = document.activeElement;
    if (!container || !(active instanceof HTMLElement) || !container.contains(active) || !isTextInput(active)) return;
    const target = active.closest<HTMLElement>(".secret-field") ?? active;
    if (typeof target.scrollIntoView === "function") {
      target.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  }, []);
  const handleTranscriptFocusCapture = useCallback((event: ReactFocusEvent<HTMLDivElement>) => {
    const target = event.target instanceof Element ? event.target : null;
    if (!isTextInput(target)) return;
    if (inlineInputBlurTimer.current !== undefined) {
      window.clearTimeout(inlineInputBlurTimer.current);
      inlineInputBlurTimer.current = undefined;
    }
    transcriptScroll.detach();
    setInlineInputFocused(true);
    requestAnimationFrame(() => keepInlineFieldVisible());
  }, [keepInlineFieldVisible, transcriptScroll.detach]);
  const handleTranscriptBlurCapture = useCallback((event: ReactFocusEvent<HTMLDivElement>) => {
    if (inlineInputBlurTimer.current !== undefined) {
      window.clearTimeout(inlineInputBlurTimer.current);
      inlineInputBlurTimer.current = undefined;
    }
    const related = event.relatedTarget instanceof Element ? event.relatedTarget : null;
    const container = scroll.current;
    if (related && container?.contains(related)) {
      if (isTextInput(related)) return;
      if (related.closest(".secret-card")) {
        // Keep composer hidden briefly while a card button (save/cancel/eye) finishes its tap without shifting layout.
        inlineInputBlurTimer.current = window.setTimeout(() => {
          inlineInputBlurTimer.current = undefined;
          const active = document.activeElement;
          if (!container || !(active instanceof Element) || !container.contains(active) || !isTextInput(active)) {
            setInlineInputFocused(false);
          }
        }, 180);
        return;
      }
    }
    requestAnimationFrame(() => {
      const currentContainer = scroll.current;
      const active = document.activeElement;
      if (!currentContainer || !(active instanceof Element) || !currentContainer.contains(active) || !isTextInput(active)) {
        setInlineInputFocused(false);
      }
    });
  }, []);
  useEffect(() => {
    if (!inlineInputFocused) return;
    const onResize = () => requestAnimationFrame(() => keepInlineFieldVisible());
    window.addEventListener("resize", onResize);
    window.visualViewport?.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("resize", onResize);
      window.visualViewport?.removeEventListener("resize", onResize);
    };
  }, [inlineInputFocused, keepInlineFieldVisible]);
  useEffect(() => {
    if (!inlineInputFocused) return;
    const container = scroll.current;
    const active = document.activeElement;
    if (!container || !(active instanceof Element) || !container.contains(active) || (!isTextInput(active) && !active.closest(".secret-card"))) {
      setInlineInputFocused(false);
    }
  }, [inlineInputFocused, messages]);
  const toggleSelected = useCallback((id: string) => setMessageSelection(current => {
    const next = new Set(current);
    if (next.has(id)) next.delete(id); else next.add(id);
    return next;
  }), []);

  // PC in-session fuzzy search (Ctrl+F on Windows/Linux, Command+F on macOS)
  const [chatFindOpen, setChatFindOpen] = useState(false);
  const [chatFindQuery, setChatFindQuery] = useState("");
  const [chatFindFocusNonce, setChatFindFocusNonce] = useState(0);
  const [chatFindSelectedId, setChatFindSelectedId] = useState<string | null>(null);
  const [chatFindNavNonce, setChatFindNavNonce] = useState(0);
  const [chatFindLoadingOlder, setChatFindLoadingOlder] = useState(false);
  const lastChatFindScrollRef = useRef<{ id: string | null; nav: number; query: string }>({ id: null, nav: -1, query: "" });

  const closeChatFind = useCallback(() => {
    setChatFindOpen(false);
    setChatFindQuery("");
    setChatFindSelectedId(null);
    clearTranscriptHighlights();
  }, []);

  useEffect(() => {
    closeChatFind();
  }, [draftKey, showingChat, closeChatFind]);

  useEffect(() => () => clearTranscriptHighlights(), []);

  useSessionFindShortcut(showingChat, (selected) => {
    if (selected) setChatFindQuery(selected);
    setChatFindOpen(true);
    setChatFindFocusNonce((n) => n + 1);
  });

  useEffect(() => {
    if (!chatFindOpen) return;
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      closeChatFind();
    };
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, [chatFindOpen, closeChatFind]);

  const chatSearchEntries = useMemo<SearchableEntry[]>(() => {
    if (!chatFindOpen || !chatFindQuery.trim()) return [];
    const entries: SearchableEntry[] = [];
    for (const m of messages) {
      const id = str(m.id);
      if (!id) continue;
      const text = m.kind === "finance-topic"
        ? [str(m.title), str(m.summary), str(m.content)].filter(Boolean).join("\n")
        : parseMessageMedia(str(m.content)).text || str(m.content);
      if (text.trim()) entries.push({ id, text });
    }
    return entries;
  }, [chatFindOpen, chatFindQuery, messages]);

  const chatFindMatches = useMemo(
    () => (chatFindOpen ? searchTranscriptEntries(chatSearchEntries, chatFindQuery) : []),
    [chatFindOpen, chatSearchEntries, chatFindQuery],
  );
  const chatFindMatchedIds = useMemo(() => new Set(chatFindMatches.map((m) => m.id)), [chatFindMatches]);
  const chatFindIndex = useMemo(() => {
    if (!chatFindMatches.length) return 0;
    if (chatFindSelectedId) {
      const existing = chatFindMatches.findIndex((m) => m.id === chatFindSelectedId);
      if (existing >= 0) return existing;
    }
    return chatFindMatches.length - 1;
  }, [chatFindMatches, chatFindSelectedId]);
  const activeChatFindMatch = chatFindMatches[chatFindIndex] ?? null;

  const stepChatFind = useCallback((dir: 1 | -1) => {
    if (!chatFindMatches.length) return;
    const nextIndex = (chatFindIndex + dir + chatFindMatches.length) % chatFindMatches.length;
    setChatFindSelectedId(chatFindMatches[nextIndex]!.id);
    setChatFindNavNonce((n) => n + 1);
  }, [chatFindMatches, chatFindIndex]);

  useEffect(() => {
    if (!showingChat || !chatFindOpen || !chatFindQuery.trim() || !chatFindMatches.length) {
      clearTranscriptHighlights();
      lastChatFindScrollRef.current = { id: null, nav: -1, query: "" };
      return;
    }
    const activeId = activeChatFindMatch?.id ?? null;
    const raf = requestAnimationFrame(() => {
      const scroller = scroll.current;
      if (!scroller) return;
      let activeEl: HTMLElement | null = null;
      if (activeId) {
        for (const el of scroller.querySelectorAll<HTMLElement>("[data-find-id]")) {
          if (el.dataset.findId === activeId) { activeEl = el; break; }
        }
      }
      const anchor = applyTranscriptHighlights(scroller, chatFindMatchedIds, activeId, chatFindQuery);
      const last = lastChatFindScrollRef.current;
      if (activeId && (last.id !== activeId || last.nav !== chatFindNavNonce || last.query !== chatFindQuery)) {
        lastChatFindScrollRef.current = { id: activeId, nav: chatFindNavNonce, query: chatFindQuery };
        setFollowing(false);
        (anchor ?? activeEl)?.scrollIntoView?.({ behavior: "smooth", block: "center" });
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [showingChat, chatFindOpen, chatFindQuery, chatFindMatches, chatFindMatchedIds, activeChatFindMatch, chatFindNavNonce, setFollowing]);

  const handleSecretChanged = useCallback(() => {
    setInlineInputFocused(false);
    void reload(true);
  }, [reload]);
  const galleryDataRef = useRef({ messages, optimisticMediaById, deleteMessageImage });
  galleryDataRef.current = { messages, optimisticMediaById, deleteMessageImage };
  const chatGalleryController = useMemo<ImageGalleryController>(() => ({
    openImage({ messageKey, image, source }) {
      const { messages: currentMessages, optimisticMediaById: optMap, deleteMessageImage: del } = galleryDataRef.current;
      const items: LightboxImageItem[] = [];
      let matchIndex = -1;
      for (const m of currentMessages) {
        if (m.kind === "finance-topic" || (m as { secret?: unknown }).secret) continue;
        const msgId = str(m.id);
        const jobId = str(m.job_id);
        if (jobId && str(m.source_key).startsWith("job-start:")) continue;
        if (str(m.cli_session_key) && str(m.source_key).startsWith("cli-dispatch")) continue;
        const direction = str(m.a2a_direction);
        if (direction === "sent" || direction === "returned" || direction === "received" || (direction === "replied" && m.role === "assistant")) continue;
        const isJobReport = !!(jobId && m.job_state);
        const parsed = isJobReport
          ? parseMessageMedia(str(m.content).replace(/^后台任务「[^\n]*」\n?/, ""))
          : parseMessageMedia(str(m.content), false, m.role === "user");
        const opt = isJobReport ? undefined : optMap.get(msgId);
        const rowImages = opt?.length ? [...opt, ...parsed.images] : parsed.images;
        for (const item of rowImages) {
          if (item.kind === "video") continue;
          const itemKey = `${msgId}:${item.id}`;
          const isClicked = (messageKey ? msgId === messageKey : true) && item.id === image.id;
          if (isClicked && matchIndex < 0) matchIndex = items.length;
          items.push(toLightboxImageItem(item, {
            key: itemKey,
            src: isClicked ? source : undefined,
            onDelete: msgId.startsWith("optimistic:") ? undefined : () => del(msgId, item),
          }));
        }
      }
      if (!items.length) {
        items.push(toLightboxImageItem(image, {
          key: `${messageKey ?? ""}:${image.id}`,
          src: source,
          onDelete: messageKey && !messageKey.startsWith("optimistic:") ? () => del(messageKey, image) : undefined,
        }));
        matchIndex = 0;
      } else if (matchIndex < 0) {
        matchIndex = Math.max(0, items.findIndex((item) => item.key?.endsWith(`:${image.id}`)));
      }
      setChatGallery({ items, index: matchIndex });
    },
  }), []);
  const handleQuoteMessage = useCallback((message: RecordRow, excerpt?: string) => {
    const targetKey = destination.current;
    const currentBots = botsRef.current, currentBot = currentBots.find((entry) => entry.id === selected.current);
    const author = senderLabel(message, currentBot, currentBots);
    const parsed = excerpt === undefined ? parseMessageMedia(str(message.content)) : undefined;
    const text = excerpt ?? (parsed?.text || (parsed?.images.length ? "图片" : ""));
    bumpDraftRevision(targetKey);
    replyJobDrafts.current.delete(targetKey);
    setReplyJob(undefined);
    setQuote({ author, text, isSelection: excerpt !== undefined });
    composerRef.current?.focus();
  }, []);
  // Stay on the current page until the lazy Agent workspace can be drawn. On a phone it then slides in;
  // going anywhere else meanwhile, even there and back, drops the request.
  const agentPageRequest = useRef(0);
  useLayoutEffect(() => () => { agentPageRequest.current += 1; }, [page, sidebarOpen, botId]);
  const openAgentPage = useCallback((update: () => void) => {
    const request = ++agentPageRequest.current;
    if (wide) { startTransition(update); return; }
    if (agentWorkspaceReady) { pageMove("push", update); return; }
    const moves = pageMoveCount();
    const show = () => {
      if (request === agentPageRequest.current && moves === pageMoveCount()) pageMove("push", update);
    };
    void loadAgentWorkspace().then(show, show);
  }, [wide]);
  const openCliSession = useCallback((key: CliSessionKey) => {
    if (!agentSection) return;
    guardLibraryLeave(() => openAgentPage(() => {
      setCliSessionTarget((prev) => ({ key, nonce: (prev?.nonce ?? 0) + 1 }));
      changePage("cli");
      setSidebarOpen(false);
    }));
  }, [guardLibraryLeave, openAgentPage]);

  const placedDispatches = useMemo(() => new Set(messages.filter((m) => m.cli_dispatch_event === "start").map((m) => str(m.cli_dispatch_id))), [messages]);
  const openHere = useMemo(() => openCollaborations(collaborations.list, botId), [collaborations.list, botId]);
  const [collabFocus, setCollabFocus] = useState<{ id: string; member: string; opener?: HTMLElement | null }>();
  const [keeping, setKeeping] = useState<Job>();
  const [splitFocus, setSplitFocus] = useState<{ split: JobSplit; jobId: string; opener?: HTMLElement | null }>();
  useEffect(() => { setCollabFocus(undefined); }, [botId, page]);
  useEffect(() => { setSplitFocus(undefined); }, [botId, page, conversation]);
  const collabItem = collabFocus ? collaborations.byId.get(collabFocus.id) : undefined;
  const jobSplitStore = useMemo<JobSplitStore>(() => ({
    focus: splitFocus && { splitId: splitFocus.split.id, jobId: splitFocus.jobId },
    open: (split, jobId, opener) => { setCollabFocus(undefined); setSplitFocus({ split, jobId, opener }); },
    stop: async (split) => { await api("jobs/split/stop", { splitId: split.id }); await reload(true); },
  }), [splitFocus, reload]);
  // The panel follows its message: it knows the parts after they left the workspace's recent jobs, and when it is gone
  // from the chat on screen (another topic, or forgotten) nothing of it stays open.
  const splitItem = splitFocus && (messages.find((m) => (m as { split?: JobSplit }).split?.id === splitFocus.split.id) as { split?: JobSplit } | undefined)?.split;
  const reloadCollaborations = collaborations.reload;
  const collaborationStore = useMemo<CollaborationStore>(() => ({
    byId: collaborations.byId, placed: placedDispatches,
    open: (id, member, opener) => { setSplitFocus(undefined); setCollabFocus({ id, member, opener }); },
    answer: async (request, decision, answers) => {
      await answerCollaboration(request, decision, answers);
      waitingQueueRef.current.workspaceChanged(true);
      reloadCollaborations();
    },
    decide: async (decision) => {
      try {
        await decideCollaboration(decision);
        waitingQueueRef.current.workspaceChanged(true);
        reloadCollaborations();
      } catch (failure) {
        if (isDecisionConflict(failure)) {
          waitingQueueRef.current.workspaceChanged(true);
          reloadCollaborations();
        }
        throw failure;
      }
    },
    reload: reloadCollaborations,
    stop: async (id) => { await stopCollaboration(id); reloadCollaborations(); },
    reply: (item) => {
      bumpDraftRevision(destination.current);
      setQuote({ author: str(botsRef.current.find((entry) => entry.id === item.botId)?.name), text: (item.endedAt === null && item.question) || item.title, isSelection: false });
      composerRef.current?.focus();
    },
    openSession: (key) => openCliSession(key as CliSessionKey),
    openRequest: wide ? undefined : (request, opener) => waitingQueueRef.current.openRequestItem(request, opener),
  }), [collaborations.byId, placedDispatches, reloadCollaborations, openCliSession, wide]);

  // Composer-only changes, including a model choice, can reuse the history subtree.
  // A finished plan sits right before the first reply of its task; open ones follow the transcript.
  const botPlans = useMemo(() => (state?.plans ?? []).filter((plan) => plan.botId === botId), [state?.plans, botId]);
  const livePlans = (conversation ? (state?.plans ?? []) : botPlans).filter((plan) => {
    if (plan.status !== "waiting" && plan.status !== "running") return false;
    const planTask = state?.tasks.find((t) => str(t.id) === plan.taskId);
    const planApproval = plan.approvalId ? waitingQueue.approvals.find((a) => str(a.id) === plan.approvalId) : undefined;
    if (plan.status === "waiting" && plan.approvalId && !planApproval) return false;
    if (conversation) {
      if (planApproval) return (str(planApproval.root_conversation_id) || str(planApproval.conversation_id)) === conversation;
      if (planTask) return (str(planTask.root_conversation_id) || str(planTask.conversation_id)) === conversation || topic?.activeTask?.id === plan.taskId;
      return plan.botId === botId;
    }
    if (planApproval && Number(planApproval.external_group) === 1) return false;
    if (planTask && Number(planTask.external_group) === 1) return false;
    return true;
  });
  const historyRows = useMemo(() => {
    if (!showingChat || !bots) return null;
    const ended = new Map(botPlans.filter((plan) => plan.status !== "waiting" && plan.status !== "running").map((plan) => [plan.taskId, plan]));
    const placed = new Set<string>();
    return messages.map((m, idx) => {
      const taskPlan = m.role === "assistant" && m.task_id ? ended.get(str(m.task_id)) : undefined;
      let planRow: ReactNode = null;
      if (taskPlan && !placed.has(taskPlan.taskId)) {
        placed.add(taskPlan.taskId);
        planRow = <NexBotPlan plan={taskPlan} onError={setError}/>;
      }
      const prev = messages[idx - 1], next = messages[idx + 1], curDay = formatDay(m.created_at);
      const prevDay = prev ? formatDay(prev.created_at) : "";
      const joined = sameGroup(prev, m) && prevDay === curDay, ends = !(next && sameGroup(m, next) && formatDay(next.created_at) === curDay);
      const msgId = str(m.id);
      const isUnreadTarget = !!unreadAnchor && unreadAnchor.key === draftKey && msgId === unreadAnchor.id && (unreadAnchor.kind === "topic") === (m.kind === "finance-topic");
      const isFindHit = chatFindOpen && chatFindMatchedIds.has(msgId);
      const isFindActive = chatFindOpen && activeChatFindMatch?.id === msgId;
      return <div key={transcriptMessageKey(m)} data-find-id={msgId || undefined} data-find-hit={isFindHit ? "1" : undefined} data-find-active={isFindActive ? "1" : undefined} data-search-match={m.id===focusedMessage?"true":undefined} data-unread-target={isUnreadTarget?"true":undefined} className={m.id===focusedMessage?"search-message-target":undefined}>
        {curDay && curDay !== prevDay ? <div className="day-divider"><span>{curDay}</span></div> : null}
        {isUnreadTarget && m.kind !== "finance-topic" ? <div className="unread-divider" role="separator" aria-label="以下为未读消息"><span>以下为未读消息</span></div> : null}
        {planRow}
        {m.kind === "finance-topic" ? <TopicBubble row={m} open={() => openTopic(str(m.id))}/> : <SelectableMessage disabled={str(m.id).startsWith("optimistic:")} id={str(m.id)} selection={messageSelection} toggle={toggleSelected}><AgentMessage onLibrarySettings={openLibrarySettings} todoNavigation={todoNavigation} message={m} actionsOpen={actionMessage === msgId} toggleActions={toggleActions} optimisticImages={optimisticMediaById.get(str(m.id))} hasJobReply={(lastJobReply.get(str(m.job_id)) ?? -1) > idx} bot={bot} bots={bots} jobs={jobById} jobActions={jobActions} onOpenCliSession={agentSection ? openCliSession : undefined} onAvatarClick={(linkedDeviceId || isExternalBot) ? (anchor) => openExternalDeviceMenu(botId, anchor, false) : undefined} busy={busy} select={select} copiedId={copiedId} joined={joined} groupEnd={ends} onCopy={copyText} onPreviewFile={openFilePreview} onDeleteImage={deleteMessageImage} onDetach={transcriptScroll.detach} onQuote={handleQuoteMessage} onSecretChanged={handleSecretChanged} onOpenSecretVault={openSecretsVault} references={referenceActions} askActions={askActions} askAnswer={Array.isArray(m.asks) && m.asks.length ? (messages.slice(idx + 1).find((row) => row.role === "user")?.content as string | undefined) ?? null : null} notes={notes} onNotes={updateNotes} disableAnnotations={Boolean(messageSelection)}/></SelectableMessage>}
      </div>;
    });
  }, [showingChat, todoNavigation, messageSelection, toggleSelected, actionMessage, toggleActions, bots, bot, botId, linkedDeviceId, isExternalBot, openExternalDeviceMenu, messages, optimisticMediaById, lastJobReply, focusedMessage, unreadAnchor, jobById, jobActions, openCliSession, busy, copiedId, select, openTopic, copyText, openFilePreview, deleteMessageImage, transcriptScroll.detach, handleQuoteMessage, handleSecretChanged, openSecretsVault, chatFindOpen, chatFindMatchedIds, activeChatFindMatch?.id, botPlans, askActions, notes, updateNotes]);
  const loadOlder = async () => {
    const snapshot = loaded.current;
    if (!snapshot?.messages.length) return;
    type HistoryPage = Pick<HistoryFeed, "messages" | "sync" | "hasOlder">;
    const first = snapshot.messages[0], before = Number(first.seq);
    const scope = localCacheScope(), key = `history:${draftKey}:before:${before}`;
    if (historyPageRequest.current === key) return;
    historyPageRequest.current = key;
    let cached: HistoryPage | undefined;
    let result: HistoryPage;
    try {
      cached = await readLocalCache<HistoryPage>(scope, key);
      result = cached ?? await api<HistoryPage>(historyWindowPath(snapshot.botId, conversation, { before, at: Number(first.created_at ?? 0) }));
    } finally {
      if (historyPageRequest.current === key) historyPageRequest.current = undefined;
    }
    const current = loaded.current;
    if (destination.current !== draftKey || !current || current.botId !== snapshot.botId || !sameDurableHistory(current.sync, result.sync) || (!cached && current.sync.bootId !== result.sync.bootId)) return;
    if (!cached) queueLocalCache(scope, key, { messages: result.messages, sync: result.sync, hasOlder: result.hasOlder });
    const olderEnd = !(result.hasOlder ?? result.messages.length >= 40);
    if (olderEnd) setOlderEnd(true);
    const merged = [...result.messages, ...current.messages.filter((m) => !result.messages.some((old) => old.id === m.id))];
    const window = { ...current, messages: merged, olderEnd };
    loaded.current = window;
    if (!historyTarget.current) rememberHistory(window);
    transcriptScroll.capturePrependAnchor();
    setMessages((shown) => withPendingOptimistic(merged, shown));
  };
  const agentCreateRef = useRef<(() => void) | null>(null);
  const agentSearchRef = useRef<(() => void) | null>(null);
  const signOut = useCallback(() => { void logout().catch(() => setError("退出登录未完成，请重试")); }, [logout]);
  const userDisplayName = state?.userProfile?.nickname || accountStatus?.account?.displayName || "NexorAI 用户";
  const userNicknameQuota = state?.userProfile?.quota ?? accountStatus?.account?.nicknameQuota;
  const handleUpdateNickname = useMemo(() => updateNickname
    ? async (nickname: string) => {
        const profile = await updateNickname(nickname);
        setState((current) => current ? { ...current, userProfile: profile } : current);
        return profile;
      }
    : undefined, [updateNickname]);
  // Raw tab switch used by the horizontal phone pager (which drives its own spring animation) and desktop mode switch.
  const goTab = useCallback((target: "agent" | "cli") => {
    agentPageRequest.current += 1;
    if (target === "agent") {
      guardLibraryLeave(() => {
        changePage("agent");
        setSidebarOpen(!wide);
        if (!wide) setDetail(false);
      });
      return;
    }
    if (agentSection) {
      // Leave the current directory on screen until the lazy workspace is ready.
      guardLibraryLeave(() => {
        startTransition(() => { changePage("cli"); setSidebarOpen(false); });
      });
    }
  }, [wide, guardLibraryLeave]);
  const navigate = useCallback((target: string) => {
    if (target === "library") {
      pageMove("push", () => { changePage("library"); setSidebarOpen(false); });
      return;
    }
    if (target === "agent") {
      guardLibraryLeave(() => {
        pageMove("pop", () => {
          changePage("agent");
          setSidebarOpen(!wide);
          if (!wide) setDetail(false);
        });
      });
      return;
    }
    if (target === "cli" && agentSection) {
      guardLibraryLeave(() => openAgentPage(() => { changePage("cli"); setSidebarOpen(false); }));
      return;
    }
    if (target === "me") {
      guardLibraryLeave(() => {
        pageMove("push", () => {
          changePage("me");
          setSidebarOpen(false);
          if (!wide) setDetail(false);
        });
      });
      return;
    }
    if (target === "todo") {
      guardLibraryLeave(() => {
        pageMove("push", () => { setTodoTarget(undefined); changePage("todo"); setSidebarOpen(false); });
      });
      return;
    }
    openSettings();
  }, [wide, openSettings, guardLibraryLeave, openAgentPage]);
  const openGroup = useCallback((id?: string, seq?: number) => {
    guardLibraryLeave(() => {
      pageMove("push", () => {
        setGroupSelection({ id, seq });
        changePage("groups");
        setSidebarOpen(false);
        setSearch(null);
      });
    });
  }, [guardLibraryLeave]);
  const botUnread = useMemo(() => state?.bots.reduce((sum, item) => sum + Math.max(0, Number(item.unread_count) || 0), 0) ?? 0, [state?.bots]);
  const agentWaiting = state?.cliAgents?.needsYou ?? state?.cliAgents?.waiting ?? 0;
  const activeTab: WorkspaceTab = page === "me" || (page === "settings" && settingsReturnPage === "me")
    ? "me"
    : showingAgentWorkspace
      ? "agent"
      : "bot";
  const selectTab = useCallback((tab: WorkspaceTab) => {
    if (tab === "bot") { setMeSheetOpen(false); goTab("agent"); }
    else if (tab === "agent") { setMeSheetOpen(false); goTab("cli"); }
    else setMeSheetOpen((open) => !open);
  }, [goTab]);
  const [shell, setShell] = useState<HTMLDivElement | null>(null);
  useEffect(() => { botListScrollTopRef.current = 0; }, [workspaceScope]);
  usePhoneChrome(shell, !wide, `${activeTab}:${page}:${sidebarOpen}`);
  usePhoneListMotion(shell, !wide);
  usePhonePress(!wide);
  const pageTo = usePhonePager(shell, !wide && agentSection, activeTab === "agent" ? 1 : 0, (next) => startTransition(() => selectTab(next ? "agent" : "bot")));
  const selectPhoneTab = useCallback((tab: WorkspaceTab) => { if (tab === "me") selectTab(tab); else pageTo(tab === "agent" ? 1 : 0); }, [selectTab, pageTo]);
  const [agentActivity, setAgentActivity] = useState<AgentActivity>({ running: [] });
  const [resultSeen, setResultSeen] = useState(0);
  const freshResult = agentActivity.result && agentActivity.result.at > resultSeen ? agentActivity.result : undefined;
  // A result stays long enough to read and tap; the session keeps its own unread mark in the list.
  useEffect(() => {
    if (!freshResult) return;
    const timer = window.setTimeout(() => setResultSeen(freshResult.at), 7_000);
    return () => window.clearTimeout(timer);
  }, [freshResult]);
  // Likeliest first: what you start depends on the page you are on.
  const canGroup = (state?.bots.length ?? 0) >= 2;
  const quickActions = useMemo<readonly QuickAction[]>(() => {
    const group = canGroup ? ["group"] as const : [], session = agentSection ? ["session"] as const : [];
    return activeTab === "agent" ? [...session, "assistant", "todo", "search"] : ["assistant", ...group, "external", ...session, "todo", "search"];
  }, [activeTab, canGroup]);
  const quickActionTimerRef = useRef<number | undefined>(undefined);
  useEffect(() => () => {
    if (quickActionTimerRef.current !== undefined) {
      window.clearTimeout(quickActionTimerRef.current);
      quickActionTimerRef.current = undefined;
    }
  }, []);
  const runQuickAction = useCallback((action: QuickAction) => {
    if (quickActionTimerRef.current !== undefined) {
      window.clearTimeout(quickActionTimerRef.current);
      quickActionTimerRef.current = undefined;
    }
    if (action === "assistant") setDialog("create-bot");
    else if (action === "group") setDialog("create-group");
    else if (action === "external") { setExternalBotLaunch(null); setDialog("external-bot"); }
    else if (action === "todo") navigate("todo");
    else if (action === "search" && activeTab !== "agent") setSearch("");
    else {
      const target = action === "search" ? agentSearchRef : agentCreateRef;
      if (target.current) { target.current(); return; }
      // The Agent page is still opening; it offers the action once it is ready.
      pageTo(1);
      let tries = 0;
      const wait = () => {
        quickActionTimerRef.current = undefined;
        if (target.current) target.current();
        else if (tries++ < 60) quickActionTimerRef.current = window.setTimeout(wait, 50);
      };
      quickActionTimerRef.current = window.setTimeout(wait, 50);
    }
  }, [activeTab, navigate, pageTo]);
  // Have the sheet ready before the bar is tapped, so it can open from the bar without a gap.
  const [sheetComponent, setSheetComponent] = useState<typeof WaitingSheetLazy | typeof waitingSheetReady>(undefined);
  if (waitingQueue.sheetOpen && !sheetComponent) setSheetComponent(() => waitingSheetReady ?? WaitingSheetLazy);
  else if (!waitingQueue.sheetOpen && sheetComponent) setSheetComponent(undefined);
  const WaitingSheet = waitingQueue.sheetOpen ? (sheetComponent ?? waitingSheetReady ?? WaitingSheetLazy) : undefined;
  // Each page reads waiting items from its own source. Keep the last one on the bar briefly while switching tabs.
  const [heldTray, setHeldTray] = useState<{ tab: WorkspaceTab; item: NonNullable<typeof waitingQueue.trayItem>; count: number } | null>(null);
  const trayHeld = !waitingQueue.trayItem && !waitingQueue.transientNotice && heldTray && heldTray.tab !== activeTab ? heldTray : undefined;
  useEffect(() => {
    if (waitingQueue.trayItem) {
      setHeldTray((cur) => cur && cur.tab === activeTab && cur.item === waitingQueue.trayItem && cur.count === waitingQueue.items.length
        ? cur
        : { tab: activeTab, item: waitingQueue.trayItem!, count: waitingQueue.items.length });
      return;
    }
    if (waitingQueue.transientNotice || !heldTray || heldTray.tab === activeTab) {
      setHeldTray((cur) => (cur === null ? cur : null));
      return;
    }
    const timer = window.setTimeout(() => setHeldTray(null), 1_500);
    return () => window.clearTimeout(timer);
  }, [activeTab, waitingQueue.trayItem, waitingQueue.items.length, waitingQueue.transientNotice, heldTray]);
  const sheetMayOpen = !wide && Boolean(waitingQueue.trayItem);
  useEffect(() => { if (sheetMayOpen) void loadWaitingSheet().catch(() => {}); }, [sheetMayOpen]);
  const showBottomTabs = showingAgentWorkspace ? page !== "settings" : page === "me" || (sidebarOpen && page !== "library");
  // Desktop: Bot | Agent tops the sidebar and the account row closes it; there is no separate 我的 page.
  const modeSwitch = useMemo(() => wide && agentSection
    ? (compact: boolean) => <ModeSwitch active={activeTab === "agent" ? "agent" : "bot"} botUnread={botUnread} agentWaiting={agentWaiting} compact={compact} onSelect={selectTab}/>
    : undefined, [wide, activeTab, botUnread, agentWaiting, selectTab]);
  const accountBar = useMemo(() => wide
    ? (compact: boolean) => <WorkspaceAccount userName={userDisplayName} nicknameQuota={userNicknameQuota} onUpdateNickname={handleUpdateNickname} connected={online} theme={themePreference} compact={compact} settingsSelected={page === "settings"}
        onSettings={() => openSettings()} onTheme={chooseTheme} onLogout={signOut}/>
    : null, [wide, userDisplayName, userNicknameQuota, handleUpdateNickname, online, themePreference, page, openSettings, chooseTheme, signOut]);
  const createMenu = useCallback(() => setDialog("create-menu"), []);
  const createBot = useCallback(() => setDialog("create-bot"), []);
  const closeSidebar = useCallback(() => setSidebarOpen(false), []);
  const backToContacts = useCallback(() => pageMove("pop", () => setSidebarOpen(true), () => releaseRow(`.contact-item[data-agent="${CSS.escape(selected.current)}"]`)), []);
  const sidebarState = useMemo(() => state && ({
    bots: state.bots, tasks: state.tasks, jobs: state.jobs, approvals: [...waitingQueue.approvals], todoSummary: state.todoSummary,
    sync: { coreId: state.sync.coreId, privacyEpoch: state.sync.privacyEpoch, bootId: state.sync.bootId },
  }), [state?.bots, state?.tasks, state?.jobs, waitingQueue.approvals, state?.todoSummary, state?.sync.coreId, state?.sync.privacyEpoch, state?.sync.bootId]);
  if (!state && !error) return <div className="boot"><LaunchMascot/></div>;
  if (!state || !sidebarState) return <div className="boot"><BrandMark size={44}/><h1>NexBot</h1><p>{error}</p>{desktop?.mode === "client" ? <button onClick={() => void desktop?.disconnect?.()}>返回连接页</button> : null}</div>;
  const botUsage = state.usage?.find((u) => u.bot_id === botId);
  const exportTranscript = async () => {
    const text = messages.map((m) => `[${formatTime(m.created_at)}] ${senderLabel(m, bot, state.bots)}: ${str(m.content)}`).join("\n\n");
    if (await writeCopyText(text) !== "copied") return;
    setExported(true); setTimeout(() => setExported(false), 1800);
  };
  const downloadTranscript = async () => {
    const target = botId, rows: RecordRow[] = [];
    let cursor = afterMessage(undefined);
    const initial = state.sync;
    for (;;) {
      const feed = await api<HistoryFeed>(historyWindowPath(target, conversation, cursor));
      if (destination.current !== draftKey || !sameDurableHistory(feed.sync, initial)) throw new Error("对话已变化，请重新导出");
      rows.push(...feed.messages);
      if (!feed.hasMore || !feed.messages.length) break;
      cursor = afterMessage(feed.messages.at(-1));
    }
    const current = await api<State>("state?view=workspace&page=tasks");
    if (selected.current !== target || !sameDurableHistory(current.sync, initial)) throw new Error("对话已变化，请重新导出");
    const content = rows.map((m) => `### ${senderLabel(m, bot, state.bots)} · ${formatTime(m.created_at)}\n\n${str(m.content)}`).join("\n\n---\n\n");
    const name = `${str(bot?.name).replace(/[\\/:*?"<>|]/g, "_") || "NexBot"}-对话.md`;
    if (desktop?.saveFile) { await desktop.saveFile(name, content); return; }
    const url = URL.createObjectURL(new Blob([content], { type: "text/markdown;charset=utf-8" }));
    const link = document.createElement("a");
    link.href = url; link.download = name;
    document.body.append(link); link.click(); link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 30_000);
  };
  // The assistant's provider, model (or that provider's default model) and reasoning effort.
  const modelChoice = modelSelection.choice;
  const botConnection = connections.find((item) => item.id === modelChoice.connectionId) ?? defaultConnection;
  const chosenModel = modelChoice.model || botConnection?.defaultModel || str(state.config?.default_model);
  const modelLabel = chosenModel ? modelName(botConnection, chosenModel) : "未连接模型";
  const openToolPolicy = () => {
    if (!bot) return;
    setDialog(<AgentPolicyEditor bot={bot} close={closeDialog} save={tools => run(async () => {
      await api("bots/policy", { id: bot.id, version: bot.policy_version, tools });
      closeDialog();
    })}/>);
  };
  const panelOpen = page === "agent" && (detail || (wide && (!!collabItem || !!splitItem))) && !!displayBot, railClosed = !rail && wide;
  const routines = state.routines.filter((r) => r.bot_id === botId);
  const heroState = !online ? companionLabels.offline : tasks.length ? taskPhrase(tasks[0]) : externalPending ? "等待回复" : externalWakeFailed ? "唤醒失败" : avatarState === "idle" ? "在线" : companionLabels[avatarState];

  const railBadge = botUnread > 0 || agentWaiting > 0;
  const railBadgeTone: "bot" | "agent" = agentWaiting > 0 ? "agent" : "bot";
  const renderSidebar = (agent?: AgentSidebarSlot) => <ContactSidebar visible={wide || sidebarOpen} userName={userDisplayName} groupId={groupSelection.id} onGroup={openGroup} onCreateMenu={createMenu} agent={agent} scrollTopRef={!wide && !agent ? botListScrollTopRef : undefined} onAction={assistantAction} state={sidebarState} selectedId={botId} page={page} search={search} pinned={pinned} connected={online} bottomBar={null} modeSwitch={modeSwitch} accountBar={accountBar} railBadge={railBadge} railBadgeTone={railBadgeTone} open={sidebarOpen} collapsed={railClosed} onToggle={toggleRail} onSearch={setSearch} onSearchResult={openSearchResult} onSelect={select} onExternalDevice={openExternalDeviceMenu} onPage={navigate} onCreate={createBot} onClose={closeSidebar}/>;
  const sidebarNode = renderSidebar();
  const createHubMode: CreateHubMode | null = dialog === "create-menu" ? "menu" : dialog === "create-bot" ? "bot" : dialog === "create-group" ? "group" : null;
  const dialogOverlay = <>{dailyOpen && summary && <DailyTodoPanel key={dailyKey} revision={todoRevision} summary={summary} bots={state.bots} cache={todoCache} openTodo={openTodo} refresh={reload} close={() => setDaily({ key: dailyKey, open: false })}/>}
    {keeping ? <CreateHubDialog initialMode="bot" bots={state.bots} onClose={() => setKeeping(undefined)} onGroupCreated={() => {}}
      keep={{ name: keeping.title, appearance: freeLook(state.bots), save: (body) => api<{ id: string }>("jobs/keep", { jobId: keeping.id, ...body }) }}
      onBotCreated={() => { setKeeping(undefined); if (!wide) setSplitFocus(undefined); void reload(true); }}/> : null}
    {createHubMode ? <CreateHubDialog key={createHubMode} initialMode={createHubMode} bots={state.bots} onClose={closeDialog} onConnectExternal={(platform) => { setExternalBotLaunch(platform ? { platform } : null); setDialog("external-bot"); }} onBotCreated={preview => {
    setCreatedBot({ scope: workspaceScope, preview });
    closeDialog();
    select(preview.id);
  }} onGroupCreated={id => {
    closeDialog();
    openGroup(id);
  }}/> : dialog === "external-bot" ? <ExternalBotDialog key={`${externalBotLaunch?.platform ?? "pick"}:${externalBotLaunch?.botId ?? ""}`} initialPlatform={externalBotLaunch?.platform} rebindBotId={externalBotLaunch?.botId} onClose={closeDialog} onConnected={id => {
    closeDialog();
    void reload();
    select(id);
  }}/> : dialog === "user-avatar" ? (state.userAvatar && <UserAvatarPicker current={state.userAvatar} onChange={reload} close={closeDialog}/>)
    : dialog ? <ModalLayer onClose={closeDialog}>{dialog}</ModalLayer> : null}</>;

  const settingsBackLabel = { agent: "返回", cli: "返回 NexAgent", groups: "返回", todo: "返回待办", library: "返回知识库", me: "返回" }[settingsReturnPage];
  const hideSidebar = page === "library" || page === "me" || (page === "settings" && settingsReturnPage === "me");
  const updateBanner = <UpdateBanner state={update} installing={installingUpdate} watching={watchingUpdateDownload}
    install={updater.installUpdate ? triggerBannerInstall : undefined}/>;
  const settingsMain = page === "settings" ? <>
    <header>
      <div className="header-side">{!wide && settingsDetailOpen && !settingsDirectOpen
        ? <button type="button" className="icon-button mobile-menu settings-back-button" aria-label="返回设置" onClick={() => pageMove("pop", () => setSettingsDetailOpen(false))}><ChevronLeft size={20}/></button>
        : <button type="button" className="settings-exit-button" aria-label={settingsBackLabel} onClick={closeSettings}><ChevronLeft size={18}/><span>{settingsBackLabel}</span></button>}</div>
      <div className="contact-heading who"><strong>{!wide && settingsDetailOpen ? SETTINGS_CATEGORY_LABELS[settingsCategory] : "设置"}</strong></div>
      <div className="header-actions"/>
    </header>
    {!(settingsCategory === "about" && (wide || settingsDetailOpen)) && updateBanner}
    {error ? <div role="alert" className="error-banner">{error}<button onClick={() => setError("")} aria-label="关闭错误"><X size={16}/></button></div> : null}
    <Suspense fallback={null}><SettingsPage key={workspaceScope} openMemories={openMemories} state={state} run={run} category={settingsCategory} onCategory={selectSettingsCategory} mobileDetail={wide || settingsDetailOpen} hideStatsNav={!wide} statsFocusDate={statsDateTarget.date} statsFocusNonce={statsDateTarget.nonce} secretFocusItemId={secretFocusTarget.itemId} secretFocusNonce={secretFocusTarget.nonce} theme={themePreference} onTheme={chooseTheme} refresh={reload} setDialog={setDialog} closeDialog={closeDialog}/></Suspense>
  </> : undefined;

  const cliWorkspace = (mobileNavigation: MobileNavigation) => (showingAgentWorkspace || visitedCliScope === workspaceScope) && <CliAgentsWorkspace
    key={workspaceScope} active={showingAgentWorkspace} keepAlive={!isMobile} prefetch={!isMobile} dark={dark} collapsed={railClosed} canViewTimeline={false}
    accountScope={state.sync.workspaceCoreId ?? state.sync.coreId} createRef={agentCreateRef} searchRef={agentSearchRef}
    sidebar={renderSidebar} sidebarList={wide} mobileNavigation={mobileNavigation} onSwitchMode={() => navigate("agent")}
    onModelSettings={() => openSettings("model")} onDeviceSettings={() => openSettings("devices")} onOpenStatsDate={openStatsDate} settingsView={settingsMain} onExitSettings={exitAgentSettings}
    bots={state.bots.map((entry) => ({ id: str(entry.id), name: str(entry.name), bot: entry, allBots: state.bots }))}
    onOpenBot={(id) => { if (!wide) setDetail(false); select(id); }}
    onOpenWaitingItem={(item, request, opener) => {
      if (!waitingQueue.openBoardItem(item, request, opener)) {
        openCliSession(item.sessionKey);
      }
    }}
    onOpenWaitingRequest={wide ? undefined : (request, opener) => waitingQueue.openRequestItem(request, opener)}
    fallbackWaitingLines={wide ? undefined : fallbackWaitingLines}
    onLiveWaitingChange={wide ? undefined : setLiveAgentFeed}
    onActivity={wide ? undefined : setAgentActivity}
    openSession={cliSessionTarget} overlay={dialogOverlay}/>;

  const main = showingAgentWorkspace ? null
    : page === "groups" ? <GroupWorkspace key={viewCacheScope} collaborations={collaborations} openSession={openCliSession} id={groupSelection.id} focus={groupSelection.seq} state={state} initial={userDisplayName} sidebar={sidebarNode} overlay={dialogOverlay} menu={()=>pageMove("pop", ()=>setSidebarOpen(true))} open={openGroup} leave={()=>navigate("agent")} dark={dark} collapsed={railClosed} wide={wide}/>
    : page === "todo" ? <TodoWorkspace key={JSON.stringify([workspaceScope, todoTarget?.sequence])} cache={todoCache} initialItem={todoTarget?.scope === workspaceScope ? todoTarget : undefined} state={state} dark={dark} collapsed={railClosed} backRef={todoBackRef} sidebar={sidebarNode} onNavigation={()=>wide ? setSidebarOpen(true) : navigate("agent")} onOpenAgent={select} overlay={dialogOverlay}/>
    : <div className="workspace-stage" data-dark={dark ? "1" : "0"} data-shell={desktop?.mode === "client" ? "1" : "0"}>
    <WorkspaceFrame className={panelOpen ? "with-detail" : ""} data-file-open={preview && page === "agent" ? "1" : undefined}
      data-sidebar-hidden={hideSidebar ? "1" : undefined}
      sidebar={!hideSidebar && sidebarNode} collapsed={railClosed} resizable={wide && !hideSidebar}
      data-right={panelOpen ? "open" : "closed"} data-page={page} data-motion={motion ? "on" : "off"} data-theme="studio" data-dark={dark ? "1" : "0"}>

    <main inert={!!preview && !wide} data-inline-input={inlineInputFocused ? "1" : undefined}>
      {page === "library" ? <MemoryLibrary key={workspaceScope} backRef={libraryBackRef} leaveRef={libraryLeave} dark={dark} initialTarget={libraryTarget} privacyEpoch={state.sync.privacyEpoch}
        openCliSession={agentSection ? key => openCliSession(key as CliSessionKey) : undefined}
        account={(compact) => <WorkspaceAccount userName={userDisplayName} nicknameQuota={userNicknameQuota} onUpdateNickname={handleUpdateNickname} connected={online} theme={themePreference} compact={compact} settingsSelected={false}
          onSettings={() => openSettings()} onTheme={chooseTheme} onLogout={signOut}/>}
        blocked={!!(dialog || draftPreview || (dailyOpen && summary))} onExit={() => navigate("agent")} onSettings={openLibrarySettings}/>
        : page === "settings" ? settingsMain
        : page === "me" ? <>
          {desktop?.mode === "client" && desktop.platform !== "android" ? <header className="me-window-bar" aria-hidden="true"/> : null}
          {error ? <div role="alert" className="error-banner">{error}<button onClick={() => setError("")} aria-label="关闭错误"><X size={16}/></button></div> : null}
          <MePage userName={userDisplayName} connected={online} onlineDevices={state.onlineDevices.length} theme={themePreference} onSettings={(category) => openSettings(category)} onTheme={chooseTheme} onLogout={signOut}/>
        </> : <>
      <header>
        <div className="header-side"><button type="button" className="icon-button mobile-menu" aria-label="返回助手列表" onClick={backToContacts}><ChevronLeft size={22} aria-hidden="true"/></button></div>
        {page === "agent" && displayBot
          ? <AssistantSwitcher key={botId} assistants={bot ? state.bots : [...state.bots, displayBot]} activeId={botId} onSelect={select}
              phone={!wide}
              headerAction={linkedDeviceId ? {
                label: deviceActionBusy ? (linkedDeviceOnline ? "正在休眠…" : "唤醒中…") : linkedDeviceOnline ? "休眠设备" : "唤醒设备",
                status: linkedDeviceOnline ? "在线" : externalWakeFailed ? "唤醒失效" : "休眠",
                busy: deviceActionBusy || !connected,
                online: linkedDeviceOnline,
                onClick: () => void (linkedDeviceOnline ? sleepLinkedDevice() : wakeLinkedDevice()),
              } : undefined}>
              <Avatar bot={displayBot} allBots={state.bots} size={30} state={avatarState} animate/>
              <strong>{displayBot.name}</strong>
            </AssistantSwitcher>
          : <div className="contact-heading who"><strong>你的助手</strong></div>}
        <div className="header-actions">
          {page === "agent" && bot && memoryNotice ? <button type="button" className="memory-pill" aria-label={`已更新记忆：${memoryNotice.title}`} title={`查看「${memoryNotice.title}」的更新详情`} onClick={() => openMemoryUpdate(memoryNotice)}><Sparkles size={13} aria-hidden="true"/><span className="memory-pill-text">已更新记忆：{memoryNotice.title}</span><ChevronRight size={12} className="memory-pill-arrow" aria-hidden="true"/></button> : null}
          {page === "agent" && displayBot ? <button type="button" className="bt-round glass assistant-inspector-toggle"
            data-jobs={badgeJobs.length > 0 && !panelOpen ? badgeJobs.length : undefined}
            aria-label={panelOpen ? "收起助手详情" : "助手详情"} title={panelOpen ? "收起助手详情" : "打开助手详情"}
            aria-expanded={panelOpen} aria-controls="assistant-inspector" onClick={() => { if (collabFocus || splitFocus) { setCollabFocus(undefined); setSplitFocus(undefined); setDetail(false); } else setDetail(!detail); }}><PanelRight size={18} aria-hidden="true"/></button> : null}
        </div>
      </header>

      {updateBanner}
      {error ? <div role="alert" className="error-banner">{error}<button onClick={() => setError("")} aria-label="关闭错误"><X size={16}/></button></div> : null}
      {page === "agent" && modelSelection.error ? <div role="alert" className="error-banner">{modelSelection.error}<button onClick={modelSelection.dismissError} aria-label="关闭模型错误"><X size={16}/></button></div> : null}
      {modelBanner ? <div className="notice model-chooser-notice"><div>{modelBanner.message}<button type="button" aria-expanded={modelChooserOpen} onClick={() => setModelChooserOpen((open) => !open)}>{modelBanner.actionLabel}</button></div>{modelChooserOpen && <Suspense fallback={null}><ProviderSettings state={state} refresh={reload} active={modelChooserOpen}/></Suspense>}</div> : null}
      {page === "agent" && externalWakeNotice ? <div role="alert" className="notice">{externalWakeNotice}</div> : null}

      {page === "agent" && !displayBot ? <div className="welcome">
        <BrandMark size={64}/>
        <h1>创建你的第一个助手</h1>
        <button className="primary" onClick={() => editBot()}><Plus size={16}/>创建助手</button>
      </div> : page === "agent" && jobView ? <JobChat key={jobView} id={jobView} actions={jobActions} reload={reload} botId={botId} jobRevision={botJobs.find(job => job.id === jobView)?.version} botName={str(bot?.name) || "助手"} avatar={<Avatar bot={bot} allBots={state.bots} size={26}/>} back={() => setJobView(undefined)} renderContent={(value, pending) => <RichText value={value} pending={pending} onPreviewFile={openFilePreview}/>}/>
      : page === "agent" ? <>
        {conversation ? <>
          <div className="topic-context"><button type="button" onClick={() => openTopic()}>‹ 返回聊天</button><strong>{topicDisplayTitle(topic, activeExternalGroup)}</strong><small>{topicContextBarSubtitle(topic, activeExternalGroup)}</small></div>
          {activeExternalGroup && activeExternalGroup.topics.length > 1 ? <GroupTopicSwitcher group={activeExternalGroup} currentTopicId={conversation} onSelect={(id) => openTopic(id)}/> : null}
        </> : null}
        <div className="session-find-stage">
        {chatFindOpen ? (
          <SessionFindBar
            query={chatFindQuery}
            onQuery={setChatFindQuery}
            index={chatFindIndex}
            total={chatFindMatches.length}
            focusNonce={chatFindFocusNonce}
            onStep={stepChatFind}
            onClose={closeChatFind}
            hasOlder={!focusedMessage && !olderEnd && Number(rawMessages[0]?.seq) > 1}
            loadingOlder={chatFindLoadingOlder}
            onLoadOlder={() => {
              setChatFindLoadingOlder(true);
              void loadOlder()
                .catch((failure: unknown) => setError(userErrorText(failure, "加载失败")))
                .finally(() => setChatFindLoadingOlder(false));
            }}
          />
        ) : null}
        <ImageGalleryContext.Provider value={chatGalleryController}>
        <div className="transcript" ref={scroll} onScroll={transcriptScroll.onScroll} onFocusCapture={handleTranscriptFocusCapture} onBlurCapture={handleTranscriptBlurCapture}>
          <div className="transcript-inner" ref={transcriptInner}>
          {focusedMessage ? <button type="button" className="older" onClick={latestMessages}>返回最新消息</button> : null}
          {!focusedMessage && !olderEnd && Number(rawMessages[0]?.seq) > 1 ? <button className="older" onClick={() => void loadOlder().catch((failure: unknown) => setError(userErrorText(failure, "加载失败")))}>加载更早的消息</button> : null}
          {!messages.length && !processing && historyLoading ? <div className="history-loading" role="status"><span className="spin"/>正在载入历史会话…</div> : !messages.length && !processing ? <div className="welcome ds-welcome">
            <span className="welcome-stage"><Avatar bot={displayBot} allBots={state.bots} large size={136} state={avatarState} animate podium/></span>
            <h1>{displayBot?.name}</h1>
            <p>{str(displayBot?.instructions) || "我是你的专属智能同伴。你可以直接向我提问、安排定时任务，或输入 @ 让我与团队其他成员协作。"}</p>
            <small>直接发消息，或安排一项定时任务。</small>
            <div className="welcome-chips">
              <button type="button" onClick={() => editMemory()}><Sparkles size={13}/>添加长期记忆</button>
              {peers.length ? <button type="button" onClick={() => { changeDraft(`@${peers[0].name} `); composerRef.current?.focus(); }}><AtSign size={13}/>让 {peers[0].name} 协作</button> : null}
            </div>
            <OnboardingChecklist state={state} botId={bot ? str(bot.id) : undefined} onSettings={(category) => openSettings(category)} onWrite={() => composerRef.current?.focus()}/>
          </div> : <CollaborationContext.Provider value={collaborationStore}><JobSplitContext.Provider value={jobSplitStore}>{historyRows}</JobSplitContext.Provider></CollaborationContext.Provider>}
          {liveStreaming.map((s) => {
            const link = state.delegations.find((d) => d.child_task_id === s.taskId), peer = state.bots.find((b) => b.id === link?.sender_bot_id);
            return <article className={`message assistant streaming ${link ? "a2a-reply" : ""}`} key={s.taskId}>
              <Avatar bot={bot} allBots={state.bots} size={26} state={avatarState}/>
              <div className="message-body">
                {link ? <><div className="message-author"><strong>{bot?.name}</strong></div><FoldedReply content={s.text} recipient={str(peer?.name) || "助手"} pending/></> : <><StreamingReply text={s.text} active={revealActive} initialLength={revealedSeedRef.current.get(s.taskId) ?? 0} onPreviewFile={openFilePreview} onRenderedText={(shownText) => reportRenderedStreamingBody(s.taskId, shownText)}/>{livePlans.some((plan) => plan.taskId === s.taskId) ? null : <span className="muted">正在回复…</span>}</>}
              </div>
            </article>;
          })}
          {/* The reply's opening words come first, then the plan they introduce. */}
          {livePlans.map((plan) => <NexBotPlan key={plan.callId} plan={plan} onError={setError}/>)}
          {processing && !livePlans.length ? <NexBotProcessingRow bot={displayBot} bots={state.bots} phrase={tasks[0] ? taskPhrase(tasks[0]) : sendingBotId === botId ? "正在发送…" : "等待回复…"} /> : null}
          </div>
        </div>
        </ImageGalleryContext.Provider>
        </div>

        <div className="composer-dock">
          {showScrollPill ? <button type="button" className={`scroll-pill ${newBelowCount > 0 ? "has-new" : ""}`} aria-label={focusedMessage ? "返回最新消息" : "回到底部"} onClick={() => { if (focusedMessage) { latestMessages(); return; } setNewBelowCount(0); transcriptScroll.pinToBottom("smooth"); }}><ArrowDown size={15} strokeWidth={2.2} aria-hidden="true"/><span>{focusedMessage ? "返回最新消息" : newBelowCount > 0 ? `${newBelowCount} 条新消息` : "回到底部"}</span></button> : null}
        {messageSelection ? <MessageSelectionBar key={draftKey} botId={botId}
          ids={messages.filter(m => messageSelection.has(str(m.id))).map(m => str(m.id))}
          close={() => { if (destination.current === draftKey) setMessageSelection(null); }}
          deleted={ids => {
            if (destination.current !== draftKey) return;
            ++serial.current; loaded.current = undefined; localHistory.current.clear();
            setMessages(rows => rows.filter(row => !ids.includes(str(row.id))));
          }} updated={reload}/> : <div className="composer-area">
          <CollaborationDock key={botId} items={openHere} revision={messages.length} onOpen={(item) => {
            const card = document.getElementById(collaborationAnchor(item.id));
            if (!card) { setCollabFocus({ id: item.id, member: activeMemberName(item) }); return; }
            transcriptScroll.detach();
            card.scrollIntoView({ block: "center", behavior: motion ? "smooth" : "auto" });
          }}/>
          {activeComputerTask ? <ComputerPreviewEntry deviceName={activeComputerTask.deviceName} subtitle={activeComputerTask.taskSummary} onOpen={() => setComputerPreview(activeComputerTask)}/> : null}
          {visibleApprovals.map((a) => { const rememberDisabled = Boolean((a as Record<string, unknown>).remember_disabled); const argsRaw = str((a as Record<string, unknown>).display_arguments_json as string | undefined) || str(a.arguments_json); const approvalBotName = state.bots.find((entry) => entry.id === a.bot_id)?.name ?? (a.bot_id === botId ? (bot?.name ?? "助手") : "助手"); const approvalJob = state.jobs?.find((item) => item.taskId === a.task_id); return <section className="approval" key={str(a.id)}><strong>{approvalBotName} 需要你的批准{approvalJob ? ` · 后台任务「${approvalJob.title}」` : ""}</strong><small>{a.remember_label ?? ({ "agent.delegate": "联系其他助手", "agent.create": "创建新的助手", "agent.update": "修改助手的名字和身份说明", "memory.write": "写入长期记忆", "memory.forget": "彻底遗忘原文与相关副本（相关工作会停止）", "secret.delete": "删除密钥", "device.read": "读取设备文件", "device.list": "查看设备目录", "device.exec": "执行终端命令", "device.computer": "操作电脑窗口", "connector.call": "调用连接器工具" } as Record<string, string>)[str(a.tool_name)] ?? a.tool_name}</small>{a.review_reason ? <small>转人工：{a.review_reason}</small> : null}<details><summary>查看具体操作</summary><pre>{JSON.stringify({ ...JSON.parse(argsRaw), ...(a.tool_name === "memory.forget" ? { 清理范围: JSON.parse(str(a.authorization_snapshot_json)).forgetCounts } : {}) }, null, 2)}</pre></details><div className="actions">
            <ConversationActionButton tone="dark" onClick={() => decideApproval(a, { allow: false, action: "discuss" })}>先聊两句</ConversationActionButton>
            <ConversationActionButton tone="dark" onClick={() => decideApproval(a, { allow: false })}>拒绝</ConversationActionButton>
            {!rememberDisabled ? <ConversationActionButton title={`始终允许 ${approvalBotName}：${a.remember_label ?? a.tool_name}`} onClick={() => decideApproval(a, { allow: true, remember: true })}>始终允许</ConversationActionButton> : null}
            <ConversationActionButton data-decision="once" onClick={() => decideApproval(a, { allow: true })}>允许一次</ConversationActionButton>
          </div></section>; })}
          {waitingPeers.map((approval) => <div className="task-status" key={str(approval.id)}><span>{state.bots.find((peer) => peer.id === approval.bot_id)?.name ?? "同伴"} 等待你的批准</span><button onClick={() => select(str(approval.bot_id))}>前往处理</button></div>)}
          {replyJob ? <div className="quote-bar reply-job-bar"><div><strong>回复后台任务：{replyJob.title}</strong></div><button type="button" aria-label="取消回复" onClick={() => { bumpDraftRevision(draftKey); replyJobDrafts.current.delete(draftKey); retries.current.delete(`job:${draftKey}:${replyJob.id}`); setReplyJob(undefined); }}><X size={14}/></button></div> : null}
          {quote ? <div className="quote-bar"><div><strong>引用 {quote.author}</strong><span>{quote.text}</span></div><button type="button" aria-label="取消引用" onClick={() => { bumpDraftRevision(draftKey); setQuote(undefined); }}><X size={14}/></button></div> : null}
          <AgentComposerForm
            store={draftStore}
            draftKey={draftKey}
            composerRef={composerRef}
            peers={peers}
            allBots={state.bots}
            layoutKey={JSON.stringify([botId, page, detail, rail])}
            running={tasks.length > 0}
            placeholder={replyJob ? `回复后台任务：${replyJob.title}` : `给 ${bot?.name ?? "助手"} 发消息…`}
            onChange={changeDraft}
            onPaste={pasteFiles}
            onFocus={() => setPhotoTrayOpen(false)}
            onSubmit={send}
            onDragOver={(e) => { if (!replyJob && e.dataTransfer?.types.includes("Files")) e.preventDefault(); }}
            onDrop={(e) => { if (!e.dataTransfer?.files?.length) return; e.preventDefault(); if (replyJob) setError("回复后台任务时不能附带文件"); else void upload(e.dataTransfer.files); }}
            fileInput={<><input ref={fileInput} type="file" hidden multiple aria-label="上传附件" onChange={(event) => void upload(event.target.files)}/><input ref={imageInput} type="file" accept="image/*" hidden multiple aria-label="选择图片" onChange={(event) => void upload(event.target.files)}/></>}
            beforeField={<>
              {showComposerPets && <PixelCompanions running={avatarState === "working" || avatarState === "thinking"} celebrateNonce={avatarState === "done" ? 1 : 0} active={motion && !showScrollPill}/>}
              {(attachments.length > 0 || pending.length > 0) && <div className="attachment-drafts" role="list" aria-label="待发送附件">
              {attachments.map((file) => file.previewUrl
                ? <div className={`attachment-image-draft ${file.mediaKind === "video" ? "is-video" : ""}`} key={file.id} role="listitem">
                    <button type="button" className="attachment-image-preview" aria-label={file.mediaKind === "video" ? `预览视频 ${file.name}` : `查看图片 ${file.name}`} onClick={() => setDraftPreview({ src: file.previewUrl!, label: file.name, kind: file.mediaKind ?? "image" })}>
                      {file.mediaKind === "video"
                        ? <><video className="attachment-thumb-tile" src={file.previewUrl} muted playsInline preload="metadata"/><span className="attachment-video-badge" aria-hidden="true"><Play size={14} fill="currentColor"/></span></>
                        : <img className="attachment-thumb-tile" src={file.previewUrl} alt={file.name}/>}
                    </button>
                    <button type="button" className="attachment-tile-remove" aria-label={`移除 ${file.name}`} disabled={busy} onClick={() => removeAttachment(file)}><X size={14}/></button>
                  </div>
                : <div className="attachment-file-draft" key={file.id} role="listitem">
                    <span className="attachment-file-draft-icon" aria-hidden="true"><FileText size={15}/></span>
                    <span title={file.name}>{file.name}</span>
                    <button type="button" className="attachment-file-remove" aria-label={`移除 ${file.name}`} disabled={busy} onClick={() => removeAttachment(file)}><X size={12}/></button>
                  </div>)}
              {pending.map((item) => item.error
                ? <div className="attachment-image-draft is-error" key={item.key} role="listitem" aria-label={`${item.file.name} 上传失败`} title={`${item.file.name}：${item.error}，点击重试`}>
                    <button type="button" className="attachment-thumb-tile is-error" aria-label={`上传失败：${item.file.name}，点击重试`} onClick={() => retryUpload(item)}><CircleAlert size={18}/></button>
                    <button type="button" className="attachment-tile-remove" aria-label={`移除 ${item.file.name}`} onClick={() => removePending(item)}><X size={12}/></button>
                  </div>
                : item.file.type.startsWith("image/") || isImageFileName(item.file.name) || isLocalVideoFile(item.file)
                  ? <div className="attachment-image-draft is-uploading" key={item.key} role="listitem" aria-busy="true" aria-label={`${item.file.name} 正在上传`}>
                      <span className="attachment-thumb-tile is-uploading" aria-hidden="true">{isLocalVideoFile(item.file) ? <Film size={18}/> : <ImageIcon size={18}/>}</span>
                      <button type="button" className="attachment-tile-remove" aria-label={`取消上传 ${item.file.name}`} onClick={() => removePending(item)}><X size={14}/></button>
                    </div>
                  : <div className="attachment-file-draft" key={item.key} role="listitem" aria-busy="true">
                      <span className="attachment-file-draft-icon" aria-hidden="true"><FileText size={15}/></span>
                      <span title={item.file.name}>{item.file.name}</span>
                      <span className="attachment-upload-state" aria-hidden="true"><Loader2 size={13}/></span>
                      <button type="button" className="attachment-file-remove" aria-label={`取消上传 ${item.file.name}`} onClick={() => removePending(item)}><X size={12}/></button>
                    </div>)}
              </div>}
              <PastedTextCards
                cards={pasteCards}
                disabled={busy}
                onInspect={(card) => setPastePreview(card)}
                onExpand={expandPasteCard}
                onRemove={removePasteCard}
              />
              <ComposerNotesControl
                notes={notes}
                disabled={busy}
                onChange={updateNotes}
                onFocusComposer={() => composerRef.current?.focus({ preventScroll: true })}
              />
            </>}
            afterField={<ComposerControls external={!!bot?.external_platform} onRoutine={bot ? async (routineDraft) => { await api("routines", { botId, ...routineDraft }); await reload(); } : undefined} loadSkills={loadSkills} onSkill={skill => { changeDraft(`请用 skill.read 读取并使用「${skill.name}」技能。\n${draftStore.get()}`); composerRef.current?.focus(); }} approvalRules={state.approvalRules?.filter((rule) => rule.bot_id === botId)} onRevokeRule={(id) => void run(() => api("approvals/revoke", { id, botId }))} key={JSON.stringify([botId,state.config?.provider_id,state.config?.endpoint])} connections={connections} choice={modelChoice} modelLabel={modelLabel} mode={str(bot?.approval_setting) || "full"} disabled={busy || !connected || !bot} uploading={uploading} canExport={messages.length > 0} onFile={() => { if (replyJob) setError("回复后台任务时不能附带文件"); else fileInput.current?.click(); }} onPhoto={openPhotoPicker} photoActive={photoTrayOpen} onModel={modelSelection.choose} onExport={() => void run(downloadTranscript)} onNewTopic={() => startsNewTopic ? (openTopic(), composerRef.current?.focus()) : void run(() => api("agents/topic", { botId }))} onMode={(mode) => void run(() => api("bots/approval-mode", { id: botId, mode, version: Number(bot?.approval_setting_version ?? 0) }))}
              onToolPolicy={openToolPolicy} context={{ botId, conversationId: conversation, connected: connected && !!bot,
                modelKey: JSON.stringify([botConnection?.id, botConnection?.version, chosenModel]),
                activityKey: JSON.stringify([rawMessages.at(-1)?.id, tasks.map(task => [task.id, task.status])]) }}>
              <DictationButton key={JSON.stringify([draftKey, replyJob?.id, viewCacheScope])} field={composerRef}
                change={changeDraft} error={setError} disabled={busy || !connected || !bot || !chatInView} activeChange={setDictating}
                canSend={Boolean(modelReady && bot && !modelSelection.saving && !uploading)}/>
              {/* While the Agent works and nothing is typed, the send key stops it; typing turns it back into send. */}
              <AgentSendAction
                store={draftStore}
                showStop={tasks.length > 0 && !pasteCards.length && !attachments.length && !pending.length && !notes.length}
                stopDisabled={busy || !connected || tasks.every((task) => task.status === "cancelling")}
                sendDisabled={dictating || busy || modelSelection.saving || uploading || !modelReady || !bot}
                hasPayload={pasteCards.length > 0 || attachments.length > 0 || notes.length > 0}
                onStop={() => void run(async () => { if (conversation) await api("agents/cancel",{botId,conversationId:conversation}); else for (const task of tasks) await api("cancel", { taskId: task.id }); })}
              />
            </ComposerControls>}
          />
          {photoTrayOpen && isAndroidPhotoTraySupported() ? (
            <PhotoTray
              maxCount={Math.max(0, 5 - attachments.length - pending.length)}
              disabled={busy || !connected || !bot || uploading}
              onConfirm={attachPhotos}
              onError={setError}
              onClose={() => setPhotoTrayOpen(false)}
            />
          ) : null}
        </div>}
        </div>
      </> : null }
      </>}
    </main>

    {pastePreview && page === "agent" && <PastedTextPreviewPane className="paste-drawer-side glass" card={pastePreview} onExpand={() => expandPasteCard(pastePreview)} onClose={() => setPastePreview(null)}/>}
    {preview && bot && page === "agent" && <ChatFileReader key={JSON.stringify([draftKey, preview, viewCacheScope])} botId={botId} {...preview} mobile={!wide} close={closeFilePreview} open={openFilePreview}
      copy={value => void copyText(`file:${preview.attachmentId ?? preview.path}`, value)} copied={copiedId === `file:${preview.attachmentId ?? preview.path}`}/>}
    {page === "agent" && splitItem && splitFocus && bot ? (() => {
      const panel = <Suspense fallback={null}><JobSplitPanel split={splitItem} jobs={jobById} jobId={splitFocus.jobId} opener={splitFocus.opener} select={(jobId) => setSplitFocus({ split: splitItem, jobId })} actions={jobActions}
        ask={(part) => { const key = destination.current; bumpDraftRevision(key); replyJobDrafts.current.delete(key); setReplyJob(undefined); setQuote({ author: str(bot.name), text: `${splitItem.title} · ${part.title}`, isSelection: false }); if (!wide) setSplitFocus(undefined); composerRef.current?.focus(); }}
        keep={setKeeping} bots={state.bots} openBot={select} close={() => setSplitFocus(undefined)}/></Suspense>;
      return wide ? <aside id="assistant-inspector" className="inspector ds-drawer glass collab-panel" aria-label={`拆开做：${splitItem.title}`}>{panel}</aside> : panel;
    })() : page === "agent" && collabItem && collabFocus ? (wide ? <aside id="assistant-inspector" className="inspector ds-drawer glass collab-panel" aria-label={`协作：${collabItem.title}`}>
      <CollaborationContext.Provider value={collaborationStore}><Suspense fallback={null}><BotCollaborationPanel item={collabItem} member={collabFocus.member} opener={collabFocus.opener} select={(member) => setCollabFocus((current) => current ? { ...current, member } : { id: collabItem.id, member })} openSession={openCliSession} close={() => setCollabFocus(undefined)}/></Suspense></CollaborationContext.Provider>
    </aside> : <CollaborationContext.Provider value={collaborationStore}><Suspense fallback={null}><BotCollaborationPanel item={collabItem} member={collabFocus.member} opener={collabFocus.opener} select={(member) => setCollabFocus((current) => current ? { ...current, member } : { id: collabItem.id, member })} openSession={openCliSession} close={() => setCollabFocus(undefined)}/></Suspense></CollaborationContext.Provider>) : page === "agent" && displayBot ? <aside id="assistant-inspector" className="inspector ds-drawer glass" aria-label="助手资料" inert={!panelOpen}><div className="inspector-heading"><button aria-label="关闭助手详情面板" className="icon-button" onClick={() => setDetail(false)}><X size={17}/></button></div>
      <div className="profile-top">
        <button type="button" className="profile-avatar-button" title={(linkedDeviceId || isExternalBot) ? "连接状态或更换头像" : "更换头像"} aria-label={(linkedDeviceId || isExternalBot) ? `${displayBot.name} 操作` : `更换 ${displayBot.name} 的头像`} aria-haspopup={(linkedDeviceId || isExternalBot) ? "menu" : undefined} disabled={!bot} onClick={(e) => (linkedDeviceId || isExternalBot) ? openExternalDeviceMenu(botId, e.currentTarget, true) : editAvatar()}><span className="hero-halo"><Avatar bot={displayBot} allBots={state.bots} size={96} state={avatarState} animate={panelOpen}/></span></button>
        <button type="button" className="profile-name-button" title="修改名称" aria-label={`修改 ${displayBot.name} 的名称`} disabled={!bot} onClick={() => editBot(bot)}>{displayBot.name}</button>
        <span className="hero-state" data-state={online ? avatarState : "offline"}><i/>{heroState}</span>
      </div>

      <div className="inspector-tabs">
        {[{ id: "profile", name: "工作" }, { id: "settings", name: "设置" }].map((item) => <button key={item.id} aria-pressed={tab === item.id} className={tab === item.id ? "selected" : ""} onClick={() => setTab(item.id)}>{item.name}</button>)}
      </div>

      {bot && <div className="inspector-content">
        {tab === "profile" ? <>
          {panelOpen && summary && <InspectorTodos key={botId} owner={botId} today={summary.date} revise={reviseTodo} cache={todoCache} openTodo={openTodo}/>}
          <JobPanel key={`jobs:${botId}`} botId={botId} jobs={openJobs} current={jobView} hasHistory={!!state.jobHistoryBotIds?.includes(botId)}
            actions={jobActions} reload={reload}/>
          <InspectorGroupChats key={`groups:${botId}`} groups={externalGroups} currentTopicId={jobView ? undefined : conversation} onOpenTopic={openGroupTopic}/>

          {/* Empty sections are not shown (user, 12-17). */}
          {routines.length ? <><h2>定时任务</h2><div className="routine-list" aria-label="定时任务列表">
            {routines.map((r) => { const latest = state.occurrences.find((o) => o.routine_id === r.id), ended = routineEnded(r); return <article className="routine-row" key={str(r.id)}>
              <div className="routine-row-heading"><button type="button" className="routine-summary" onClick={() => viewRoutine(r)} title={`查看 ${r.name}`}><strong>{r.name}</strong><span>{routineSchedule(r)}</span></button>
                <span className="routine-ended">{ended ? "已结束" : r.enabled ? "已安排" : "已关闭"}</span>
              </div>
              {r.enabled && r.next_due_at ? <p className="routine-next">下次 {formatTime(r.next_due_at)}</p> : null}
              <div className="routine-row-actions"><button type="button" onClick={() => viewRoutine(r)}>查看任务</button>{latest ? <button type="button" onClick={() => openOccurrence(str(latest.id))}>查看最近结果</button> : null}</div>
            </article>; })}
          </div></> : null}

        </> : null}
        {tab === "settings" ? <>

          <section className="agent-configuration"><h2>助手设置</h2><div>          <div className="ds-field-group">
            <div className="ds-field-label">名称</div>
            <div className="ds-field-card">
              <BotName key={str(bot.id)} bot={bot} refresh={reload}/>
            </div>
          </div>

          <div className="ds-field-group">
            <div className="ds-field-label">关于</div>
            <div className="ds-field-card">
              <BotIdentity key={str(bot.id)} bot={bot} refresh={reload}/>
            </div>
          </div>

          {agentSection ? (
            <div className="ds-field-group">
              <div className="ds-field-label">协作分工</div>
              <div className="ds-field-card"><BotTeamSettings key={str(bot.id)} botId={str(bot.id)} active={panelOpen && tab === "settings"}/></div>
            </div>
          ) : null}
          {agentSection ? (
            <div className="ds-field-group">
              <div className="ds-field-label">NexAgent 派发</div>
              <div className="ds-field-card">
                <BotDispatchDefaults
                  key={str(bot.id)}
                  botId={str(bot.id)}
                  active={panelOpen && tab === "settings"}
                  onOpenGlobalSettings={() => openSettings("model")}
                />
              </div>
            </div>
          ) : null}

          <div className="ds-field-group">
            <div className="ds-field-label">用量</div>
            <div className="ds-field-card usage-card">
              <div className="ds-usage-grid">
                <div><small>累计调用</small><strong>{Number(botUsage?.calls ?? 0)} 次</strong></div>
                <div><small>输入 Token</small><strong>{formatCompactTokens(Number(botUsage?.input_tokens ?? 0))}</strong></div>
                <div><small>输出 Token</small><strong>{formatCompactTokens(Number(botUsage?.output_tokens ?? 0))}</strong></div>
              </div>
            </div>
          </div>

</div></section>
          <div className="profile-actions">
            {messages.length > 0 ? <button className="text-button" onClick={() => exportTranscript()}>{exported ? "已复制记录" : "导出记录"}</button> : null}
            <button className="text-button danger-link" onClick={() => setDialog(<Confirm title="归档这个助手？" detail="保留消息与记忆，停用例行任务。" onClose={closeDialog} onConfirm={() => run(async () => { await api("bots/archive", { id: bot.id, version: bot.version }); closeDialog(); })}/>)}>归档助手</button>
          </div>
        </> : null}


      </div>}
    </aside> : null}

    {dialogOverlay}
    {chatGallery ? <ImageLightbox items={chatGallery.items} initialIndex={chatGallery.index} onClose={() => setChatGallery(null)}/> : null}
    {draftPreview ? (draftPreview.kind === "video"
      ? <ImageLightbox kind="video" src={draftPreview.src} alt={draftPreview.label} deleteLabel="移除视频" onClose={() => setDraftPreview(undefined)} onDelete={() => removeDraftImage(draftPreview.src)}/>
      : (() => {
          const draftItems: LightboxImageItem[] = attachments
            .filter((file): file is Attachment & { previewUrl: string } => Boolean(file.previewUrl && file.mediaKind !== "video"))
            .map((file) => ({
              key: file.id,
              src: file.previewUrl,
              name: file.name,
              alt: file.name,
              deleteLabel: "移除图片",
              onDelete: () => removeDraftImage(file.previewUrl),
            }));
          const draftIndex = draftItems.findIndex((item) => item.src === draftPreview.src);
          return draftItems.length
            ? <ImageLightbox items={draftItems} initialIndex={Math.max(0, draftIndex)} onClose={() => setDraftPreview(undefined)}/>
            : <ImageLightbox src={draftPreview.src} alt={draftPreview.label} deleteLabel="移除图片" onClose={() => setDraftPreview(undefined)} onDelete={() => removeDraftImage(draftPreview.src)}/>;
        })())
      : null}
    {computerPreview ? <Suspense fallback={null}><ComputerPreviewViewer key={computerPreview.taskId} taskId={computerPreview.taskId} deviceId={computerPreview.deviceId} deviceName={computerPreview.deviceName} devicePlatform={computerPreview.devicePlatform} onClose={() => setComputerPreview(null)}/></Suspense> : null}
    </WorkspaceFrame>
  </div>;
  const waitingTraySuppressed = Boolean(
    wide
    || waitingQueue.sheetOpen
    || Boolean(collabItem)
    || Boolean(splitItem)
    || meSheetOpen
    || dialog
    || preview
    || draftPreview
    || chatGallery
    || dailyOpen
    || externalDeviceMenu
    || computerPreview
    || search !== null
    || page === "me"
    || page === "settings"
    || page === "library"
    || page === "todo"
    || page === "groups"
    || (!showingAgentWorkspace && !sidebarOpen),
  );
  const handleWaitingTrayOpen = (item: WaitingQueueItem, opener: HTMLElement) => {
    if (!item.canHandleInSheet) {
      if (item.side === "bot") {
        if (!wide) setDetail(false);
        select(item.botId);
      } else {
        openCliSession(item.sessionKey);
      }
      return;
    }
    rememberSheetOrigin(opener);
    waitingQueue.openSheet(item, opener);
  };
  const trayItem = waitingQueue.trayItem ?? trayHeld?.item ?? null;
  const waitingTrayVisible = Boolean(!waitingTraySuppressed && trayItem && showBottomTabs);
  // One bar, one thing: an answer you owe, then a fresh result, then what is running.
  const activityItem = ((): PhoneActivityItem | undefined => {
    if (wide || !agentSection || !showBottomTabs || waitingTraySuppressed || trayItem || waitingQueue.transientNotice) return undefined;
    if (freshResult) return {
      kind: freshResult.failed ? "failed" : "result", id: freshResult.key, title: freshResult.title, line: freshResult.failed ? "出错了" : "有结果了",
      open: () => { setResultSeen(freshResult.at); openCliSession(freshResult.key); },
    };
    // Sessions can run for hours. Away from the Agent page that is not news, so the bar leaves it out.
    if (!showingAgentWorkspace || !liveAgentFeed?.synced || !agentActivity.running.length) return undefined;
    const one = agentActivity.running.length === 1 ? agentActivity.running[0] : undefined;
    return {
      kind: "running", id: one?.key ?? "running", title: one?.title ?? "Agent",
      line: one ? (one.total ? `${one.total - one.done} 个工人在干活` : "正在进行") : `${agentActivity.running.length} 个会话正在进行`,
      progress: one?.total ? `${one.done}/${one.total}` : undefined,
      open: () => { if (one) openCliSession(one.key); else pageTo(1); },
    };
  })();
  const waitingTrayNode = !wide ? (<>
    {activityItem ? <PhoneActivity item={activityItem}/> : null}
    <WaitingTray
      item={trayItem}
      count={trayHeld ? trayHeld.count : waitingQueue.items.length}
      truncated={waitingQueue.truncated}
      bots={state.bots}
      connected={online}
      suppressed={waitingTraySuppressed}
      transientNotice={waitingQueue.transientNotice}
      onOpen={handleWaitingTrayOpen}
      onRestoreSnoozed={waitingQueue.restoreAllSnoozed}
    />
  </>) : undefined;
  return (
    <UserAvatarProvider preference={state.userAvatar} motion={motion} edit={() => {
      if (state.userAvatar) { setMeSheetOpen(false); setDialog("user-avatar"); }
    }}>
    <StatsCacheContext.Provider value={statsCache}>
      <div ref={setShell} className="nex-app-shell" data-mode={activeTab} data-dark={dark ? "1" : "0"} data-waiting-tray={waitingTrayVisible ? "1" : undefined} data-activity={activityItem?.kind}>
        <WorkspaceBody key={viewCacheScope} scope={workspaceScope} showingAgent={showingAgentWorkspace} renderAgent={cliWorkspace} main={main}
          tabs={wide ? undefined : { active: activeTab, hidden: !showBottomTabs, showAgent: agentSection, botUnread, agentWaiting, hideAgentBadge: waitingTrayVisible, userName: userDisplayName, nicknameQuota: userNicknameQuota, onUpdateNickname: handleUpdateNickname, connected: online, onSelect: selectPhoneTab,
            onCreate: activeTab === "agent" ? () => agentCreateRef.current?.() : activeTab === "bot" ? () => setDialog("create-menu") : undefined,
            createLabel: activeTab === "agent" ? "新建会话" : "新建",
            tray: waitingTrayNode, quickActions, onQuickAction: runQuickAction }}/>
        {!wide && waitingQueue.sheetOpen && WaitingSheet ? (
          <Suspense fallback={null}>
            <WaitingSheet
              queue={waitingQueue}
              dark={dark}
              bots={state.bots}
              onOpenCliSession={(key) => openCliSession(key)}
              onOpenBot={(id, focusComposer) => {
                if (!wide) setDetail(false);
                select(id);
                if (focusComposer) window.requestAnimationFrame(() => composerRef.current?.focus({ preventScroll: true }));
              }}
              onReloadBotState={reload}
              onBotApprovalError={(_targetBotId, message) => setError(message)}
              onReloadCollaborations={reloadCollaborations}
            />
          </Suspense>
        ) : null}
        {externalDeviceMenu ? (() => {
          const targetBot = state.bots.find((entry) => entry.id === externalDeviceMenu.botId);
          if (!targetBot) return null;
          const targetDeviceId = str(targetBot.external_linked_device_id);
          const targetPlatform = isExternalBotPlatform(targetBot.external_platform) ? targetBot.external_platform : undefined;
          if (!targetDeviceId && !targetPlatform) return null;
          const targetDeviceRow = targetDeviceId ? state.devices.find((d) => d.id === targetDeviceId) : undefined;
          const targetDeviceName = str(targetDeviceRow?.name) || "Grok 云电脑";
          const targetOnline = Boolean(targetDeviceId && state.onlineDevices?.includes(targetDeviceId));
          const targetWakeFailed = str(targetBot.external_wake_status) === "failed";
          const targetWakeNotice = targetWakeFailed
            ? (str(targetBot.external_wake_error) ? `唤醒失败：${str(targetBot.external_wake_error)}` : "唤醒已失效，请重新绑定")
            : "";
          const activeError = (targetDeviceId && deviceActionError?.deviceId === targetDeviceId ? deviceActionError.message : "") || targetWakeNotice;
          const signalLastSeenAt = typeof targetBot.external_signal_last_seen_at === "number" ? targetBot.external_signal_last_seen_at : null;
          const checkinEveryMinutes = typeof targetBot.external_checkin_every_minutes === "number" ? targetBot.external_checkin_every_minutes : null;
          return <ExternalDeviceMenu
            anchor={externalDeviceMenu.anchor}
            botName={str(targetBot.name) || (targetPlatform === "muse" ? "Muse" : targetPlatform === "dot" ? "Dot" : "Grok Bot")}
            hasLinkedDevice={Boolean(targetDeviceId)}
            deviceName={targetDeviceName}
            online={targetOnline}
            busy={deviceActionBusy}
            connected={online}
            wakeFailed={targetWakeFailed}
            signalLive={isExternalSignalLive(signalLastSeenAt)}
            checkinEveryMinutes={checkinEveryMinutes}
            errorMessage={activeError || undefined}
            allowAvatarEdit={externalDeviceMenu.allowAvatarEdit}
            onWake={targetDeviceId ? () => void wakeExternalDeviceById(targetDeviceId) : undefined}
            onSleep={targetDeviceId ? () => void sleepExternalDeviceById(targetDeviceId) : undefined}
            onOpenDevices={targetDeviceId ? () => { setSidebarOpen(false); openSettings("devices"); } : undefined}
            onRebind={targetPlatform ? () => {
              setExternalBotLaunch({ platform: targetPlatform, botId: str(targetBot.id) });
              setDialog("external-bot");
            } : undefined}
            onEditAvatar={externalDeviceMenu.allowAvatarEdit ? editAvatar : undefined}
            onClose={closeExternalDeviceMenu}
          />;
        })() : null}
        {!wide && meSheetOpen ? (
          <MePage
            asSheet
            userName={userDisplayName}
            connected={online}
            onlineDevices={state.onlineDevices.length}
            theme={themePreference}
            onSettings={(category) => {
              setMeSheetOpen(false);
              openSettings(category);
            }}
            onTheme={chooseTheme}
            onLogout={() => {
              setMeSheetOpen(false);
              signOut();
            }}
            onClose={() => setMeSheetOpen(false)}
          />
        ) : null}
      </div>
    </StatsCacheContext.Provider>
    </UserAvatarProvider>
  );
}

type MobileNavigation = NonNullable<ComponentProps<typeof CliAgentsWorkspace>["mobileNavigation"]>;

// Commit the directory and its bottom bar together. A pane change should not
// render AgentDesktop (including the Bot transcript) just to report its visibility.
function WorkspaceBody({ scope, showingAgent, renderAgent, main, tabs }: {
  scope: string;
  showingAgent: boolean;
  renderAgent(navigation: MobileNavigation): ReactNode;
  main: ReactNode;
  tabs?: ComponentProps<typeof WorkspaceTabs>;
}) {
  const [paneScope, setPaneScope] = useState<string>();
  const view = paneScope === scope ? "pane" : "list";
  const select = useCallback((next: MobileNavigation[0]) => setPaneScope(next === "pane" ? scope : undefined), [scope]);
  return <>
    {tabs && <WorkspaceTabs {...tabs} hidden={tabs.hidden || (showingAgent && view === "pane")}/>}
    <div className="nex-app-body">
      <Suspense fallback={showingAgent ? <div className="boot"><LaunchMascot/></div> : null}>{renderAgent([view, select])}</Suspense>
      <Suspense fallback={null}>{main}</Suspense>
    </div>
  </>;
}

function A2AMarker({ direction, peer, bots, timestamp, select }: { direction: string; peer?: RecordRow; bots: RecordRow[]; timestamp: RecordRow[string]; select: (id: string) => void }) {
  return <div className="a2a-marker" data-a2a-direction={direction}><span>{direction === "sent" ? "已发消息给" : "消息来自"}</span><button className="a2a-contact" aria-label={`打开 ${peer?.name ?? "助手"} 的消息`} disabled={!peer} onClick={() => { if (peer) select(str(peer.id)); }}><Avatar bot={peer} allBots={bots} size={20}/><span>{peer?.name ?? "助手"}</span></button><time title={timestamp ? new Date(Number(timestamp)).toLocaleString("zh-CN") : undefined}>{formatTime(timestamp)}</time></div>;
}
function FoldedReply({ content, recipient, pending = false }: { content: string; recipient: string; pending?: boolean }) {
  return <details className="bubble folded-content folded-reply"><summary><span className="reply-recipient">{pending ? "正在回复给" : "已回复给"}{recipient}</span><span aria-hidden="true">·</span><span className="expand-label">展开</span><span className="collapse-label">收起</span><ChevronDown size={13}/></summary><div className="folded-body" data-reply-content><RichText value={content} pending={pending}/></div></details>;
}
function senderLabel(m: RecordRow, bot: RecordRow | undefined, bots: RecordRow[]) {
  if (m.role === "user") return "我";
  if (m.role === "system") return "系统";
  if (m.role === "peer") return str(bots.find((b) => b.id === (m.a2a_peer_id ?? m.sender_bot_id))?.name) || "同伴助手";
  return str(bot?.name) || "助手";
}
function JobMarker({ message, job, open }: { message: RecordRow; job?: Job; open: (id: string) => void }) {
  return <div className="a2a-marker job-marker"><span>已交给后台</span><button type="button" className="a2a-contact" aria-label={`查看后台任务：${job?.title ?? str(message.job_title)}`} onClick={() => open(str(message.job_id))}><span>{job?.title ?? str(message.job_title)}</span></button><time title={message.created_at ? new Date(Number(message.created_at)).toLocaleString("zh-CN") : undefined}>{formatTime(message.created_at)}</time></div>;
}
function cliDispatchMeta(message: RecordRow): { label: string; tone: "running" | "approval" | "failed" | "completed" | "cancelled" | "question"; detail?: string } {
  const event = str(message.cli_dispatch_event) || str(message.cli_dispatch_status);
  const reason = str(message.cli_dispatch_reason);
  if (event === "start" || event === "running") return { label: "已派发到 NexAgent", tone: "running" };
  if (event === "rework") return { label: "已续派到 NexAgent", tone: "running" };
  if (event === "approval") return { label: "NexAgent 权限待审核", tone: "approval" };
  if (event === "escalated" || event === "question" || event === "needs_user" || event === "recovery") {
    const raw = str(message.content);
    const sep = raw.indexOf("）：");
    const detail = sep >= 0 ? raw.slice(sep + 2).trim() : raw;
    return { label: event === "escalated" ? "NexAgent 高危操作待审批" : "NexAgent 需要决定", tone: "question", detail: detail || undefined };
  }
  const status = parseDispatchStatus(event, reason) ?? dispatchOutcome(reason || event);
  if (status === "failed") return { label: "NexAgent 失败", tone: "failed" };
  if (status === "cancelled") return { label: "NexAgent 已取消", tone: "cancelled" };
  return { label: "NexAgent 已完成", tone: "completed" };
}
function CliDispatchMarker({ message, open }: { message: RecordRow; open?: (key: CliSessionKey) => void }) {
  const key = str(message.cli_session_key) as CliSessionKey;
  const title = str(message.cli_dispatch_title) || "NexAgent 会话";
  const store = useCollaborations(), collaboration = store?.byId.get(str(message.cli_dispatch_id));
  if (collaboration && store) {
    if (message.cli_dispatch_event === "start") return <BotCollaborationCard item={collaboration}/>;
    if (store.placed.has(collaboration.id)) return null;
  }
  const { label, tone, detail } = cliDispatchMeta(message);
  return <div className="a2a-marker cli-dispatch-marker" data-tone={tone}>
    <div className="cli-dispatch-row">
      <span className="cli-dispatch-dot" aria-hidden="true"/>
      <span className="cli-dispatch-label">{label}</span>
      {open ? <button type="button" className="a2a-contact cli-dispatch-link" aria-label={`打开 NexAgent 会话：${title}`} title={title} onClick={() => open(key)}><span>{title}</span><ChevronRight size={12} aria-hidden="true"/></button>
        : <span className="a2a-contact cli-dispatch-link" title={title}><span>{title}</span></span>}
      <time title={message.created_at ? new Date(Number(message.created_at)).toLocaleString("zh-CN") : undefined}>{formatShortTime(message.created_at)}</time>
    </div>
    {detail ? <p className="cli-dispatch-detail">{detail}</p> : null}
  </div>;
}
const AgentMessage = memo(function AgentMessage({ onLibrarySettings, todoNavigation, message: m, actionsOpen, toggleActions, optimisticImages, hasJobReply, bot, bots, jobs, jobActions, onOpenCliSession, onAvatarClick, busy, select, copiedId, joined = false, groupEnd = true, onCopy, onQuote, onPreviewFile, onDeleteImage, onDetach, onSecretChanged, onOpenSecretVault, references, askAnswer = null, askActions, notes, onNotes, disableAnnotations = false }: { onLibrarySettings: () => void; todoNavigation?: TodoNavigation; message: RecordRow & { tool_steps?: ToolStep[]; secret?: SecretCardView; todo?: TodoLink; todos?: TodoLink[]; references?: TaskReferences; asks?: TaskAsk[]; split?: JobSplit }; askAnswer?: string | null; askActions?: AskActions; actionsOpen: boolean; toggleActions: (id: string) => void; optimisticImages?: readonly MessageImage[]; hasJobReply: boolean; bot?: RecordRow; bots: RecordRow[]; jobs: Map<string, Job>; jobActions: JobCardActions; onOpenCliSession?: (key: CliSessionKey) => void; onAvatarClick?: (anchor: HTMLElement) => void; busy: boolean; select: (id: string) => void; copiedId: string; joined?: boolean; groupEnd?: boolean; onCopy: (id: string, text: string) => void; onQuote: (msg: RecordRow) => void; onPreviewFile: ChatFileHandler; onDeleteImage: (messageId: string, image: MessageImage) => Promise<void>; onDetach: () => void; onSecretChanged?: () => void; onOpenSecretVault?: (itemId?: string | null) => void; references?: ReferenceActions; notes: Note[]; onNotes: (next: Note[]) => void; disableAnnotations?: boolean }) {
  const [stepDetail, setStepDetail] = useState<{ id: string; loading?: boolean; item?: PreviewItem }>();
  const parsed = useMemo(() => parseMessageMedia(str(m.content), false, m.role === "user"), [m.content, m.role]);
  const parsedAnn = useMemo(() => (m.role === "user" && parsed.text ? parseSentAnnotations(parsed.text) : { text: parsed.text, annotations: [] }), [m.role, parsed.text]);
  const toggleStep = (step: ToolStep) => {
    if (step.tool_name === "device.read" && step.summary) { onPreviewFile({ path: step.summary }); return; }
    if (stepDetail?.id === step.id) { setStepDetail(undefined); return; }
    onDetach();
    setStepDetail({ id: step.id, loading: true });
    void api<PreviewItem>(`preview?callId=${encodeURIComponent(step.id)}`).then((item) => setStepDetail((current) => current?.id === step.id ? { id: step.id, item } : current))
      .catch(() => setStepDetail((current) => current?.id === step.id ? { id: step.id, item: { kind: "tool", id: step.id, title: toolLabel(step.tool_name), status: step.status, content: step.preview || "暂无输出内容", createdAt: step.created_at } } : current));
  };
  const direction = str(m.a2a_direction), peer = bots.find((b) => b.id === (m.a2a_peer_id ?? m.sender_bot_id));
  const jobId = str(m.job_id), job = jobId ? jobs.get(jobId) : undefined;
  const msgId = str(m.id);
  const isOptimistic = msgId.startsWith("optimistic:");
  const annotationsDisabled = disableAnnotations || isOptimistic || !msgId;
  const cards = todoNavigation && (m.todos ?? (m.todo ? [m.todo] : [])).map(link =>
    <TodoCard key={link.id} link={link} bots={bots} {...todoNavigation}/>);
  const secretCard = m.secret;
  if (secretCard) return <article className="message assistant secret-message group-end" data-message-id={msgId}><Avatar bot={bot} allBots={bots} size={26}/><div className="message-body"><SecretCard card={secretCard} onChanged={onSecretChanged} onOpenVault={onOpenSecretVault}/>{cards}<div className="message-meta"><time title={formatTime(m.created_at)}>{formatShortTime(m.created_at)}</time></div></div></article>;
  if (m.split) return <><JobSplitCard split={m.split} jobs={jobs} bot={bot} bots={bots}/>{cards}</>;
  const kept = m.kept_bot_id ? bots.find((entry) => entry.id === m.kept_bot_id) : undefined;
  if (kept) return <><KeptBotCard kept={kept} at={Number(m.created_at)} bot={bot} bots={bots} open={select}/>{cards}</>;
  if (jobId && str(m.source_key).startsWith("job-start:")) return <><JobMarker message={m} job={job} open={jobActions.open}/>{cards}</>;
  if (str(m.cli_session_key) && str(m.source_key).startsWith("cli-dispatch")) return <><CliDispatchMarker message={m} open={onOpenCliSession}/>{cards}</>;
  if (jobId && m.job_state) return <article className="message assistant job-report group-end" data-message-id={msgId}><Avatar bot={bot} allBots={bots} size={26}/><div className="message-body"><JobReportCard message={m} job={job} hasReply={hasJobReply} busy={busy} actions={jobActions} renderContent={(value) => <AnnotatedMessage id={msgId} notes={notes} onNotes={onNotes} disabled={annotationsDisabled}><RichText value={value} onPreviewFile={onPreviewFile}/></AnnotatedMessage>} onDeleteImage={(image) => onDeleteImage(msgId, image)}/>{cards}<div className="message-meta"><time title={formatTime(m.created_at)}>{formatShortTime(m.created_at)}</time></div></div></article>;
  if (direction === "sent" || direction === "returned" || direction === "received") return <><A2AMarker direction={direction} peer={peer} bots={bots} timestamp={m.created_at} select={select}/>{cards}</>;
  if (direction === "replied" && m.role === "assistant") return <article className="message assistant a2a-reply"><Avatar bot={bot} allBots={bots} size={26}/><div className="message-body"><div className="message-author"><strong>{bot?.name ?? "助手"}</strong></div><FoldedReply content={str(m.content)} recipient={peer?.name ? str(peer.name) : "助手"}/>{cards}<time>{formatTime(m.created_at)}</time></div></article>;
  const canAct = m.role === "user" || m.role === "assistant" || m.role === "peer";
  const showTime = m.role !== "user" && (groupEnd || m.role !== "assistant");
  const showActions = canAct && actionsOpen;
  const steps = Array.isArray(m.tool_steps) ? m.tool_steps : [];
  const earliestStep = steps.reduce((min, step) => step.created_at > 0 && (min === 0 || step.created_at < min) ? step.created_at : min, 0);
  const messageAt = Number(m.created_at) || 0;
  const progressDurationMs = earliestStep > 0 && messageAt > earliestStep ? messageAt - earliestStep : undefined;
  const images = optimisticImages?.length ? [...optimisticImages, ...parsed.images] : parsed.images;
  const screenStep = steps.reduce<ToolStep | undefined>((latest, step) => step.screen ? step : latest, undefined);
  const { files } = parsed;
  const text = parsedAnn.annotations.length ? parsedAnn.text : parsed.text;
  const assistant = m.role === "assistant", document = assistant && !!text && replyLayout(text).document;
  return <article className={`message ${m.role} ${m.kind} ${joined ? "joined" : ""} ${groupEnd ? "group-end" : ""} ${document ? "has-doc" : ""}`} data-message-id={msgId} data-page={str(m.source_key).startsWith("a2a-page:") || undefined}>
    {assistant ? groupEnd ? (onAvatarClick ? <button type="button" className="message-avatar-button" aria-label={`${bot?.name ?? "助手"} 设备操作`} aria-haspopup="menu" title="唤醒或管理云电脑" onClick={(e) => onAvatarClick(e.currentTarget)}><Avatar bot={bot} allBots={bots} size={26}/></button> : <Avatar bot={bot} allBots={bots} size={26}/>) : <span className="message-gutter" aria-hidden="true"/> : null}
    <div className="message-body" {...(canAct && messageActionTarget(msgId, showActions, toggleActions))}>
      {m.role === "user" && jobId ? <div className="job-reply-label">回复后台任务：{job?.title ?? str(m.job_title)}</div> : null}
      {m.role === "peer" ? <div className="message-author"><Avatar bot={peer} allBots={bots} size={22}/>{peer?.name ?? "助手"} · {m.kind === "request" ? "发来任务" : "返回结果"}</div> : null}
      {m.stream_progress || steps.length > 0 ? <MoreContent durationMs={progressDurationMs} onDetach={onDetach}>{() => <>
        {m.stream_progress ? <ThinkingRow preview={str(m.stream_progress).split("\n")[0]}><RichText value={str(m.stream_progress)} onPreviewFile={onPreviewFile}/></ThinkingRow> : null}
        {steps.length > 0 ? <div className="step-list">{steps.map((step) => <div className="step-item" key={step.id} data-status={step.status}><button type="button" className="step-row" aria-expanded={stepDetail?.id === step.id ? "true" : "false"} onClick={() => toggleStep(step)} title={stepDetail?.id === step.id ? "点击收起" : "点击展开详情"}><StepMark icon={toolIcon(step.tool_name)} running={step.status === "running"}/><strong>{toolLabel(step.tool_name)}</strong>{step.summary ? <span className="step-chip" data-mono={monoTool(step.tool_name) || undefined}>{step.summary}</span> : null}{step.status !== "succeeded" ? <small data-status={step.status}>{statuses[step.status] ?? step.status}</small> : null}</button>{stepDetail?.id === step.id ? <div className="step-detail"><ToolStepDetail tool={step.tool_name} item={stepDetail.item} loading={stepDetail.loading}/></div> : null}</div>)}</div> : null}
      </>}</MoreContent> : null}
      {screenStep ? <AgentScreen step={screenStep} live={steps.some((step) => step.status === "executing" || step.status === "running")}/> : null}
      {m.kind === "error" && m.role !== "user" ? <FailureNotice text={str(m.content)}/> : <>
      {document ? <div data-assistant-body-task={assistant && m.kind !== "system" && str(m.task_id) ? str(m.task_id) : undefined} data-assistant-body-kind={assistant ? (str(m.kind) || "message") : undefined}><DocumentCard markdown={text} onExpand={onDetach}><AnnotatedMessage id={msgId} notes={notes} onNotes={onNotes} disabled={annotationsDisabled}><RichText value={text} onPreviewFile={onPreviewFile}/></AnnotatedMessage></DocumentCard></div> : (text || files?.length) ? <div className="bubble" data-assistant-body-task={assistant && m.kind !== "system" && text && str(m.task_id) ? str(m.task_id) : undefined} data-assistant-body-kind={assistant ? (str(m.kind) || "message") : undefined}>
        {text && <AnnotatedMessage id={msgId} notes={notes} onNotes={onNotes} disabled={annotationsDisabled}><RichText value={text} onPreviewFile={onPreviewFile}/></AnnotatedMessage>}
        {!!files?.length && <div className="message-files">
          {files.map((file, index) => <MessageFileCard key={`${file.url}:${index}`} file={file} preview={onPreviewFile} pending={isOptimistic}/>)}
        </div>}
      </div> : null}
      <MessageImages images={images} messageKey={msgId} onDelete={isOptimistic ? undefined : (image) => onDeleteImage(msgId, image)}/>
      {parsedAnn.annotations.length > 0 ? <div className="na-sent-pills"><SentDetailsPill annotations={parsedAnn.annotations}/></div> : null}
      </>}
      {m.role === "system" && str(m.source_key).startsWith("knowledge-reminder:") && text !== "[已遗忘]" && <ReminderReview onSettings={onLibrarySettings}/>}
      {assistant && m.references?.total && references ? <MessageReferences references={m.references} actions={references}/> : null}
      {assistant && m.asks?.length && askActions ? <AskCards asks={m.asks} answer={askAnswer} actions={askActions} busy={busy}/> : null}
      {cards}
      {(showTime || showActions) && <div className="message-meta">
        {showTime && <time title={formatTime(m.created_at)}>{formatShortTime(m.created_at)}</time>}
        {showActions && <span className="message-tools">
          <button type="button" className="tool-link" onClick={() => { onQuote(m); toggleActions(str(m.id)); }} title="引用回复"><CornerUpLeft size={11}/>引用</button>
          <button type="button" className="tool-link" onClick={() => onCopy(str(m.id), str(m.content))} title="复制内容">{copiedId === str(m.id) ? <><Check size={11}/>已复制</> : <><Copy size={11}/>复制</>}</button>
        </span>}
      </div>}
    </div>
  </article>;
});
/** Consecutive replies from the same assistant within five minutes read as one group. */
function sameGroup(a: RecordRow | undefined, b: RecordRow) {
  const plain = (m: RecordRow) => m.role === "assistant" && !str(m.a2a_direction) && !str(m.job_id) && !(m as { secret?: unknown }).secret;
  const gap = Number(b.created_at) - Number(a?.created_at);
  return !!a && plain(a) && plain(b) && str(a.sender_bot_id) === str(b.sender_bot_id) && gap >= 0 && gap <= 5 * 60_000;
}
