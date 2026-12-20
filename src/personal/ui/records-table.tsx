// Records tables (docs/plans/2026-12-16-tone-ui-redesign.md §9.7, after beautifului.dev): a grid with
// a sticky header, columns sorted by clicking their heading, quiet category tags and a count footer.
// Used by the knowledge library's table view and NexAgent's model statistics. Styles in ../records-table.css.
import { useMemo, useState, type ReactNode } from "react";
import { ArrowDown, ArrowUp, ArrowUpDown } from "lucide-react";
import { cn } from "./cn";

export type SortDir = "asc" | "desc";
export interface SortState<K extends string> { key: K; dir: SortDir }
export type SortValue = string | number | undefined;

const collator = new Intl.Collator("zh-CN", { numeric: true, sensitivity: "base" });

/** Rows ordered by the chosen column. Numbers start high-to-low, text A-to-Z; a second click flips.
 * Blank values stay last either way. Pass `accessors` as a module constant so the order is memoized. */
export function useSortedRows<T, K extends string>(rows: readonly T[], accessors: Record<K, (row: T) => SortValue>, initial?: SortState<K>) {
  const [sort, setSort] = useState<SortState<K> | undefined>(initial);
  const sorted = useMemo(() => {
    if (!sort) return rows;
    const read = accessors[sort.key], sign = sort.dir === "asc" ? 1 : -1;
    return rows.map((row, index) => ({ row, index, value: read(row) })).sort((a, b) => {
      const blankA = a.value === undefined || a.value === "", blankB = b.value === undefined || b.value === "";
      if (blankA || blankB) return blankA === blankB ? a.index - b.index : blankA ? 1 : -1;
      const order = typeof a.value === "number" && typeof b.value === "number" ? a.value - b.value : collator.compare(String(a.value), String(b.value));
      return order * sign || a.index - b.index;
    }).map(entry => entry.row);
  }, [rows, accessors, sort]);
  const toggle = (key: K, numeric: boolean) => setSort(current => current?.key === key
    ? { key, dir: current.dir === "asc" ? "desc" : "asc" }
    : { key, dir: numeric ? "desc" : "asc" });
  return { sorted, sort, toggle };
}

/** A column heading that sorts its column. */
export function SortHeader<K extends string>({ label, column, sort, toggle, numeric = false, className }: {
  label: ReactNode;
  column: K;
  sort?: SortState<K>;
  toggle(key: K, numeric: boolean): void;
  numeric?: boolean;
  className?: string;
}) {
  const active = sort?.key === column;
  const Icon = !active ? ArrowUpDown : sort.dir === "asc" ? ArrowUp : ArrowDown;
  return (
    <th className={cn(numeric && "num", className)} aria-sort={active ? (sort.dir === "asc" ? "ascending" : "descending") : "none"}>
      <button type="button" className="rt-sort" data-active={active ? "" : undefined} onClick={() => toggle(column, numeric)}>
        {label}<Icon size={12} strokeWidth={2.2} aria-hidden="true"/>
      </button>
    </th>
  );
}

export type TagTone = "gray" | "ink" | "violet" | "amber" | "teal" | "blue" | "green" | "rose" | "orange";

/** A quiet category label; each kind of value keeps one tone. */
export function Tag({ tone, children, title }: { tone: TagTone; children: ReactNode; title?: string }) {
  return <span className="rt-tag" data-tone={tone} title={title}>{children}</span>;
}
