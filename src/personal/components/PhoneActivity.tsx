// The bottom bar when nothing waits for an answer: one line about what is running, or what just came back.
import { Check, CircleAlert } from "lucide-react";
import { PlushTabMark } from "./WorkspaceTabs";

export interface PhoneActivityItem {
  kind: "running" | "result" | "failed";
  id: string;
  title: string;
  line: string;
  progress?: string;
  open(): void;
}

export function PhoneActivity({ item }: { item: PhoneActivityItem }) {
  return <button type="button" className="phone-activity" data-kind={item.kind} aria-label={`${item.title}，${item.line}`} onClick={item.open}>
    <PlushTabMark variant="agent" size={26}/>
    {/* A new subject or state replaces the old words in place. */}
    <span className="phone-activity-copy" key={`${item.id}:${item.line}`}><strong>{item.title}</strong><small>{item.line}</small></span>
    {item.kind === "result" ? <Check className="phone-activity-mark" size={18} strokeWidth={2.4} aria-hidden="true"/>
      : item.kind === "failed" ? <CircleAlert className="phone-activity-mark" size={18} aria-hidden="true"/>
      : item.progress ? <span className="phone-activity-progress">{item.progress}</span>
      : <span className="phone-activity-spinner" aria-hidden="true"/>}
  </button>;
}
