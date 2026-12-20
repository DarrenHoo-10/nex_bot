import { useSyncExternalStore } from "react";

const PHONE_QUERY = "(max-width: 720px)";

function subscribePhoneWidth(onChange: () => void) {
  const media = window.matchMedia?.(PHONE_QUERY);
  media?.addEventListener?.("change", onChange);
  return () => media?.removeEventListener?.("change", onChange);
}

export function usePhoneWidth() {
  return useSyncExternalStore(subscribePhoneWidth,
    () => window.matchMedia?.(PHONE_QUERY).matches ?? window.innerWidth <= 720,
    () => false);
}
