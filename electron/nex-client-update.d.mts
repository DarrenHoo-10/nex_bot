export interface ClientUpdateSnapshot {
  status: string;
  current: string;
  version?: string;
  progress?: number;
  error?: string;
  notes?: string;
}

export interface ClientUpdateOffer {
  available: true;
  version: string;
  file: string;
  size: number;
  sha256: string;
  url: string;
  notes?: string;
}

export type PrepareInstallResult =
  | { action: "install"; file: string; offer: ClientUpdateOffer }
  | { action: "updating"; state: ClientUpdateSnapshot; download?: Promise<ClientUpdateSnapshot> }
  | { action: "current"; state: ClientUpdateSnapshot };

export class ClientUpdater {
  status: string;
  busy: boolean;
  file?: string;
  constructor(options: {
    version: string;
    directory: string;
    fetch?: typeof fetch;
    changed?: (state: ClientUpdateSnapshot) => void;
    now?: () => number;
    checkTimeoutMs?: number;
    downloadHeaderTimeoutMs?: number;
    downloadStallTimeoutMs?: number;
    downloadTotalTimeoutMs?: number;
  });
  state(): ClientUpdateSnapshot;
  set(status: string, extra?: Partial<ClientUpdateSnapshot>): void;
  clearReady(): void;
  restoreReady(error?: string): boolean;
  pruneDownloads(): string[];
  check(origin: string, options?: { background?: boolean; prefetchedOffer?: ClientUpdateOffer }): Promise<ClientUpdateSnapshot>;
  checkIfStale(origin: string, options?: { minIntervalMs?: number; background?: boolean }): Promise<ClientUpdateSnapshot>;
  prepareInstall(origin?: string, options?: { freshnessTimeoutMs?: number }): Promise<PrepareInstallResult>;
}

export function compareVersions(a: string, b: string): -1 | 0 | 1;

export interface InstallerLauncherProcess {
  once(event: "error", listener: (error: Error) => void): unknown;
  once(event: "exit", listener: (code: number | null, signal: NodeJS.Signals | null) => void): unknown;
  kill(): unknown;
}

export function runInstallerAfterExit(options: {
  downloaded: string;
  currentExe: string;
  pid: number;
  args: string[];
  launch?: (
    command: string,
    args: string[],
    options: { detached: boolean; stdio: "ignore"; windowsHide: boolean; cwd?: string },
  ) => InstallerLauncherProcess;
  timeoutMs?: number;
  installerTimeoutMs?: number;
  logFile?: string;
  cwd?: string;
}): Promise<void>;
