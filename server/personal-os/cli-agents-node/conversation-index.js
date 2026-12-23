// Per-subscription turn index. The source and progress logs stay on this device;
// the wire gets projected primary items or one explicitly requested detail page.
import { CONVERSATION_TURNS, MAX_ITEMS_PER_MESSAGE, isCliCommandRecord, isInterruptRecord, normalizeCliTaskItem, } from "../../../shared/cli-agents.ts";
import { conversationPage, projectConversation, } from "../cli-conversation.ts";
/** Seek by native id, not page number or timestamp. A stale/stuck cursor is
 * terminal; it must never wrap back around to the latest turn. */
async function* pages(page, before, initial) {
    const visited = new Set();
    for (;;) {
        if (before !== undefined) {
            if (visited.has(before))
                return;
            visited.add(before);
        }
        const next = initial ?? await page({ before, limit: MAX_ITEMS_PER_MESSAGE });
        initial = undefined;
        if (!next.items.length || (before !== undefined && next.items.some(item => item.id === before)))
            return;
        // Managed overlay objects can be extended in place between two awaits.
        yield { items: next.items.map(item => ({ ...item })), more: next.more };
        if (!next.more)
            return;
        before = next.items[0].id;
    }
}
function startsTurn(item, explicit) {
    if (item.kind === "turn")
        return item.phase === "started";
    return !explicit && item.kind === "user" && !item.queued && !item.id.startsWith("guide:") &&
        !isInterruptRecord(item.text) && !isCliCommandRecord(item.text) && normalizeCliTaskItem(item).kind === "user";
}
function isActiveAgentOutput(raw) {
    const item = normalizeCliTaskItem(raw);
    return item.kind === "assistant" || item.kind === "tool" || item.kind === "thinking";
}
function isSettledTurn(turn) {
    if (!turn)
        return false;
    return turn.details.length > 0 || turn.items.some(item => item.kind !== "user" && item.kind !== "turn");
}
function difference(previous, next) {
    const old = new Map(previous.flatMap(turn => turn.items.map(item => [item.id, item])));
    const items = [];
    for (const turn of next)
        for (const item of turn.items) {
            const prior = old.get(item.id);
            if (!prior || JSON.stringify(prior) !== JSON.stringify(item))
                items.push(item);
            old.delete(item.id);
        }
    return { items, ...(old.size ? { removeIds: [...old.keys()] } : {}) };
}
export class ConversationIndex {
    source;
    projection;
    positions = new Map();
    /** Older detail requests can jump to the end of their turn without retaining its body. */
    successors = new Map();
    detail;
    raw = [];
    turns = [];
    more = false;
    active;
    /** Last turn already settled while inactive. Turning `active` back on (e.g. when the user
     * sends a follow-up before the CLI writes the new prompt) must not re-open it and briefly
     * re-expand its collapsed streaming/thinking output until that turn gets new work or a new turn begins. */
    sealedTurnId;
    closed = false;
    constructor(source, active, projection) {
        this.source = source;
        this.active = active;
        this.projection = projection;
    }
    close() {
        this.closed = true;
        this.raw = [];
        this.turns = [];
        this.detail = undefined;
        this.sealedTurnId = undefined;
        this.positions.clear();
        this.successors.clear();
    }
    remember(turns, before) {
        for (let i = 0; i < turns.length; ++i) {
            const next = turns[i + 1]?.turnId ?? before;
            if (next)
                this.successors.set(turns[i].turnId, next);
        }
        while (this.successors.size > 4096)
            this.successors.delete(this.successors.keys().next().value);
    }
    /** Walk as far as necessary for whole turns. A Codex steer is indistinguishable
     * from a prompt mid-page, so only a started marker is a safe early exit there.
     * The projector, not this coarse stopping condition, defines the final cut. */
    async collect(limit, before, target, initial) {
        const source = this.source;
        const history = "reader" in source ? source.reader.history(before) : pages(source.page, before, initial);
        const blocks = [];
        let boundaries = 0, more = false, found = false, complete = false;
        for await (const block of history) {
            if (this.closed)
                break;
            const marked = "reader" in source ? source.reader.hasTurnMarkers : !!source.codex;
            let start = 0;
            for (let i = block.items.length - 1; i >= 0; i--) {
                const item = block.items[i];
                if (target && item.id === target)
                    found = true;
                if (!startsTurn(item, marked))
                    continue;
                if (target && !found) {
                    // Cold detail lookup: discard newer unrelated turns as we go.
                    blocks.length = 0;
                }
                else if (found || ++boundaries > limit) {
                    start = i;
                    complete = true;
                    break;
                }
            }
            blocks.push(block.items.slice(start));
            more = block.more || start > 0;
            if (complete)
                break;
        }
        if (this.closed || (target && !found))
            return { raw: [], turns: [], more: false };
        const raw = blocks.reverse().flat();
        const turns = projectConversation(raw, !before && this.active, this.projection);
        this.remember(turns, before);
        return { raw, turns, more };
    }
    async load(initial) {
        const window = await this.collect(CONVERSATION_TURNS, undefined, undefined, initial);
        if (this.closed)
            return;
        this.raw = window.raw;
        this.turns = window.turns;
        this.more = window.more;
        const last = this.turns.at(-1);
        this.sealedTurnId = !this.active && isSettledTurn(last) ? last.turnId : undefined;
        this.trim(true);
    }
    /** Keep only the displayed tail. Discarding local history is not a deletion
     * on Core: the diff is always made BEFORE advancing this window. */
    trim(rebuild) {
        if (this.turns.length > CONVERSATION_TURNS) {
            this.turns = this.turns.slice(-CONVERSATION_TURNS);
            const start = this.raw.findIndex(item => item.id === this.turns[0].turnId);
            if (start > 0) {
                this.raw = this.raw.slice(start);
                rebuild = true;
            }
            this.more = true;
        }
        if (!rebuild)
            return;
        // Sealed JSONL turns can be re-opened at the successor cursor. Do not pin
        // megabytes of old tool outputs just to display a prompt and a final reply.
        if ("reader" in this.source && this.raw.length > MAX_ITEMS_PER_MESSAGE && this.turns.length > 1) {
            const last = this.turns.at(-1);
            const pending = this.turns.find(turn => turn.details.some(item => item.kind === "tool" && item.status === "running"));
            const keep = pending ?? last;
            const start = this.raw.findIndex(item => item.id === keep.turnId);
            if (start > 0) {
                this.raw = this.raw.slice(start);
                for (const turn of this.turns) {
                    if (turn === keep)
                        break;
                    turn.details = [];
                }
            }
        }
        this.positions.clear();
        for (let i = 0; i < this.raw.length; i++)
            this.positions.set(this.raw[i].id, i);
    }
    snapshot() {
        // Do not apply a GET's transport cap to a watch. The bridge fragments it.
        return { items: this.turns.flatMap(turn => turn.items), more: this.more };
    }
    async read(options) {
        if (options.view === "detail") {
            const { turnId, before } = options;
            if (!turnId)
                return { items: [], more: false };
            let turn = this.positions.has(turnId) ? this.turns.find(entry => entry.turnId === turnId) : undefined;
            if (!turn && this.detail?.turnId === turnId)
                turn = this.detail;
            if (!turn) {
                const end = this.successors.get(turnId);
                const { turns } = await this.collect(1, end, turnId);
                turn = turns.find(entry => entry.turnId === turnId);
                if (turn && !this.closed)
                    this.detail = turn;
            }
            if (!turn || (before && !turn.details.some(item => item.id === before)))
                return { items: [], more: false };
            return conversationPage([turn], options);
        }
        const limit = Math.min(CONVERSATION_TURNS, options.limit ?? CONVERSATION_TURNS);
        const cursor = options.before ? this.turns.findIndex(entry => entry.turnId === options.before) : this.turns.length;
        if (cursor >= 0 && this.turns.length && (cursor >= limit || !this.more)) {
            const page = conversationPage(this.turns, options);
            return { items: page.items, more: page.more || this.more };
        }
        const { turns, more } = await this.collect(limit, options.before);
        const page = conversationPage(turns, options);
        return { items: page.items, more: page.more || more };
    }
    /** Only the changed turn and its successors need a new revision. */
    reproject(firstChange, rebuild = false, changed = []) {
        let cut = this.turns.length - 1;
        while (cut > 0 && (this.positions.get(this.turns[cut].turnId) ?? 0) >= firstChange && this.positions.has(this.turns[cut - 1].turnId))
            cut--;
        const start = cut > 0 ? this.positions.get(this.turns[cut].turnId) : 0;
        const previous = this.turns.splice(Math.max(0, cut));
        const slice = this.raw.slice(start);
        let next;
        if (this.active && this.sealedTurnId) {
            if (changed.some(isActiveAgentOutput)) {
                this.sealedTurnId = undefined;
                next = projectConversation(slice, true, this.projection);
            }
            else {
                const settled = projectConversation(slice, false, this.projection);
                const tailId = settled.at(-1)?.turnId;
                if (tailId && tailId !== this.sealedTurnId) {
                    this.sealedTurnId = undefined;
                    next = projectConversation(slice, true, this.projection);
                }
                else {
                    next = settled;
                }
            }
        }
        else {
            next = projectConversation(slice, this.active, this.projection);
            if (!this.active) {
                const last = next.at(-1);
                this.sealedTurnId = isSettledTurn(last) ? last.turnId : undefined;
            }
        }
        const delta = difference(previous, next);
        this.remember(next);
        this.turns = this.turns.concat(next);
        this.trim(rebuild || previous.length !== next.length);
        return delta;
    }
    state(active) {
        if (this.active === active || this.closed)
            return { items: [] };
        this.active = active;
        if (active) {
            const last = this.turns.at(-1);
            if (isSettledTurn(last)) {
                this.sealedTurnId = last.turnId;
                return { items: [] };
            }
            this.sealedTurnId = undefined;
            return this.reproject(this.raw.length);
        }
        this.sealedTurnId = undefined;
        const delta = this.reproject(this.raw.length);
        const last = this.turns.at(-1);
        this.sealedTurnId = isSettledTurn(last) ? last.turnId : undefined;
        return delta;
    }
    /** JSONL is append-only except for same-id completion of a running tool. */
    append(batch) {
        if (this.closed)
            return { items: [] };
        let first = this.raw.length;
        for (const item of batch) {
            const at = this.positions.get(item.id) ?? this.raw.length;
            first = Math.min(first, at);
            this.positions.set(item.id, at);
            this.raw[at] = item;
        }
        return this.reproject(first, false, batch);
    }
    /** A changed database marker gives us a new raw tail, not an append event.
     * Join on a native id, extending backwards across bursts and overlay settlement
     * until an overlapping item is found. Never infer deletes from a page limit. */
    async refresh(latest) {
        if (this.closed || !("page" in this.source))
            return { items: [] };
        const blocks = [];
        let cut = 0, older = false;
        for await (const block of pages(this.source.page, undefined, latest)) {
            if (this.closed)
                return { items: [] };
            const start = this.more && this.raw.length ? block.items.findIndex(item => item.id === this.raw[0].id) : -1;
            blocks.push(start > 0 ? block.items.slice(start) : block.items);
            const match = this.positions.get(block.items[0].id);
            if (start >= 0 || match !== undefined || !block.more) {
                cut = start >= 0 || !block.more ? 0 : match ?? 0;
                older = start > 0 || (block.more && this.more);
                break;
            }
        }
        const next = this.raw.slice(0, cut).concat(blocks.reverse().flat());
        this.more = older;
        // A poll typically replaces a few mutable items in the newest turn. Leave
        // the stable prefix alone even when the raw window is shorter than a turn.
        while (cut < next.length && cut < this.raw.length && JSON.stringify(next[cut]) === JSON.stringify(this.raw[cut]))
            cut++;
        if (cut === next.length && cut === this.raw.length)
            return { items: [] };
        const changed = next.slice(cut);
        this.raw = next;
        return this.reproject(cut, true, changed);
    }
}
