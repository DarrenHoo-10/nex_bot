#!/usr/bin/env python3
"""End-to-end acceptance run for nex-computer on a real Mac.

Runs on the test Mac against one daemon socket and one running NexComputerFixture instance:

    python3 -I e2e.py --socket ~/Library/Caches/nex-computer/dev-lead.sock \
        --state ~/work/nexcomputer-dev/lead/fixture-state.json [--apps] [--json out.json]

Every input check is verified twice: by the tool's own result and independently through the fixture's state
file (or, for real apps, a file on disk / a fresh read). `--apps` adds Calculator, TextEdit and Safari runs; it
only quits an app it launched itself.
"""
import argparse
import json
import os
import socket
import subprocess
import sys
import tempfile
import time

RESULTS = []


class Daemon:
    def __init__(self, path):
        self.path = os.path.expanduser(path)
        self.next_id = 0

    def call(self, tool, args=None, timeout=60):
        self.next_id += 1
        req = {"id": self.next_id, "method": "tools/call", "params": {"name": tool, "arguments": args or {}}}
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout)
        t0 = time.monotonic()
        s.connect(self.path)
        s.sendall((json.dumps(req) + "\n").encode())
        buf = b""
        while b"\n" not in buf:
            chunk = s.recv(1 << 20)
            if not chunk:
                break
            buf += chunk
        s.close()
        ms = (time.monotonic() - t0) * 1000
        resp = json.loads(buf.split(b"\n", 1)[0])
        if "error" in resp:
            raise RuntimeError(f"{tool}: transport error {resp['error']}")
        r = resp["result"]
        r["_ms"] = round(ms)
        return r


def check(name, ok, detail="", ms=None):
    RESULTS.append({"name": name, "ok": bool(ok), "detail": detail if not ok else (detail[:200] if detail else ""), "ms": ms})
    mark = "PASS" if ok else "FAIL"
    print(f"[{mark}] {name}" + (f" ({ms} ms)" if ms is not None else "") + (f" — {detail}" if detail and not ok else ""), flush=True)
    return ok


FIXTURE_SECRET = "fixture-secret-7Q2"
SHOTS = True  # --no-shots: AX-only run (no Screen Recording); pixel/zoom/desktop checks are skipped


def state(path, wait_for=None, timeout=3.0):
    """Reads the fixture state; with wait_for(predicate) polls until it holds."""
    deadline = time.monotonic() + timeout
    while True:
        try:
            with open(os.path.expanduser(path)) as f:
                st = json.load(f)
        except (OSError, ValueError):
            st = {}
        if wait_for is None or wait_for(st) or time.monotonic() > deadline:
            return st
        time.sleep(0.1)


def elements(d, pid, wid, **extra):
    args = {"pid": pid, "window_id": wid, "tree_format": "both", "include_screenshot": SHOTS, "max_elements": 400}
    args.update(extra)
    r = d.call("get_window_state", args)
    return r, (r.get("structured") or {}).get("elements") or []


def find(els, role=None, label=None, value_prefix=None, contains=None):
    for e in els:
        if role and e.get("role") != role:
            continue
        if label is not None and (e.get("label") or "") != label:
            continue
        if value_prefix is not None and not str(e.get("value") or "").startswith(value_prefix):
            continue
        if contains is not None and contains.lower() not in json.dumps(e, ensure_ascii=False).lower():
            continue
        return e
    return None


def ours(pid, name):
    """True when pid is still the named app process (never act on a pid we cannot attribute)."""
    comm = subprocess.run(["ps", "-p", str(pid), "-o", "comm="], capture_output=True, text=True).stdout.strip()
    return comm == name or comm.endswith("/" + name)


def quit_ours(d, pid, wid, name, wait=1.5):
    d.call("hotkey", {"pid": pid, "window_id": wid, "keys": ["cmd", "q"]})
    time.sleep(wait)
    gone = not ours(pid, name)
    if not gone:
        subprocess.run(["kill", str(pid)])
    return gone


def window_titled(d, pid, needle, timeout=8.0):
    """The window of pid whose title contains needle (waits for it); None if it never appears."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        r = d.call("list_windows", {"pid": pid})
        for w in (r.get("structured") or {}).get("windows", []):
            if needle in (w.get("title") or ""):
                return w["window_id"]
        time.sleep(0.3)
    return None


def frontmost():
    out = subprocess.run(["lsappinfo", "info", "-only", "name", subprocess.run(["lsappinfo", "front"], capture_output=True, text=True).stdout.strip()],
                         capture_output=True, text=True).stdout.strip()
    return out


def center(e):
    f = e["frame"]
    return f["x"] + f["width"] / 2, f["y"] + f["height"] / 2


def fixture_suite(d, st_path):
    st0 = state(st_path)
    pid = st0.get("pid")
    if not check("fixture running", pid, "no pid in state file"):
        return

    r = d.call("check_permissions", {})
    s = r.get("structured") or {}
    check("permissions granted", s.get("accessibility") and s.get("screen_recording"), json.dumps(s), r["_ms"])

    r = d.call("list_apps", {})
    check("list_apps lists fixture", any(a.get("pid") == pid for a in (r.get("structured") or {}).get("apps", [])), r["text"][:200], r["_ms"])

    r = d.call("list_windows", {"pid": pid})
    wins = [w for w in (r.get("structured") or {}).get("windows", []) if w.get("title") == "NexComputer Fixture"]
    if not check("list_windows finds fixture window", wins, r["text"][:300], r["_ms"]):
        return
    wid = wins[0]["window_id"]

    cur0 = (d.call("get_cursor_position", {}).get("structured") or {})

    r, els = elements(d, pid, wid)
    check("get_window_state returns tree" + (" + screenshot" if SHOTS else ""), els and (r.get("images") or not SHOTS), r["text"][:300], r["_ms"])
    r2 = d.call("get_window_state", {"pid": pid, "window_id": wid, "include_screenshot": False})
    check("get_window_state without screenshot", not r2.get("isError"), r2["text"][:200], r2["_ms"])
    r, els = elements(d, pid, wid)
    name = find(els, label="Name")
    greet = find(els, role="AXButton", label="Greet")
    agree = find(els, role="AXCheckBox")
    secret = find(els, label="Secret")
    greeting = find(els, value_prefix="Waiting") or find(els, value_prefix="Hello")
    canvas = find(els, label="canvas")
    if not check("fixture controls present", all([name, greet, agree, secret, greeting, canvas]),
                 json.dumps({k: bool(v) for k, v in dict(name=name, greet=greet, agree=agree, secret=secret, greeting=greeting, canvas=canvas).items()})):
        return
    leaked = FIXTURE_SECRET in json.dumps(r, ensure_ascii=False)
    check("secure field redacted (value never in output)", not leaked and secret.get("value") in (None, "<redacted>"),
          "secret value present in output" if leaked else "value field: %s" % ("hidden" if secret.get("value") else "empty"))

    q = d.call("get_window_state", {"pid": pid, "window_id": wid, "query": "greet", "include_screenshot": False})
    check("query narrows tree", "Greet" in q["text"] and "Agree" not in q["text"], q["text"][:300], q["_ms"])
    r, els = elements(d, pid, wid)  # the query read made a new snapshot: earlier tokens are stale now
    base_id = (r.get("structured") or {}).get("snapshot_id")
    name = find(els, label="Name")
    greet = find(els, role="AXButton", label="Greet")
    r = d.call("click", {"element_token": "%s:%d" % (q.get("structured", {}).get("snapshot_id", "s00000000"), 0)})
    check("stale token refused", r.get("errorCode") in ("stale_snapshot", "unknown_snapshot", "element_not_found"), r["text"][:150], r["_ms"])

    # --- background input through AX ---
    r = d.call("type_text", {"element_token": name["element_token"], "text": "Bob"})
    st = state(st_path, lambda s: s.get("name") == "Bob")
    check("type_text (AX) into name field", not r.get("isError") and st.get("name") == "Bob", f"{r['text'][:150]} state={st.get('name')}", r["_ms"])

    r = d.call("click", {"element_token": greet["element_token"]})
    st = state(st_path, lambda s: s.get("greeting") == "Hello, Bob")
    check("click (AXPress) Greet", not r.get("isError") and st.get("greeting") == "Hello, Bob", f"{r['text'][:150]} state={st.get('greeting')}", r["_ms"])

    r, _ = elements(d, pid, wid, since="latest")
    s = r.get("structured") or {}
    check("since:latest reports the change as a diff", s.get("since_status") == "diff" and s.get("since_base_id") == base_id
          and s.get("changed") and "Hello, Bob" in r["text"], json.dumps({k: s.get(k) for k in ("since_status", "since_base_id", "changed")}) + " " + r["text"][:300], r["_ms"])

    r, els = elements(d, pid, wid)
    agree = find(els, role="AXCheckBox")
    name = find(els, label="Name") or find(els, value_prefix="Bob")
    want = not state(st_path).get("agree", False)  # a reused fixture may start checked
    r = d.call("click", {"element_token": agree["element_token"]})
    st = state(st_path, lambda s: s.get("agree") is want)
    check("click checkbox toggles it", st.get("agree") is want, f"{r['text'][:150]} agree={st.get('agree')}", r["_ms"])

    r = d.call("verify_state", {"pid": pid, "window_id": wid, "expect": [{"text_present": "Hello, Bob"}, {"text_present": "no such text 123"}]})
    res = (r.get("structured") or {}).get("results") or []
    check("verify_state satisfied/unsatisfied", len(res) == 2 and res[0].get("status") == "satisfied" and res[1].get("status") == "unsatisfied", r["text"][:200], r["_ms"])

    r = d.call("set_value", {"element_token": name["element_token"], "value": "Alice"})
    st = state(st_path, lambda s: s.get("name") == "Alice")
    check("set_value", st.get("name") == "Alice", f"{r['text'][:150]} state={st.get('name')}", r["_ms"])

    r = d.call("hotkey", {"pid": pid, "window_id": wid, "keys": ["cmd", "shift", "h"]})
    st = state(st_path, lambda s: s.get("greeting") == "menu: hi")
    check("hotkey cmd+shift+h in background (menu)", st.get("greeting") == "menu: hi", f"{r['text'][:150]} via={(r.get('structured') or {}).get('via')}", r["_ms"])

    r = d.call("invoke_menu", {"pid": pid, "window_id": wid, "path": ["Fixture", "Reset"]})
    st = state(st_path, lambda s: s.get("greeting") == "Waiting" and s.get("name") == "")
    check("invoke_menu Fixture > Reset", st.get("greeting") == "Waiting", r["text"][:150], r["_ms"])

    r, els = elements(d, pid, wid)
    name = find(els, label="Name")
    greet = find(els, role="AXButton", label="Greet")
    r = d.call("run_steps", {"pid": pid, "window_id": wid, "steps": [
        {"tool": "type_text", "args": {"element_token": name["element_token"], "text": "Zed"}},
        {"click": {"element_token": greet["element_token"]}},
        {"wait_for": {"text_present": "Hello, Zed", "timeout_ms": 2000}},
        {"expect": {"text_present": "Hello, Zed"}},
    ], "observe": {}})
    st = state(st_path, lambda s: s.get("greeting") == "Hello, Zed")
    obs = (r.get("structured") or {}).get("observation") or {}
    check("run_steps type+click+wait_for+expect+observe", not r.get("isError") and st.get("greeting") == "Hello, Zed" and obs.get("snapshot_id"),
          f"{r['text'][:300]}", r["_ms"])

    r = d.call("run_steps", {"pid": pid, "window_id": wid, "steps": [
        {"tool": "click", "args": {"element_token": "s00000000:1"}},
        {"tool": "click", "args": {"element_token": greet["element_token"]}},
    ]})
    s = r.get("structured") or {}
    check("run_steps stops at first failure", r.get("isError") and s.get("completed") == 0, r["text"][:200], r["_ms"])

    if not SHOTS:
        d.call("invoke_menu", {"pid": pid, "window_id": wid, "path": ["Fixture", "Reset"]})
        return
    # --- pixel path on the canvas (no AX actions) ---
    r, els = elements(d, pid, wid)
    canvas = find(els, label="canvas")
    cx, cy = center(canvas)

    def canvas_event(tool, args, expect_prefix, label, contains=""):
        before = len(state(st_path).get("events", []))
        a = {"pid": pid, "window_id": wid}
        a.update(args)
        res = d.call(tool, a)
        hit = lambda e: e.startswith(expect_prefix) and contains in e
        st = state(st_path, lambda s: any(hit(e) for e in s.get("events", [])[before:]))
        got = [e for e in st.get("events", [])[before:]]
        ok = any(hit(e) for e in got)
        if not ok and res.get("errorCode") == "background_unavailable":
            check(label + " (reported background_unavailable)", True, res["text"][:150], res["_ms"])
            return "background_unavailable"
        check(label, ok, f"{res['text'][:150]} events={got[-3:]}", res["_ms"])
        return ok

    canvas_event("click", {"x": cx, "y": cy}, "click ", "pixel click on canvas (background)")
    canvas_event("right_click", {"x": cx + 20, "y": cy}, "right_click", "pixel right_click on canvas (background)")
    canvas_event("double_click", {"x": cx - 20, "y": cy}, "click ", "pixel double_click on canvas (background)", contains="clicks=2")
    canvas_event("scroll", {"x": cx, "y": cy, "direction": "down", "amount": 3}, "scroll", "scroll on canvas (background)")
    canvas_event("drag", {"from_x": cx - 80, "from_y": cy, "to_x": cx + 80, "to_y": cy}, "drag", "drag on canvas (background)")
    d.call("click", {"pid": pid, "window_id": wid, "x": cx, "y": cy})
    canvas_event("press_key", {"key": "a"}, "key a", "press_key to focused canvas (background)")

    # The canvas holds keyboard focus now. set_value must still reach the app's edit handlers, then give focus back.
    r, els = elements(d, pid, wid)
    name = find(els, label="Name")
    r = d.call("set_value", {"element_token": name["element_token"], "value": "Carol"})
    st = state(st_path, lambda s: s.get("name") == "Carol")
    check("set_value while another view has focus", st.get("name") == "Carol", f"{r['text'][:150]} state={st.get('name')}", r["_ms"])
    canvas_event("press_key", {"key": "b"}, "key b", "set_value gave focus back to the canvas")

    # A background pixel click on a text area that does not hold focus must move focus there, or the text typed
    # next lands in the field focused before (the Name field here).
    r, els = elements(d, pid, wid)
    name = find(els, label="Name")
    notes = find(els, role="AXTextArea")
    if check("notes text area present", name and notes, json.dumps({"name": bool(name), "notes": bool(notes)})):
        d.call("click", {"element_token": name["element_token"]})
        name_before = state(st_path).get("name")
        nx, ny = center(notes)
        r = d.call("click", {"pid": pid, "window_id": wid, "x": nx, "y": ny})
        p = (r.get("structured") or {}).get("pointer") or {}
        check("pixel click reports where it landed", not r.get("isError") and 0 < p.get("x", -1) < 1 and 0 < p.get("y", -1) < 1,
              f"{r['text'][:150]} pointer={p}", r["_ms"])
        memo = "memo%d" % (time.time() * 1000 % 100000)  # a reused fixture may already hold older notes
        r = d.call("type_text", {"pid": pid, "window_id": wid, "text": memo})
        st = state(st_path, lambda s: memo in (s.get("notes") or ""))
        check("pixel click on a text area moves focus before typing (background)",
              memo in (st.get("notes") or "") and st.get("name") == name_before,
              f"{r['text'][:150]} notes={st.get('notes')!r} name={st.get('name')!r}", r["_ms"])
        d.call("click", {"pid": pid, "window_id": wid, "x": cx, "y": cy})  # give the canvas focus back

    cur1 = (d.call("get_cursor_position", {}).get("structured") or {})
    check("real cursor unchanged by background input", cur0 and cur1 and abs(cur0.get("x", 0) - cur1.get("x", 0)) < 1 and abs(cur0.get("y", 0) - cur1.get("y", 0)) < 1,
          f"{cur0} -> {cur1}")

    # --- foreground ---
    front_before = frontmost()
    canvas_event("click", {"x": cx, "y": cy, "delivery_mode": "foreground"}, "click ", "pixel click on canvas (foreground)")
    time.sleep(0.5)
    front_after = frontmost()
    check("foreground restores previous frontmost app", front_before == front_after, f"{front_before!r} -> {front_after!r}")

    # --- zoom & desktop ---
    r = d.call("zoom", {"pid": pid, "window_id": wid, "x1": cx - 40, "y1": cy - 20, "x2": cx + 40, "y2": cy + 20})
    check("zoom returns an image", r.get("images") and not r.get("isError"), r["text"][:150], r["_ms"])
    r = d.call("get_desktop_state", {})
    check("get_desktop_state returns screenshot", r.get("images") and not r.get("isError"), r["text"][:150], r["_ms"])
    d.call("invoke_menu", {"pid": pid, "window_id": wid, "path": ["Fixture", "Reset"]})


def calculator_suite(d):
    running = subprocess.run(["pgrep", "-x", "Calculator"], capture_output=True).returncode == 0
    if running:
        check("calculator: skipped (already running, not ours)", True)
        return
    r = d.call("launch_app", {"bundle_id": "com.apple.calculator"})
    s = r.get("structured") or {}
    wins = s.get("windows") or []
    if not check("calculator: launch_app in background", wins, r["text"][:200], r["_ms"]):
        return
    pid, wid = s["pid"], wins[0]["window_id"]
    try:
        r, els = elements(d, pid, wid)
        def key(label):
            return find(els, role="AXButton", label=label)
        need = {"clear": key("全部清除") or key("All Clear") or key("清除") or key("Clear"),
                "7": key("7"), "mul": key("乘") or key("Multiply") or key("×"), "6": key("6"), "eq": key("等于") or key("Equals") or key("=")}
        if not check("calculator: buttons found", all(need.values()), json.dumps({k: bool(v) for k, v in need.items()}), r["_ms"]):
            return
        steps = [{"tool": "click", "args": {"element_token": need[k]["element_token"]}} for k in ("clear", "7", "mul", "6", "eq")]
        r = d.call("run_steps", {"pid": pid, "window_id": wid, "steps": steps})
        r2 = d.call("verify_state", {"pid": pid, "window_id": wid, "expect": [{"text_present": "42"}], "timeout_ms": 1500})
        check("calculator: 7×6=42 via run_steps (background)", (r2.get("structured") or {}).get("satisfied"), f"{r['text'][:200]} | {r2['text'][:120]}", r["_ms"])
    finally:
        check("calculator: cmd+q in background quits it", quit_ours(d, pid, wid, "Calculator"))


def textedit_suite(d):
    running = subprocess.run(["pgrep", "-x", "TextEdit"], capture_output=True).returncode == 0
    if running:
        check("textedit: skipped (already running, not ours)", True)
        return
    fname = "nexcomp-e2e-%d.txt" % os.getpid()
    path = os.path.join(tempfile.mkdtemp(prefix="nexcomp-e2e-"), fname)
    with open(path, "w") as f:
        f.write("start\n")
    r = d.call("launch_app", {"bundle_id": "com.apple.TextEdit", "urls": [path]})
    s = r.get("structured") or {}
    wins = s.get("windows") or []
    if not check("textedit: launch_app with file", wins, r["text"][:200], r["_ms"]):
        return
    pid = s["pid"]
    # Only ever type into the window of our own temp file (TextEdit may restore other documents).
    wid = window_titled(d, pid, fname)
    if not check("textedit: window of our temp file found", wid, json.dumps([w.get("title") for w in wins])):
        quit_ours(d, pid, wins[0]["window_id"], "TextEdit")
        return
    try:
        r, els = elements(d, pid, wid)
        area = find(els, role="AXTextArea")
        if not check("textedit: text area found", area, r["text"][:200], r["_ms"]):
            return
        r = d.call("type_text", {"element_token": area["element_token"], "text": "hello from nex-computer"})
        check("textedit: type_text", not r.get("isError"), r["text"][:150], r["_ms"])
        r = d.call("hotkey", {"pid": pid, "window_id": wid, "keys": ["cmd", "s"]})
        check("textedit: background cmd+s reports background_unavailable (Save disabled while inactive)",
              r.get("errorCode") == "background_unavailable", r["text"][:200], r["_ms"])
        front_before = frontmost()
        r = d.call("hotkey", {"pid": pid, "window_id": wid, "keys": ["cmd", "s"], "delivery_mode": "foreground"})
        time.sleep(1.0)
        with open(path) as f:
            content = f.read()
        check("textedit: foreground cmd+s saved the typed text", "hello from nex-computer" in content, f"{r['text'][:150]} file={content!r}", r["_ms"])
        check("textedit: foreground hotkey restored the previous frontmost app", frontmost() == front_before, f"{front_before!r} -> {frontmost()!r}")
    finally:
        quit_ours(d, pid, wid, "TextEdit")


def safari_suite(d):
    running = subprocess.run(["pgrep", "-x", "Safari"], capture_output=True).returncode == 0
    if running:
        check("safari: skipped (already running, not ours)", True)
        return
    r = d.call("launch_app", {"bundle_id": "com.apple.Safari", "urls": ["https://example.com/"]})
    s = r.get("structured") or {}
    wins = s.get("windows") or []
    if not check("safari: launch_app with URL", wins, r["text"][:200], r["_ms"]):
        return
    pid = s["pid"]
    # Only ever act in the window showing our page (Safari may restore other windows).
    wid = window_titled(d, pid, "Example Domain", timeout=15)
    if not check("safari: window of our page found", wid, json.dumps([w.get("title") for w in wins])):
        quit_ours(d, pid, wins[0]["window_id"], "Safari")
        return
    try:
        r2 = d.call("verify_state", {"pid": pid, "window_id": wid, "expect": [{"text_present": "Example Domain"}], "timeout_ms": 8000})
        check("safari: page loaded (web content in AX tree)", (r2.get("structured") or {}).get("satisfied"), r2["text"][:200], r2["_ms"])
        link = None
        for _ in range(20):  # the window title arrives before the page's web content is in the AX tree
            r, els = elements(d, pid, wid, max_elements=600)
            link = find(els, role="AXLink")
            if link:
                break
            time.sleep(0.5)
        if check("safari: link found in web content", link, r["text"][:200], r["_ms"]):
            r = d.call("click", {"element_token": link["element_token"]})
            # "Learn more" opens IANA's "Example Domains" page (the old title is a prefix of the new one).
            r3 = d.call("verify_state", {"pid": pid, "window_id": wid, "expect": [{"window_title_contains": "Example Domains"}], "timeout_ms": 15000})  # external site
            check("safari: background click on link navigates", (r3.get("structured") or {}).get("satisfied"), f"{r['text'][:150]} | {r3['text'][:120]}", r["_ms"])
    finally:
        quit_ours(d, pid, wid, "Safari")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--socket", required=True)
    ap.add_argument("--state", required=True)
    ap.add_argument("--apps", action="store_true")
    ap.add_argument("--json")
    ap.add_argument("--no-shots", action="store_true")
    a = ap.parse_args()
    global SHOTS
    SHOTS = not a.no_shots
    d = Daemon(a.socket)
    subprocess.run(["caffeinate", "-u", "-t", "2"])
    try:
        fixture_suite(d, a.state)
        if a.apps:
            calculator_suite(d)
            textedit_suite(d)
            safari_suite(d)
    except Exception as e:  # report and keep the summary
        check("suite crashed", False, repr(e))
    passed = sum(1 for r in RESULTS if r["ok"])
    print(f"\n{passed}/{len(RESULTS)} passed")
    if a.json:
        with open(os.path.expanduser(a.json), "w") as f:
            json.dump(RESULTS, f, ensure_ascii=False, indent=1)
    sys.exit(0 if passed == len(RESULTS) else 1)


if __name__ == "__main__":
    main()
