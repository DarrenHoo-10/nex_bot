import { knowledgeInsights } from "./knowledge-insights.ts";
import { reminderKeywords, reminderPriority } from "./reminder-priority.ts";
import { reminderKinds, type ReminderKind, type ReminderInsight, type ReminderInterests, type ReminderOptions, type ReminderView } from "../../shared/knowledge-reminders.ts";
import type { AgentModule } from "./agents.ts";
import { IdentityError } from "./identity-provider.ts";
import type { MemoryBookshelf } from "./memory-bookshelf.ts";
import { hash, now, type CoreStore } from "./store.ts";
import { todayForTodos } from "./todos.ts";

const DAY = 86_400_000;
const PREF = "memory.reminders";
type Options = ReminderOptions & ReminderInterests;
const defaults: Options = {
  discover: false, audit: false, enabled: false, botId: "", hour: 10, days: 7, timeZone: "Asia/Shanghai", focus: "", muted: "", useTopics: true,
};
type Candidate = {
  key: string; title: string; reason: string; kind: ReminderKind; updatedAt: number;
  insight?: ReminderInsight;
  high: boolean; muted: boolean; rank: number;
};
type Mark = { sent: number; requested?: boolean } | { later: string } | { dismissed: true } | { reviewed: number };
interface State {
  options: Options;
  // Opaque IDs only. The underlying records, not notification history, own titles and visibility.
  marks: Record<string, Mark>;
  lastDay?: string;
  lastAt?: number;
}

function clock(at: number, timeZone: string) {
  const parts = new Intl.DateTimeFormat("en-CA", { timeZone, year: "numeric", month: "2-digit",
    day: "2-digit", hour: "2-digit", hourCycle: "h23" }).formatToParts(at);
  const part = (name: string) => parts.find(p => p.type === name)!.value;
  return { day: [part("year"), part("month"), part("day")].join("-"), hour: Number(part("hour")) };
}

function available(mark: Mark | undefined, day: string) {
  return !mark || ("later" in mark && mark.later <= day);
}

export class KnowledgeReminders {
  private scanned = "";
  private audited = "";
  constructor(
    private readonly store: CoreStore,
    private readonly shelf: Pick<MemoryBookshelf, "savedChanges" | "reminderTopics" | "insightSources">,
    private readonly agents: Pick<AgentModule, "publish">,
  ) {}

  private load(): { state: State; version: number } {
    const row = this.store.get("SELECT version,value_json FROM user_preferences WHERE key=?", PREF);
    if (!row) return { version: 0, state: { options: { ...defaults }, marks: {} } };
    // Initial versions stored no keywords. Never silently discard a mute list on a decryption error.
    const { encryptedInterests, ...state } = JSON.parse(String(row.value_json)) as State & { encryptedInterests?: string };
    const interests = encryptedInterests ? JSON.parse(this.store.decrypt(encryptedInterests)) : {};
    state.options = { ...defaults, ...state.options, ...interests };
    return { version: Number(row.version), state };
  }

  private save(state: State, at: number) {
    const { focus, muted, mutedKinds, ...options } = state.options;
    const encryptedInterests = this.store.encrypt(JSON.stringify({ focus, muted, mutedKinds }));
    this.store.run(`INSERT INTO user_preferences(key,value_json,updated_at) VALUES(?,?,?)
      ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,version=version+1,updated_at=excluded.updated_at`,
      PREF, JSON.stringify({ ...state, options, encryptedInterests }), at);
  }

  private bots() {
    return this.store.all(`SELECT id,name FROM bots WHERE workspace_id=? AND owner_user_id=?
      AND status='active' ORDER BY created_at,id`, this.store.workspace, this.store.owner)
      .map(row => ({ id: String(row.id), name: String(row.name) }));
  }

  private candidates(options: Options, at: number): Candidate[] {
    if (!options.enabled) return [];
    const mutedKinds = new Set(options.mutedKinds ?? []);
    const today = todayForTodos(new Date(at));
    const classify = reminderPriority(options, options.useTopics ? this.shelf.reminderTopics(options.botId) : []);
    const rows = this.store.all(`SELECT id,title,status,updated_at,version,priority,due_date,undated FROM todos
      WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NULL AND status IN ('todo','review')
      AND updated_at<=? AND (status='review' OR undated=1 OR due_date<=?)
      AND NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=todos.task_id)
      AND NOT EXISTS (SELECT 1 FROM memory_alerts a WHERE a.todo_id=todos.id AND a.cleared_at IS NOT NULL)`,
      this.store.workspace, this.store.owner, at - options.days * DAY, today);
    const items: Candidate[] = rows.map(row => {
      const days = Math.floor((at - Number(row.updated_at)) / DAY);
      const kind = row.status === "review" ? "review" : "todo";
      const title = String(row.title);
      const overdue = !row.undated && !!row.due_date && String(row.due_date) < today;
      const { why, ...priority } = classify({ title, kind, priority: String(row.priority), overdue });
      const age = kind === "review" ? `等待验收已有 ${days} 天` : `待办已有 ${days} 天未更新`;
      return { key: hash(JSON.stringify(["todo", row.id, row.version])), title, kind, ...priority,
        updatedAt: Number(row.updated_at), reason: why ? age + " · " + why : age };
    });
    const discover = !!options.discover && !mutedKinds.has("connection");
    const audit = !!options.audit && !mutedKinds.has("audit");
    const insights = discover || audit
      ? knowledgeInsights(this.shelf.insightSources(options.botId, discover && options.useTopics), { ...options, discover, audit }, at)
      : undefined;
    for (const finding of insights?.findings ?? []) {
      const connection = finding.insight.kind === "connection";
      items.push({ ...finding, kind: connection ? "connection" : "audit", muted: false,
        rank: finding.high ? 101 : finding.insight.kind === "conflict" ? 42 : connection ? 32 : 22 });
    }
    if (!mutedKinds.has("chapter")) {
      for (const chapter of this.shelf.savedChanges()) {
        // A disputed chapter must not bypass review by also qualifying as an unread update.
        if (insights?.disputed.has(chapter.id)) continue;
        const { why, ...priority } = classify({ title: chapter.title, kind: "chapter" });
        items.push({ key: hash(JSON.stringify(["chapter", chapter.id, chapter.revision])), kind: "chapter", ...priority,
          updatedAt: chapter.updatedAt, title: chapter.title, reason: "收藏章节有未读更新" + (why ? " · " + why : "") });
      }
    }
    return items.filter(item => !mutedKinds.has(item.kind)).sort((a, b) => b.rank - a.rank || a.updatedAt - b.updatedAt || a.key.localeCompare(b.key));
  }

  view(at = now()): ReminderView {
    const { state, version } = this.load();
    const bots = this.bots();
    const day = clock(at, state.options.timeZone).day;
    const items = this.candidates(state.options, at).flatMap(({ key, kind, title, reason, high, muted, insight }) => {
      const mark = state.marks[key];
      const sent = mark && "sent" in mark ? mark.sent : 0;
      if (!sent && !available(mark, day)) return [];
      const requested = !muted && !!mark && ("later" in mark || ("sent" in mark && mark.requested === true));
      return [{ key, kind, title, insight, reason: requested ? reason + " · 已预约" : reason, high: high || requested, muted, sent, notified: !!sent }];
    });
    // Keep the latest digest accessible even when there are more than twenty candidates.
    const priority = (sent: number) => !sent ? 1 : sent === state.lastAt ? 0 : 2;
    items.sort((a, b) => priority(a.sent) - priority(b.sent) || b.sent - a.sent);
    // Keep the last digest at the top, but leave room for silent reviews even with a large todo backlog.
    const reserved = new Set(items.filter(i => !i.sent && i.insight && i.insight.kind !== "connection").slice(0, 3));
    const rest = items.filter(i => !reserved.has(i)).slice(0, 20 - reserved.size);
    const shown = new Set([...rest, ...reserved]);
    return { ...state.options, version, bots, botId: state.options.botId || bots[0]?.id || "",
      items: items.filter(i => shown.has(i)).map(({ sent: _sent, ...item }) => item) };
  }

  update(data: Record<string, unknown>, at = now()): ReminderView {
    return this.store.transaction(() => {
      const { state, version } = this.load();
      if (data.version !== version) throw new IdentityError(409, "提醒已变化，请刷新后重试");
      if ("action" in data) {
        const { key, action } = data;
        if (typeof key !== "string" || (action !== "later" && action !== "dismiss" && action !== "reviewed" && action !== "mute-kind")) throw new IdentityError(400, "提醒操作无效");
        const target = this.view(at).items.find(item => item.key === key);
        const issue = target?.insight?.kind === "conflict" || target?.insight?.kind === "stale";
        if (!target || (action === "later" && (target.muted || issue)) || (action === "reviewed" && !issue))
          throw new IdentityError(409, "这条提醒已变化，请刷新");
        if (action === "mute-kind") {
          state.options.mutedKinds = [...(state.options.mutedKinds ?? []), target.kind];
        } else {
          // Three local calendar days, even if the user clicks after this morning's window or during a DST change.
          const today = clock(at, state.options.timeZone).day;
          const later = new Date(Date.parse(today + "T00:00:00Z") + 3 * DAY).toISOString().slice(0, 10);
          state.marks[key] = action === "later" ? { later } : action === "reviewed" ? { reviewed: at } : { dismissed: true };
        }
      } else {
        const { enabled, botId, hour, timeZone, days } = data;
        if (typeof enabled !== "boolean" || typeof botId !== "string" || botId.length > 100 ||
            typeof hour !== "number" || !Number.isInteger(hour) || hour < 8 || hour > 20 ||
            typeof days !== "number" || ![3, 7, 14].includes(days) ||
            typeof timeZone !== "string" || !timeZone || timeZone.length > 100) throw new IdentityError(400, "提醒设置无效");
        try { clock(at, timeZone); } catch { throw new IdentityError(400, "提醒时区无效"); }
        if (enabled && !this.bots().some(b => b.id === botId)) throw new IdentityError(409, "请重新选择提醒助手");
        // Older clients can still change timing without overwriting the user's filters.
        const focus = reminderKeywords(data.focus === undefined ? state.options.focus : data.focus);
        const muted = reminderKeywords(data.muted === undefined ? state.options.muted : data.muted);
        const useTopics = data.useTopics === undefined ? state.options.useTopics : data.useTopics;
        if (typeof useTopics !== "boolean") throw new IdentityError(400, "常驻主题选项无效");
        const discover = data.discover === undefined ? state.options.discover : data.discover;
        const audit = data.audit === undefined ? state.options.audit : data.audit;
        if (typeof discover !== "boolean" || typeof audit !== "boolean") throw new IdentityError(400, "知识复核或发现选项无效");
        const mutedKinds = data.mutedKinds === undefined ? state.options.mutedKinds : data.mutedKinds;
        if (mutedKinds !== undefined && (!Array.isArray(mutedKinds) || mutedKinds.length > reminderKinds.length ||
            mutedKinds.some(kind => !reminderKinds.includes(kind)) || new Set(mutedKinds).size !== mutedKinds.length))
          throw new IdentityError(400, "提醒类别无效");
        state.options = { enabled, botId, hour, timeZone, days, focus, muted, useTopics, discover, audit, mutedKinds };
      }
      this.save(state, at);
      return this.view(at);
    });
  }

  /** APNs authorization is async. Recheck the exact digest against live records and filters before delivery. */
  canNotify(botId: string, source: string, at = now()) {
    const { state } = this.load();
    if (!state.options.enabled || state.options.botId !== botId || !state.lastAt ||
        source !== "knowledge-reminder:" + state.lastDay || !this.bots().some(b => b.id === botId)) return false;
    const { day, hour } = clock(at, state.options.timeZone);
    if (day !== state.lastDay || hour !== state.options.hour) return false;
    return this.candidates(state.options, at).some(item => {
      const mark = state.marks[item.key];
      return !item.muted && mark && "sent" in mark && mark.sent === state.lastAt && (item.high || mark.requested);
    });
  }

  private quiet(state: State, at: number) {
    if (!state.lastAt) return false;
    const elapsed = at - state.lastAt;
    if (elapsed < 3 * DAY) return true;
    // Check this exact digest against the inbox cursor, independently of other messages and Bot changes.
    return elapsed < 7 * DAY && !!this.store.get(`SELECT 1 FROM visible_agent_messages m
      JOIN agent_inboxes i ON i.bot_id=m.bot_id WHERE m.source_key=? AND m.seq>i.read_seq
      AND m.workspace_id=? AND m.owner_user_id=? AND m.content<>'[已遗忘]'`,
      "knowledge-reminder:" + state.lastDay, this.store.workspace, this.store.owner);
  }

  private due(state: State, at: number) {
    if (!state.options.enabled) return;
    const { day, hour } = clock(at, state.options.timeZone);
    if (hour !== state.options.hour || day === state.lastDay || (state.lastAt && at - state.lastAt < 20 * 3600_000)) return;
    if (this.quiet(state, at) && !Object.values(state.marks).some(mark => "later" in mark && mark.later <= day)) return;
    return day;
  }

  private auditDue(state: State, at: number) {
    if (!state.options.enabled || !state.options.audit || state.options.mutedKinds?.includes("audit")) return;
    const { day, hour } = clock(at, state.options.timeZone);
    return hour === state.options.hour && this.audited !== day ? day : undefined;
  }

  /** Authorize only inside the selected hour. Re-read state after authorization and publish atomically. */
  async tick(authorize: () => Promise<boolean>, time = now): Promise<boolean> {
    const before = this.load();
    const start = time();
    const day = this.due(before.state, start) ?? this.auditDue(before.state, start);
    if (!day || this.scanned === day + ":" + before.version || !await authorize()) return false;
    return this.store.transaction(() => {
      const at = time();
      const { state, version } = this.load();
      const deliver = this.due(state, at) === day;
      const audit = this.auditDue(state, at) === day;
      if (version !== before.version || (!deliver && !audit)) return false;
      if (!this.bots().some(b => b.id === state.options.botId)) return false;
      const candidates = this.candidates(state.options, at);
      // Daily checks continue during notification backoff. Only counts survive the scan.
      // On opening the list we always re-resolve sources and their current permissions.
      if (audit) {
        const open = candidates.filter(c => c.kind === "audit" && !state.marks[c.key]);
        if (!this.store.get(`SELECT 1 FROM audit_records WHERE workspace_id=? AND entity_type='library'
            AND entity_id=? AND action='memory.library.review'`, this.store.workspace, day)) {
          this.store.audit("memory.library.review", "library", day, {
            stale: open.filter(c => c.insight?.kind === "stale").length,
            conflicts: open.filter(c => c.insight?.kind === "conflict").length,
          });
        }
        this.audited = day;
      }
      if (!deliver) return false;
      const quiet = this.quiet(state, at);
      // A requested follow-up cannot open the quiet period to unrelated automatic suggestions.
      const eligible = candidates.filter(c => {
        const mark = state.marks[c.key];
        return c.kind !== "audit" && !c.muted && available(mark, day) && (mark ? "later" in mark : c.high && !quiet);
      }).sort((a, b) => Number(!!state.marks[b.key]) - Number(!!state.marks[a.key]));
      // Never let a burst of related pages fill the digest. Explicit follow-ups keep priority.
      const discovery = eligible.find(c => c.kind === "connection" && !state.marks[c.key]);
      const pending = eligible.filter(c => c.kind !== "connection" || state.marks[c.key] || c === discovery).slice(0, 2);
      if (!pending.length) {
        this.scanned = day + ":" + version;
        return false;
      }
      const lines = (["review", "todo", "chapter", "connection"] as const).flatMap(kind => {
        const n = pending.filter(c => c.kind === kind).length;
        if (!n) return [];
        return [kind === "review" ? `${n} 项结果等你验收` : kind === "todo" ?
          `${n} 项待办至少 ${state.options.days} 天没有更新` :
          kind === "connection" ? `${n} 份新资料与你关注的内容相关` : `${n} 个收藏章节有未读更新`];
      });
      const content = lines.join("，") + "。有空时可以看看，暂时不处理的也可以推迟 3 天。";
      const message = this.agents.publish(state.options.botId, "system", "message", content,
        "knowledge-reminder:" + day, null, null, at);
      if (!message) return false;
      for (const item of pending) state.marks[item.key] = { sent: at, requested: !!state.marks[item.key] };
      state.lastAt = at;
      state.lastDay = day;
      this.save(state, at);
      return true;
    });
  }
}
