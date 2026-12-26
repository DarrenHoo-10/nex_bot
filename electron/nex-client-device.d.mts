export const REFRESH_LEAD_MS: number;

export interface ClientDeviceSession {
  origin: string;
  name?: string;
  token: string;
  coreId: string;
  sessionId: string;
  expiresAt: number;
}

export function consentScope(session: { origin: string; coreId: string; sessionId: string; workspaceId?: string }): string;

/** Public state for renderers. Control follows the login: there is no paused state. */
export interface ClientDeviceState {
  available: boolean;
  name?: string;
  status?: string;
  connected?: boolean;
  deviceId?: string;
  credentialId?: string;
  authorized?: boolean;
  root?: string;
  exec?: boolean;
  computer?: boolean;
  computerSupported?: boolean;
  cliAgents?: { available: boolean; enabled: boolean; hc: string; engines: unknown[] };
  unknownCalls?: unknown[];
}

export class ClientDevice {
  constructor(options: {
    directory: string;
    safeStorage: { encryptString(text: string): Buffer; decryptString(bytes: Buffer): string };
    request(origin: string, route: string, body?: unknown, token?: string): Promise<any>;
    createNode(folder: string, key: Buffer, changed: () => void, origin: string, options: {
      autoConnect: boolean;
      cliAgents: true | { nativeNex: true };
      fixtureMode?: boolean;
    }): any;
    fixtureMode?: boolean;
    changed?(): void;
    interval?: number;
    sessionRefreshed?(next: unknown): unknown;
    machineId?: string;
  });
  timer?: ReturnType<typeof setTimeout>;
  state(): ClientDeviceState;
  start(session: ClientDeviceSession): Promise<void>;
  setCliAgentsEnabled(enabled: boolean): Promise<ClientDeviceState>;
  setComputerEnabled(enabled: boolean): Promise<ClientDeviceState>;
  reconcile(callId: string, version: number): Promise<ClientDeviceState>;
  stop(options?: { revoke?: boolean }): Promise<void>;
}
