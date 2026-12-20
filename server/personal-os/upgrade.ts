// A single HTTP upgrade listener routes device, terminal, computer preview and dictation sockets to their owners.
import { COMPUTER_STREAM_PATH } from "../../shared/computer-preview.ts";
import { DICTATION_PATH } from "../../shared/dictation.ts";
import type { IncomingMessage, Server } from "node:http";
import type { Duplex } from "node:stream";

export const DEVICE_UPGRADE_PATH = "/dcp/v1/connect";
export const CLI_STREAM_PATH = "/api/cli-agents/stream";

type UpgradeHandler = (request: IncomingMessage, socket: Duplex, head: Buffer) => void;

export interface UpgradeTargets {
  device: UpgradeHandler;
  stream: UpgradeHandler;
  computerPreview?: UpgradeHandler;
  dictation?: UpgradeHandler;
}

/** Routes an upgrade request by its path. */
export function routeUpgrade(targets: UpgradeTargets): UpgradeHandler {
  return (request, socket, head) => {
    const pathname = (request.url ?? "").split("?")[0];
    if (request.url === DEVICE_UPGRADE_PATH) targets.device(request, socket, head);
    else if (pathname === CLI_STREAM_PATH) targets.stream(request, socket, head);
    else if (pathname === COMPUTER_STREAM_PATH && targets.computerPreview) targets.computerPreview(request, socket, head);
    else if (request.url === DICTATION_PATH && targets.dictation) targets.dictation(request, socket, head);
    else socket.destroy();
  };
}

/** Registers the dispatcher on the server and returns it, so the owner can later swap it (workspaces.ts). */
export function installUpgrade(server: Server, targets: UpgradeTargets): UpgradeHandler {
  const listener = routeUpgrade(targets);
  server.on("upgrade", listener);
  return listener;
}
