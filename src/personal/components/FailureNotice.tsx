import { CircleAlert, CircleStop } from "lucide-react";
import { taskFailureParts } from "../../../shared/public-errors";

/** Failure payloads are plain text, including when read from an older local cache. */
export function FailureNotice({ text }: { text: string }) {
  const failure = taskFailureParts(text);
  const Icon = failure.stopped ? CircleStop : CircleAlert;
  return <div className="failure-notice" data-stopped={failure.stopped || undefined} role="note">
    <Icon size={17} strokeWidth={1.9} aria-hidden="true"/>
    <div>{failure.title && <strong>{failure.title}</strong>}<p>{failure.reason}</p></div>
  </div>;
}
