// Reasoning effort ("思考强度"). Every chat model has the same five choices.
// The values are the agent SDK's thinking levels, which it turns into OpenAI reasoning_effort or Anthropic thinking.
export const reasoningLevels = ["low", "medium", "high", "xhigh", "max"];
/** Normalizes a stored or submitted list of levels: known values only, in order, no duplicates. */
export function parseReasoningLevels(value) {
    if (value === undefined || value === null)
        return [];
    if (!Array.isArray(value) || value.some((level) => typeof level !== "string"))
        throw new Error("推理档位无效");
    if (value.some((level) => !reasoningLevels.includes(level)))
        throw new Error("推理档位无效");
    return reasoningLevels.filter((level) => value.includes(level));
}
/** Reads a submitted reasoning choice; undefined keeps the stored one. */
export function parseReasoningChoice(value) {
    if (value === undefined)
        return undefined;
    if (value === "off" || reasoningLevels.includes(value))
        return value;
    throw new Error("思考强度无效");
}
/**
 * The level a request uses: the assistant's choice when the model offers it, otherwise the nearest level the model
 * offers (the lower one on a tie). With no choice yet, aim for high. A model offering no levels is off.
 */
export function resolveReasoning(choice, offered) {
    if (!offered.length || choice === "off")
        return "off";
    const wanted = reasoningLevels.includes(String(choice)) ? String(choice) : "high";
    if (offered.includes(wanted))
        return wanted;
    const at = reasoningLevels.indexOf(wanted);
    return [...offered].sort((a, b) => Math.abs(reasoningLevels.indexOf(a) - at) - Math.abs(reasoningLevels.indexOf(b) - at) || reasoningLevels.indexOf(a) - reasoningLevels.indexOf(b))[0];
}
