const INTERACTION_EVENTS = ["pointerdown", "touchstart", "keydown", "input", "scroll"] as const;
const LISTENER_OPTIONS: AddEventListenerOptions = { passive: true, capture: true };
const DEFAULT_IDLE_COOLDOWN_MS = 2500;
const DEFAULT_POLL_BUSY_MS = 500;

export interface IdleWaitOptions {
  cooldownMs?: number;
  isBusy?: () => boolean;
  pollBusyMs?: number;
}

let trackerRefs = 0;
let lastInteractionAt = 0;
const interactionListeners = new Set<() => void>();
const busySources = new Map<string, () => boolean>();

/** Registers a foreground busy-state probe shared across all background prefetchers. */
export function registerBusySource(id: string, isBusy: () => boolean): () => void {
  busySources.set(id, isBusy);
  return () => {
    if (busySources.get(id) === isBusy) busySources.delete(id);
  };
}

function isAnyBusy(options?: IdleWaitOptions): boolean {
  if (options?.isBusy?.()) return true;
  for (const check of busySources.values()) {
    if (check()) return true;
  }
  return false;
}

function handleInteraction() {
  lastInteractionAt = Date.now();
  for (const listener of interactionListeners) listener();
}

/** Retains passive, capture-phase interaction listeners using reference counting. */
export function retainIdleGate(): () => void {
  if (trackerRefs === 0 && typeof window !== "undefined") {
    for (const event of INTERACTION_EVENTS) {
      window.addEventListener(event, handleInteraction, LISTENER_OPTIONS);
    }
  }
  trackerRefs++;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    trackerRefs = Math.max(0, trackerRefs - 1);
    if (trackerRefs === 0 && typeof window !== "undefined") {
      for (const event of INTERACTION_EVENTS) {
        window.removeEventListener(event, handleInteraction, LISTENER_OPTIONS);
      }
    }
  };
}

function isOnlineAndVisible(): boolean {
  if (typeof navigator !== "undefined" && navigator.onLine === false) return false;
  if (typeof document !== "undefined" && document.visibilityState !== "visible") return false;
  return true;
}

/** Returns true when online, visible, not busy, and past the post-interaction cooldown. */
export function isEnvironmentIdle(options?: IdleWaitOptions): boolean {
  if (!isOnlineAndVisible()) return false;
  if (isAnyBusy(options)) return false;
  const cooldownMs = options?.cooldownMs ?? DEFAULT_IDLE_COOLDOWN_MS;
  return Date.now() - lastInteractionAt >= cooldownMs;
}

/** Sleeps for `ms` milliseconds, resolving immediately with `false` when `signal` aborts. */
export function sleepWithSignal(ms: number, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return Promise.resolve(false);
  if (ms <= 0) return Promise.resolve(true);
  return new Promise<boolean>((resolve) => {
    const onAbort = () => {
      clearTimeout(timer);
      resolve(false);
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve(true);
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

/** Waits until the page is online, visible, not busy, and idle for `cooldownMs`, or until aborted. */
export function waitForIdle(signal: AbortSignal, options?: IdleWaitOptions): Promise<boolean> {
  if (signal.aborted) return Promise.resolve(false);
  const cooldownMs = options?.cooldownMs ?? DEFAULT_IDLE_COOLDOWN_MS;
  const pollBusyMs = options?.pollBusyMs ?? DEFAULT_POLL_BUSY_MS;
  return new Promise<boolean>((resolve) => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let done = false;
    const releaseTracker = retainIdleGate();

    const clearTimer = () => {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
    };

    const finish = (ready: boolean) => {
      if (done) return;
      done = true;
      clearTimer();
      signal.removeEventListener("abort", onAbort);
      interactionListeners.delete(evaluate);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", evaluate);
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("online", evaluate);
        window.removeEventListener("offline", evaluate);
      }
      releaseTracker();
      resolve(ready);
    };

    const onAbort = () => finish(false);

    const evaluate = () => {
      if (done) return;
      clearTimer();
      if (signal.aborted) {
        finish(false);
        return;
      }
      if (!isOnlineAndVisible()) return;
      if (isAnyBusy(options)) {
        if (signal.aborted) {
          finish(false);
          return;
        }
        timer = setTimeout(evaluate, pollBusyMs);
        return;
      }
      const remaining = cooldownMs - (Date.now() - lastInteractionAt);
      if (remaining > 0) {
        timer = setTimeout(evaluate, remaining);
        return;
      }
      finish(true);
    };

    signal.addEventListener("abort", onAbort, { once: true });
    interactionListeners.add(evaluate);
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", evaluate);
    }
    if (typeof window !== "undefined") {
      window.addEventListener("online", evaluate);
      window.addEventListener("offline", evaluate);
    }
    evaluate();
  });
}

interface SlotWaiter {
  resolve: (release: (() => void) | undefined) => void;
  cleanup: () => void;
  aborted: () => boolean;
}

let slotBusy = false;
const slotWaiters: SlotWaiter[] = [];

function createSlotRelease(): () => void {
  let released = false;
  return () => {
    if (released) return;
    released = true;
    while (slotWaiters.length > 0) {
      const next = slotWaiters.shift()!;
      next.cleanup();
      if (next.aborted()) {
        next.resolve(undefined);
        continue;
      }
      next.resolve(createSlotRelease());
      return;
    }
    slotBusy = false;
  };
}

function acquirePrefetchSlot(signal: AbortSignal): Promise<(() => void) | undefined> {
  if (signal.aborted) return Promise.resolve(undefined);
  if (!slotBusy) {
    slotBusy = true;
    return Promise.resolve(createSlotRelease());
  }
  return new Promise<(() => void) | undefined>((resolve) => {
    const onAbort = () => {
      const index = slotWaiters.indexOf(waiter);
      if (index >= 0) slotWaiters.splice(index, 1);
      resolve(undefined);
    };
    const waiter: SlotWaiter = {
      resolve,
      cleanup: () => signal.removeEventListener("abort", onAbort),
      aborted: () => signal.aborted,
    };
    slotWaiters.push(waiter);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

/**
 * Runs one background prefetch task under the shared concurrency-1 slot after waiting for idle.
 * Never holds the slot while waiting for cooldown, visibility, network, or active-session work.
 */
export async function runInPrefetchSlot<T>(
  signal: AbortSignal,
  task: () => Promise<T>,
  options?: IdleWaitOptions,
): Promise<T | undefined> {
  while (!signal.aborted) {
    const ready = await waitForIdle(signal, options);
    if (!ready || signal.aborted) return undefined;
    const release = await acquirePrefetchSlot(signal);
    if (!release) return undefined;
    try {
      if (signal.aborted) return undefined;
      if (!isEnvironmentIdle(options)) continue;
      return await task();
    } finally {
      release();
    }
  }
  return undefined;
}
