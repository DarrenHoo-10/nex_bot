import { useEffect, useMemo, useState } from "react";
import { canOfferManualCliTranslation, hasCliTranslationText, hasTranslatableEnglishCandidate, type CliSessionKey, type CliTranslationVerdictRecord } from "../../../shared/cli-agents";
import { translateReply, type CliTranslationReplyOutcome } from "./api";

export const CORE_STREAM_STABLE_MS = 1500;

export interface CoreReply {
  key: CliSessionKey;
  id: string;
  auto?: boolean;
  debounce?: boolean;
  verdict?: CliTranslationVerdictRecord;
  generation?: number;
}

type Mode = "auto" | "debounce" | "manual";
interface ReplyState {
  target: { key?: CliSessionKey; id?: string; source: string; generation?: number };
  mode: Mode;
  status: "idle" | "working" | "failed";
  result?: CliTranslationReplyOutcome;
}

export function useCoreReply(source: string, core?: CoreReply) {
  const key = core?.key, id = core?.id, generation = core?.generation;
  const target = useMemo(() => ({ key, id, source, generation }), [key, id, source, generation]);
  const [state, setState] = useState<ReplyState>();
  const current = state?.target === target ? state : undefined;
  const eligible = useMemo(() => !!key && hasCliTranslationText(source), [key, source]);
  const mode = current?.mode === "manual" ? "manual" : core?.auto === true ? "auto" : core?.debounce === true ? "debounce" : undefined;
  const verdict = current ? undefined : core?.verdict;
  useEffect(() => {
    if (!eligible || !key || !id || !mode) return;
    const manual = mode === "manual";
    const retryAt = manual ? undefined : current?.result?.retryAt;
    if (current && current.status !== "working" && !retryAt &&
        (current.mode === mode || current.result?.translation || current.result?.verdict)) return;
    const controller = new AbortController();
    const { signal } = controller;
    const run = async () => {
      if (signal.aborted) return;
      if (retryAt && document.hidden) {
        document.addEventListener("visibilitychange", run, { once: true });
        return;
      }
      try {
        const result = await translateReply(key, id, source, signal, { manual, settled: mode === "debounce", verdict });
        if (signal.aborted) return;
        const legacySkip = !manual && !result.decision && !hasTranslatableEnglishCandidate(source);
        setState({ target, mode, result: legacySkip ? { offerManual: false } : result, status: "idle" });
      } catch {
        if (signal.aborted) return;
        if (retryAt) {
          setState({ target, mode, status: "idle", result: { ...current?.result, retryAt: Date.now() + 60_000 } });
        } else {
          setState({ target, mode, status: manual ? "failed" : "idle" });
        }
      }
    };
    // A stale server clock must not turn a provisional rule into a tight retry loop.
    const wait = retryAt ? retryAt - Date.now() : undefined;
    const delay = wait !== undefined ? (wait > 0 ? Math.max(1000, Math.min(wait, 2_147_483_647)) : 60_000)
      : mode === "debounce" ? CORE_STREAM_STABLE_MS : 0;
    const timer = delay ? setTimeout(run, delay) : undefined;
    if (!delay) void run();
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", run);
      controller.abort();
    };
  }, [eligible, key, id, source, target, mode, current, verdict]);

  const result = current?.result;
  const manualEmpty = current?.mode === "manual" && current.status === "idle" && !result?.translation;
  const offerManual = eligible && !manualEmpty && !result?.translation && result?.decision !== "skip" &&
    (current !== undefined || mode !== "auto") && (result?.offerManual ?? canOfferManualCliTranslation(source));
  return {
    translation: result?.translation,
    status: current?.status ?? "idle",
    manualEmpty,
    offerManual,
    request: () => setState({ target, mode: "manual", status: "working" }),
  };
}
