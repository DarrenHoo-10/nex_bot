// Picks a loopback port that other programs are unlikely to take.
//
// The model relay keeps one port for its whole life on a computer, because every session's CLI was
// told that address once, at launch (see stream-observer.ts). A port handed out by the system
// (`listen(0)`) comes from the dynamic range, the same pool every outgoing connection draws its local
// port from, so while the client restarts any program may grab it. On Windows, Hyper-V, WSL and
// Docker also reserve blocks of ports, which then refuse to bind. So the first port is drawn from
// what lies outside both.
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

/** Inclusive. */
export interface PortRange {
  start: number;
  end: number;
}

export interface SystemPortRanges {
  /** Where the system takes ports for outgoing connections and `listen(0)`. */
  dynamic: PortRange;
  /** Blocks the system refuses to bind (Windows excluded port ranges). */
  excluded: PortRange[];
}

/** Below this, ports are left to the many tools that use fixed small ports (dev servers, databases). */
export const QUIET_PORT_MIN = 20_000;
const PORT_MAX = 65_535;

const DEFAULT_DYNAMIC: Record<string, PortRange> = {
  win32: { start: 49_152, end: 65_535 },
  darwin: { start: 49_152, end: 65_535 },
  linux: { start: 32_768, end: 60_999 },
};

function range(start: number, end: number): PortRange | null {
  return Number.isInteger(start) && Number.isInteger(end) && start >= 1 && end <= PORT_MAX && start <= end ? { start, end } : null;
}

/** `netsh int ipv4 show dynamicport tcp`: a start port and a number of ports, labels in the system's language. */
export function parseWindowsDynamicPorts(text: string): PortRange | null {
  const numbers = [...text.matchAll(/:\s*(\d+)/g)].map((match) => Number(match[1]));
  if (numbers.length < 2) return null;
  const [start, count] = numbers as [number, number];
  return count > 0 ? range(start, start + count - 1) : null;
}

/** `netsh int ipv4 show excludedportrange protocol=tcp`: one "start end [*]" row per block. */
export function parseWindowsExcludedPorts(text: string): PortRange[] {
  const found: PortRange[] = [];
  for (const line of text.split(/\r?\n/)) {
    const match = /^\s*(\d+)\s+(\d+)\s*\*?\s*$/.exec(line);
    const parsed = match ? range(Number(match[1]), Number(match[2])) : null;
    if (parsed) found.push(parsed);
  }
  return found;
}

/** Two numbers, as Linux's `ip_local_port_range` and macOS's `sysctl` print them. */
export function parsePortPair(text: string): PortRange | null {
  const numbers = text.match(/\d+/g)?.map(Number) ?? [];
  return numbers.length >= 2 ? range(numbers[0] as number, numbers[1] as number) : null;
}

type Run = (file: string, args: string[]) => Promise<string>;
const runCommand: Run = async (file, args) =>
  (await execFileAsync(file, args, { encoding: "utf8", timeout: 5000, windowsHide: true })).stdout;

/** This computer's dynamic port range and reserved blocks; the platform's defaults where it cannot tell. */
export async function systemPortRanges(platform: NodeJS.Platform = process.platform, run: Run = runCommand): Promise<SystemPortRanges> {
  const fallback = DEFAULT_DYNAMIC[platform] ?? DEFAULT_DYNAMIC.linux!;
  if (platform === "win32") {
    const [dynamic, excluded] = await Promise.all([
      run("netsh", ["int", "ipv4", "show", "dynamicport", "tcp"]).then(parseWindowsDynamicPorts, () => null),
      run("netsh", ["int", "ipv4", "show", "excludedportrange", "protocol=tcp"]).then(parseWindowsExcludedPorts, () => []),
    ]);
    return { dynamic: dynamic ?? fallback, excluded };
  }
  if (platform === "darwin") {
    const dynamic = await run("/usr/sbin/sysctl", ["-n", "net.inet.ip.portrange.first", "net.inet.ip.portrange.last"]).then(parsePortPair, () => null);
    return { dynamic: dynamic ?? fallback, excluded: [] };
  }
  const dynamic = await readFile("/proc/sys/net/ipv4/ip_local_port_range", "utf8").then(parsePortPair, () => null);
  return { dynamic: dynamic ?? fallback, excluded: [] };
}

/** Up to `count` distinct random ports from QUIET_PORT_MIN..65535 outside the dynamic range and every
 * reserved block. Empty when nothing is left. */
export function quietPortCandidates(ranges: SystemPortRanges, count: number, random: () => number = Math.random): number[] {
  // the allowed stretches: the quiet span with the dynamic range and the reserved blocks cut out
  let allowed: PortRange[] = [{ start: QUIET_PORT_MIN, end: PORT_MAX }];
  for (const cut of [ranges.dynamic, ...ranges.excluded]) {
    allowed = allowed.flatMap((piece) => {
      if (cut.end < piece.start || cut.start > piece.end) return [piece];
      return [range(piece.start, cut.start - 1), range(cut.end + 1, piece.end)].filter((part): part is PortRange => part !== null);
    });
  }
  const total = allowed.reduce((sum, piece) => sum + piece.end - piece.start + 1, 0);
  const picked = new Set<number>();
  for (let tries = 0; picked.size < Math.min(count, total) && tries < count * 10; tries++) {
    let offset = Math.floor(random() * total);
    for (const piece of allowed) {
      const size = piece.end - piece.start + 1;
      if (offset < size) {
        picked.add(piece.start + offset);
        break;
      }
      offset -= size;
    }
  }
  return [...picked];
}
