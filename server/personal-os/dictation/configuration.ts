import type { DictationProvider } from "./provider.ts";
import { doubaoFromEnv } from "./doubao.ts";
import { googleFromEnv } from "./google.ts";

// Register new adapters here. The Core stream, session and clients depend only on the contract.
export function configuredDictationProvider(env = process.env): DictationProvider | undefined {
  const hotwords = (env.NEXBOT_DICTATION_HOTWORDS ?? "NexBot,NexAgent")
    .split(/[,，\n]/).map(word => word.trim()).filter(Boolean);
  switch (env.NEXBOT_DICTATION_PROVIDER?.trim().toLowerCase() || "doubao") {
    case "doubao": return doubaoFromEnv(env, hotwords);
    case "google": return googleFromEnv(env, hotwords);
    default: return undefined;
  }
}
