import { ChevronRight, Monitor } from "lucide-react";
import "./computer-preview.css";

export interface ComputerPreviewEntryProps {
  deviceName?: string | null;
  subtitle?: string | null;
  onOpen: () => void;
}

export function ComputerPreviewEntry({ deviceName, subtitle, onOpen }: ComputerPreviewEntryProps) {
  const resolvedName = deviceName?.trim() || "电脑";
  const resolvedSubtitle = subtitle?.trim() || "点按查看实时画面";
  return (
    <button
      type="button"
      className="cpv-entry"
      aria-label={`正在操作 ${resolvedName}，查看实时画面`}
      onClick={onOpen}
    >
      <span className="cpv-entry-icon" aria-hidden="true">
        <Monitor size={18} strokeWidth={2} />
        <span className="cpv-entry-live-dot" />
      </span>
      <span className="cpv-entry-copy">
        <span className="cpv-entry-title">正在操作 {resolvedName}</span>
        <span className="cpv-entry-subtitle">{resolvedSubtitle}</span>
      </span>
      <span className="cpv-entry-cta" aria-hidden="true">
        <span>查看</span>
        <ChevronRight size={14} strokeWidth={2.2} />
      </span>
    </button>
  );
}
