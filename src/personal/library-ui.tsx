import { useEffect, useLayoutEffect, useState, type ReactNode, type RefObject } from "react";
import { BookOpen, Star } from "lucide-react";
import type { LibraryChapterSummary, LibraryPosition, LibraryReadingUpdate, LibraryRequests } from "../../shared/memory-library";
import { api } from "./api";

export type ReadingTarget = {
  bookId: string;
  chapterId?: string;
  blockId?: string;
  sourceId?: string;
  preferChange?: boolean;
  query?: string;
  notice?: string;
  restore?: { position?: LibraryPosition; focused: boolean; collapsed: boolean };
};
export type UpdateReading = (update: LibraryReadingUpdate) => Promise<boolean>;
export type LibraryControls = RefObject<{ back(): boolean; find(): void } | undefined>;

export function useLibraryControls(controls: LibraryControls, active: boolean, back: () => boolean, find: () => void) {
  useLayoutEffect(() => {
    if (!active) return;
    controls.current = { back, find };
    return () => { controls.current = undefined; };
  }, [controls, active, back, find]);
}

export function postLibrary<K extends Exclude<keyof LibraryRequests, "shelf" | "book">>(
  path: K, body: LibraryRequests[K]["body"], signal?: AbortSignal,
) {
  return api<LibraryRequests[K]["response"]>(`memory/library/${path}`, body, signal);
}

export function statusOf(error: unknown) {
  return (error as { status?: number } | null)?.status;
}

export const shortDate = new Intl.DateTimeFormat("zh-CN", { month: "numeric", day: "numeric" });
export const fullDate = new Intl.DateTimeFormat("zh-CN", { dateStyle: "medium", timeStyle: "short" });
export const origins = {
  core: "核心记忆", summary: "主题整理", user: "用户陈述", assistant: "助手整理",
  tool: "工具记录", conversation: "对话提取", nexagent: "NexAgent", manual: "手动添加",
};

interface Preferences {
  size: 15 | 16 | 18;
  wide: boolean;
  theme: "light" | "dark" | "system";
}
export interface LibrarySettings {
  prefs: Preferences;
  change(patch: Partial<Preferences>): void;
}

const preferencesKey = "nexbot.library.preferences";
function loadPreferences(): Preferences {
  try {
    const value = JSON.parse(localStorage.getItem(preferencesKey) || "{}");
    return {
      size: value?.size === 15 || value?.size === 18 ? value.size : 16,
      wide: value?.wide === true,
      theme: value?.theme === "light" || value?.theme === "dark" ? value.theme : "system",
    };
  } catch { return { size: 16, wide: false, theme: "system" }; }
}

export function useLibrarySettings() {
  const [prefs, setPrefs] = useState(loadPreferences);
  const [systemDark, setSystemDark] = useState(() => window.matchMedia("(prefers-color-scheme: dark)").matches);
  useEffect(() => {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const update = () => setSystemDark(media.matches);
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, []);
  const change = (patch: Partial<Preferences>) => {
    const next = { ...prefs, ...patch };
    setPrefs(next);
    try { localStorage.setItem(preferencesKey, JSON.stringify(next)); } catch { /* Session only. */ }
  };
  return { prefs, change, dark: prefs.theme === "system" ? systemDark : prefs.theme === "dark" };
}

export function ThemeChoices({ prefs, change }: LibrarySettings) {
  return <div className="lib-preference">外观<div className="lib-switch" role="group" aria-label="外观">
    {(["system", "light", "dark"] as const).map(theme => <button key={theme} type="button" aria-pressed={prefs.theme === theme}
      onClick={() => change({ theme })}>{({ system: "跟随系统", light: "浅色", dark: "深色" })[theme]}</button>)}
  </div></div>;
}

export function ChapterStar({ chapter, bookId, update }: { chapter: LibraryChapterSummary; bookId: string; update: UpdateReading }) {
  const [saving, setSaving] = useState(false);
  const label = chapter.saved ? "取消收藏" : "收藏本章";
  return <button type="button" className="lib-icon lib-star" aria-pressed={chapter.saved} aria-label={label} title={label} disabled={saving}
    onClick={() => {
      setSaving(true);
      void update({ bookId, chapterId: chapter.id, revision: chapter.revision, saved: !chapter.saved }).finally(() => setSaving(false));
    }}><Star size={17}/></button>;
}

export function Highlight({ text, query }: { text: string; query?: string }) {
  const phrase = query?.trim().toLowerCase();
  if (!phrase) return text;
  const lower = text.toLowerCase(), nodes: ReactNode[] = [];
  let start = 0;
  for (let index = lower.indexOf(phrase); index >= 0; index = lower.indexOf(phrase, start)) {
    nodes.push(text.slice(start, index));
    start = index + phrase.length;
    nodes.push(<mark key={index}>{text.slice(index, start)}</mark>);
  }
  return <>{nodes}{text.slice(start)}</>;
}

export function LibraryStatus({ error, retry, empty, children }: {
  error?: string; retry?: () => void; empty?: string; children?: ReactNode;
}) {
  if (!empty && !error) return <div className="library-loading" role="status" aria-label="正在读取记忆"><i/><i/><i/></div>;
  return <div className="library-empty" role={error ? "alert" : "status"}>
    <BookOpen size={32} aria-hidden="true"/><strong>{error || empty}</strong>
    {error && retry ? <button type="button" onClick={retry}>重试</button> : children}
  </div>;
}
