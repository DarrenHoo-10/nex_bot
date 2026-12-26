// Older runs copied the lead session title. It can be a truncated prompt
// prefix without its closing tag, so never use the contents as a name.
function cleanTitle(value: unknown): string {
  if (typeof value !== "string" || /<\/?nexbot-memory-context\b|<!--\s*nexagent-team:|^\s*\[NexAgent(?: team)?\]/i.test(value)) return "";
  return value.replace(/[\s\p{Cc}]+/gu, " ").trim();
}

function shortTitle(title: string): string {
  const chars = Array.from(title);
  return chars.length <= 32 ? title : chars.slice(0, 31).join("").trimEnd() + "…";
}

/** Only the first start names the run. Older clients supply just the task title. */
export function newTeamRunTitle(runTitle: unknown, taskTitle: string): string {
  return shortTitle(cleanTitle(runTitle) || cleanTitle(taskTitle) || "协作");
}

/** Keep valid historical names intact. Workers and board tasks are in creation order. */
export function displayTeamRunTitle(stored: unknown, tasks: readonly { title: string }[]): string {
  const name = cleanTitle(stored);
  if (name) return name;
  for (const task of tasks) {
    const title = cleanTitle(task.title);
    if (title) return shortTitle(title);
  }
  return "协作";
}
