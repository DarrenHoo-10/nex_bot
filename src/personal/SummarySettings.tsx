import { TranslationSettings } from "./TranslationSettings";
import type { Connection } from "./api";

export function SummarySettings({connections}: {connections: Connection[]}) {
  return <TranslationSettings connections={connections} summary/>;
}
