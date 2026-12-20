/** The server supplies the instruction for a card exit. Never treat it as an option or a grant. */
export const CARD_GUIDANCE = {
  discuss: "用户想先讨论，暂不执行，请等待用户的下一条消息。",
  skip: "用户跳过了本次提问，请按你的最佳判断继续。",
} as const;
export type CardAction = keyof typeof CARD_GUIDANCE;

/** A card under a NexBot reply that asks the owner something (docs/plans/2026-12-16-tone-ui-redesign.md §11.11–11.12):
 * a recommendation with alternatives (the first option is the recommendation), or a missing connection with why. */
export interface AskOption { label: string; detail?: string }
export type TaskAsk =
  | { id: string; kind: "choice"; title: string; options: AskOption[]; note?: string }
  | { id: string; kind: "connect"; tool: string; note: string; sources: string[] };

/** The message a pick sends, so a later reply can be matched back to the option. */
export const choiceAnswer = (label: string) => `选「${label}」`;
