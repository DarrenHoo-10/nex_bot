// Phone page moves: the page that opens slides over the list, and the list follows it at a third of the distance.
// Without the View Transition API, or under reduced motion, the change is instant and synchronous.
import { flushSync } from "react-dom";
import { prefersReducedMotion } from "./motion";

type Transition = { ready: Promise<void>; finished: Promise<void>; skipTransition?(): void };
type TransitionDocument = Document & { startViewTransition?(update: () => void): Transition };
let running: Transition | undefined;
let suppressMove = false;
let insideUpdate = false;
let moves = 0;
const pagerCancelers = new Set<() => void>();

/** Registers a callback that tears down any in-flight tab-pager move before a push/pop transition starts. */
export function registerPagerCancel(cancel: () => void): () => void {
  pagerCancelers.add(cancel);
  return () => { pagerCancelers.delete(cancel); };
}

/** Runs `fn` with View Transitions suppressed (e.g. when the browser already performed its own swipe-back transition). */
export function withoutPageMove<T>(fn: () => T): T {
  const prev = suppressMove;
  suppressMove = true;
  try { return fn(); } finally { suppressMove = prev; }
}

/** Grows with every push or pop, animated or not, so work that waited can tell whether the user has gone on. */
export const pageMoveCount = () => moves;

/** `landed` runs once the new page is in place, while it is still moving. */
export function pageMove(direction: "push" | "pop", update: () => void, landed?: () => void) {
  moves += 1;
  if (insideUpdate) { update(); landed?.(); return; }
  for (const cancel of pagerCancelers) cancel();
  const doc = document as TransitionDocument;
  const phone = window.matchMedia?.("(max-width: 720px)").matches === true;
  if (suppressMove || !phone || !doc.startViewTransition || document.hidden || prefersReducedMotion()) { update(); return; }
  // A second tap lands at once instead of queueing behind the first animation.
  running?.skipTransition?.();
  const root = document.documentElement;
  root.dataset.pageMove = direction;
  let transition: Transition;
  try {
    transition = doc.startViewTransition(() => {
      insideUpdate = true;
      try { flushSync(update); landed?.(); } finally { insideUpdate = false; }
    });
  } catch {
    delete root.dataset.pageMove;
    update();
    return;
  }
  running = transition;
  transition.ready.catch(() => {});
  transition.finished.catch(() => {}).finally(() => {
    if (running !== transition) return;
    running = undefined;
    delete root.dataset.pageMove;
  });
}
