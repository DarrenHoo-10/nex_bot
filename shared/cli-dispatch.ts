// Shared by the broker validator, the device protocol and the task board.
export const DISPATCH_DONE_WHEN_MAX = 6;
export const DISPATCH_DONE_WHEN_ITEM_MAX = 200;

export interface DispatchCheck {
  item: string;
  /** null means the device could not check this item. Never count a skip as a failed check. */
  ok: boolean | null;
  detail: string;
}

export function isDispatchCheckItem(item: string): boolean {
  if (item === "git:clean" || item === "git:pushed") return true;
  if (!item.startsWith("file:") || item.length > 2 * DISPATCH_DONE_WHEN_ITEM_MAX || Array.from(item).length > DISPATCH_DONE_WHEN_ITEM_MAX) return false;
  const name = item.slice(5);
  return Boolean(name.trim()) && name !== "~" && !/^(?:[\\/]|[A-Za-z]:|~[\\/])|[\p{Cc}\p{Zl}\p{Zp}]/u.test(name)
    && !name.split(/[\\/]/).includes("..");
}

export function parseDispatchChecks(value: unknown): DispatchCheck[] {
  if (!Array.isArray(value)) return [];
  return value.slice(0, DISPATCH_DONE_WHEN_MAX).flatMap((row) => {
    if (!row || typeof row.item !== "string" || !isDispatchCheckItem(row.item)
      || (row.ok !== null && typeof row.ok !== "boolean") || typeof row.detail !== "string") return [];
    return [{ item: row.item, ok: row.ok, detail: row.detail }];
  });
}

export function dispatchCheckLine(check: DispatchCheck): string {
  if (check.ok) return `✓ ${check.item}`;
  return `${check.ok === false ? "✗ " : ""}${check.item} · ${check.detail}`;
}
