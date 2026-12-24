export interface ReminderInterests {
  focus: string;
  muted: string;
  useTopics: boolean;
}
export interface ReminderInsight {
  kind: "connection" | "stale" | "conflict";
  advice: string;
  sources: { label: string; title: string; updatedAt: number; excerpt: string }[];
}

export const reminderKinds = ["todo", "review", "chapter", "connection", "audit"] as const;
export type ReminderKind = typeof reminderKinds[number];

export interface ReminderOptions extends Partial<ReminderInterests> {
  enabled: boolean;
  mutedKinds?: ReminderKind[];
  discover?: boolean;
  audit?: boolean;
  botId: string;
  hour: number;
  timeZone: string;
  days: number;
}
export interface ReminderView extends ReminderOptions {
  version: number;
  bots: { id: string; name: string }[];
  items: { kind: ReminderKind; key: string; title: string; reason: string; notified: boolean; high: boolean; muted: boolean; insight?: ReminderInsight }[];
}
export type ReminderUpdate = { version: number } & (
  | ReminderOptions
  | { key: string; action: "later" | "dismiss" | "reviewed" | "mute-kind" }
);
