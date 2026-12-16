// Tool steps as compact rows (docs/plans/2026-12-16-tone-ui-redesign.md §11, after beautifului.dev's Tool
// Chips and Thinking): an icon that turns into a chevron on hover, a short label, the argument as a chip,
// and status only when it is not plain success. Styles in ../tool-steps.css.
import { useState, type ReactNode } from "react";
import {
  Blocks, Brain, ChevronRight, Clock, FileText, Globe, Image as ImageIcon, ListChecks, LoaderCircle, MessageSquare,
  Monitor, Search, Sparkles, SquareTerminal, Users, Wrench,
} from "lucide-react";

/** The icon of a NexBot broker tool, by its family. */
export function toolIcon(tool: string) {
  if (tool === "web.fetch") return Globe;
  if (tool === "memory.search" || tool === "tool.search") return Search;
  if (tool.startsWith("memory.")) return Brain;
  if (tool === "device.exec" || tool === "device.linux_command") return SquareTerminal;
  if (tool === "device.computer" || tool === "device.phone") return Monitor;
  if (tool.startsWith("device.") || tool === "attachment.read" || tool.startsWith("skill.")) return FileText;
  if (tool.startsWith("todo.")) return ListChecks;
  if (tool.startsWith("routine.") || tool.startsWith("job.")) return Clock;
  if (tool.startsWith("agent.") || tool.startsWith("group.")) return Users;
  if (tool.startsWith("image.") || tool === "html.render") return ImageIcon;
  if (tool.startsWith("connector.")) return Blocks;
  if (tool.startsWith("cli.")) return MessageSquare;
  return Wrench;
}

/** Arguments that read better in monospace: commands, paths, URLs, queries for code. */
export const monoTool = (tool: string) => tool === "device.exec" || tool === "device.read" || tool === "device.list" || tool === "web.fetch";

/** The icon slot of a step row: the tool's icon, a spinner while running, a chevron on hover or when open. */
export function StepMark({ icon: Icon, running }: { icon: typeof Wrench; running?: boolean }) {
  return <span className="step-mark" aria-hidden="true">
    {running ? <LoaderCircle className="step-mark-icon step-spin" size={14}/> : <Icon className="step-mark-icon" size={14}/>}
    <ChevronRight className="step-mark-chevron" size={14}/>
  </span>;
}

/** The assistant's interim words while it worked: a 思考 row that opens to the prose. */
export function ThinkingRow({ preview, children, initiallyOpen = true }: { preview: string; children: ReactNode; initiallyOpen?: boolean }) {
  const [open, setOpen] = useState(initiallyOpen);
  return <div className="step-item step-thinking" data-open={open || undefined}>
    <button type="button" className="step-row" aria-expanded={open} onClick={() => setOpen(value => !value)}>
      <StepMark icon={Sparkles}/>
      <strong>思考</strong>
      {!open && preview ? <span className="step-chip">{preview}</span> : null}
    </button>
    {open ? <div className="step-detail step-prose">{children}</div> : null}
  </div>;
}
