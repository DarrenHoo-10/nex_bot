// A session being started shows under a placeholder key until the computer lists it.
// Nothing about it can be read from the computer yet: its pane shows the first message only.
export const LAUNCH_PREFIX = "launch-";

export function isLaunchKey(key: string | null | undefined): boolean {
  return !!key && key.split(":")[2]?.startsWith(LAUNCH_PREFIX) === true;
}
