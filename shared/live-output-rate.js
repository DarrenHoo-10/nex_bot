export const LIVE_TPS_WINDOW_MS = 2500;
/** Estimate current decode speed from cumulative output observed in a single stream. */
export class LiveOutputRate {
    points = [];
    observe(now, tokens) {
        const last = this.points.at(-1);
        if (last && last.tokens === tokens)
            return null;
        if (last && (now < last.at || tokens < last.tokens))
            this.points.length = 0;
        while (this.points.length && now - this.points[0].at > LIVE_TPS_WINDOW_MS)
            this.points.shift();
        if (this.points.at(-1)?.at === now)
            this.points[this.points.length - 1].tokens = tokens;
        else
            this.points.push({ at: now, tokens });
        const first = this.points[0];
        const elapsed = now - first.at;
        const delta = tokens - first.tokens;
        if (this.points.length < 3 || elapsed < 400 || delta < 6)
            return null;
        const rate = delta * 1000 / elapsed;
        return rate >= 0.5 && rate <= 600 ? rate : null;
    }
}
