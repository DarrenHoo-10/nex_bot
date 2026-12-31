import { isCliDeviceId, type CliDeviceView } from "../../../shared/cli-agents";
import type { ManagedDeviceView } from "../../../shared/device-telemetry";
import { isVisibleDevice } from "../managed-devices";

function readableName(name?: string) {
  const text = typeof name === "string" ? name.trim() : "";
  return /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i.test(text) ? "" : text;
}

export function deviceDisplayName(device?: Pick<CliDeviceView, "name">) {
  return readableName(device?.name) || "未知设备";
}

function isComputer(card: ManagedDeviceView): card is ManagedDeviceView & { deviceId: string } {
  return card?.kind === "computer" && card.platform !== "mobile" && card.platform !== "web"
    && isCliDeviceId(card.deviceId);
}

/** Historical sessions may belong to a computer that's currently offline and not selectable. */
export function managedComputerNames(managed?: readonly ManagedDeviceView[]) {
  const names = new Map<string, string>();
  for (const card of managed ?? []) {
    if (!isComputer(card)) continue;
    const name = readableName(card.name) || readableName(card.hostname);
    if (name && !names.has(card.deviceId)) names.set(card.deviceId, name);
  }
  return names;
}

/** /clients identifies computers by deviceId. Its card and login IDs are not CLI targets.
 * Keep CLI connection state for live sessions, even when an older directory read finishes last. */
export function mergeCliDevices(
  cli: readonly CliDeviceView[],
  managed: readonly ManagedDeviceView[] | undefined,
  purpose: "dispatch" | "sessions",
): CliDeviceView[] {
  const known = new Map(cli.map((device) => [device.id, device]));
  const result = new Map<string, CliDeviceView>();
  for (const card of managed ?? []) {
    if (!isComputer(card) || result.has(card.deviceId)) continue;
    const id = card.deviceId;
    const agent = known.get(id);
    if (!isVisibleDevice(card) && !(purpose === "sessions" && agent)) continue;
    const live = purpose === "sessions" ? agent : undefined;
    result.set(id, {
      ...agent,
      id,
      name: readableName(card.name) || readableName(card.hostname) || deviceDisplayName(agent),
      online: live?.online ?? card.online,
      wakeable: live?.wakeable ?? card.wakeable,
      cliAgents: purpose === "dispatch" && !agent?.online ? null : agent?.cliAgents ?? null,
    });
  }
  // A missing /clients directory (offline or older Core) differs from a successful empty one.
  if (!managed || purpose === "sessions") {
    for (const device of cli) {
      if (result.has(device.id)) continue;
      if (managed && !device.cliAgents && !device.wakeable) continue;
      if (purpose === "dispatch" && !device.online && !device.wakeable) continue;
      result.set(device.id, { ...device, name: deviceDisplayName(device) });
    }
  }
  return [...result.values()];
}
