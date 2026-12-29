export type NexTodoAutoApproveSubcommand = "list" | "show" | "create" | "update" | "done" | "delete";

export type ParsedNexTodoArgs =
  | {
      ok: true;
      sub: NexTodoAutoApproveSubcommand | null;
      help: boolean;
      json: boolean;
      positional: string[];
      flags: Record<string, string | undefined>;
      fileArgs: string[];
    }
  | {
      ok: false;
      error: string;
    };

export function parseNexTodoArgs(rawArgv: readonly string[]): ParsedNexTodoArgs;
