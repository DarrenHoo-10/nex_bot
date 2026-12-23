import { DAY_MS, HOUR_MS, dayStart, shanghaiDate } from "../../../shared/cli-timeline.ts";
export function timelineRange(params) {
    const values = ["from", "to"].map(key => {
        const raw = params.get(key);
        return raw && /^\d{1,15}$/.test(raw) ? Number(raw) : NaN;
    });
    const [from, to] = values;
    return to > from && to - from <= 7 * DAY_MS + HOUR_MS ? { from, to } : null;
}
export function saveTurns(store, key, turns, deviceNow, now, onClosed) {
    if (!store.get("SELECT 1 FROM cli_agent_sessions WHERE key=?", key))
        return false;
    const offset = now - deviceNow;
    const valid = (t) => t >= now - 8 * DAY_MS && t <= now + 300_000;
    let closed = false;
    const result = store.transaction(() => {
        let changed = false;
        for (const t of turns) {
            const start = t.startedAt + offset, end = t.endedAt === null ? null : t.endedAt + offset;
            if (!valid(start) || (end !== null && !valid(end)) || t.events.some(e => !valid(e.ts + offset)))
                continue;
            const prior = store.get("SELECT outcome,digest_json FROM cli_agent_turns WHERE session_key=? AND turn_id=?", key, t.turnId);
            const body = JSON.stringify(t);
            if (prior && ((prior.outcome !== "open" && t.outcome === "open") || store.decrypt(String(prior.digest_json)) === body))
                continue;
            store.run(`INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
        VALUES(?,?,?,?,?,?,?) ON CONFLICT(session_key,turn_id) DO UPDATE SET started_at=excluded.started_at,
        ended_at=excluded.ended_at,outcome=excluded.outcome,digest_json=excluded.digest_json,updated_at=excluded.updated_at`, key, t.turnId, start, end, t.outcome, store.encrypt(body), now);
            if (end !== null && (!prior || prior.outcome === "open"))
                closed = true;
            changed = true;
        }
        return changed;
    });
    if (closed)
        onClosed?.();
    return result;
}
// Waits interrupt a run. Preserve its continuation in the same lane after the request is resolved.
function hourLane(sorted) {
    const boundaries = [...new Set(sorted.flatMap(t => [t.s, t.e]))].sort((a, b) => a - b);
    const runs = [], waits = [], lane = [];
    let index = 0, previous;
    for (let i = 0; i + 1 < boundaries.length; i++) {
        const s = boundaries[i], e = boundaries[i + 1];
        while (index < sorted.length && sorted[index].s <= s) {
            const t = sorted[index++];
            (t.kind === "wait" ? waits : runs).push(t);
        }
        for (const stack of [waits, runs])
            while (stack.length && stack[stack.length - 1].e <= s)
                stack.pop();
        const visible = waits.at(-1) ?? runs.at(-1);
        if (visible) {
            const outcome = visible.outcome === "open" && e < visible.e ? "end" : visible.outcome;
            if (previous === visible)
                Object.assign(lane[lane.length - 1], { e, outcome });
            else
                lane.push({ ...visible, id: visible.s === s ? visible.id : visible.id + "@" + s, s, e, outcome });
        }
        previous = visible;
    }
    return lane;
}
function coveredIntervals(turns) {
    const covered = [];
    for (const { s, e } of turns) {
        const previous = covered.at(-1);
        if (previous && previous.e >= s)
            previous.e = Math.max(previous.e, e);
        else
            covered.push({ s, e });
    }
    return covered;
}
export function readTimeline(hub, from, to, now = Date.now()) {
    const { store } = hub;
    const hours = to - from <= 26 * HOUR_MS;
    const days = [];
    if (!hours)
        for (let t = dayStart(shanghaiDate(from)); t < to; t += DAY_MS)
            days.push(shanghaiDate(t));
    const hourRows = [], dayRows = [];
    const window = "started_at<? AND coalesce(ended_at,?)>?";
    const keys = store.all(`SELECT session_key,max(started_at) FROM (
    SELECT session_key,started_at FROM cli_agent_spans WHERE ${window}
    UNION ALL SELECT session_key,started_at FROM cli_agent_turns WHERE ${window})
    GROUP BY session_key ORDER BY max(started_at) DESC,session_key LIMIT 200`, to, now, from, to, now, from);
    const model = hub.summaries.settings();
    const summaryModel = model.available ? model.selection.model : null;
    for (const { session_key } of keys) {
        const key = String(session_key), session = hub.session(key);
        if (!session)
            continue;
        const base = { key: session.key, title: session.title || session.nativeId, state: session.state, ...(summaryModel ? hub.summaries.detail(key, model) : {}) };
        const turns = store.all(`SELECT turn_id,started_at,ended_at,outcome${hours ? ",digest_json" : ""}
      FROM cli_agent_turns WHERE session_key=? AND ${window} ORDER BY started_at,turn_id`, key, to, now, from);
        const spans = store.all(`SELECT * FROM cli_agent_spans WHERE session_key=? AND ${window} ORDER BY started_at,id`, key, to, now, from);
        const segments = [];
        for (const t of turns) {
            const live = t.ended_at === null && session.online && session.state === "running";
            const end = t.ended_at ?? (live ? now : Math.max(Number(t.started_at) + 1, Math.min(session.lastActivityAt, now)));
            const s = Math.max(from, Number(t.started_at)), e = Math.min(to, Number(end));
            if (s >= e)
                continue;
            const seg = { id: String(t.turn_id), s, e, kind: "run", outcome: live ? "open" : t.outcome === "open" ? "end" : t.outcome };
            if (hours) {
                const digest = JSON.parse(store.decrypt(String(t.digest_json)));
                const offset = Number(t.started_at) - digest.startedAt;
                Object.assign(seg, { plan: digest.plan, prompt: digest.prompt, reply: digest.reply,
                    events: digest.events.map(evt => ({ ...evt, ts: evt.ts + offset })) });
            }
            segments.push(seg);
        }
        const covered = coveredIntervals(segments);
        let coverIndex = 0;
        const hasLedger = covered.length > 0 || (hours && !!store.get("SELECT 1 FROM cli_agent_turns WHERE session_key=? LIMIT 1", key));
        for (const span of spans) {
            const wait = span.state === "waiting";
            const s = Math.max(from, Number(span.started_at)), e = Math.min(to, Number(span.ended_at ?? now));
            if (s >= e)
                continue;
            const segment = { id: "span-" + span.id, s, e, kind: wait ? "wait" : "run", outcome: span.ended_at === null ? "open" : "end" };
            if (!wait) {
                // Both sources arrive in start order. Keep each uncovered piece of the Core span.
                while (coverIndex < covered.length && covered[coverIndex].e <= s)
                    coverIndex++;
                let start = s;
                for (let i = coverIndex; i < covered.length && covered[i].s < e; i++) {
                    if (start < covered[i].s)
                        segments.push({ ...segment, id: segment.id + "@" + start, s: start, e: covered[i].s, outcome: "end" });
                    start = Math.max(start, covered[i].e);
                }
                if (start < e)
                    segments.push({ ...segment, s: start });
                continue;
            }
            if (hours && hasLedger) {
                const request = store.get(`SELECT summary_json FROM cli_agent_requests WHERE session_key=? AND created_at BETWEEN ? AND ?
          ORDER BY created_at DESC LIMIT 1`, key, span.started_at, span.ended_at ?? now);
                if (request)
                    segment.prompt = JSON.parse(store.decrypt(String(request.summary_json))).summary;
            }
            segments.push(segment);
        }
        if (!segments.length)
            continue;
        segments.sort((a, b) => a.s - b.s || b.e - a.e);
        if (hours)
            hourRows.push({ ...base, online: session.online, waitingFor: session.waitingFor, hasLedger, turns: hourLane(segments) });
        else {
            const stats = [];
            for (const date of days) {
                const start = dayStart(date), end = start + DAY_MS;
                let activeMs = 0, count = 0, previous = start;
                for (const seg of segments) {
                    if (seg.e <= start || seg.s >= end)
                        continue;
                    count++;
                    activeMs += Math.max(0, Math.min(end, seg.e) - Math.max(previous, seg.s));
                    previous = Math.max(previous, Math.min(end, seg.e));
                }
                if (count)
                    stats.push({ date, turns: count, activeMs });
            }
            dayRows.push({ ...base, days: stats });
        }
    }
    return hours ? { level: "hours", summaryModel, now, sessions: hourRows } : { level: "days", summaryModel, now, days, sessions: dayRows };
}
