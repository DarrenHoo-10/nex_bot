import { useCallback, useLayoutEffect, useRef } from "react";

/** Stable event handler that always uses the most recently committed render. */
export function useEventCallback<Args extends unknown[], Result>(handler: (...args: Args) => Result) {
  const current = useRef(handler);
  useLayoutEffect(() => { current.current = handler; }, [handler]);
  return useCallback((...args: Args) => current.current(...args), []);
}
