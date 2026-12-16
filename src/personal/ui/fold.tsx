import { useState, type ReactNode } from "react";

/** Folds its content open and closed by height (styles in ../credentials.css). Closed content is inert. */
export function Fold({ open, children, className }: { open: boolean; children: ReactNode; className?: string }) {
  return <div className={className ? `fold ${className}` : "fold"} data-open={open ? "" : undefined} inert={!open}>
    <div>{children}</div>
  </div>;
}

export type FieldNoteValue = { text: string; error?: boolean };

/** The line under a field: what is wrong with it, or what was done to it (a value moved in, a path dropped).
 * The last text stays while the note folds away. */
export function FieldNote({ id, note }: { id: string; note?: FieldNoteValue }) {
  const [shown, setShown] = useState(note);
  if (note && note !== shown) setShown(note);
  return <div id={id} className="field-note" data-open={note ? "" : undefined} data-error={shown?.error ? "" : undefined} aria-live="polite">
    <div><p aria-hidden={note ? undefined : true}>{shown?.text}</p></div>
  </div>;
}
