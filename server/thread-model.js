import { readyToRun, signedOut } from "./default-model-selection.ts";
import { sameModelSelection } from "../shared/thread-model.ts";
function canRunOn(engine, selection, context) {
    return Boolean(engine?.enabled) && engine.snapshot.state === "available" && context.refusal?.(engine) === undefined &&
        context.allows?.(selection) !== false;
}
/** Why this thread's own model gives way to its bot's, or null when the turn
 * runs on it as picked:
 * - "unavailable": its engine is gone, disabled, unavailable or not allowed
 *   (by the organisation, or a hosted workspace's assigned models);
 * - "signed-out": its engine is signed out and the bot's model is on another
 *   engine that can run. On the same engine the turn runs as picked, so the
 *   engine's own sign-in prompt shows; a fallback never hides it. */
export function threadModelFallback(own, botModel, engine, context = {}) {
    if (sameModelSelection(own, botModel))
        return null;
    const mine = engine(own.instanceId);
    if (!canRunOn(mine, own, context))
        return "unavailable";
    if (!signedOut(mine))
        return null;
    // On the same engine the bot's model is signed out too, so it never stands in.
    const theirs = engine(botModel.instanceId);
    return canRunOn(theirs, botModel, context) && readyToRun(theirs, context) ? "signed-out" : null;
}
