/** The removed engine's driver kind ("boxAgent" was Boat's historical name). */
export const REMOVED_COMPUTER_DRIVER = "boxAgent";
/** The instance id every default fleet gave it. */
const REMOVED_COMPUTER_INSTANCE = "computer";
/** Instance ids that named the Computer engine. A saved fleet may hold the
 * default id or one of its own; an id the person reused for another engine
 * is theirs and stays. */
export function removedComputerInstanceIds(saved) {
    const ids = new Set();
    const reused = saved && Object.hasOwn(saved, REMOVED_COMPUTER_INSTANCE) &&
        saved[REMOVED_COMPUTER_INSTANCE].driver !== REMOVED_COMPUTER_DRIVER;
    if (!reused)
        ids.add(REMOVED_COMPUTER_INSTANCE);
    for (const [id, entry] of Object.entries(saved ?? {})) {
        if (entry.driver === REMOVED_COMPUTER_DRIVER)
            ids.add(id);
    }
    return ids;
}
/** A fleet without the removed engine: a saved entry for it is dropped, so
 * it is never offered and the next save leaves it off disk. */
export function withoutComputerEngine(map) {
    for (const [id, entry] of Object.entries(map)) {
        if (entry.driver === REMOVED_COMPUTER_DRIVER)
            delete map[id];
    }
    return map;
}
/** The line a moved conversation shows, in plain words. It names the removed
 * choice as people saw it in the model list ("Computer", not the panel's
 * Computer tab), claims a cloud computer only where one is still used, says
 * so when the new engine can't use the one it had, and names the one setting
 * to change when a turn there would be refused. */
export function computerEngineMoveText(move, botName, engine) {
    const removed = "The Computer choice in the model list was removed.";
    const bot = move.scope !== "conversation";
    const head = move.scope === "conversation" ? `This conversation now uses ${engine}.`
        : move.scope === "bot-only" ? `${botName} now uses ${engine}; this conversation keeps its own model.`
            : `${botName} now uses ${engine}.`;
    const noComputer = ` ${engine} can't use a computer, so`;
    const place = move.cloud
        ? bot ? ` ${botName} still works on its cloud computer.` : ` It still works on ${botName}'s cloud computer.`
        : move.noComputer === "auto"
            ? `${noComputer} ${bot ? `${botName} no longer works on its` : `it no longer works on ${botName}'s`}` +
                " cloud computer. To use it again, choose a model that can use a computer."
            : move.noComputer === "works-on"
                ? `${noComputer} ${botName} can't reply on ${engine} while its Works on is Cloud computer.` +
                    " Choose a model that can use a computer, or set Works on to Auto."
                : move.noComputer === "pin"
                    ? `${noComputer} ${botName} can't reply here while this conversation is pinned to its cloud computer.` +
                        " Choose a model that can use a computer, or clear this conversation's place in the composer."
                    : "";
    const ask = !move.askNow ? ""
        : move.scope === "bot-only" ? ` ${botName}'s permissions are now Ask, but this conversation's stay as they were.`
            : " Its permissions are now Ask.";
    return `${head} ${removed}${place}${ask}`;
}
/** Writes each moved conversation's line. The move is saved by then, so a
 * later try never finds these conversations again: a line that fails is
 * logged, and every other line is still written. */
export function writeComputerEngineMoveLines(moves, write) {
    for (const move of moves) {
        try {
            write(move);
        }
        catch (error) {
            console.warn(`[engines] the Computer engine move line for ${move.threadId} was not written: ${error instanceof Error ? error.message : String(error)}`);
        }
    }
}
