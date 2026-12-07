// The name and one-line description of an HTML page an agent wrote: its <title> and
// <meta name="description">. Read with DOMParser (no script runs) and cached briefly,
// so a card and the viewer tab show the same name without reading the file twice.
import { fetchFile } from "./api";

export interface PageMeta { title: string; description: string }

const TITLE_MAX = 80, DESCRIPTION_MAX = 160;
const clip = (text: string, max: number) => {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > max ? flat.slice(0, max - 1) + "…" : flat;
};

export function pageMeta(html: string): PageMeta {
  if (typeof DOMParser !== "undefined") {
    const doc = new DOMParser().parseFromString(html, "text/html");
    const metas = Array.from(doc.querySelectorAll("meta"));
    const named = (attribute: string, value: string) => metas.find((meta) => meta.getAttribute(attribute)?.toLowerCase() === value)?.getAttribute("content");
    const description = named("name", "description") ?? named("property", "og:description") ?? "";
    return { title: clip(doc.title, TITLE_MAX), description: clip(description, DESCRIPTION_MAX) };
  }
  const title = /<title[^>]*>([\s\S]*?)<\/title>/i.exec(html)?.[1] ?? "";
  return { title: clip(title, TITLE_MAX), description: "" };
}

const cache = new Map<string, { at: number; value: Promise<PageMeta | undefined> }>();
const FRESH_MS = 30_000;
const cacheKey = (key: string, path: string) => key + "|" + path.replace(/\\/g, "/").toLowerCase();

/** The page's name and description, or undefined when the file cannot be read. */
export function loadPageMeta(key: string, path: string): Promise<PageMeta | undefined> {
  const id = cacheKey(key, path), hit = cache.get(id);
  if (hit && Date.now() - hit.at < FRESH_MS) return hit.value;
  const value = fetchFile(key, path).then((file) => file.kind === "html" && file.content ? pageMeta(file.content) : undefined, () => undefined);
  cache.set(id, { at: Date.now(), value });
  if (cache.size > 200) cache.delete(cache.keys().next().value!);
  return value;
}

/** The viewer read the file anyway: remember what it found. */
export function rememberPageMeta(key: string, path: string, meta: PageMeta): void {
  cache.set(cacheKey(key, path), { at: Date.now(), value: Promise.resolve(meta) });
}
