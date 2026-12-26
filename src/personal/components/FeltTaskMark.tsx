import type { CSSProperties } from "react";
import "./felt-task-mark.css";

/** Felt pocket for task lists: green on the NexAgent side (任务), blue on the NexBot side (待办). */
export function FeltTaskMark({ tone = "green", size = 26 }: { tone?: "green" | "blue"; size?: number }) {
  return <span className="felt-task-mark" data-tone={tone} style={{ fontSize: size } as CSSProperties} aria-hidden="true"><i /><b /></span>;
}
