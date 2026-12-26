// One request split into parts that run at the same time: what its card says, from the parts' own stages.
import { createContext, useContext, useEffect, useState } from "react";
import { appearanceOf, firstCreatedBotId, plushIds, type Appearance } from "./avatars/appearance";
import { api, busyJob, jobStageLabels, type Job, type JobSplit, type RecordRow } from "./api";

export type SplitTone = "run" | "wait" | "done" | "idle";
export interface JobSplitStore {
  /** The part shown in the side panel, if any. */
  focus?: { splitId: string; jobId: string };
  open(split: JobSplit, jobId: string, opener?: HTMLElement | null): void;
  stop(split: JobSplit): Promise<void>;
}
export const JobSplitContext = createContext<JobSplitStore | null>(null);
export const useJobSplits = () => useContext(JobSplitContext);

/** The message holds the parts as of its last load; the workspace's live jobs win. */
export const splitParts = (split: JobSplit, jobs: ReadonlyMap<string, Job>): Job[] => split.parts.map((part) => jobs.get(part.id) ?? part);

const finished = (part: Job) => part.stage === "done" || part.stage === "review";
export function splitState(split: JobSplit, parts: readonly Job[]): { label: string; tone: SplitTone; running: boolean } {
  const busy = parts.filter(busyJob).length, done = parts.filter(finished).length;
  if (parts.some((part) => part.stage === "question" || part.stage === "approval")) return { label: "等你定", tone: "wait", running: busy > 0 };
  if (busy) return { label: `${busy} 份在做`, tone: "run", running: true };
  if (done === parts.length) return { label: "做好了", tone: "done", running: false };
  if (done) return { label: `做好 ${done} 份`, tone: "done", running: false };
  return split.stopped || parts.every((part) => part.stage === "stopped") ? { label: "停了", tone: "idle", running: false } : { label: "没做成", tone: "idle", running: false };
}
/** The short state under a part, only when it is not simply finished or running. */
export const partState = (part: Job): string => finished(part) || part.stage === "running" ? "" : part.stage === "dropped" ? "没有要做的" : jobStageLabels[part.stage];
export const partText = (part: Job): string => part.stage === "question" ? part.latestReport?.question ?? "" : part.latestReport?.summary ?? "";

/** A look nobody wears yet, so a kept helper is easy to tell apart. Blue and green stand for Bot and Agent. */
export function freeLook(bots: RecordRow[]): Appearance {
  const worn = new Set(bots.map((bot) => appearanceOf(bot, firstCreatedBotId(bots))).map((look) => look.kind === "plush" ? look.id : ""));
  return { kind: "plush", id: plushIds.find((id) => !worn.has(id) && id !== "blue" && id !== "green") ?? plushIds[2 + bots.length % (plushIds.length - 2)] };
}

export type Visual = { html: string } | { image: string };
const visuals = new Map<string, Promise<Visual>>();
/** A finished picture never changes, so one read serves the card and the panel. */
export function useVisual(id: string | null | undefined): Visual | undefined {
  const [loaded, setLoaded] = useState<{ id: string; visual: Visual }>();
  useEffect(() => {
    if (!id) return;
    let live = true;
    let request = visuals.get(id);
    if (!request) {
      request = api<Visual>(`jobs/visual?id=${encodeURIComponent(id)}`);
      visuals.set(id, request);
      if (visuals.size > 24) visuals.delete(visuals.keys().next().value!);
      request.catch(() => visuals.delete(id));
    }
    request.then((visual) => { if (live) setLoaded({ id, visual }); }, () => {});
    return () => { live = false; };
  }, [id]);
  return loaded?.id === id ? loaded?.visual : undefined;
}
