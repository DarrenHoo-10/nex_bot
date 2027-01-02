import { todoStatusLabels as labels } from "./TodoSurfaces";
import { TodoAttachmentLightbox, TodoAttachmentsSection } from "./TodoAttachments";
import "./todo-attachments.css";
import { batchResultText, editableDate, moveResultText, newTodo, todoListRevision, useTodoCache, useTodoSnapshot, type TodoAction, type TodoCache } from "./todo-api";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type MutableRefObject,
  type ReactNode,
} from "react";
import {
  ArrowUp,
  CalendarDays,
  Check,
  CheckCheck,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Circle,
  CircleCheck,
  FileText,
  Flag,
  Image as ImageIcon,
  ListTodo,
  Loader2,
  Plus,
  RotateCcw,
  Search,
  Send,
  Sparkles,
  Square,
  Trash2,
  UserRound,
  X,
} from "lucide-react";
import { AgentAvatar } from "../components/AgentAvatar";
import { FeltTaskMark } from "../components/FeltTaskMark";
import { UserAvatar } from "../components/UserAvatar";
import { desktop, statuses, type State } from "../api";
import type {
  TodoItem as Item,
  TodoStatus as Status,
} from "../../../shared/personal-todos";
import { GlowButton, GlassSwitch } from "./controls";
import { SoftSelect, DatePicker } from "./pickers";
import { pageMove } from "../ui/page-move";
import {
  isCalendarOverdue,
  shanghaiDate,
  shiftDate,
  weekDays,
  monthDays,
  inPeriod,
  matchesStatus,
  periodTitle,
} from "./calendar-model";
const priorityOptions = ["高", "普通", "低"].map((value) => ({
  value,
  label: value,
  icon: (
    <span
      className={`priority-dot priority-${value === "高" ? "high" : value === "低" ? "low" : "normal"}`}
    />
  ),
}));
function StatusIcon({ status, size = 15 }: { status: Status; size?: number }) {
  return status === "running" ? (
    <Loader2 size={size} />
  ) : status === "review" ? (
    <CircleCheck size={size} />
  ) : status === "done" ? (
    <CheckCheck size={size} />
  ) : (
    <Circle size={size} />
  );
}
function due(date: string, today: string) {
  return !date
    ? "无截止日期"
    : date === today
      ? "今天"
      : date === shiftDate(today, 1)
        ? "明天"
        : `${Number(date.slice(5, 7))}月${Number(date.slice(8))}日`;
}
function nextMonday(today: string) {
  const day = new Date(`${today}T00:00:00Z`).getUTCDay();
  return shiftDate(today, day === 0 ? 1 : 8 - day);
}
function TodoOwnerAvatar({
  owner,
  bots,
  size = 30,
}: {
  owner: string;
  bots: State["bots"];
  size?: number;
}) {
  return owner === "me" ? (
    <span className="todo-self" style={{ width: size, height: size }}>
      <UserAvatar size={size} animated={false}/>
    </span>
  ) : (
    <AgentAvatar
      bot={bots.find((b) => b.id === owner)}
      allBots={bots}
      size={size}
    />
  );
}
interface TodoRowProps {
  item: Item;
  today: string;
  bots: State["bots"];
  ownerLabel: string;
  selected: boolean;
  busy: boolean;
  moveable?: boolean;
  multiMode: boolean;
  picked: boolean;
  canMulti: boolean;
  onChoose(id: string): void;
  onToggleStatus(item: Item): void;
  onMoveToday(item: Item): void;
  onTogglePick(id: string, shiftKey: boolean): void;
  onLongPress(id: string): void;
}
function TodoRow({
  item,
  today,
  bots,
  ownerLabel,
  selected,
  busy,
  moveable = false,
  multiMode,
  picked,
  canMulti,
  onChoose,
  onToggleStatus,
  onMoveToday,
  onTogglePick,
  onLongPress,
}: TodoRowProps) {
  const pressTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pressOrigin = useRef<{ x: number; y: number } | null>(null);
  const longPressed = useRef(false);
  const clearPress = () => {
    if (pressTimer.current) {
      clearTimeout(pressTimer.current);
      pressTimer.current = null;
    }
    pressOrigin.current = null;
  };
  useEffect(() => clearPress, []);
  const handleRowClick = (e: ReactMouseEvent<HTMLButtonElement>) => {
    if (multiMode || (canMulti && (e.metaKey || e.ctrlKey))) {
      e.preventDefault();
      onTogglePick(item.id, e.shiftKey);
      return;
    }
    onChoose(item.id);
  };
  return (
    <div
      className={`todo-row status-${item.status} ${!multiMode && selected ? "is-selected" : ""} ${multiMode && picked ? "is-picked" : ""}`}
      onPointerDown={(e) => {
        if (e.pointerType === "mouse" || !canMulti || multiMode) return;
        clearPress();
        pressOrigin.current = { x: e.clientX, y: e.clientY };
        pressTimer.current = setTimeout(() => {
          pressTimer.current = null;
          longPressed.current = true;
          navigator.vibrate?.(12);
          onLongPress(item.id);
        }, 400);
      }}
      onPointerMove={(e) => {
        if (!pressOrigin.current) return;
        if (Math.hypot(e.clientX - pressOrigin.current.x, e.clientY - pressOrigin.current.y) > 10) clearPress();
      }}
      onPointerUp={clearPress}
      onPointerCancel={clearPress}
      onClickCapture={(e) => {
        if (!longPressed.current) return;
        longPressed.current = false;
        e.preventDefault();
        e.stopPropagation();
      }}
      onContextMenu={(e) => {
        if (canMulti && (multiMode || longPressed.current || pressTimer.current !== null)) e.preventDefault();
      }}
    >
      {multiMode ? (
        <button
          type="button"
          className={`todo-pick-box ${picked ? "is-picked" : ""}`}
          aria-label={`${picked ? "取消选择" : "选择"}：${item.title}`}
          aria-pressed={picked}
          disabled={busy}
          onClick={(e) => onTogglePick(item.id, e.shiftKey)}
        >
          {picked ? <Check size={13} strokeWidth={2.6} aria-hidden="true" /> : null}
        </button>
      ) : (
        <button
          type="button"
          className={`todo-check status-${item.status}`}
          aria-label={`${item.status === "done" ? "重新打开" : "完成"}：${item.title}`}
          disabled={busy || (item.status === "running" && !!item.taskId)}
          onClick={(e) => {
            if (canMulti && (e.metaKey || e.ctrlKey)) {
              e.preventDefault();
              onTogglePick(item.id, false);
              return;
            }
            onToggleStatus(item);
          }}
        >
          <StatusIcon status={item.status} size={17} />
        </button>
      )}
      <button
        type="button"
        className="todo-row-content"
        onClick={handleRowClick}
        aria-label={multiMode ? `${picked ? "取消选择" : "选择"}：${item.title}` : `打开：${item.title}`}
        aria-pressed={multiMode ? picked : selected}
      >
        <span className="todo-row-title">{item.title}</span>
        <span className="todo-row-meta">
          {item.status === "review" && (
            <span className="review-label">待验收</span>
          )}
          {item.priority === "高" && (
            <span className="todo-priority">
              <Flag size={11} />
              高优先级
            </span>
          )}
          <span className={isCalendarOverdue(item, today) ? "overdue" : ""}>
            <CalendarDays size={12} />
            {due(item.date, today)}
          </span>
          {item.steps.length > 0 && (
            <span>
              <ListTodo size={12} />
              {item.steps.filter((s) => s.done).length}/{item.steps.length}
            </span>
          )}
          {item.attachments && item.attachments.length > 0 && (
            <span>
              <ImageIcon size={12} />
              {item.attachments.length}
            </span>
          )}
        </span>
      </button>
      <button
        type="button"
        className="todo-row-owner"
        aria-label={multiMode ? `${picked ? "取消选择" : "选择"}：${item.title}` : `查看${item.title}的负责人`}
        onClick={handleRowClick}
        title={ownerLabel}
      >
        <TodoOwnerAvatar owner={item.owner} bots={bots} size={22} />
        <span className="todo-row-owner-name">{ownerLabel}</span>
      </button>
      {moveable && !multiMode && (
        <button
          className="text-button"
          disabled={busy || !editableDate(item)}
          onClick={() => onMoveToday(item)}
        >
          改到今天
        </button>
      )}
    </div>
  );
}
function Modal({
  title,
  close,
  children,
  error,
}: {
  title: string;
  close(): void;
  children: ReactNode;
  error?: string;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    ref.current?.showModal();
    ref.current?.querySelector<HTMLInputElement>("input,textarea")?.focus();
    return () => ref.current?.close();
  }, []);
  return (
    <dialog
      ref={ref}
      aria-label={title}
      className="todo-modal"
      onCancel={(e) => {
        e.preventDefault();
        close();
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) close();
      }}
    >
      <div className="todo-modal-heading">
        <h2>{title}</h2>
        <button
          type="button"
          className="icon-button"
          onClick={close}
          aria-label="关闭弹窗"
        >
          <X size={18} />
        </button>
      </div>
      <div className="todo-modal-body">
        {error && (
          <p className="todo-error" role="alert">
            {error}
          </p>
        )}
        {children}
      </div>
    </dialog>
  );
}

interface WorkspaceProps {
  state: State;
  cache?: TodoCache;
  initialItem?: { id?: string; date?: string };
  sidebar: ReactNode;
  overlay?: ReactNode;
  dark: boolean;
  collapsed: boolean;
  backRef?: MutableRefObject<(() => boolean) | undefined>;
  onNavigation(): void;
  onOpenAgent(id: string): void;
}

export function TodoWorkspace(props: WorkspaceProps) {
  return props.cache ? <TodoCalendar {...props} cache={props.cache}/> : <StandaloneWorkspace {...props}/>;
}
function StandaloneWorkspace(props: WorkspaceProps) {
  const { sync } = props.state;
  const scope = JSON.stringify([sync.coreId, sync.bootId, sync.privacyEpoch]);
  const cache = useTodoCache(scope, true, todoListRevision(props.state));
  return <TodoCalendar key={scope} {...props} cache={cache}/>;
}
function TodoCalendar({
  state, cache, initialItem, sidebar, overlay, dark, collapsed, backRef, onNavigation, onOpenAgent,
}: WorkspaceProps & { cache: TodoCache }) {
  const { items, busy, loaded, error } = useTodoSnapshot(cache);
  const supportsInbox = !!state.todoSummary;
  const today = state.todoSummary?.date ?? shanghaiDate();
  const [selected, setSelected] = useState<string | null>(initialItem?.id ?? null);
  const [filter, setFilter] = useState("all"),
    [view, setView] = useState("day"),
    [search, setSearch] = useState(""),
    [anchor, setAnchor] = useState(initialItem?.date || today);
  const previousToday = useRef(today);
  useEffect(() => {
    const previous = previousToday.current;
    previousToday.current = today;
    setAnchor(current => current === previous ? today : current);
  }, [today]);
  const [quickDate, setQuickDate] = useState<string | null>();
  const quickTarget = quickDate === undefined || (!supportsInbox && quickDate === null) ? anchor : quickDate;
  const [quick, setQuick] = useState(""),
    [toast, setToast] = useState("");
  type ModalKind = "new" | "edit" | "result" | "revise" | "delete" | "batch-delete" | null;
  const [modal, setModalState] = useState<ModalKind>(null),
    [editing, setEditing] = useState<Item | null>(null),
    [newId, setNewId] = useState(crypto.randomUUID()),
    [lightboxId, setLightboxId] = useState<string | null>(null);
  const [multiMode, setMultiMode] = useState(false);
  const [pickedIds, setPickedIds] = useState<ReadonlySet<string>>(() => new Set());
  const [lastPickedId, setLastPickedId] = useState<string | null>(null);
  const [batchPopover, setBatchPopover] = useState<"date" | "priority" | null>(null);
  const batchBarRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const pinnedScroll = useRef<number | null>(null);
  const clearPinRaf = useRef<number>(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const task = items.find((x) => x.id === selected);
  const taskImages = (task?.attachments ?? []).filter((a) => a.mime.startsWith("image/"));
  const canMulti = view === "day";
  const exitMulti = useCallback(() => {
    setMultiMode(false);
    setPickedIds(new Set());
    setLastPickedId(null);
    setBatchPopover(null);
  }, []);
  const setModal = (value: ModalKind) => {
    if (busy) return;
    if (value === "edit") setEditing(task ?? null);
    if (value === "new") setNewId(crypto.randomUUID());
    setBatchPopover(null);
    setModalState(value);
  };
  useLayoutEffect(() => {
    if (pinnedScroll.current !== null && scrollRef.current) {
      scrollRef.current.scrollTop = pinnedScroll.current;
    }
  }, [items, busy]);
  useEffect(() => () => cancelAnimationFrame(clearPinRaf.current), []);
  useEffect(() => {
    pinnedScroll.current = null;
    exitMulti();
  }, [view, anchor, filter, search, exitMulti]);
  useEffect(() => {
    if (!batchPopover) return;
    const close = (e: MouseEvent) => {
      if (!batchBarRef.current?.contains(e.target as Node)) setBatchPopover(null);
    };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [batchPopover]);
  useEffect(() => {
    setLightboxId(null);
  }, [selected]);
  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(""), 3000);
    return () => clearTimeout(timer);
  }, [toast]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (batchPopover) {
        setBatchPopover(null);
        return;
      }
      if (modal || lightboxId) return;
      if (multiMode) {
        exitMulti();
        return;
      }
      setSelected(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [batchPopover, modal, lightboxId, multiMode, exitMulti]);
  useEffect(() => {
    if (!backRef) return;
    backRef.current = () => {
      if (lightboxId) {
        setLightboxId(null);
        return true;
      }
      if (batchPopover) {
        setBatchPopover(null);
        return true;
      }
      if (modal) {
        setModalState(null);
        return true;
      }
      if (multiMode) {
        exitMulti();
        return true;
      }
      if (selected) {
        pageMove("pop", () => setSelected(null));
        return true;
      }
      return false;
    };
    return () => {
      backRef.current = undefined;
    };
  }, [backRef, batchPopover, lightboxId, modal, multiMode, exitMulti, selected]);
  const withPreservedScroll = async <T,>(work: () => Promise<T>): Promise<T> => {
    cancelAnimationFrame(clearPinRaf.current);
    pinnedScroll.current = scrollRef.current?.scrollTop ?? null;
    try {
      return await work();
    } finally {
      clearPinRaf.current = requestAnimationFrame(() => {
        if (pinnedScroll.current !== null && scrollRef.current) {
          scrollRef.current.scrollTop = pinnedScroll.current;
        }
        pinnedScroll.current = null;
      });
    }
  };
  const save = async (fields: object, message = "已保存待办") => {
    const saved = await withPreservedScroll(() => cache.save(fields));
    if (saved) setToast(message);
    return saved;
  };
  const action = async (item: Item, kind: TodoAction, feedback?: string) => {
    const updated = await withPreservedScroll(() => cache.action(item, kind, feedback));
    if (updated) setToast(kind === "start" ? "已交给 AI" : kind === "stop" ? "正在停止" : "已更新待办");
    return updated;
  };
  const moveOverdue = async (rows: Item[]) => {
    const result = await withPreservedScroll(() => cache.moveToToday(rows, today));
    if (result) setToast(moveResultText(result));
  };
  const update = (id: string, patch: Partial<Omit<Item, "date">> & { date?: string | null }) => {
    const item = items.find((x) => x.id === id);
    if (!item) return;
    if (patch.status) {
      void action(item, patch.status === "done" ? "complete" : "reopen");
      return;
    }
    void save({ ...item, ...patch });
  };
  const choose = (id: string) => setSelected(id);
  const selectPeriod = (value: string) => {
    setView(value);
    setSelected(null);
  };
  const movePeriod = (amount: number) => {
    setAnchor(shiftDate(anchor, amount, view));
    setSelected(null);
  };
  const openDay = (date: string) => {
    setAnchor(date);
    setView("day");
    setSelected(null);
  };
  const newOnDay = (date: string) => {
    setAnchor(date);
    setModal("new");
  };
  const changeStatus = (status: Status) => {
    if (task)
      void action(
        task,
        status === "done"
          ? "complete"
          : status === "running"
            ? "start"
            : task.status === "running"
              ? "stop"
              : "reopen",
      );
  };
  const addQuick = async () => {
    if (!quick.trim()) return;
    const fields = newTodo(quick.trim(), "me", quickTarget);
    if (await save(fields, "已添加待办")) {
      setQuick("");
      choose(fields.id);
    }
  };
  const ownerName = (id: string) =>
    id === "me"
      ? "我"
      : String(state.bots.find((b) => b.id === id)?.name ?? "已归档助手");
  const ownerOptions = [
    {
      value: "me",
      label: "我",
      icon: <TodoOwnerAvatar owner="me" bots={state.bots} size={28} />,
      hint: "自己完成",
    },
    ...state.bots.map((b) => ({
      value: String(b.id),
      label: String(b.name),
      icon: <TodoOwnerAvatar owner={String(b.id)} bots={state.bots} size={28} />,
    })),
  ];
  const scoped = items.filter((x) =>
    `${x.title} ${x.description} ${ownerName(x.owner)}`
      .toLowerCase()
      .includes(search.toLowerCase()),
  );
  const inRange = scoped.filter((x) => inPeriod(x.date, anchor, view)),
    filtered = inRange.filter((x) => matchesStatus(x.status, filter)),
    unscheduled = scoped.filter(
      (x) => supportsInbox && !x.date && matchesStatus(x.status, filter),
    );
  const pinOverdue = view === "day" && anchor === today;
  const overdue = pinOverdue ? scoped.filter(item => isCalendarOverdue(item, today) && matchesStatus(item.status, filter))
    .sort((a, b) => a.date.localeCompare(b.date)) : [];
  const week = weekDays(anchor),
    month = monthDays(anchor),
    title = "待办",
    groups: Status[] = ["running", "todo", "done"];
  const statusOptions = [
    { id: "all", label: "全部" },
    { id: "running", label: "进行中" },
    { id: "todo", label: "未开始" },
    { id: "done", label: "已完成" },
  ].map((x) => ({
    ...x,
    count: scoped.filter((i) => ((supportsInbox && !i.date) || inPeriod(i.date, anchor, view) || (pinOverdue && isCalendarOverdue(i, today))) && matchesStatus(i.status, x.id)).length,
  }));
  const groupedDay = groups.map((status) => ({
    status,
    list: filtered.filter((x) =>
      status === "running"
        ? x.status === "running" || x.status === "review"
        : x.status === status,
    ),
  }));
  const visibleRows = canMulti ? [...overdue, ...groupedDay.flatMap((g) => g.list), ...unscheduled] : [];
  const visibleIds = visibleRows.map((i) => i.id);
  const visibleIdSet = new Set(visibleIds);
  const activePicked = new Set<string>();
  for (const id of pickedIds) if (visibleIdSet.has(id)) activePicked.add(id);
  const pickedItems = visibleRows.filter((i) => activePicked.has(i.id));
  const allVisiblePicked = visibleIds.length > 0 && activePicked.size === visibleIds.length;
  const allPickedDone = pickedItems.length > 0 && pickedItems.every((i) => i.status === "done");
  const canBatchComplete = pickedItems.some((i) => editableDate(i) && (allPickedDone ? i.status === "done" : i.status !== "done"));
  const canBatchEdit = pickedItems.some(editableDate);
  const enterMulti = (initialId?: string) => {
    setSelected(null);
    setMultiMode(true);
    setBatchPopover(null);
    if (initialId) {
      setPickedIds(new Set([initialId]));
      setLastPickedId(initialId);
    } else {
      setPickedIds(new Set());
      setLastPickedId(null);
    }
  };
  const togglePick = (id: string, shiftKey: boolean) => {
    if (!multiMode) {
      enterMulti(id);
      return;
    }
    setPickedIds((prev) => {
      const next = new Set(prev);
      if (shiftKey && lastPickedId && visibleIdSet.has(lastPickedId)) {
        const a = visibleIds.indexOf(lastPickedId);
        const b = visibleIds.indexOf(id);
        if (a !== -1 && b !== -1) {
          const [start, end] = a < b ? [a, b] : [b, a];
          const shouldAdd = !next.has(id);
          for (let i = start; i <= end; i++) {
            const target = visibleIds[i]!;
            if (shouldAdd) next.add(target);
            else next.delete(target);
          }
          return next;
        }
      }
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
    setLastPickedId(id);
  };
  const toggleGroupPick = (rows: Item[]) => {
    const ids = rows.map((r) => r.id);
    if (!ids.length) return;
    setPickedIds((prev) => {
      const next = new Set(prev);
      const every = ids.every((id) => next.has(id));
      for (const id of ids) {
        if (every) next.delete(id);
        else next.add(id);
      }
      return next;
    });
  };
  const toggleAllVisible = () => {
    if (allVisiblePicked) setPickedIds(new Set());
    else setPickedIds(new Set(visibleIds));
  };
  const runBatchComplete = async () => {
    if (!pickedItems.length || !canBatchComplete) return;
    setBatchPopover(null);
    const kind: TodoAction = allPickedDone ? "reopen" : "complete";
    const result = await withPreservedScroll(() => cache.batchAction(pickedItems, kind));
    if (result) {
      setToast(batchResultText(kind === "reopen" ? "已重新打开" : "已完成", result));
      exitMulti();
    }
  };
  const runBatchDate = async (date: string | null) => {
    if (!pickedItems.length || !canBatchEdit) return;
    setBatchPopover(null);
    const result = await withPreservedScroll(() => cache.batchUpdate(pickedItems, { date }));
    if (result) {
      const verb = date === null ? "已移入收件箱" : date === today ? "已改到今天" : "已修改日期";
      setToast(batchResultText(verb, result));
      exitMulti();
    }
  };
  const runBatchPriority = async (priority: string) => {
    if (!pickedItems.length || !canBatchEdit) return;
    setBatchPopover(null);
    const result = await withPreservedScroll(() => cache.batchUpdate(pickedItems, { priority }));
    if (result) {
      setToast(batchResultText(`已设为${priority}优先级`, result));
      exitMulti();
    }
  };
  const runBatchDelete = async () => {
    if (!pickedItems.length) return;
    const result = await withPreservedScroll(() => cache.batchAction(pickedItems, "delete"));
    if (result) {
      setToast(batchResultText("已删除", result));
      setModalState(null);
      exitMulti();
    }
  };
  const toggleItemStatus = (item: Item) => {
    void update(item.id, { status: item.status === "done" ? "todo" : "done" });
  };
  const moveItemToday = (item: Item) => {
    void save({ ...item, date: today }, "已改到今天");
  };
  const renderRow = (item: Item, moveable = false) => (
    <TodoRow
      key={item.id}
      item={item}
      today={today}
      bots={state.bots}
      ownerLabel={ownerName(item.owner)}
      selected={selected === item.id}
      busy={busy}
      moveable={moveable}
      multiMode={multiMode}
      picked={activePicked.has(item.id)}
      canMulti={canMulti}
      onChoose={id => pageMove("push", () => choose(id))}
      onToggleStatus={toggleItemStatus}
      onMoveToday={moveItemToday}
      onTogglePick={togglePick}
      onLongPress={(id) => enterMulti(id)}
    />
  );
  return (
    <div
      className="workspace-stage"
      data-shell={desktop?.mode === "client" ? "1" : "0"}
      data-dark={dark ? "1" : "0"}
    >
      <div
        className="app rk-workspace todo-app"
        data-dark={dark ? "1" : "0"}
        data-theme="studio"
        data-left={collapsed ? "closed" : "open"}
        data-right={task ? "open" : "closed"}
        data-page="todo"
        data-mobile-detail={task ? "open" : "closed"}
      >
        {sidebar}
        <main className="todo-main">
          <header>
            <div className="header-side">
              <button
                className="bt-round todo-mobile-nav"
                aria-label="打开导航"
                onClick={onNavigation}
              >
                <ChevronLeft size={22} aria-hidden="true"/>
              </button>
              <label className="todo-header-search">
                <Search size={15} />
                <input
                  aria-label="搜索待办"
                  placeholder="搜索待办"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                />
                {search && (
                  <button
                    type="button"
                    className="todo-search-clear"
                    aria-label="清除搜索"
                    onClick={() => setSearch("")}
                  >
                    <X size={13} />
                  </button>
                )}
              </label>
            </div>
            <div className="header-actions">
              <GlowButton
                disabled={busy}
                aria-label="新增待办"
                onClick={() => setModal("new")}
              >
                <Plus size={16} />
                <span>新建待办</span>
              </GlowButton>
            </div>
          </header>
          {error && (
            <div role="alert" className="todo-error">
              {error}
              <button
                className="text-button"
                onClick={() => void cache.load()}
              >
                重新加载
              </button>
            </div>
          )}
          {!loaded && !error && (
            <div role="status" className="todo-load-state">
              正在读取待办…
            </div>
          )}
          <section
            className={`todo-content glass ${multiMode ? "is-multi" : ""}`}
            data-view={view}
            aria-busy={(!loaded && !error) || busy}
          >
            <div className="todo-header-band">
              {multiMode && (
                <div className="todo-multi-mobile-bar" role="region" aria-label="多选控制">
                  <button type="button" className="text-button" disabled={busy} onClick={exitMulti}>取消</button>
                  <strong>已选 {activePicked.size} 项</strong>
                  <button type="button" className="text-button" disabled={busy || !visibleIds.length} onClick={toggleAllVisible}>
                    {allVisiblePicked ? "取消全选" : "全选"}
                  </button>
                </div>
              )}
              <div className="todo-header-inner">
                <div className="todo-page-heading">
                  <div className="todo-heading-main">
                    <h1>
                      <FeltTaskMark tone="blue" size={28} />
                      {title}
                      <span>{overdue.length + filtered.length + unscheduled.length}</span>
                    </h1>
                    <span className="todo-heading-sep" aria-hidden="true" />
                    <div className="calendar-range">
                      <h2 aria-live="polite">{periodTitle(anchor, view)}</h2>
                      <DatePicker
                        label="选择查看日期"
                        compact
                        today={today}
                        clearable={false}
                        value={anchor}
                        onChange={(date) => {
                          if (date) setAnchor(date);
                          setSelected(null);
                        }}
                      />
                    </div>
                  </div>
                  <div className="todo-heading-controls">
                    <div className="calendar-navigation">
                      <button
                        type="button"
                        className="calendar-arrow"
                        aria-label={
                          view === "day"
                            ? "上一天"
                            : view === "week"
                              ? "上一周"
                              : "上个月"
                        }
                        onClick={() => movePeriod(-1)}
                      >
                        <ChevronLeft size={16} />
                      </button>
                      <button
                        type="button"
                        className="calendar-today"
                        onClick={() => {
                          setAnchor(today);
                          setSelected(null);
                        }}
                      >
                        今天
                      </button>
                      <button
                        type="button"
                        className="calendar-arrow"
                        aria-label={
                          view === "day"
                            ? "下一天"
                            : view === "week"
                              ? "下一周"
                              : "下个月"
                        }
                        onClick={() => movePeriod(1)}
                      >
                        <ChevronRight size={16} />
                      </button>
                    </div>
                    <GlassSwitch
                      label="时间视角"
                      className="period-switch"
                      value={view}
                      onChange={selectPeriod}
                      items={[
                        { id: "day", label: "日" },
                        { id: "week", label: "周" },
                        { id: "month", label: "月" },
                      ]}
                    />
                  </div>
                </div>
                <div className="todo-toolbar">
                  <GlassSwitch
                    label="状态筛选"
                    className="status-switch"
                    value={filter}
                    onChange={setFilter}
                    items={statusOptions}
                  />
                  {canMulti && (
                    <button
                      type="button"
                      className={`todo-multi-trigger ${multiMode ? "is-active" : ""}`}
                      aria-pressed={multiMode}
                      disabled={busy || (!multiMode && !visibleIds.length)}
                      onClick={() => (multiMode ? exitMulti() : enterMulti())}
                    >
                      {multiMode ? "取消" : "多选"}
                    </button>
                  )}
                </div>
              </div>
            </div>
            <div
              ref={scrollRef}
              className={`todo-list-scroll calendar-scroll view-${view}`}
              key={`${view}-${anchor}-${filter}`}
            >
              {overdue.length > 0 && <section className="todo-group todo-overdue-group" aria-label="已过期">
                <div className="todo-group-heading"><h2>已过期</h2><span>{overdue.length}</span>
                  {multiMode ? (
                    <button type="button" className="text-button todo-group-select" disabled={busy} onClick={() => toggleGroupPick(overdue)}>
                      {overdue.every((i) => activePicked.has(i.id)) ? "取消本组" : "本组全选"}
                    </button>
                  ) : (
                    <button className="text-button" disabled={busy || !overdue.some(editableDate)} onClick={() => void moveOverdue(overdue)}>全部改到今天</button>
                  )}
                </div>
                <div className="todo-group-list">{overdue.map(item => renderRow(item, true))}</div>
              </section>}
              {view === "day" && (filtered.length > 0 || (!overdue.length && !unscheduled.length)) && (
                <div className="day-agenda">
                  {filtered.length === 0 ? (
                    <div className="todo-empty">
                      <FeltTaskMark tone="blue" size={64} />
                      <h3>
                        {search
                          ? "没有找到相关待办"
                          : "这一天暂时没有匹配的待办"}
                      </h3>
                      <button
                        className="text-button"
                        onClick={() => newOnDay(anchor)}
                      >
                        安排一件事 <Plus size={13} />
                      </button>
                    </div>
                  ) : (
                    groupedDay.map(({ status, list }) =>
                      list.length > 0 && (
                        <section key={status} className="todo-group">
                          <div
                            className={`todo-group-heading status-${status}`}
                          >
                            <StatusIcon status={status} size={14} />
                            <h2>{labels[status]}</h2>
                            <span>{list.length}</span>
                            {multiMode && (
                              <button
                                type="button"
                                className="text-button todo-group-select"
                                disabled={busy}
                                onClick={() => toggleGroupPick(list)}
                              >
                                {list.every((i) => activePicked.has(i.id)) ? "取消本组" : "本组全选"}
                              </button>
                            )}
                          </div>
                          <div className="todo-group-list">
                            {list.map((item) => renderRow(item))}
                          </div>
                        </section>
                      ),
                    )
                  )}
                </div>
              )}
              {view === "week" && (
                <div className="calendar-week" aria-label="本周待办">
                  {week.map((day, index) => {
                    const dayItems = filtered.filter((x) => x.date === day);
                    return (
                      <section
                        className={`week-day ${day === today ? "is-today" : ""}`}
                        key={day}
                      >
                        <div className="week-day-heading">
                          <button
                            className="week-date"
                            onClick={() => openDay(day)}
                            aria-label={`查看${day}`}
                          >
                            <span>
                              {
                                [
                                  "周一",
                                  "周二",
                                  "周三",
                                  "周四",
                                  "周五",
                                  "周六",
                                  "周日",
                                ][index]
                              }
                            </span>
                            <strong>{Number(day.slice(8))}</strong>
                            {day === today && <i />}
                          </button>
                          <button
                            className="day-add"
                            onClick={() => newOnDay(day)}
                            aria-label={`在${day}添加待办`}
                          >
                            <Plus size={13} />
                          </button>
                        </div>
                        <div className="week-events">
                          {dayItems.map((item) => (
                            <button
                              key={item.id}
                              className={`calendar-task status-${item.status} ${selected === item.id ? "is-selected" : ""}`}
                              onClick={() => pageMove("push", () => choose(item.id))}
                              aria-label={`打开：${item.title}`}
                            >
                              <span className="calendar-task-heading">
                                <StatusIcon status={item.status} size={13} />
                                <small>
                                  {item.status === "review"
                                    ? "待验收"
                                    : labels[item.status]}
                                </small>
                              </span>
                              <strong>{item.title}</strong>
                              <span className="calendar-task-footer">
                                <TodoOwnerAvatar owner={item.owner} bots={state.bots} size={23} />
                                {item.priority === "高" && <Flag size={12} />}
                              </span>
                            </button>
                          ))}
                          {!dayItems.length && (
                            <span className="week-free">—</span>
                          )}
                        </div>
                      </section>
                    );
                  })}
                </div>
              )}
              {view === "month" && (
                <div className="calendar-month" aria-label="本月待办">
                  <div className="month-weekdays">
                    {["一", "二", "三", "四", "五", "六", "日"].map((day) => (
                      <span key={day}>周{day}</span>
                    ))}
                  </div>
                  <div className="month-grid">
                    {month.map((day) => {
                      const dayItems = scoped.filter(
                        (x) =>
                          x.date === day && matchesStatus(x.status, filter),
                      );
                      return (
                        <section
                          key={day}
                          className={`month-day ${day.slice(0, 7) !== anchor.slice(0, 7) ? "outside-month" : ""} ${day === today ? "is-today" : ""}`}
                        >
                          <div className="month-day-heading">
                            <button
                              className="month-date"
                              onClick={() => openDay(day)}
                              aria-label={`查看${day}`}
                            >
                              <span>
                                {Number(day.slice(8)) === 1
                                  ? `${Number(day.slice(5, 7))}月1日`
                                  : Number(day.slice(8))}
                              </span>
                            </button>
                            <button
                              className="day-add"
                              onClick={() => newOnDay(day)}
                              aria-label={`在${day}添加待办`}
                            >
                              <Plus size={12} />
                            </button>
                          </div>
                          <div className="month-events">
                            {dayItems.slice(0, 2).map((item) => (
                              <button
                                type="button"
                                key={item.id}
                                className={`month-event status-${item.status}`}
                                onClick={() => pageMove("push", () => choose(item.id))}
                                title={`${item.title} · ${labels[item.status]}`}
                                aria-label={`打开：${item.title}`}
                              >
                                <i />
                                <span>{item.title}</span>
                              </button>
                            ))}
                            {dayItems.length > 2 && (
                              <button
                                type="button"
                                className="month-more"
                                aria-label={`查看${day}其余${dayItems.length - 2}项待办`}
                                onClick={() => openDay(day)}
                              >
                                +{dayItems.length - 2}
                              </button>
                            )}
                          </div>
                          {dayItems.length > 0 && (
                            <button
                              className="month-mobile-count"
                              onClick={() => openDay(day)}
                              aria-label={`查看${day}的${dayItems.length}项待办`}
                            >
                              {dayItems.slice(0, 3).map((item) => (
                                <i key={item.id} data-status={item.status !== "done" && day < today ? "overdue" : item.status} aria-hidden="true" />
                              ))}
                              <span>{dayItems.length} 项</span>
                            </button>
                          )}
                        </section>
                      );
                    })}
                  </div>
                </div>
              )}
              {supportsInbox && <details className="unscheduled-tray" open>
                <summary>
                  <span>
                    <ListTodo size={14} />
                    收件箱<small>{unscheduled.length}</small>
                  </span>
                  <span className="todo-inbox-summary-right">
                    {multiMode && unscheduled.length > 0 && (
                      <button
                        type="button"
                        className="text-button todo-group-select"
                        disabled={busy}
                        onClick={(e) => {
                          e.preventDefault();
                          e.stopPropagation();
                          toggleGroupPick(unscheduled);
                        }}
                      >
                        {unscheduled.every((i) => activePicked.has(i.id)) ? "取消本组" : "本组全选"}
                      </button>
                    )}
                    <ChevronDown size={15} />
                  </span>
                </summary>
                <div className="todo-group-list">
                  {!unscheduled.length && <p className="todo-inbox-empty">没有无日期的待办</p>}
                  {unscheduled.map((item) => renderRow(item))}
                </div>
              </details>}
            </div>
            <div className="todo-quick-wrap">
              {multiMode ? (
                <div ref={batchBarRef} className="todo-batch-bar" role="toolbar" aria-label="批量操作">
                  <div className="todo-batch-summary">
                    <span>已选 <strong>{activePicked.size}</strong> 项</span>
                    <button type="button" className="text-button" disabled={busy || !visibleIds.length} onClick={toggleAllVisible}>
                      {allVisiblePicked ? "取消全选" : "全选"}
                    </button>
                  </div>
                  <div className="todo-batch-actions">
                    <button
                      type="button"
                      className="todo-batch-btn"
                      disabled={busy || !canBatchComplete}
                      onClick={() => void runBatchComplete()}
                    >
                      {allPickedDone ? <RotateCcw size={15} aria-hidden="true" /> : <Check size={15} aria-hidden="true" />}
                      <span>{allPickedDone ? "重新打开" : "完成"}</span>
                    </button>
                    <div className="todo-batch-anchor">
                      <button
                        type="button"
                        className={`todo-batch-btn ${batchPopover === "date" ? "is-open" : ""}`}
                        aria-expanded={batchPopover === "date"}
                        disabled={busy || !canBatchEdit}
                        onClick={() => setBatchPopover((current) => (current === "date" ? null : "date"))}
                      >
                        <CalendarDays size={15} aria-hidden="true" />
                        <span>改日期</span>
                      </button>
                      {batchPopover === "date" && (
                        <div className="todo-batch-popover" role="menu" aria-label="选择目标日期">
                          <button type="button" role="menuitem" onClick={() => void runBatchDate(today)}>今天</button>
                          <button type="button" role="menuitem" onClick={() => void runBatchDate(shiftDate(today, 1))}>明天</button>
                          <button type="button" role="menuitem" onClick={() => void runBatchDate(nextMonday(today))}>下周一</button>
                          {supportsInbox && (
                            <button type="button" role="menuitem" onClick={() => void runBatchDate(null)}>无日期（收件箱）</button>
                          )}
                          <div className="todo-batch-date-custom">
                            <span>指定日期</span>
                            <DatePicker label="指定日期" clearable={false} today={today} value={today}
                              onChange={(date) => { if (date) void runBatchDate(date); }}/>
                          </div>
                        </div>
                      )}
                    </div>
                    <div className="todo-batch-anchor">
                      <button
                        type="button"
                        className={`todo-batch-btn ${batchPopover === "priority" ? "is-open" : ""}`}
                        aria-expanded={batchPopover === "priority"}
                        disabled={busy || !canBatchEdit}
                        onClick={() => setBatchPopover((current) => (current === "priority" ? null : "priority"))}
                      >
                        <Flag size={15} aria-hidden="true" />
                        <span>优先级</span>
                      </button>
                      {batchPopover === "priority" && (
                        <div className="todo-batch-popover" role="menu" aria-label="选择优先级">
                          {priorityOptions.map((opt) => (
                            <button key={opt.value} type="button" role="menuitem" onClick={() => void runBatchPriority(opt.value)}>
                              {opt.icon}
                              <span>{opt.label}</span>
                            </button>
                          ))}
                        </div>
                      )}
                    </div>
                    <button
                      type="button"
                      className="todo-batch-btn is-danger"
                      disabled={busy || !pickedItems.length}
                      onClick={() => setModal("batch-delete")}
                    >
                      <Trash2 size={15} aria-hidden="true" />
                      <span>删除</span>
                    </button>
                  </div>
                  <button type="button" className="icon-button todo-batch-close" aria-label="退出多选" disabled={busy} onClick={exitMulti}>
                    <X size={16} />
                  </button>
                </div>
              ) : (
                <form
                className="todo-quick"
                onSubmit={(e) => {
                  e.preventDefault();
                  addQuick();
                }}
              >
                <button
                  type="button"
                  className="icon-button"
                  aria-label="填写完整待办"
                  onClick={() => setModal("new")}
                >
                  <Plus size={18} />
                </button>
                <input
                  ref={inputRef}
                  placeholder="添加待办"
                  aria-label="快速添加待办"
                  value={quick}
                  onChange={(e) => setQuick(e.target.value)}
                  maxLength={120}
                />
                <DatePicker label="新待办日期" clearable={supportsInbox} today={today} value={quickTarget ?? ""} onChange={setQuickDate} />
                <button
                  className="todo-send"
                  type="submit"
                  disabled={busy || !quick.trim()}
                  aria-label="添加待办"
                >
                  <ArrowUp size={16} />
                </button>
              </form>
              )}
            </div>
          </section>
        </main>
        {task && (
          <aside className="todo-detail glass" aria-label="待办详情">
            <div className="todo-detail-top">
              <span className={`todo-status-pill status-${task.status}`}>
                <StatusIcon status={task.status} />
                {labels[task.status]}
              </span>
              <div>
                <button
                  type="button"
                  className="icon-button todo-icon-danger"
                  aria-label="删除待办"
                  onClick={() => setModal("delete")}
                >
                  <Trash2 size={15} />
                </button>
                <button
                  className="icon-button"
                  aria-label="关闭详情"
                  onClick={() => pageMove("pop", () => setSelected(null))}
                >
                  <X size={18} />
                </button>
              </div>
            </div>
            <div className="todo-detail-scroll">
              <button
                disabled={busy || (task.status === "running" && !!task.taskId)}
                className="todo-edit-title"
                onClick={() => setModal("edit")}
                title="编辑待办"
              >
                <h2>{task.title}</h2>
              </button>
              <div className="todo-properties">
                <div>
                  <span>
                    <UserRound size={14} />
                    负责人
                  </span>
                  <SoftSelect
                    label="负责人"
                    options={ownerOptions}
                    value={task.owner}
                    disabled={
                      busy || (task.status === "running" && !!task.taskId)
                    }
                    onChange={(owner) => update(task.id, { owner })}
                  />
                </div>
                <div>
                  <span>
                    <CalendarDays size={14} />
                    截止日期
                  </span>
                  <DatePicker
                    label="截止日期"
                    clearable={supportsInbox}
                    today={today}
                    disabled={
                      busy || (task.status === "running" && !!task.taskId)
                    }
                    value={task.date}
                    onChange={(date) => update(task.id, { date })}
                  />
                </div>
                <div>
                  <span>
                    <Flag size={14} />
                    优先级
                  </span>
                  <SoftSelect
                    label="优先级"
                    disabled={
                      busy || (task.status === "running" && !!task.taskId)
                    }
                    options={priorityOptions}
                    value={task.priority}
                    onChange={(priority) => update(task.id, { priority })}
                  />
                </div>
              </div>

              <section className="todo-description">
                <div className="todo-section-title">
                  <h3>完成要求</h3>
                  <button
                    disabled={
                      busy || (task.status === "running" && !!task.taskId)
                    }
                    className="text-button"
                    onClick={() => setModal("edit")}
                  >
                    编辑
                  </button>
                </div>
                <p>{task.description || "还没有添加说明"}</p>
              </section>
              {task.attachments && task.attachments.length > 0 && (
                <TodoAttachmentsSection
                  attachments={task.attachments}
                  onOpenImage={setLightboxId}
                />
              )}
              {task.steps.length > 0 && (
                <section className="todo-checklist">
                  <div className="todo-section-title">
                    <h3>步骤</h3>
                    <span>
                      {task.steps.filter((s) => s.done).length} /{" "}
                      {task.steps.length}
                    </span>
                  </div>
                  {task.steps.map((step, i) => (
                    <label className={step.done ? "is-done" : ""} key={i}>
                      <input
                        type="checkbox"
                        disabled={
                          busy || (task.status === "running" && !!task.taskId)
                        }
                        checked={step.done}
                        onChange={() =>
                          update(task.id, {
                            steps: task.steps.map((s, n) =>
                              n === i ? { ...s, done: !s.done } : s,
                            ),
                          })
                        }
                      />
                      <span>{step.text}</span>
                    </label>
                  ))}
                </section>
              )}
              {(task.status === "review" || task.status === "done") &&
                task.result && (
                  <section className="todo-delivery">
                    <div className="todo-delivery-by">
                      <TodoOwnerAvatar owner={task.owner} bots={state.bots} size={30} />
                      <div>
                        <strong>{ownerName(task.owner)}</strong>
                        <span>
                          {task.status === "done"
                            ? "已确认完成"
                            : "已完成，等你看看"}
                        </span>
                      </div>
                      <Sparkles size={15} />
                    </div>
                    <button
                      className="todo-result"
                      onClick={() => setModal("result")}
                    >
                      <span className="todo-file-icon">
                        <FileText size={20} />
                      </span>
                      <span>
                        <strong>
                          {task.result?.split("\n")[0] || task.title}
                        </strong>
                        <small>查看交付内容</small>
                      </span>
                      <ChevronRight size={16} />
                    </button>
                  </section>
                )}
              {task.status === "running" && task.taskId && (
                <section className="todo-running">
                  <span>
                    <Loader2 size={15} />
                    {statuses[task.taskStatus ?? "running"] ?? "进行中"}
                  </span>
                  <button
                    className="text-button"
                    onClick={() => onOpenAgent(task.owner)}
                  >
                    打开对话与审批 <ChevronRight size={13} />
                  </button>
                </section>
              )}
              {task.status === "todo" &&
                task.taskStatus &&
                ["failed", "rejected", "cancelled"].includes(
                  task.taskStatus,
                ) && (
                  <section className="todo-running">
                    <span>{statuses[task.taskStatus]}</span>
                    <p>{task.result}</p>
                  </section>
                )}
              <details className="todo-activity-fold" key={task.id}>
                <summary>
                  <span>
                    动态记录 <small>{task.log.length}</small>
                  </span>
                  <ChevronDown size={14} />
                </summary>
                <section className="todo-activity">
                  {task.log.map((log, i) => (
                    <div key={i}>
                      <span className="todo-timeline-dot" />
                      <div>
                        <p>{log}</p>
                        <small>{i === 0 ? "最近更新" : "此前"}</small>
                      </div>
                    </div>
                  ))}
                </section>
              </details>
            </div>
            <footer className="todo-detail-footer">
              {task.status === "review" ? (
                <>
                  <button
                    className="todo-secondary"
                    onClick={() => setModal("revise")}
                  >
                    继续修改
                  </button>
                  <GlowButton
                    disabled={busy}
                    className=""
                    onClick={() => changeStatus("done")}
                  >
                    <Check size={15} />
                    确认完成
                  </GlowButton>
                </>
              ) : task.status === "running" && !task.taskId ? (
                <>
                  <button
                    className="todo-secondary"
                    disabled={busy}
                    onClick={() => void action(task, "stop")}
                  >
                    暂停处理
                  </button>
                  <GlowButton
                    disabled={busy}
                    onClick={() => changeStatus("done")}
                  >
                    <Check size={15} />
                    标记完成
                  </GlowButton>
                </>
              ) : task.status === "running" ? (
                <button
                  className="todo-secondary todo-full"
                  onClick={() => changeStatus("todo")}
                >
                  <Square size={13} />
                  停止执行
                </button>
              ) : task.status === "done" ? (
                <button
                  className="todo-secondary todo-full"
                  onClick={() => changeStatus("todo")}
                >
                  重新打开
                </button>
              ) : task.owner === "me" ? (
                <>
                  <button
                    className="todo-secondary"
                    disabled={busy}
                    onClick={() => void action(task, "begin")}
                  >
                    开始处理
                  </button>
                  <GlowButton
                    disabled={busy}
                    onClick={() => changeStatus("done")}
                  >
                    <Check size={15} />
                    标记完成
                  </GlowButton>
                </>
              ) : (
                <GlowButton
                  disabled={busy}
                  className="todo-full"
                  onClick={() => changeStatus("running")}
                >
                  <Sparkles size={15} />
                  交给{ownerName(task.owner)}
                </GlowButton>
              )}
            </footer>
          </aside>
        )}
        {toast && (
          <div role="status" className="todo-toast">
            <CircleCheck size={16} />
            {toast}
          </div>
        )}
        {(modal === "new" || modal === "edit") && (
          <Modal
            error={error}
            title={modal === "new" ? "新建待办" : "编辑待办"}
            close={() => setModal(null)}
          >
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                const data = new FormData(e.currentTarget);
                const fields = {
                  id: modal === "edit" ? editing!.id : newId,
                  version: modal === "edit" ? editing!.version : 0,
                  title: String(data.get("title")).trim(),
                  description: String(data.get("description")),
                  owner: String(data.get("owner")),
                  date: String(data.get("date") ?? "") || (supportsInbox ? null : today),
                  priority: String(data.get("priority")),
                  steps: modal === "edit" ? editing!.steps : [],
                };
                if (await save(fields)) {
                  setModalState(null);
                  choose(fields.id);
                }
              }}
            >
              <fieldset className="todo-form-fieldset" disabled={busy}>
                <label className="todo-form-field">
                  要做什么
                  <input
                    autoFocus
                    name="title"
                    aria-label="待办标题"
                    placeholder="例如：整理这周的项目进展"
                    defaultValue={modal === "edit" ? editing?.title : ""}
                    required
                    maxLength={120}
                  />
                </label>
                <label className="todo-form-field">
                  完成要求
                  <textarea
                    name="description"
                    aria-label="完成要求"
                    placeholder="希望得到什么结果？"
                    rows={4}
                    maxLength={4000}
                    defaultValue={modal === "edit" ? editing?.description : ""}
                  />
                </label>
                <div className="todo-form-row">
                  <div className="todo-form-field">
                    <span>交给谁</span>
                    <SoftSelect
                      label="交给谁"
                      name="owner"
                      options={ownerOptions}
                      defaultValue={modal === "edit" ? editing?.owner : "me"}
                      disabled={
                        modal === "edit" && editing?.status === "running" && !!editing.taskId
                      }
                    />
                  </div>
                  <div className="todo-form-field">
                    <span>截止日期</span>
                    <DatePicker
                      label="截止日期"
                      clearable={supportsInbox}
                      today={today}
                      name="date"
                      defaultValue={modal === "edit" ? editing?.date : anchor}
                    />
                  </div>
                  <div className="todo-form-field">
                    <span>优先级</span>
                    <SoftSelect
                      label="优先级"
                      name="priority"
                      options={priorityOptions}
                      defaultValue={
                        modal === "edit" ? editing?.priority : "普通"
                      }
                    />
                  </div>
                </div>
                <div className="todo-modal-actions">
                  <button
                    type="button"
                    className="todo-secondary"
                    onClick={() => setModal(null)}
                  >
                    取消
                  </button>
                  <GlowButton type="submit">
                    {modal === "new" ? "添加待办" : "保存修改"}
                  </GlowButton>
                </div>
              </fieldset>
            </form>
          </Modal>
        )}
        {modal === "result" && task && (
          <Modal error={error} title="交付内容" close={() => setModal(null)}>
            <pre className="todo-result-document">{task.result}</pre>
            {task.status === "review" && (
              <div className="todo-modal-actions">
                <button
                  className="todo-secondary"
                  onClick={() => {
                    setModal("revise");
                  }}
                >
                  继续修改
                </button>
                <GlowButton
                  disabled={busy}
                  className=""
                  onClick={async () => {
                    if (task && (await action(task, "complete")))
                      setModalState(null);
                  }}
                >
                  确认完成
                </GlowButton>
              </div>
            )}
          </Modal>
        )}
        {modal === "revise" && task && (
          <Modal error={error} title="继续修改" close={() => setModal(null)}>
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                const message = String(
                  new FormData(e.currentTarget).get("message"),
                ).trim();
                if (message && task && (await action(task, "start", message)))
                  setModalState(null);
              }}
            >
              <fieldset className="todo-form-fieldset" disabled={busy}>
                <label className="todo-form-field">
                  告诉 AI 要调整什么
                  <textarea
                    autoFocus
                    required
                    name="message"
                    maxLength={2000}
                    placeholder="例如：补充每项工作的下一步安排"
                    rows={4}
                  />
                </label>
                <div className="todo-modal-actions">
                  <GlowButton disabled={busy} className="">
                    <Send size={14} />
                    提交修改要求
                  </GlowButton>
                </div>
              </fieldset>
            </form>
          </Modal>
        )}
        {modal === "delete" && task && (
          <Modal
            error={error}
            title="删除这条待办？"
            close={() => setModal(null)}
          >
            <p className="todo-modal-copy">{task.title}</p>
            <div className="todo-modal-actions">
              <button
                type="button"
                className="todo-secondary"
                onClick={() => setModal(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="todo-danger"
                disabled={busy}
                onClick={async () => {
                  if (await action(task, "delete")) {
                    setSelected(null);
                    setModalState(null);
                  }
                }}
              >
                删除
              </button>
            </div>
          </Modal>
        )}
        {modal === "batch-delete" && pickedItems.length > 0 && (
          <Modal
            error={error}
            title={`删除这 ${pickedItems.length} 条待办？`}
            close={() => setModal(null)}
          >
            <p className="todo-modal-copy">删除后无法恢复。</p>
            <div className="todo-modal-actions">
              <button
                type="button"
                className="todo-secondary"
                onClick={() => setModal(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="todo-danger"
                disabled={busy}
                onClick={() => void runBatchDelete()}
              >
                删除
              </button>
            </div>
          </Modal>
        )}
        {lightboxId && taskImages.length > 0 && (
          <TodoAttachmentLightbox
            images={taskImages}
            activeId={lightboxId}
            onSelect={setLightboxId}
            onClose={() => setLightboxId(null)}
          />
        )}
        {overlay}
      </div>
    </div>
  );
}
