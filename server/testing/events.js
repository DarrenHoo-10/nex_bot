export function recordEvents(adapter) {
    const events = [];
    const waiters = [];
    const unsubscribe = adapter.onEvent((event) => {
        events.push(event);
        for (let i = waiters.length - 1; i >= 0; i--) {
            if (waiters[i].pred(event)) {
                const [w] = waiters.splice(i, 1);
                w.resolve(event);
            }
        }
    });
    return {
        events,
        until(pred, timeoutMs = 10_000) {
            const seen = events.find(pred);
            if (seen)
                return Promise.resolve(seen);
            return new Promise((resolve, reject) => {
                const waiter = { pred, resolve: (e) => (clearTimeout(timer), resolve(e)) };
                const timer = setTimeout(() => {
                    const idx = waiters.indexOf(waiter);
                    if (idx !== -1)
                        waiters.splice(idx, 1);
                    reject(new Error(`no matching event within ${timeoutMs}ms; saw: ${events.map((e) => e.type).join(", ") || "(none)"}`));
                }, timeoutMs);
                timer.unref?.();
                waiters.push(waiter);
            });
        },
        stop: unsubscribe,
    };
}
