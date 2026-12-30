/** Exclude reclaimable caches from the macOS memory used by telemetry and idle session eviction. */
export function parseMacosVmStatUsedBytes(raw: string, memTotalBytes: number): number | undefined {
  if (!Number.isFinite(memTotalBytes) || memTotalBytes <= 0) return undefined;
  const pageMatch = /page size of (\d+) bytes/i.exec(raw);
  const pageSize = pageMatch ? Number(pageMatch[1]) : 0;
  if (!Number.isFinite(pageSize) || pageSize <= 0) return undefined;

  const readPages = (label: string): number | undefined => {
    const escaped = label.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const match = new RegExp(`^${escaped}:\\s+(\\d+)\\.?\\s*$`, "m").exec(raw);
    if (!match) return undefined;
    const value = Number(match[1]);
    return Number.isFinite(value) && value >= 0 ? value : undefined;
  };

  const wired = readPages("Pages wired down");
  const compressed = readPages("Pages occupied by compressor") ?? 0;
  const anonymous = readPages("Anonymous pages");
  const purgeable = readPages("Pages purgeable") ?? 0;

  let usedPages: number | undefined;
  if (anonymous !== undefined && wired !== undefined) {
    usedPages = Math.max(0, anonymous - purgeable) + wired + compressed;
  } else {
    const active = readPages("Pages active");
    if (active !== undefined && wired !== undefined) {
      usedPages = active + wired + compressed;
    }
  }
  if (usedPages === undefined) return undefined;
  return Math.max(0, Math.min(memTotalBytes, Math.round(usedPages * pageSize)));
}
