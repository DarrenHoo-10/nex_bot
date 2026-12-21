export const WIN_AUTOSTART_REG_KEY: "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
export const WIN_AUTOSTART_VALUE_NAME: "NexBot";

export type RegExecutor = (file: string, args: string[]) => string | Buffer | void;

export function isNormalizedDefaultProfile(
  profileArg: string | null | undefined,
  options?: { fixtureMode?: boolean },
): boolean;

export function buildWindowsAutostartCommand(exePath: string): string;

export function enableWindowsAutostart(options?: {
  exePath?: string;
  profileArg?: string | null;
  fixtureMode?: boolean;
  isPackaged?: boolean;
  packaged?: boolean;
  platform?: NodeJS.Platform;
  execReg?: RegExecutor;
}): {
  ok: boolean;
  skipped: boolean;
  key?: string;
  valueName?: string;
  command?: string;
  reason?: string;
  error?: string;
};

export function disableWindowsAutostart(options?: {
  profileArg?: string | null;
  fixtureMode?: boolean;
  isPackaged?: boolean;
  packaged?: boolean;
  platform?: NodeJS.Platform;
  execReg?: RegExecutor;
}): {
  ok: boolean;
  skipped: boolean;
  removed: boolean;
  reason?: string;
  error?: string;
};

export function queryWindowsAutostart(options?: {
  profileArg?: string | null;
  fixtureMode?: boolean;
  isPackaged?: boolean;
  packaged?: boolean;
  platform?: NodeJS.Platform;
  execReg?: RegExecutor;
}): {
  ok: boolean;
  skipped: boolean;
  enabled: boolean;
  command: string | null;
  reason?: string;
  error?: string;
};
