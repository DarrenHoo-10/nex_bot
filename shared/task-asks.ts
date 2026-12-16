/** A card under a NexBot reply that asks the owner something (docs/plans/2026-12-16-tone-ui-redesign.md §11.11–11.12):
 * a recommendation with alternatives (the first option is the recommendation), or a missing connection with why. */
export interface AskOption { label: string; detail?: string }
export type TaskAsk =
  | { id: string; kind: "choice"; title: string; options: AskOption[]; note?: string }
  | { id: string; kind: "connect"; tool: string; note: string; sources: string[] };

/** The message a pick sends, so a later reply can be matched back to the option. */
export const choiceAnswer = (label: string) => `选「${label}」`;
