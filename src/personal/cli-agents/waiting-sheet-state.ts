// No timers or external state. Keep the last token even while closed so that
// dismissing and immediately reopening the same request invalidates old replies.
export interface SheetItem {
  id: string;
  createdAt: number;
  inline: boolean;
  needsContent: boolean;
  signature?: string;
}
export type SheetStatus = "loading" | "ready" | "submitting" | "uncertain" | "elsewhere" | "gone";
export type SheetState =
  | { open: false; token?: number }
  | { open: true; token: number; item: SheetItem; status: SheetStatus; readyAt?: number;
      closed?: boolean; until?: number; unknown?: boolean; guidance?: boolean };
export type SheetEvent =
  | { type: "open"; item: SheetItem; at: number }
  | { type: "queue"; items: SheetItem[]; synced: boolean; closed: string[]; at: number }
  | { type: "content"; id: string; createdAt: number; at: number; token?: number }
  | { type: "submit" | "submitOk" | "submitFailed" | "submitUnknown"; token: number; at: number; guidance?: boolean }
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
    return target ? show(event.item, token + 1, event.at)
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
      const current = event.items.find(entry => entry.id === state.item.id);
      if (current && !sameIssue(current, state.item)) {
        return current.createdAt >= state.item.createdAt ? show(current, token + 1, event.at) : state;
      }
      const closed = event.closed.includes(state.item.id) || (event.synced && !current);
      if (state.status === "submitting") return closed && !state.closed ? { ...state, closed: true } : state;
      if (closed) {
        if (state.unknown) return { ...state, status: "uncertain", closed: true };
        if (state.status === "elsewhere") return state;
        return { ...state, status: "elsewhere", until: event.at + 1000 };
      }
      if (current && state.status === "elsewhere") return show(current, token + 1, event.at);
      if (current && state.status === "loading" && !current.needsContent) {
        return show(current, token, event.at);
      }
      return state;
    }
    case "content":
      if (state.status !== "loading" || event.id !== state.item.id || event.createdAt !== state.item.createdAt) return state;
      return show(queue.find(entry => sameIssue(entry, state.item) && !entry.needsContent)
        ?? { ...state.item, needsContent: false }, token, event.at);
    case "submit":
      return canAct(state, event.at) ? { ...state, status: "submitting", guidance: event.guidance, unknown: false, closed: false } : state;
    case "submitOk":
      return advance(event.at);
    case "submitFailed":
    case "submitUnknown":
      if (state.status !== "submitting") return state;
      if (event.type === "submitUnknown" && state.closed) return { ...state, status: "uncertain" };
      return { ...state, status: "ready", unknown: event.type === "submitUnknown", closed: false };
    case "tick":
      return state.status === "elsewhere" && event.at >= state.until! ? advance(event.at) : state;
    default:
      return state;
  }
}
