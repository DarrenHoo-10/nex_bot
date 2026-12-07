import { renameSync, statSync } from "node:fs";

/** Default ceiling for an append-only log before it is rotated. */
export const LOG_ROTATE_BYTES = 10 * 1024 * 1024;

/**
 * Moves `file` to `file.1` (replacing the previous one) once it has grown past
 * `maxBytes`, so append-only logs keep at most two generations on disk. Call
 * before opening the file for appending. Never throws: logging must not break startup.
 */
export function rotateLogIfLarge(file, maxBytes = LOG_ROTATE_BYTES) {
  try {
    if (statSync(file).size <= maxBytes) return false;
    renameSync(file, `${file}.1`);
    return true;
  } catch {
    return false;
  }
}
