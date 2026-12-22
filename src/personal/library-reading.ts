import { useLayoutEffect, useRef, useState } from "react";
import type { LibraryBook, LibraryPosition } from "../../shared/memory-library";
import { anchorKey } from "./LibraryDocument";
import type { ReadingTarget, UpdateReading } from "./library-ui";

interface ReadingActions {
  jump(key?: string): void;
  flush(): LibraryPosition | undefined;
  pause(value: boolean): void;
  engage(): void;
}

export function useReading(book: LibraryBook, target: ReadingTarget, update: UpdateReading, paused: boolean) {
  const viewport = useRef<HTMLDivElement>(null);
  const actions = useRef<ReadingActions | undefined>(undefined);
  const [current, setCurrent] = useState("");

  useLayoutEffect(() => {
    const view = viewport.current;
    if (!view) return;
    const nodes = Array.from(view.querySelectorAll<HTMLElement>("[data-anchor]"));
    const byKey = new Map(nodes.map(node => [node.dataset.anchor, node]));
    const headings = nodes.filter(node => node.dataset.heading);
    const chapters = new Map(book.chapters.map(chapter => [chapter.id, chapter]));
    const unread = new Map(book.chapters.filter(chapter => chapter.unread).map(chapter => [chapter.id, new Set(chapter.changedBlockIds)]));
    let stopped = false, covered = false, engaged = !!target.chapterId && !target.sourceId;
    let pinned = "", frame = 0, lastSent = "", dirty = false;
    let position: LibraryPosition | undefined;
    let settle: ReturnType<typeof setTimeout> | undefined;
    let flash: ReturnType<typeof setTimeout> | undefined;

    // Only the first visible block and current heading are needed on each frame.
    function lastAbove(elements: HTMLElement[], y: number, edge: "top" | "bottom") {
      let low = 0, high = elements.length;
      while (low < high) {
        const mid = (low + high) >>> 1;
        if (elements[mid].getBoundingClientRect()[edge] <= y) low = mid + 1;
        else high = mid;
      }
      return low - 1;
    }
    function track() {
      if (!view) return;
      const rect = view.getBoundingClientRect();
      const atEnd = view.scrollTop + view.clientHeight >= view.scrollHeight - 2;
      if (!atEnd) pinned = "";
      const index = Math.max(0, lastAbove(headings, rect.top + Math.min(100, rect.height * 0.18), "top"));
      const heading = atEnd && view.scrollTop > 1 ? headings.at(-1) : headings[index];
      setCurrent(pinned || heading?.dataset.anchor || "");
      const node = nodes[lastAbove(nodes, rect.top + 1, "bottom") + 1];
      if (!node?.dataset.chapter || view.scrollTop < 1) {
        position = undefined;
        return;
      }
      const box = node.getBoundingClientRect();
      position = {
        chapterId: node.dataset.chapter, blockId: node.dataset.block ?? "",
        offset: (rect.top - box.top) / Math.max(1, box.height),
      };
    }
    function flush() {
      track();
      if (!dirty || !position) return position;
      dirty = false;
      const chapter = chapters.get(position.chapterId);
      const blockId = position.blockId || chapter?.blocks[0]?.id;
      if (chapter && blockId) {
        const offset = Math.round(Math.min(1, Math.max(0, position.offset)) * 1000) / 1000;
        const key = JSON.stringify([chapter.id, blockId, offset]);
        if (lastSent !== key) {
          lastSent = key;
          void update({ bookId: book.id, chapterId: chapter.id, revision: chapter.revision, position: { blockId, offset } })
            .then(ok => { if (!ok && key === lastSent) lastSent = ""; });
        }
      }
      return position;
    }
    function acknowledge() {
      if (!view || covered || document.hidden || !unread.size || view.clientHeight < 1) return;
      if (!engaged && view.scrollHeight > view.clientHeight && view.scrollTop < 1) return;
      const rect = view.getBoundingClientRect();
      const first = lastAbove(nodes, rect.top, "bottom") + 1;
      for (let i = first; i < nodes.length; i++) {
        const node = nodes[i], box = node.getBoundingClientRect();
        if (box.top >= rect.bottom) break;
        const { chapter: id, block } = node.dataset;
        if (!id || !block) continue;
        const changed = unread.get(id), chapter = chapters.get(id);
        if (!changed || !chapter || !changed.has(block)) continue;
        const visible = Math.min(rect.bottom, box.bottom) - Math.max(rect.top, box.top);
        if (visible < Math.min(60, box.height * 0.6) || visible < 1) continue;
        changed.delete(block);
        if (changed.size) continue;
        unread.delete(id);
        void update({ bookId: book.id, chapterId: id, revision: chapter.revision, seen: true })
          .then(ok => { if (!ok) unread.set(id, new Set([block])); });
      }
    }
    function schedule() {
      clearTimeout(settle);
      if (!covered && !document.hidden) settle = setTimeout(() => { flush(); acknowledge(); }, 1050);
    }
    function scrolled() {
      if (engaged) dirty = true;
      if (!frame) frame = requestAnimationFrame(() => { frame = 0; track(); });
      schedule();
    }
    function engage() { engaged = true; schedule(); }
    function scroll(node?: HTMLElement, offset?: number, highlight = false) {
      if (!view) return;
      const box = node?.getBoundingClientRect();
      const top = box ? view.scrollTop + box.top - view.getBoundingClientRect().top + (offset === undefined ? -28 : box.height * offset) : 0;
      pinned = node?.dataset.heading && top >= view.scrollHeight - view.clientHeight - 2 ? node.dataset.anchor ?? "" : "";
      view.scrollTop = Math.max(0, top);
      track();
      if (highlight && node) {
        node.classList.add("lib-arrival");
        flash = setTimeout(() => node.classList.remove("lib-arrival"), 1800);
      }
    }
    function restore(place?: LibraryPosition) {
      const block = place && byKey.get(anchorKey(place.chapterId, place.blockId));
      const chapter = place && byKey.get(anchorKey(place.chapterId));
      scroll(block || chapter, block ? place?.offset : undefined);
    }
    const jump = (key?: string) => {
      engage();
      dirty = true;
      scroll(key ? byKey.get(key) : undefined);
      view.focus({ preventScroll: true });
    };
    actions.current = { jump, flush, engage, pause(value) { covered = value; schedule(); } };
    if (target.chapterId) {
      const chapter = chapters.get(target.chapterId);
      const sourceId = target.sourceId;
      const blockId = target.blockId ?? (sourceId ? chapter?.blocks.find(block => block.sourceIds.includes(sourceId))?.id
        : target.preferChange ? chapter?.changedBlockIds[0] : undefined);
      const chapterNode = byKey.get(anchorKey(target.chapterId));
      scroll((blockId && byKey.get(anchorKey(target.chapterId, blockId))) || chapterNode, undefined, true);
      dirty = true;
    } else restore(target.restore ? target.restore.position : book.position);
    if (!target.sourceId && !target.restore?.still) view.focus({ preventScroll: true });

    const visibility = () => { if (document.hidden) flush(); schedule(); };
    const observer = new ResizeObserver(() => {
      if (stopped) return;
      const end = pinned;
      if (end) scroll(byKey.get(end));
      else if (position) restore(position);
      else track();
    });
    observer.observe(view);
    if (view.firstElementChild) observer.observe(view.firstElementChild);
    view.addEventListener("scroll", scrolled, { passive: true });
    view.addEventListener("wheel", engage, { passive: true });
    view.addEventListener("pointerdown", engage);
    view.addEventListener("keydown", engage);
    document.addEventListener("visibilitychange", visibility);
    window.addEventListener("pagehide", flush);
    schedule();
    return () => {
      stopped = true;
      actions.current = undefined;
      observer.disconnect();
      cancelAnimationFrame(frame);
      clearTimeout(settle);
      clearTimeout(flash);
      view.removeEventListener("scroll", scrolled);
      view.removeEventListener("wheel", engage);
      view.removeEventListener("pointerdown", engage);
      view.removeEventListener("keydown", engage);
      document.removeEventListener("visibilitychange", visibility);
      window.removeEventListener("pagehide", flush);
    };
  }, [book, target, update]);
  useLayoutEffect(() => { actions.current?.pause(paused); }, [paused, book, target]);
  return { viewport, actions, current };
}
