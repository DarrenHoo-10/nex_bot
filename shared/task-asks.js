/** The server supplies the instruction for a card exit. Never treat it as an option or a grant. */
export const CARD_GUIDANCE = {
    discuss: "用户想先讨论，暂不执行，请等待用户的下一条消息。",
    skip: "用户跳过了本次提问，请按你的最佳判断继续。",
};
/** The message a pick sends, so a later reply can be matched back to the option. */
export const choiceAnswer = (label) => `选「${label}」`;
