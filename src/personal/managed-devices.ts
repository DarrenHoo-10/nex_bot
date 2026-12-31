import { useEffect, useState } from "react";
import { isNexBotUpgradeActive, type ManagedDeviceView } from "../../shared/device-telemetry";
import { api } from "./api";
import { localCacheScope } from "./local-content-cache";

export function isVisibleDevice(device: ManagedDeviceView) {
  return device.online || device.wakeable || isNexBotUpgradeActive(device.nexbot?.upgrade?.phase);
}

const DEVICES_CHANGED = "nex-managed-devices-changed";

export function notifyDevicesChanged() {
  window.dispatchEvent(new Event(DEVICES_CHANGED));
}

/** Keep the last good directory in this workspace while a refresh is in flight or fails.
 * Older Core versions only return login sessions, which cannot identify a dispatch target. */
export function useManagedDevices(active: boolean, refreshKey: string) {
  const scope = localCacheScope();
  const [directory, setDirectory] = useState<{ scope?: string; devices: ManagedDeviceView[] }>();
  useEffect(() => {
    if (!active) return;
    let request: AbortController | undefined;
    function refresh() {
      request?.abort();
      request = new AbortController();
      const { signal } = request;
      void api<{ devices?: ManagedDeviceView[] }>("clients", undefined, signal).then((data) => {
        if (!signal.aborted && Array.isArray(data.devices)) setDirectory({ scope, devices: data.devices });
      }).catch(() => { /* Keep known names and let the next activation or reconnect retry. */ });
    }
    refresh();
    window.addEventListener(DEVICES_CHANGED, refresh);
    window.addEventListener("focus", refresh);
    window.addEventListener("online", refresh);
    return () => {
      request?.abort();
      window.removeEventListener(DEVICES_CHANGED, refresh);
      window.removeEventListener("focus", refresh);
      window.removeEventListener("online", refresh);
    };
  }, [active, refreshKey, scope]);
  return directory?.scope === scope ? directory?.devices : undefined;
}
