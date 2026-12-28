import type { DatabaseSync } from "node:sqlite";

export type CdcSource = "core" | "runtime";

export interface CdcSelection {
  workspaceKey: string;
  generation: string;
  maxEvents: number;
}

export interface CdcWatermark {
  source: CdcSource;
  workspace_key: string;
  generation: string;
  schema_version: number;
  seq: number;
}

export interface CdcDatabases {
  core: DatabaseSync;
  runtime: DatabaseSync;
}

export function assertCdcSelection(selection: CdcSelection): void {
  if (!/^[0-9a-f]{64}$/.test(selection.workspaceKey) || !/^[0-9a-f]{32}$/.test(selection.generation)
    || !Number.isSafeInteger(selection.maxEvents) || selection.maxEvents < 1 || selection.maxEvents > 1_000_000) {
    throw new Error("Invalid migration capture selection");
  }
}
