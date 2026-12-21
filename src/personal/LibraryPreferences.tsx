// The knowledge library's options, in Settings → 模型 → 记忆与压缩 (user, 12-17): the library has no settings of
// its own, and its light/dark follows NexBot's appearance. Reading size and width stay on this device;
// background chapter composing is a Core option.
import { useEffect, useState } from "react";
import type { MemoryShelf } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { postLibrary, useLibrarySettings } from "./library-ui";
import { SegmentedControl } from "./ui/motion";
import { KnowledgeReminders } from "./KnowledgeReminders";

const SIZES = [{ value: "15", label: "小" }, { value: "16", label: "标准" }, { value: "18", label: "大" }] as const;
const WIDTHS = [{ value: "standard", label: "标准" }, { value: "wide", label: "宽版" }] as const;

export function LibraryPreferences({ active }: { active: boolean }) {
  const { prefs, change } = useLibrarySettings();
  // undefined while loading; null when this Core has no bookshelf (then composing has no switch)
  const [shelf, setShelf] = useState<Pick<MemoryShelf, "enabled" | "composeEnabled"> | null>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    void api<MemoryShelf>("memory/library/shelf", undefined, controller.signal)
      .then(value => { if (!controller.signal.aborted) setShelf({ enabled: value.enabled, composeEnabled: value.composeEnabled }); })
      .catch(() => { if (!controller.signal.aborted) setShelf(null); });
    return () => controller.abort();
  }, [active]);

  const compose = (composeEnabled: boolean) => {
    setSaving(true);
    setError("");
    void postLibrary("options", { composeEnabled }, new AbortController().signal)
      .then(() => setShelf(value => value && { ...value, composeEnabled }))
      .catch((failure: unknown) => setError(userErrorText(failure, "设置保存失败")))
      .finally(() => setSaving(false));
  };

  return <section className="preferences-section library-preferences">
    <div className="preferences-section-heading"><h3>知识库</h3></div>
    <div className="preferences-toggle">
      <span className="preferences-toggle-copy"><strong>正文字号</strong></span>
      <SegmentedControl label="正文字号" value={String(prefs.size) as typeof SIZES[number]["value"]} options={SIZES}
        onChange={value => change({ size: Number(value) as 15 | 16 | 18 })}/>
    </div>
    <div className="preferences-toggle">
      <span className="preferences-toggle-copy"><strong>正文宽度</strong></span>
      <SegmentedControl label="正文宽度" value={prefs.wide ? "wide" : "standard"} options={WIDTHS}
        onChange={value => change({ wide: value === "wide" })}/>
    </div>
    {shelf !== null && <label className="preferences-toggle">
      <span className="preferences-toggle-copy"><strong>后台整理章节</strong><small>会额外调用记忆模型。</small></span>
      <input type="checkbox" role="switch" checked={!!shelf?.composeEnabled}
        disabled={!shelf || saving || (!shelf.enabled && !shelf.composeEnabled)} onChange={event => compose(event.target.checked)}/>
    </label>}
    {error && <p role="alert" className="model-error">{error}</p>}
    {active && <KnowledgeReminders/>}
  </section>;
}
