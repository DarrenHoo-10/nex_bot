export type NexMessageArgs = { self: true } | { target: string; text: string };

export function parseNexMessageArgs(argv: readonly string[]):
  | ({ json: boolean } & (NexMessageArgs | { target: string; file: string }))
  | null;

export function nexMessageArgsError(args: unknown): string | null;
