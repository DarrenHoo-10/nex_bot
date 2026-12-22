import type { ReminderInsight, ReminderInterests } from "../../shared/knowledge-reminders.ts";
import { hash } from "./store.ts";
import { mentions, normalize } from "./reminder-priority.ts";

const DAY = 86_400_000;

export interface InsightSource {
  id: string;
  revision: string;
  title: string;
  text: string;
  updatedAt: number;
  saved: boolean;
  seen: boolean;
  topic?: boolean;
  bookId?: string;
  documentId?: string;
  links?: Set<string>;
}

export interface Finding {
  key: string;
  title: string;
  reason: string;
  insight: ReminderInsight;
  high: boolean;
  updatedAt: number;
}

const edition = (s: InsightSource) => [s.id, s.revision];

function source(s: InsightSource, label: string, text = s.text) {
  const excerpt = Array.from(text.replace(/\s+/gu, " ").trim()).slice(0, 140).join("");
  return { label, title: s.title, updatedAt: s.updatedAt, excerpt };
}

// Only compare explicit, single-valued fields in the same book. Skip code examples and free prose.
function fields(text: string) {
  const result = new Map<string, { value: string; line: string }>();
  let fence = "";
  for (const line of text.split(/\r?\n/)) {
    const marker = /^\s*(`{3,}|~{3,})/.exec(line)?.[1];
    if (marker) {
      if (!fence) fence = marker;
      else if (marker.startsWith(fence)) fence = "";
      continue;
    }
    if (fence || line.length > 128) continue;
    const pair = /^ {0,3}(?:[-*] )?([\p{L}\p{N} ._-]{0,28}(?:版本号?|截止日期|发布日期|生效日期|保留天数|超时时间))\s*[:：]\s*(v?\d+(?:[./-]\d+){0,3}(?:\s*(?:天|秒|分钟|小时|ms|s))?)\s*$/iu.exec(line);
    if (!pair) continue;
    const key = normalize(pair[1]);
    const raw = normalize(pair[2]).replace(/^v|\s/g, "");
    const value = key.endsWith("日期") ? raw.replace(/^(\d{4})[./-](\d{1,2})[./-](\d{1,2})$/,
      (_, year, month, day) => [year, month.padStart(2, "0"), day.padStart(2, "0")].join("-")) : raw;
    result.set(key, { value: result.has(key) && result.get(key)?.value !== value ? "" : value, line: line.trim() });
  }
  return result;
}

function auditSources(docs: InsightSource[], at: number, findings: Finding[], disputed: Set<string>) {
  type RecordLine = { doc: InsightSource; field: string; value: string; line: string };
  const index = new Map<string, RecordLine[]>();
  for (const doc of docs) {
    if (doc.topic || !doc.bookId) continue;
    for (const [field, { value, line }] of fields(doc.text)) {
      if (!value) continue;
      const key = JSON.stringify([doc.bookId, field]);
      const entries = index.get(key) ?? [];
      entries.push({ doc, field, value, line });
      index.set(key, entries);
    }
  }
  for (const entries of index.values()) {
    const left = entries.find(e => e.doc.saved);
    if (!left) continue;
    const right = entries.find(e => e.value !== left.value);
    if (!right) continue;
    for (const entry of entries) disputed.add(entry.doc.id);
    findings.push({
      key: hash(JSON.stringify(["conflict", left.field, [edition(left.doc), edition(right.doc)].sort()])),
      title: left.doc.title, updatedAt: Math.max(left.doc.updatedAt, right.doc.updatedAt), high: false,
      reason: `同一本书的「${left.field}」有不同记录`,
      insight: { kind: "conflict", advice: "请对照适用范围和生效日期，确认是否需要修订原文。",
        sources: [source(left.doc, "收藏章节", left.line), source(right.doc, "对照章节", right.line)] },
    });
  }
  for (const s of docs) {
    if (!s.saved || disputed.has(s.id) || at - s.updatedAt < 90 * DAY) continue;
    findings.push({
      key: hash(JSON.stringify(["stale", edition(s)])), title: s.title, updatedAt: s.updatedAt, high: false,
      reason: `收藏资料已有 ${Math.floor((at - s.updatedAt) / DAY)} 天未更新`,
      insight: { kind: "stale", advice: "请核对是否仍然适用。时间久并不表示内容有误。", sources: [source(s, "收藏章节")] },
    });
  }
}

type Settings = ReminderInterests & { discover?: boolean; audit?: boolean };

export function knowledgeInsights(sources: InsightSource[], options: Settings, at: number) {
  const findings: Finding[] = [];
  const disputed = new Set<string>();
  const mute = options.muted.split("，").filter(Boolean).map(normalize);
  const eligible = sources.filter(s => s.updatedAt > 0 && s.updatedAt <= at && (!s.topic || options.useTopics)
    && !mute.some(word => normalize(s.title).includes(word))).sort((a, b) => b.updatedAt - a.updatedAt || a.id.localeCompare(b.id));
  if (options.audit) auditSources(eligible, at, findings, disputed);
  if (!options.discover) return { findings, disputed };

  const focus = options.focus.split("，").filter(Boolean).map(normalize);
  const anchors = eligible.filter(s => (s.topic || s.saved) && at - s.updatedAt >= 14 * DAY && !disputed.has(s.id));
  const byDocument = new Map<string, InsightSource>();
  const byInterest = new Map<string, InsightSource>();
  for (const s of anchors) {
    if (s.documentId && !byDocument.has(s.documentId)) byDocument.set(s.documentId, s);
    const title = normalize(s.title);
    if (s.saved) for (const word of focus) if (!byInterest.has(word) && mentions(title, word)) byInterest.set(word, s);
    if (s.topic) byInterest.set(title, s);
  }
  // One suggestion per unread document. Bookmark updates already have their own reminder.
  const used = new Set<string>();
  const savedDocs = new Set(eligible.filter(s => s.saved).map(s => s.documentId));
  for (const s of eligible) {
    if (s.topic || s.seen || !s.documentId || savedDocs.has(s.documentId) || disputed.has(s.id) ||
        used.has(s.documentId) || at - s.updatedAt > 7 * DAY) continue;
    const title = normalize(s.title);
    const linked = [...(s.links ?? [])].map(id => byDocument.get(id)).find(Boolean);
    const matched = [...byInterest].filter(([word]) => mentions(title, word));
    const pinned = matched.find(([, anchor]) => anchor.topic)?.[1];
    const prior = linked ?? pinned ?? matched[0]?.[1];
    if (!prior) continue;
    // A single title match must not count twice just because the user also pinned that keyword.
    const focused = focus.some(word => mentions(title, word) && (linked || !pinned || !mentions(normalize(pinned.title), word)));
    const high = linked ? focused || !!pinned : !!pinned && focused;
    const reason = [linked ? "引用了早先收藏的资料" : pinned ? "与早先的常驻主题相关" : "与早先的收藏命中同一重点词",
      linked && pinned ? "匹配常驻主题" : "", focused && (linked || pinned) ? "匹配重点关键词" : ""].filter(Boolean).join(" · ");
    findings.push({
      key: hash(JSON.stringify(["connection", edition(s)])), title: s.title, reason, high, updatedAt: s.updatedAt,
      insight: { kind: "connection", advice: "建议对照这两份资料，看看新内容是否会改变原有方案。",
        sources: [source(prior, prior.topic ? "常驻主题" : "早先收藏"), source(s, "近期未读资料")] },
    });
    used.add(s.documentId);
  }
  return { findings, disputed };
}
