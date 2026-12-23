export const COMPUTER_USE_TOOL_NAME = "computer_use";
function isPlainObject(value) {
    return !!value && typeof value === "object" && !Array.isArray(value);
}
/**
 * First-party Pi extension tools whose execution is bridged through Core's
 * authorization, device lease, audit, and crash-reconciliation pipeline.
 */
export function isBridgedExtensionTool(toolName) {
    return toolName === COMPUTER_USE_TOOL_NAME;
}
/**
 * Deterministically derives the authorized Core broker arguments from a
 * first-party Pi extension tool call. Both the worker and Core call this
 * function so a worker can never alter or forge a Core capability.
 */
export function resolveBridgedExtensionTool(toolName, rawArgs) {
    if (!isPlainObject(rawArgs))
        return undefined;
    if (toolName === COMPUTER_USE_TOOL_NAME) {
        if ("action" in rawArgs && rawArgs.action !== undefined)
            return undefined;
        return { action: "device.computer", ...rawArgs };
    }
    return undefined;
}
/** Tool name stored in Core `tool_calls` for third-party Pi extension tools. */
export function extensionToolStepName(toolName) {
    const cleaned = toolName.trim().slice(0, 72) || "tool";
    return cleaned.startsWith("pi.") ? cleaned : `pi.${cleaned}`;
}
