// What a change looks like: a dispatch that touches the interface asks the session for a picture before and after, and
// Core copies them from the session's computer onto the collaboration card. The pictures belong to the dispatch.
import { randomBytes } from "node:crypto";
import { MAX_SEND_TEXT, utf8ByteLength, type CliFileRead } from "../../../shared/cli-agents.ts";
import { CLI_IMAGE_MAX_BYTES, CLI_IMAGE_PREFIX, cliImageMime } from "../../../shared/cli-images.ts";
import { imageDimensions } from "../../../shared/provider-icon.ts";
import type { BotCollaborationShot, BotCollaborationShots } from "../../../shared/bot-collaboration.ts";
import { compressImagePreview } from "../image-preview.ts";
import type { CoreStore, Row } from "../store.ts";

export const SHOTS_MAX = 3;
const NAME_MAX = 20, PATH_MAX = 1024, COLLECT_MS = 20_000;
const FENCE = /(?:^|\n)[ \t]*```nex-shots[ \t]*\n([\s\S]*?)\n[ \t]*```[ \t]*(?=\n|$)/g;

/** Migration 141. `shots_dir` names the folder this dispatch may bring pictures from; work with nothing to see has none.
 * `shots_off` ends it once the chat was forgotten or deleted, and `shots_tasks_json` keeps the tasks the work came from:
 * their tool receipts, which name the dispatch, expire. Pictures of a dispatch that is deleted, or replaced by a later
 * round, are swept like unsent uploads. */
export const dispatchShotsSchema = `
ALTER TABLE bot_cli_dispatches ADD COLUMN shots_dir TEXT;
ALTER TABLE bot_cli_dispatches ADD COLUMN shots_off INTEGER NOT NULL DEFAULT 0 CHECK (shots_off IN (0,1));
ALTER TABLE bot_cli_dispatches ADD COLUMN shots_tasks_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(shots_tasks_json));
ALTER TABLE bot_cli_dispatches ADD COLUMN shots_json TEXT CHECK (shots_json IS NULL OR json_valid(shots_json));
CREATE TRIGGER bot_dispatch_shots_removed AFTER DELETE ON bot_cli_dispatches WHEN OLD.shots_json IS NOT NULL BEGIN
  UPDATE cli_agent_images SET published=0 WHERE id IN (
    SELECT json_extract(value,'$.before.id') FROM json_each(OLD.shots_json) UNION SELECT json_extract(value,'$.after.id') FROM json_each(OLD.shots_json));
END;
CREATE TRIGGER bot_dispatch_shots_replaced AFTER UPDATE OF shots_json ON bot_cli_dispatches WHEN OLD.shots_json IS NOT NULL BEGIN
  UPDATE cli_agent_images SET published=0 WHERE id IN (
    SELECT json_extract(value,'$.before.id') FROM json_each(OLD.shots_json) UNION SELECT json_extract(value,'$.after.id') FROM json_each(OLD.shots_json))
    AND id NOT IN (
    SELECT coalesce(json_extract(value,'$.before.id'),'') FROM json_each(coalesce(NEW.shots_json,'[]')) UNION SELECT coalesce(json_extract(value,'$.after.id'),'') FROM json_each(coalesce(NEW.shots_json,'[]')));
END;
`;

/** Drops the pictures of the matching dispatches for good: a turn still being collected cannot bring any back. */
export function withdrawShots(store: CoreStore, where: string, ...values: (string | number)[]): void {
  store.run(`UPDATE bot_cli_dispatches SET shots_off=1,shots_json=NULL WHERE shots_dir IS NOT NULL AND shots_off=0 AND ${where}`, ...values);
}
/** The folder while pictures may still be brought from it. */
export const openShotsDir = (row: Row | undefined): string | undefined => row?.shots_dir && !row.shots_off ? String(row.shots_dir) : undefined;
export function noteShotsTask(store: CoreStore, dispatchId: string, taskId: unknown): void {
  if (typeof taskId === "string" && taskId) store.run(`UPDATE bot_cli_dispatches SET shots_tasks_json=json_insert(shots_tasks_json,'$[#]',?)
    WHERE id=? AND shots_dir IS NOT NULL AND NOT EXISTS(SELECT 1 FROM json_each(shots_tasks_json) WHERE value=?)`, taskId, dispatchId, taskId);
}

const VISUAL = /界面|页面|样式|布局|配色|按钮|图标|弹窗|菜单|导航|侧栏|卡片|动画|深色|浅色|首页|前端|视觉|排版|改版|设计稿|\b(?:ui|ux|css|scss|tailwind|swiftui|frontend|front-end|layout|dark mode)\b/i;
/** The Bot says whether there is something to see; when it does not, the words of the task do. */
export const wantsShots = (flag: unknown, title: string, text: string): boolean => typeof flag === "boolean" ? flag : VISUAL.test(`${title}\n${text}`);

/** A name nobody else can know, so text that merely quotes a picture list never makes Core read a file. */
export const newShotsDir = () => "nex-shots-" + randomBytes(6).toString("hex");
const list = (value: unknown) => "```nex-shots\n" + JSON.stringify([value]) + "\n```";

export const shotsRequest = (dir: string) => `

【画面】这次会改到用户看得见的地方，请让用户直接看到改成什么样：
1. 动手前截一张「之前」，改完在同一处、同样大小截一张「现在」。全新的页面只截「现在」。
2. 存成 PNG，放进系统临时目录里的 ${dir} 文件夹（自己新建，只认这个文件夹）。最多 ${SHOTS_MAX} 处，挑变化最大的。
3. 最后一条回复的末尾原样附上这一段，路径用绝对路径：
${list({ name: "首页", before: `/tmp/${dir}/home-before.png`, after: `/tmp/${dir}/home-after.png` })}
由别人实现时，让实现的人截好把路径交给你。项目规则不允许运行，或者没有能截图的环境，就用一句话写明原因，不要为此安装东西。`;
/** Added to a later prompt of the same work. */
export const shotsReminder = (dir: string) => `

【画面】界面有变化就重新截「现在」，放进系统临时目录里的 ${dir} 文件夹，同一处沿用原来的 name；还没动手、也没截过「之前」的，先补一张。最后一条回复的末尾附上：
${list({ name: "首页", after: `/tmp/${dir}/home-after.png` })}`;
/** Seeing the result is a bonus: a prompt near the limit goes out without it, leaving room for the sender line and media tickets. */
export const askForShots = (prompt: string, request: string): string => utf8ByteLength(prompt + request) + 4096 <= MAX_SEND_TEXT ? prompt + request : prompt;

interface ShotPaths { name: string; before?: string; after?: string }
/** The folder a picture is in, when it is the one this dispatch was given. */
function shotRoot(path: string, dir: string): string | undefined {
  const at = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")), root = path.slice(0, at), parts = root.split(/[\\/]/);
  if (!/^(?:\/(?![\\/])|[a-z]:[\\/])/i.test(path) || parts.includes("..") || parts.at(-1) !== dir) return undefined;
  return /\.(?:png|jpe?g|webp)$/i.test(path.slice(at + 1)) ? root : undefined;
}
function shotPaths(raw: string, dir: string): ShotPaths[] {
  let parsed: unknown;
  try { parsed = JSON.parse(raw); } catch { return []; }
  const path = (value: unknown) => typeof value === "string" && value.length <= PATH_MAX && shotRoot(value.trim(), dir) ? value.trim() : undefined;
  const entries = (Array.isArray(parsed) ? parsed : []).flatMap((value): ShotPaths[] => {
    const item = value && typeof value === "object" ? value as Record<string, unknown> : {};
    const before = path(item.before), after = path(item.after);
    const name = typeof item.name === "string" ? Array.from(item.name.replace(/\s+/g, " ").trim()).slice(0, NAME_MAX).join("") : "";
    return after || before ? [{ name: name || "界面", ...(before && { before }), ...(after && { after }) }] : [];
  });
  return [...new Map(entries.map((entry) => [entry.name, entry])).values()].slice(0, SHOTS_MAX);
}
/** Takes the picture list out of the session's reply: it is for Core, not for reading. Any other text stays, a sample of the format included. */
export function splitShots(reply: string, dir: string | undefined): { text: string; entries: ShotPaths[] } {
  for (const block of dir ? [...reply.matchAll(FENCE)].reverse() : []) {
    const entries = shotPaths(block[1], dir!);
    if (entries.length) return { text: (reply.slice(0, block.index) + reply.slice(block.index + block[0].length)).trim(), entries };
  }
  return { text: reply, entries: [] };
}

export interface ShotSource {
  read(path: string, root: string, maxBytes: number): Promise<Pick<CliFileRead, "path" | "data" | "truncated">>;
  store(bytes: Buffer): Promise<{ path: string }>;
  /** Whether the dispatch still takes pictures: its chat may be forgotten, or its turn replaced, on the way. */
  open?(): boolean;
}
/** Copies the listed pictures within `budget`. One that cannot be read is counted, never a reason to hold the result back. */
export async function collectShots(entries: readonly ShotPaths[], source: ShotSource, options: { dir: string; at: number; known?: readonly StoredShots[]; budget?: number }): Promise<{ shots: StoredShots[]; missed: number }> {
  const { dir, at, known = [], budget = COLLECT_MS } = options, until = performance.now() + budget, shots: StoredShots[] = [];
  let missed = 0, over = false;
  // A picture that arrives late is never saved with the dispatch, so it is swept.
  const within = async <T>(start: () => Promise<T>): Promise<T> => {
    const left = until - performance.now();
    if (over || left <= 0 || source.open?.() === false) throw new Error("over");
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([start(), new Promise<never>((_, reject) => { timer = setTimeout(() => { over = true; reject(new Error("over")); }, left); })]);
    } finally { clearTimeout(timer); }
  };
  const one = async (path: string | undefined): Promise<BotCollaborationShot | undefined> => {
    if (!path) return undefined;
    try {
      const read = await within(() => source.read(path, shotRoot(path, dir)!, CLI_IMAGE_MAX_BYTES));
      // The device answers with the resolved path: a folder that only links elsewhere is not the one given out.
      if (read.truncated || !shotRoot(read.path, dir)) throw new Error("not this dispatch's");
      const bytes = Buffer.from(read.data, "base64"), mime = cliImageMime(bytes), size = mime && imageDimensions(bytes, mime);
      if (!size) throw new Error("not a picture");
      // What the card asks for: a picture that cannot be shown there is not one.
      await within(() => compressImagePreview(bytes));
      return { id: (await within(() => source.store(bytes))).path.slice(CLI_IMAGE_PREFIX.length), width: size.width, height: size.height };
    } catch { missed += 1; return undefined; }
  };
  for (const entry of entries) {
    const first = known.some((shot) => shot.name === entry.name && shot.before);
    const after = await one(entry.after), before = first ? undefined : await one(entry.before);
    if (before || after) shots.push({ name: entry.name, ...(before && { before }), ...(after && { after }), at });
  }
  return { shots, missed };
}

/** `at` is when the prompt of the turn that took the pictures went out (`sent_at`): it tells one round from the next,
 * a rework as well as a follow-up after the user's answer. */
export type StoredShots = Omit<BotCollaborationShots, "outdated"> & { at: number };
export function storedShots(raw: unknown): StoredShots[] {
  if (typeof raw !== "string" || !raw) return [];
  try { return JSON.parse(raw) as StoredShots[]; } catch { return []; }
}
/** A rework usually takes only a new 「现在」: 「之前」 stays the one from before any of the work. */
export function mergeShots(earlier: readonly StoredShots[], taken: readonly StoredShots[]): StoredShots[] {
  if (!taken.length) return [...earlier];
  const known = new Map(earlier.map((shot) => [shot.name, shot]));
  const now = taken.map((shot): StoredShots => {
    const old = known.get(shot.name);
    known.delete(shot.name);
    const before = old?.before ?? shot.before, after = shot.after ?? old?.after;
    return { name: shot.name, ...(before && { before }), ...(after && { after }), at: shot.after ? shot.at : old?.at ?? shot.at };
  });
  return [...now, ...known.values()].slice(0, SHOTS_MAX);
}
export const shotIds = (shots: readonly StoredShots[]) => shots.flatMap((shot) => [shot.before?.id, shot.after?.id]).filter((id): id is string => !!id);
/** For the card. Pictures from an earlier round say so instead of passing for the latest result. */
export function shotsView(raw: unknown, sentAt: number): { shots?: BotCollaborationShots[] } {
  const shots = storedShots(raw).map(({ at, ...shot }): BotCollaborationShots => ({ ...shot, ...(at < sentAt && { outdated: true }) }));
  return shots.length ? { shots } : {};
}
/** For the Bot that reviews the result. The names come from the session, so they stay out of what Core states. */
export function shotsLine(row: Row): string[] {
  const shots = storedShots(row.shots_json).filter((shot) => shot.at === Number(row.sent_at)), now = shots.filter((shot) => shot.after);
  if (!shots.length) return [];
  if (!now.length) return ["画面：只取到了改之前的截图，没有改完的，用户还看不到结果。"];
  const pairs = now.filter((shot) => shot.before).length;
  const seen = [pairs && `${pairs} 处改动的之前和现在`, now.length > pairs && `${now.length - pairs} 处现在的样子`].filter(Boolean).join("、");
  return [`画面：用户在派活卡片上能直接看到 ${seen}，告诉用户看卡片就行，不用描述长相。`];
}
