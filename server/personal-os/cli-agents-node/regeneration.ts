export interface ReplacementControl {
  current(): boolean;
  interrupt(): Promise<void>;
}

// All transports receive the same guidance without rewriting history.
// Keep it separate from the outbox body, and remove exactly one complete prefix
// when reading back a user message. Never interpret it as a command or authority.
const GUIDANCE = "[NexAgent revision v1] 停止上一条请求，以以下修订后的完整请求为准。先核对已执行的操作，避免重复执行。\n---\n";
const WINDOWS_GUIDANCE = GUIDANCE.replaceAll("\n", "\r\n");

export function replacementGuidance(text: string): string {
  return GUIDANCE + text;
}

export function revisedUserText(text: string): string {
  if (text.startsWith(GUIDANCE)) return text.slice(GUIDANCE.length);
  if (text.startsWith(WINDOWS_GUIDANCE)) return text.slice(WINDOWS_GUIDANCE.length);
  return text;
}
