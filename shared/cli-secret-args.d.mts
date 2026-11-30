export type NexSecretAutoApproveSubcommand = "list" | "show" | "request" | "reveal" | "put" | "rename" | "delete";

export type ParsedNexSecretArgs =
  | {
      ok: true;
      sub: NexSecretAutoApproveSubcommand | null;
      help: boolean;
      json: boolean;
      wait: boolean;
      positional: string[];
      flags: Record<string, string | undefined>;
      fileArgs: string[];
    }
  | {
      ok: false;
      error: string;
    };

export function parseNexSecretArgs(rawArgv: readonly string[]): ParsedNexSecretArgs;
