export type NexBoardSubcommand = "read" | "post" | "update" | "claim" | "renew" | "resolve" | "delete";

export interface NexBoardRefArg {
  kind: "entry" | "url";
  id: string;
}

export type ParsedNexBoardArgs =
  | {
      ok: true;
      sub: NexBoardSubcommand | null;
      help: boolean;
      json: boolean;
      positional: string[];
      flags: Record<string, string | boolean | undefined>;
      refs: NexBoardRefArg[];
      hasRefs: boolean;
      fileArgs: string[];
    }
  | {
      ok: false;
      error: string;
    };

export function parseNexBoardArgs(rawArgv: readonly string[]): ParsedNexBoardArgs;
