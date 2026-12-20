// The material a NexBot reply drew on (docs/plans/2026-12-16-tone-ui-redesign.md §9.6): what its
// lookups returned in that task, as cards under the reply. Core folds them from the stored tool calls.

export type TaskReferenceKind = "document" | "memory" | "message" | "episode" | "attachment" | "web";

export interface TaskReference {
  kind: TaskReferenceKind;
  title: string;
  excerpt: string;
  /** characters in the whole piece the excerpt comes from */
  chars: number;
  /** where it lives: 知识库, 长期记忆, 聊天记录, 会话归档, a file name or a host */
  source: string;
  /** what the source opens: a library item (`document:<id>` / `memory:<id>`), `attachment:<id>` or an http(s) URL */
  target?: string;
  at?: number;
}

export interface TaskReferences {
  /** the first few, in the order they were looked up */
  items: TaskReference[];
  /** all distinct pieces, shown as the count */
  total: number;
}

export const TASK_REFERENCE_LIMITS = { cards: 8, excerpt: 140, title: 48 } as const;
