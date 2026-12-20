export type NexKbSubcommand =
  | "list"
  | "toc"
  | "read"
  | "search"
  | "create-book"
  | "create"
  | "update"
  | "delete"
  | "links";

export type ParsedNexKbArgs =
  | {
      ok: true;
      sub: NexKbSubcommand | null;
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

export function parseNexKbArgs(rawArgv: readonly string[]): ParsedNexKbArgs;
