#!/usr/bin/env python3
"""A/B: NexComputer vs cua-driver on Calculator 7 x 6 = 42, element-token clicks in background.

Runs on the Mac (python3 -I ab_calculator.py --nex-socket S [--rounds N]). Launches Calculator itself and
only quits a Calculator process it launched (refuses to start if Calculator is already running).
"""
import argparse, json, os, statistics, subprocess, sys, time

CUA = "/Applications/CuaDriver.app/Contents/MacOS/cua-driver"


class MCP:
    """Minimal MCP stdio client: one long-lived session (cua element tokens are scoped to the session)."""

    def __init__(self, argv):
        self.p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1)
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "ab", "version": "1"}})
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")

    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        while True:
            line = self.p.stdout.readline()
            if not line:
                raise RuntimeError("MCP server exited")
            msg = json.loads(line)
            if msg.get("id") == self.n:
                return msg

    def __call__(self, tool, args):
        msg = self.rpc("tools/call", {"name": tool, "arguments": args})
        r = msg.get("result") or {}
        text = "".join(c.get("text", "") for c in r.get("content", []) if c.get("type") == "text")
        if "error" in msg:
            return False, {}, json.dumps(msg["error"])
        return (not r.get("isError")), (r.get("structuredContent") or {}), text

    def close(self):
        self.p.stdin.close()
        self.p.wait(timeout=10)


def drivers(nex_bin, nex_socket):
    return {"nex": lambda: MCP([nex_bin, "mcp", "--socket", nex_socket, "--no-launch"]),
            "cua": lambda: MCP([CUA, "mcp"])}


def strings(el):
    out = []
    for k in ("label", "title", "description", "value", "identifier", "help", "name", "role_description"):
        v = el.get(k)
        if isinstance(v, str) and v:
            out.append(v.lower())
    return out


def find(elements, names):
    for want in names:
        for el in elements:
            if "button" not in str(el.get("role", "")).lower():
                continue
            if want in strings(el):
                return el.get("element_token") or el.get("token")
    return None


def calc_running():
    return subprocess.run(["pgrep", "-x", "Calculator"], capture_output=True).returncode == 0


def one_round(call):
    times, log = {}, []

    def timed(name, tool, args):
        t = time.perf_counter()
        ok, s, text = call(tool, args)
        times[name] = (time.perf_counter() - t) * 1000
        if not ok:
            log.append(f"{name}: {text[:200]}")
        return ok, s, text

    ok, s, _ = timed("launch", "launch_app", {"bundle_id": "com.apple.calculator"})
    wins = s.get("windows") or []
    if not ok or not wins:
        return False, times, log + ["no window"], None
    pid, wid = wins[0]["pid"], wins[0]["window_id"]
    time.sleep(0.5)
    ok, s, text = timed("observe", "get_window_state",
                        {"pid": pid, "window_id": wid, "include_screenshot": False, "tree_format": "elements"})
    els = s.get("elements") or []
    plan = [("7", ["7"]), ("x", ["multiply", "乘", "×", "times", "*"]), ("6", ["6"]), ("=", ["equals", "等于", "=", "equal"])]
    for label, names in plan:
        tok = find(els, names)
        if not tok:
            return False, times, log + [f"no button {label} among {len(els)} elements: {text[:160]!r}"], pid
        ok, _, _ = timed(f"click {label}", "click", {"pid": pid, "window_id": wid, "element_token": tok})
        if not ok:
            return False, times, log, pid
    time.sleep(0.3)
    ok, s, text = timed("verify", "get_window_state",
                        {"pid": pid, "window_id": wid, "include_screenshot": False, "tree_format": "markdown"})
    blob = json.dumps(s, ensure_ascii=False) + text
    return ("42" in blob), times, log + ([] if "42" in blob else ["42 not found: " + text[:700]]), pid


def quit_pid(pid):
    if not pid:
        return
    cmd = subprocess.run(["ps", "-p", str(pid), "-o", "comm="], capture_output=True, text=True).stdout.strip()
    if cmd.endswith("/Calculator") or cmd == "Calculator":
        os.kill(pid, 15)
        for _ in range(30):
            if subprocess.run(["ps", "-p", str(pid)], capture_output=True).returncode != 0:
                break
            time.sleep(0.1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--nex-bin", required=True)
    ap.add_argument("--nex-socket", required=True)
    ap.add_argument("--rounds", type=int, default=3)
    ap.add_argument("--only", choices=["nex", "cua"])
    a = ap.parse_args()
    if calc_running():
        sys.exit("Calculator is already running; refusing to touch it")
    front_before = subprocess.run(["lsappinfo", "front"], capture_output=True, text=True).stdout.strip()
    summary = {}
    for name, make in drivers(a.nex_bin, a.nex_socket).items():
        if a.only and name != a.only:
            continue
        call = make()
        rows = []
        for i in range(a.rounds):
            ok, times, log, pid = one_round(call)
            quit_pid(pid)
            time.sleep(0.5)
            rows.append((ok, times))
            print(f"{name} round {i + 1}: {'PASS' if ok else 'FAIL'} " +
                  " ".join(f"{k}={v:.0f}ms" for k, v in times.items()) + (f"  {log}" if log else ""), flush=True)
        call.close()
        steps = sorted({k for _, t in rows for k in t})
        summary[name] = {"pass": sum(ok for ok, _ in rows), "rounds": len(rows),
                         "median_ms": {k: round(statistics.median([t[k] for _, t in rows if k in t])) for k in steps},
                         "total_median_ms": round(statistics.median([sum(t.values()) for _, t in rows]))}
    front_after = subprocess.run(["lsappinfo", "front"], capture_output=True, text=True).stdout.strip()
    print(json.dumps({"summary": summary, "frontmost_unchanged": front_before == front_after}, ensure_ascii=False, indent=1))


if __name__ == "__main__":
    main()
