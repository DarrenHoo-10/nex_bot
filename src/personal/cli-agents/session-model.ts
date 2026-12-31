// Pure helpers over the session rows Core sends: grouping, labels and what the
// composer may do. No React, no network.
import { CLI_ENGINES, compareSessionsByOrder, hasCliFeature, summarizeUserMessage, type CliDeviceView, type CliEngine, type CliSessionKey, type CliSessionView, type SortableCliSession } from "../../../shared/cli-agents";

export const ENGINE_LABEL: Record<CliEngine, string> = { claude: "Claude", codex: "Codex", zcode: "ZCode", pi: "Pi", agy: "Antigravity" };
/** The agent names the session list groups by. */
export const AGENT_LABEL: Record<CliEngine, string> = { claude: "Claude Code", codex: "Codex", zcode: "ZCode", pi: "Pi", agy: "Antigravity CLI" };

export function sessionStatusLabel(session: Pick<CliSessionView, "state" | "online">): string {
  if (!session.online) return "电脑离线";
  switch (session.state) {
    case "running": return "运行中";
    case "waiting": return "等你处理";
    case "idle": return "空闲";
    default: return "已停止";
  }
}

/** The tone a status chip uses; offline wins over the session's own state. */
export function sessionTone(session: Pick<CliSessionView, "state" | "online">): "offline" | "running" | "waiting" | "idle" | "stopped" {
  return session.online ? session.state : "offline";
}

/** Child sessions belong to their parent conversation and stay out of top-level directories. */
export function isChildSession(
  session: Pick<CliSessionView, "key" | "forkOf" | "sideOf">,
  meta?: { kind?: string; parent?: string | null; parentId?: string | null },
  childKeys?: ReadonlySet<CliSessionKey>,
): boolean {
  return Boolean(
    session.forkOf ||
    session.sideOf ||
    meta?.parent ||
    meta?.parentId ||
    meta?.kind === "fork" ||
    meta?.kind === "side" ||
    meta?.kind === "worker" ||
    childKeys?.has(session.key),
  );
}

export function folderLabel(cwd: string): string {
  const parts = cwd.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] || cwd || "未知目录";
}

/** The name of the linked worktree a cwd sits in, for the worktrees Claude
 * Code and NexAgent create; null for anything else (usually the main tree). */
export function worktreeName(cwd: string): string | null {
  const match = /[\\/]\.claude[\\/]worktrees[\\/]([^\\/]+)/i.exec(cwd) ?? /[\\/]\.nexbot-worktrees[\\/][^\\/]+[\\/]([^\\/]+)/i.exec(cwd);
  return match ? match[1] : null;
}

/** A path without the Windows long-path prefix (`\\?\D:\x` -> `D:\x`, `\\?\UNC\h\s` -> `\\h\s`). */
export function stripLongPath(path: string): string {
  return path.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/, "");
}

function folderPath(path: string): string {
  const clean = stripLongPath(path);
  const trimmed = clean.replace(/[\\/]+$/, "");
  return trimmed && !/^[a-z]:$/i.test(trimmed) ? trimmed : clean;
}

/** The form paths are compared in: no long-path prefix, one separator, no trailing slash, lower case. */
export function normalizePath(path: string): string {
  return stripLongPath(path).replace(/[\\/]+/g, "/").replace(/\/$/, "").toLowerCase();
}

/** Paths compare equal across `\\?\` prefixes, separators, case and a trailing slash. */
export function samePath(a: string, b: string): boolean {
  return normalizePath(a) === normalizePath(b);
}

/** The repository root a linked-worktree cwd belongs to (`<root>\.claude\worktrees\<name>`,
 * `<parent>\.nexbot-worktrees\<repo>\<name>`); any other cwd is its own root. The long-path prefix is dropped. */
export function worktreeRoot(cwd: string): string {
  const clean = folderPath(cwd);
  const sep = clean.includes("\\") ? "\\" : "/";
  const claude = /^(.*?)[\\/]\.claude[\\/]worktrees(?:[\\/]|$)/i.exec(clean);
  if (claude) return /^[a-z]:$/i.test(claude[1]) ? claude[1] + sep : claude[1] || sep;
  const nexbot = /^(.*?)[\\/]\.nexbot-worktrees[\\/]([^\\/]+)(?:[\\/]|$)/i.exec(clean);
  if (nexbot) return `${nexbot[1]}${sep}${nexbot[2]}`;
  return clean || cwd;
}

/** A folder not tied to a user project: empty cwd (e.g. Antigravity desktop chats without a workspace),
 * Codex's `…\Documents\Codex\<yyyy-mm-dd>\<anything>`, or ZCode's `…\.zcode\workspace\(default|<timestamp>-<uuid>)`. */
export function isScratchCwd(cwd: string): boolean {
  if (!cwd.trim()) return true;
  const clean = normalizePath(cwd);
  return (
    /\/documents\/codex\/\d{4}-\d{2}-\d{2}(?:\/|$)/.test(clean) ||
    /\/\.zcode\/workspace\/(?:default|\d{10,}-[0-9a-f]{6,}(?:-[0-9a-f]+)*)(?:\/|$)/.test(clean)
  );
}

export const SCRATCH_LABEL = "未关联项目";
const SCRATCH_KEY = "\u0000scratch";

export interface ProjectRef {
  /** what sessions group by: the normalized root, or one shared key for scratch chats */
  key: string;
  /** the root path in its original casing; empty for the scratch group */
  root: string;
  label: string;
  scratch: boolean;
}

/** The project a session belongs to. `root` overrides the derived root (the review fixture names one). */
export function projectOf(session: CliSessionView, root?: string): ProjectRef {
  // `repoRoot` is absent on devices that predate it
  const explicit = root?.trim() || session.repoRoot?.trim();
  const candidate = explicit || session.cwd;
  if (isScratchCwd(candidate)) return { key: SCRATCH_KEY, root: "", label: SCRATCH_LABEL, scratch: true };
  const path = explicit ? folderPath(explicit) : worktreeRoot(session.cwd);
  return { key: normalizePath(path), root: path, label: folderLabel(path), scratch: false };
}

export interface ProjectGroup<T = CliSessionView> extends ProjectRef {
  rows: T[];
  latest: number;
  /** the folders the project joins, each by its own key, and their paths (empty for the scratch group) */
  members: string[];
  roots: string[];
}

const NAME_KEY = "\u0000name:";

/** Rows grouped by project: real projects by latest activity, the scratch group last. Folders that show the same name
 * are one project, wherever they are (two `workspace` folders list once); it starts new sessions in the folder used
 * last. A project of one folder keeps that folder's key, so its saved place and fold state stay as they were. */
export function projectGroups(
  rows: readonly CliSessionView[],
  rootOf?: (row: CliSessionView) => string | undefined,
  projectOverride?: (row: CliSessionView) => ProjectRef | undefined,
): ProjectGroup[] {
  const groups = new Map<string, ProjectGroup>();
  for (const row of rows) {
    const ref = projectOverride?.(row) ?? projectOf(row, rootOf?.(row));
    const name = ref.scratch ? ref.key : NAME_KEY + ref.label.toLocaleLowerCase();
    let group = groups.get(name);
    if (!group) groups.set(name, (group = { ...ref, rows: [], latest: 0, members: [], roots: [] }));
    if (!group.members.includes(ref.key)) {
      group.members.push(ref.key);
      if (ref.root) group.roots.push(ref.root);
    }
    // label and path casing follow the newest session
    if (row.lastActivityAt >= group.latest && group.rows.length) Object.assign(group, { root: ref.root, label: ref.label });
    group.rows.push(row);
    group.latest = Math.max(group.latest, row.lastActivityAt);
  }
  for (const [name, group] of groups) if (group.members.length > 1) group.key = name;
  return [...groups.values()].sort((a, b) => Number(a.scratch) - Number(b.scratch) || b.latest - a.latest || a.label.localeCompare(b.label));
}

type Orderable = ProjectRef & { latest: number; members?: readonly string[] };

/** A project's place in the saved order: its own key's, or for a project that joined folders saved apart, the earliest of theirs. */
function savedAt(group: Orderable, at: ReadonlyMap<string, number>): number | undefined {
  const own = at.get(group.key);
  if (own !== undefined) return own;
  const places = (group.members ?? []).map((key) => at.get(key)).filter((index): index is number => index !== undefined);
  return places.length ? Math.min(...places) : undefined;
}

/** Projects in the user's order: projects not in `saved` yet are new and go first (newest activity
 * first), the rest keep their saved order, and the scratch group stays last. */
export function orderProjects<T extends Orderable>(groups: readonly T[], saved: readonly string[]): T[] {
  const at = new Map(saved.map((key, index) => [key, index]));
  const fresh = groups.filter((group) => !group.scratch && savedAt(group, at) === undefined).sort((a, b) => b.latest - a.latest);
  const known = groups.filter((group) => !group.scratch && savedAt(group, at) !== undefined).sort((a, b) => savedAt(a, at)! - savedAt(b, at)!);
  return [...fresh, ...known, ...groups.filter((group) => group.scratch)];
}

/** The saved order after `groups` were shown: new projects go in front, nothing known moves. A project that joined
 * folders saved apart is saved under its own key in the earliest of their places. */
export function rememberProjects(groups: readonly Orderable[], saved: readonly string[], max = 300): string[] {
  const order = [...saved];
  for (const group of groups) {
    if (group.scratch || order.includes(group.key)) continue;
    const place = savedAt(group, new Map(order.map((key, index) => [key, index])));
    if (place !== undefined) order.splice(place, 0, group.key);
  }
  const known = new Set(order);
  const fresh = orderProjects(groups, order).filter((group) => !group.scratch && !known.has(group.key)).map((group) => group.key);
  return [...fresh, ...order].slice(0, max);
}

/** The saved order with `key` dropped before or after `target`. */
export function moveProject(saved: readonly string[], key: string, target: string, after: boolean): string[] {
  if (key === target) return [...saved];
  const rest = saved.filter((entry) => entry !== key);
  const index = rest.indexOf(target);
  if (index < 0) return [...saved];
  rest.splice(index + (after ? 1 : 0), 0, key);
  return rest;
}

/** Newest created session first; falls back to lastActivityAt (legacy Core / same-ms discovery) and key for stability. */
export function byCreatedDesc(a: Pick<SortableCliSession, "key" | "createdAt" | "lastActivityAt">, b: Pick<SortableCliSession, "key" | "createdAt" | "lastActivityAt">): number {
  const createdA = a.createdAt ?? a.lastActivityAt;
  const createdB = b.createdAt ?? b.lastActivityAt;
  return createdB - createdA || b.lastActivityAt - a.lastActivityAt || a.key.localeCompare(b.key);
}

/** Sessions ordered by user-defined sortOrder (descending) when present, falling back to createdAt descending. */
export function orderSessions<T extends SortableCliSession>(rows: readonly T[], overrides?: ReadonlyMap<CliSessionKey, number>): T[] {
  const withOrder = overrides?.size
    ? (row: T): SortableCliSession => {
      const ov = overrides.get(row.key);
      return ov === undefined ? row : { ...row, sortOrder: ov };
    }
    : (row: T): SortableCliSession => row;
  return [...rows].sort((a, b) => compareSessionsByOrder(withOrder(a), withOrder(b)));
}

/** Compare two sessions by fixed order (user sortOrder ?? createdAt desc, then createdAt desc,
 * then UTF-16 code-unit order on `key`). Never falls back to mutable `lastActivityAt`. */
export function compareFixedSessionOrder(
  a: SortableCliSession,
  b: SortableCliSession,
  overrides?: ReadonlyMap<CliSessionKey, number>,
): number {
  const scoreA = overrides?.get(a.key) ?? a.sortOrder ?? a.createdAt ?? 0;
  const scoreB = overrides?.get(b.key) ?? b.sortOrder ?? b.createdAt ?? 0;
  if (scoreB !== scoreA) return scoreB - scoreA;
  const createdDiff = (b.createdAt ?? 0) - (a.createdAt ?? 0);
  if (createdDiff !== 0) return createdDiff;
  return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
}

/** Fixed sibling order for Recent view children and live pinned roots: never falls back to mutable `lastActivityAt`,
 * and breaks ties by cross-platform UTF-16 code-unit order on `key`. */
export function orderRecentChildren<T extends SortableCliSession>(rows: readonly T[], overrides?: ReadonlyMap<CliSessionKey, number>): T[] {
  return [...rows].sort((a, b) => compareFixedSessionOrder(a, b, overrides));
}

/** Projects whose sessions are hidden from the list per device; the device-level
 * project manager and the archive view still list and restore them. */
export type HiddenProjects = Record<string, string[]>;

export function readHiddenProjects(storage: Pick<Storage, "getItem"|"setItem"> = localStorage): HiddenProjects {
  try {
    const value = JSON.parse(storage.getItem("nexagent.hiddenProjects") || "{}");
    return value && typeof value === "object" && !Array.isArray(value)
      ? Object.fromEntries(Object.entries(value as HiddenProjects).map(([device, keys]) => [device, Array.isArray(keys) ? keys : []]))
      : {};
  } catch { return {}; }
}

export function writeHiddenProjects(hidden: HiddenProjects, storage: Pick<Storage, "getItem"|"setItem"> = localStorage): void {
  try { storage.setItem("nexagent.hiddenProjects", JSON.stringify(hidden)); } catch { /* lasts for the page */ }
}

/** The hidden-project keys of one device, ordered like the saved order puts them. */
export function hiddenProjectsOf(hidden: HiddenProjects, deviceId: string): readonly string[] {
  return hidden[deviceId] ?? [];
}

/** `deviceId`'s hidden set with `keys` hidden (true) or shown (false). */
export function setHiddenProjects(hidden: HiddenProjects, deviceId: string, keys: readonly string[], next: boolean): HiddenProjects {
  const current = new Set(hidden[deviceId] ?? []);
  let changed = false;
  for (const key of keys) {
    if (next && !current.has(key)) { current.add(key); changed = true; }
    else if (!next && current.has(key)) { current.delete(key); changed = true; }
  }
  if (!changed) return hidden;
  const all = { ...hidden };
  if (current.size) all[deviceId] = [...current];
  else delete all[deviceId];
  return all;
}

/** Every whitespace-separated term of `query` occurs in `text`, ignoring case. An empty query matches. */
export function matchesTerms(text: string, query: string): boolean {
  const haystack = text.toLocaleLowerCase();
  return query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean).every((term) => haystack.includes(term));
}

/** The session this one was forked from on the same computer and agent, when Core reports it. */
export function forkParentKey(session: CliSessionView): CliSessionKey | null {
  const key: CliSessionKey | null = session.forkOf ? `${session.deviceId}:${session.engine}:${session.forkOf}` : null;
  return key && key !== session.key ? key : null;
}

/** Resolves the visible ancestor lead a worker attaches to within `byKey`.
 * Returns `session` itself when not a worker, when its parent is absent from `byKey`, or when a cycle is detected. */
export function resolveWorkerAnchor(
  session: CliSessionView,
  byKey: ReadonlyMap<CliSessionKey, CliSessionView>,
  isWorker: (session: CliSessionView) => boolean,
  parentOf: (session: CliSessionView) => CliSessionKey | null | undefined,
): CliSessionView {
  if (!isWorker(session)) return session;
  let cur = session;
  const seen = new Set<CliSessionKey>([session.key]);
  while (isWorker(cur)) {
    const parentKey = parentOf(cur);
    if (!parentKey) break;
    const next = byKey.get(parentKey);
    if (!next) break;
    if (seen.has(next.key)) return session;
    seen.add(next.key);
    cur = next;
  }
  return cur;
}

/** Partitions listed sessions into per-device directory buckets.
 * In all-devices mode (`crossDevice = true`), a team worker whose lead is visible in `sessions`
 * is hosted in its lead's device bucket so it nests under the lead without duplication;
 * when filtered to a single device (`crossDevice = false`) or when the lead is not visible,
 * the worker remains in its own real device bucket. */
export function partitionDirectorySessionsByDevice(
  deviceIds: readonly string[],
  sessions: readonly CliSessionView[],
  crossDevice: boolean,
  isWorker: (session: CliSessionView) => boolean,
  parentOf: (session: CliSessionView) => CliSessionKey | null | undefined,
): Map<string, CliSessionView[]> {
  const buckets = new Map<string, CliSessionView[]>(deviceIds.map((id) => [id, []]));
  const byKey = crossDevice ? new Map(sessions.map((s) => [s.key, s] as const)) : null;
  for (const session of sessions) {
    const host = byKey ? resolveWorkerAnchor(session, byKey, isWorker, parentOf) : session;
    const hostId = buckets.has(host.deviceId) ? host.deviceId : session.deviceId;
    const list = buckets.get(hostId);
    if (list) list.push(session);
    else buckets.set(hostId, [session]);
  }
  return buckets;
}

/** Tree parent per session key within `rows`: the parent only counts when it is in `rows`, and a loop is
 * cut so every session stays reachable from a root. */
export function treeParents(rows: readonly CliSessionView[], parentOf: (row: CliSessionView) => CliSessionKey | null | undefined): Map<CliSessionKey, CliSessionKey | null> {
  const keys = new Set(rows.map((row) => row.key));
  const parents = new Map<CliSessionKey, CliSessionKey | null>();
  for (const row of rows) {
    const parent = parentOf(row);
    parents.set(row.key, parent && parent !== row.key && keys.has(parent) ? parent : null);
  }
  for (const row of rows) {
    const seen = new Set([row.key]);
    for (let p = parents.get(row.key); p; p = parents.get(p)) {
      if (p === row.key) { parents.set(row.key, null); break; }
      if (seen.has(p)) break;
      seen.add(p);
    }
  }
  return parents;
}

/** Follow only eligible parents. The newest hit ranks its entire branch,
 * including when the hit is a grandchild and its parent missed the search.
 * Optional `orderChildren` fixes sibling order inside each parent while keeping root branches ranked by recency. */
export function recentSessionOutline(
  eligible: readonly CliSessionView[],
  ranked: readonly CliSessionView[],
  parentOf: (row: CliSessionView) => CliSessionKey | null | undefined,
  isClosed: (key: CliSessionKey) => boolean,
  orderChildren?: (siblings: readonly CliSessionView[]) => CliSessionView[],
) {
  const byKey = new Map(eligible.map(s => [s.key, s]));
  const children = new Map<CliSessionKey | null, CliSessionView[]>();
  const added = new Set<CliSessionKey>();
  for (const hit of ranked) {
    if (added.has(hit.key)) continue;
    const path: CliSessionView[] = [];
    const visiting = new Set<CliSessionKey>();
    let node = byKey.get(hit.key);
    // Cut cycles at the first repeated node. Each eligible row attaches once.
    while (node && !added.has(node.key) && !visiting.has(node.key)) {
      visiting.add(node.key);
      path.push(node);
      const key = parentOf(node);
      node = key ? byKey.get(key) : undefined;
    }
    let anchor = node && added.has(node.key) ? node.key : null;
    for (const entry of path.reverse()) {
      const siblings: CliSessionView[] = children.get(anchor) ?? [];
      siblings.push(entry);
      children.set(anchor, siblings);
      added.add(entry.key);
      anchor = entry.key;
    }
  }
  const rows: Array<{ session: CliSessionView; depth: number; childCount: number; guides: number[] }> = [];
  const stack = (children.get(null) ?? []).map(session => ({ session, depth: 0, guides: [] as number[] })).reverse();
  while (stack.length) {
    const node = stack.pop()!;
    const rawKids = children.get(node.session.key) ?? [];
    const kids = orderChildren && rawKids.length > 1 ? orderChildren(rawKids) : rawKids;
    rows.push({ ...node, childCount: kids.length });
    if (!isClosed(node.session.key)) {
      for (let i = kids.length - 1; i >= 0; --i) {
        const depth = node.depth + 1;
        const guides = i === kids.length - 1 || depth > 4 ? node.guides : [...node.guides, depth];
        stack.push({ session: kids[i], depth, guides });
      }
    }
  }
  return rows;
}

export const RECENT_MS = 7 * 24 * 3600 * 1000;
/** A toggle row for a single older session saves no space, so history folds from this many sessions up. */
export const FOLD_MIN = 2;

/** Keys of the sessions worth showing without opening history: those `active` accepts plus their ancestors.
 * Fewer than `FOLD_MIN` hidden sessions are not worth a toggle row, so everything stays shown then. */
export function foldHistory(rows: readonly CliSessionView[], parents: ReadonlyMap<CliSessionKey, CliSessionKey | null>, active: (row: CliSessionView) => boolean): Set<CliSessionKey> {
  const shown = new Set<CliSessionKey>();
  for (const row of rows) {
    if (!active(row)) continue;
    for (let key: CliSessionKey | null | undefined = row.key; key && !shown.has(key); key = parents.get(key)) shown.add(key);
  }
  return rows.length - shown.size < FOLD_MIN ? new Set(rows.map((row) => row.key)) : shown;
}

export function sessionTitle(session: Pick<CliSessionView, "title" | "engine" | "cwd">): string {
  return summarizeUserMessage(session.title).trim() || `${ENGINE_LABEL[session.engine]} 会话`;
}
/** The name the session list shows: a rename, then a NexAgent worker's task, then the session's own title. */
export function listTitle(session: Pick<CliSessionView, "title" | "engine" | "cwd">, rename?: string | null, workerTitle?: string): string {
  return (rename ? summarizeUserMessage(rename) : "") || workerTitle || sessionTitle(session);
}

export interface AgentGroup { engine: CliEngine; label: string; sessions: CliSessionView[] }
export interface DeviceGroup { device: CliDeviceView; agents: AgentGroup[]; count: number }

const byRecent = (a: CliSessionView, b: CliSessionView) => b.lastActivityAt - a.lastActivityAt;

/** Computer -> agent (Claude Code, Codex) -> session. A device with no sessions stays in the list
 * so a new session can be started on it. Hidden rows only appear on request. */
export function groupSessions(devices: readonly CliDeviceView[], sessions: readonly CliSessionView[], showHidden = false, deviceNames?: ReadonlyMap<string, string>): DeviceGroup[] {
  const known = new Map<string, CliDeviceView>(devices.map((device) => [device.id, device]));
  const visible = sessions.filter((session) => showHidden || (!session.hidden && !session.archived));
  for (const session of visible) {
    if (!known.has(session.deviceId)) known.set(session.deviceId, { id: session.deviceId, name: deviceNames?.get(session.deviceId) || "未知设备", online: session.online, cliAgents: null });
  }
  const groups: DeviceGroup[] = [];
  for (const device of known.values()) {
    const mine = visible.filter((session) => session.deviceId === device.id).sort(byRecent);
    // agents in a fixed order, sessions newest first; an agent without sessions is left out
    const agents = CLI_ENGINES.map((engine) => ({ engine, label: AGENT_LABEL[engine], sessions: mine.filter((session) => session.engine === engine) })).filter((agent) => agent.sessions.length);
    groups.push({ device, agents, count: mine.length });
  }
  return groups.sort((a, b) => Number(b.device.online) - Number(a.device.online) || a.device.name.localeCompare(b.device.name, "zh-CN"));
}

export function hiddenCount(sessions: readonly CliSessionView[]): number {
  return sessions.filter((session) => session.hidden || session.archived === true).length;
}

/** Most recently used project roots on a computer, for the new-session dialog. */
export function recentCwds(sessions: readonly CliSessionView[], deviceId: string, limit = 8): string[] {
  const latest = new Map<string, { root: string; at: number }>();
  for (const session of sessions) {
    if (session.deviceId !== deviceId) continue;
    const project = projectOf(session);
    if (project.scratch) continue;
    const previous = latest.get(project.key);
    if (!previous || session.lastActivityAt > previous.at) {
      latest.set(project.key, { root: project.root, at: session.lastActivityAt });
    }
  }
  return [...latest.values()].sort((a, b) => b.at - a.at).slice(0, limit).map(({ root }) => root);
}

/** Why a new session cannot start on this computer, or null when it can. */
export function deviceBlocker(device: CliDeviceView | undefined, engine?: CliEngine): string | null {
  if (!device) return "电脑离线";
  if (!device.online) return device.wakeable ? null : "电脑离线";
  if (!device.cliAgents) return "未开启 Agent 会话";
  const { agyNeedsUpdate, engines, terminal } = device.cliAgents;
  if (engine === "agy") return engines.includes("agy") ? null : agyNeedsUpdate ? "请更新 Antigravity CLI" : "找不到 Antigravity CLI";
  if (engine === "pi") return engines.includes("pi") ? null : "找不到 Pi";
  if (engine === "zcode") return engines.includes("zcode") ? null : "找不到 ZCode";
  if (!engine && (engines.includes("pi") || engines.includes("agy") || engines.includes("zcode"))) return null;
  if (!terminal.ready) return terminal.error || "终端组件不可用";
  if (engine && !engines.includes(engine)) return `找不到 ${AGENT_LABEL[engine]}`;
  if (!engines.length) return agyNeedsUpdate ? "请更新 Antigravity CLI" : "找不到可用的运行工具";
  return null;
}

/** The chosen CLI is missing on an online computer that can look for its CLIs again (`probe`): the new-session form offers 重新检测. */
export function canReprobe(device: CliDeviceView | undefined, engine: CliEngine): boolean {
  const agents = device?.online ? device.cliAgents : null;
  return !!agents && !agents.engines.includes(engine) && hasCliFeature(agents, "probe");
}

/** Sessions waiting for the user: waiting by their own state, or holding a pending request (`asked` holds their keys). */
export function waitingCount(sessions: readonly CliSessionView[], asked?: ReadonlySet<string>): number {
  return sessions.filter((session) => session.online && !session.hidden && !session.archived && (session.state === "waiting" || !!asked?.has(session.key))).length;
}

/** A session that holds a pending request reads as waiting whatever its file says. */
export function askedSession<T extends Pick<CliSessionView, "state" | "online">>(session: T, pending: number): T {
  return pending > 0 && session.online && session.state !== "waiting" ? { ...session, state: "waiting" } : session;
}

export function terminalBlocker(session: CliSessionView, hasPendingHandoff = false): "offline" | "stopped" | "unmanaged" | null {
  if (!session.online) return "offline";
  // A pending account handoff starts a new managed terminal on demand.
  if (hasPendingHandoff) return session.engine === "agy" || session.engine === "zcode" || session.engine === "pi" ? "unmanaged" : null;
  if (session.state === "stopped") return "stopped";
  if (session.liveIn !== "nexbot" || !session.terminal) return "unmanaged";
  return null;
}

/** The session runs in a nex_bot terminal this page can attach to. */
export function canAttach(session: CliSessionView): boolean {
  return terminalBlocker(session) === null;
}

/** The session runs on the computer outside nex_bot's terminals and takes messages through its own inbox, daemon, ACP or host channel. */
export function sendsOutside(session: Pick<CliSessionView, "sendVia">): boolean {
  return session.sendVia === "inbox" || session.sendVia === "daemon" || session.sendVia === "rpc" || session.sendVia === "acp" || session.sendVia === "host";
}

export type ComposerMode =
  | { kind: "send"; running: boolean; outside?: true }
  | { kind: "stopped"; hint?: string }
  | { kind: "blocked"; hint: string };

/** What the composer offers for a session (plan 6.5). */
export function composerMode(session: CliSessionView): ComposerMode {
  if (!session.online) return { kind: "blocked", hint: "电脑离线" };
  if (session.state === "stopped") return { kind: "stopped", hint: session.writerUnknown ? "可能在电脑上打开" : undefined };
  if (session.liveIn === "nexbot" && session.terminal) return { kind: "send", running: session.state === "running" };
  if (session.sendVia === "rpc" || session.sendVia === "acp" || (session.sendVia === "host" && session.liveIn === "background")) return { kind: "send", running: session.state === "running" || session.state === "waiting" };
  // A Claude's inbox or external ZCode desktop host takes Stop; the Codex daemon has no stop path.
  if (sendsOutside(session)) return { kind: "send", running: ((session.engine === "claude" && session.sendVia === "inbox") || session.sendVia === "host") && (session.state === "running" || session.state === "waiting"), outside: true };
  if (session.liveIn === "desktop" && session.engine === "claude") return { kind: "blocked", hint: "在 Claude 桌面应用中打开" };
  if (session.liveIn === "desktop" && session.engine === "codex") return { kind: "blocked", hint: "在 Codex 桌面应用中打开" };
  if (session.liveIn === "desktop" && session.engine === "zcode") return { kind: "blocked", hint: "在 ZCode 桌面应用中打开" };
  return { kind: "blocked", hint: session.writerUnknown ? "可能在电脑上打开" : "在电脑上运行" };
}
