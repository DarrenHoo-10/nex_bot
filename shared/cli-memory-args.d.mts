export type NexMemorySubcommand =
  | "recall"
  | "create"
  | "update"
  | "delete"
  | "list"
  | "show"
  | "status"
  | "embed";

export type ParsedNexMemoryArgs =
  | {
      ok: true;
      sub: NexMemorySubcommand | null;
      help: boolean;
      json: boolean;
      positional: string[];
      flags: Record<string, string | boolean | undefined>;
      fileArgs: string[];
    }
  | {
      ok: false;
      error: string;
    };

export function parseNexMemoryArgs(rawArgv: readonly string[]): ParsedNexMemoryArgs;
