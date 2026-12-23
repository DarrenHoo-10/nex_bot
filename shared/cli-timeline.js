export const DAY_MS = 86_400_000;
export const HOUR_MS = 3_600_000;
export const TURN_BYTES = 4096;
export function shanghaiDate(ts) {
    return new Date(ts + 8 * HOUR_MS).toISOString().slice(0, 10);
}
export function dayStart(date) {
    return Date.parse(date + "T00:00:00+08:00");
}
