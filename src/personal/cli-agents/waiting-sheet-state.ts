// No timers or external state. Keep the last token even while closed so that
// dismissing and immediately reopening the same request invalidates old replies.
export interface SheetItem {
  id: string;
  createdAt: number;
  inline: boolean;
  needsContent: boolean;
  signature?: string;
  lookup?: boolean;
  verified?: boolean;
}
export type SheetStatus = "loading" | "ready" | "submitting" | "uncertain" | "elsewhere" | "gone";
export type SheetState =
  | { open: false; token?: number }
  | { open: true; token: number; item: SheetItem; status: SheetStatus; readyAt?: number;
      closed?: boolean; confirmed?: boolean; until?: number; unknown?: boolean; guidance?: boolean };
export type SheetEvent =
  | { type: "open"; item: SheetItem; at: number }
  | { type: "queue"; items: SheetItem[]; synced: boolean; closed: string[]; at: number }
  | { type: "content"; id: string; createdAt: number; at: number; token?: number }
  | { type: "submit" | "submitOk" | "submitFailed" | "submitUnknown" | "submitGone" | "submitUncertain"; token: number; at: number; guidance?: boolean }
  | { type: "tick"; at: number; token?: number }
  | { type: "missing"; token: number }
  | { type: "dismiss" | "scope" };

export function sameIssue(a: SheetItem, b: SheetItem): boolean {
  return a.id === b.id && a.createdAt === b.createdAt && a.signature === b.signature;
}

export function canAct(state: SheetState, at: number): boolean {
  return state.open && state.status === "ready" && state.readyAt !== undefined && at - state.readyAt >= 500;
}

function show(item: SheetItem, token: number, at: number): SheetState {
  return item.needsContent
    ? { open: true, item, token, status: "loading" }
    : { open: true, item, token, status: "ready", readyAt: at };
}

export function reduceSheet(state: SheetState, event: SheetEvent, queue: SheetItem[]): SheetState {
  if ("token" in event && event.token !== undefined && event.token !== state.token) return state;
  const token = state.token ?? 0;
  if (event.type === "dismiss" || event.type === "scope") return state.open ? { open: false, token } : state;
  if (event.type === "open") {
    const target = queue.find(entry => sameIssue(entry, event.item));
    return target || event.item.lookup ? show(event.item, token + 1, event.at)
      : { open: true, item: event.item, token: token + 1, status: "gone" };
  }
  if (!state.open || state.status === "gone" || state.status === "uncertain") return state;
  const advance = (at: number): SheetState => {
    const next = queue.find(entry => entry.inline && !sameIssue(entry, state.item));
    return next ? show(next, token + 1, at) : { open: false, token };
  };
  switch (event.type) {
    case "missing": return state.status === "loading" ? { ...state, status: "gone" } : state;
    case "queue": {
      if (state.item.lookup) return state;
      const current = event.items.find(entry => entry.id === state.item.id);
      if (current && !sameIssue(current, state.item)) {
        return current.createdAt >= state.item.createdAt ? show(current, token + 1, event.at) : state;
      }
      const confirmed = event.closed.includes(state.item.id);
      const closed = confirmed || (event.synced && !current);
      if (state.status === "submitting") {
        if (confirmed && !state.confirmed) return { ...state, closed: true, confirmed: true };
        return closed && !state.closed ? { ...state, closed: true } : state;
      }
      if (closed) {
        if (state.unknown) return { ...state, status: "uncertain", closed: true };
        if (state.status === "elsewhere") {
          if (confirmed && !state.confirmed) return { ...state, confirmed: true };
          // After not_found, disregard the old list until it drops the row.
          // A later list may restore it unless request.resolved was received.
          if (!state.confirmed && state.closed && !current) return { ...state, closed: false };
          return state;
        }
        return { ...state, status: "elsewhere", confirmed, until: event.at + 1000 };
      }
      // A partial reconnect is not a close. Keep the mounted card and its
      // selection, but start a fresh action delay when its issue returns.
      if (state.status === "ready" && !state.item.verified) {
        if (!current && state.readyAt !== undefined) return { ...state, readyAt: undefined };
        if (current && state.readyAt === undefined) return { ...state, item: current, readyAt: event.at };
      }
      if (current && state.status === "elsewhere" && !state.closed && !state.confirmed) return show(current, token + 1, event.at);
      if (current && state.status === "loading" && !current.needsContent) {
        return show(current, token, event.at);
      }
      return state;
    }
    case "content":
      if (state.status !== "loading" || event.id !== state.item.id) return state;
      if (state.item.lookup) {
        const resolved = queue.find(entry => entry.id === event.id && entry.createdAt === event.createdAt
          && entry.signature === state.item.signature && !entry.needsContent);
        return resolved ? show(resolved, token, event.at) : state;
      }
      if (event.createdAt !== state.item.createdAt) return state;
      return show(queue.find(entry => sameIssue(entry, state.item) && !entry.needsContent)
        ?? { ...state.item, needsContent: false }, token, event.at);
    case "submit":
      return canAct(state, event.at) ? { ...state, status: "submitting", guidance: event.guidance, closed: false } : state;
    case "submitOk":
      return advance(event.at);
    case "submitGone":
    case "submitUncertain":
      if (state.status !== "submitting") return state;
      return event.type === "submitUncertain" || state.unknown
        ? { ...state, status: "uncertain", closed: true }
        : { ...state, status: "elsewhere", until: event.at + 1000, closed: true };
    case "submitFailed":
    case "submitUnknown":
      if (state.status !== "submitting") return state;
      if (event.type === "submitUnknown" && state.closed) return { ...state, status: "uncertain" };
      return { ...state, status: "ready", unknown: state.unknown || event.type === "submitUnknown", closed: false };
    case "tick":
      return state.status === "elsewhere" && event.at >= state.until! ? advance(event.at) : state;
    default:
      return state;
  }
}
