"""Generate the pre-cutover HTTP and WebSocket inventory without running Node.

Run from any working directory. The default source is the local origin/dev.
Regenerate with python fixtures/D01/extract-public.py, review the diff and
run the identity::tests::route_inventory Rust tests with --nocapture.
Use --check to verify source drift, or --cutover-log FILE for the strict
pre-switch gate that also rejects remaining named 503s.
The literal, CLI set, and external matcher rules extend the composition team's
extract-routes.py (e5130cee2). This fixture distinguishes upgrades and HEAD,
and records the expected final recipient for each account.
"""
from collections import defaultdict
from functools import cache
from pathlib import Path
import argparse
import difflib
import hashlib
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--ref", default="origin/dev")
parser.add_argument("--check", action="store_true")
parser.add_argument("--compose-ref", help="verify named 503 declarations against a separate composition branch")
parser.add_argument("--cutover-log", type=Path, help="require native registrations for every W route in a Rust probe log")
args = parser.parse_args()


def git(*commands):
    return subprocess.check_output(
        ["git", "-C", HERE, *commands], encoding="utf-8"
    ).replace("\r\n", "\n")


sha = git("rev-parse", "--verify", "--end-of-options", args.ref + "^{commit}").strip()


source_hashes = {}


@cache
def source(name):
    path = name if name.startswith("shared/") else "server/personal-os/" + name
    text = git("show", f"{sha}:{path}.ts")
    source_hashes[path + ".ts"] = hashlib.sha256(text.encode()).hexdigest()
    return text


routes = defaultdict(set)


def add(method, path):
    routes[path].update(method.split())


index = source("index")
if set(re.findall(r"url\.pathname\s*===\s*(\w+)", index)) != {
    "LINUX_INSTALL_PATH", "GOOGLE_CALLBACK", "GITHUB_CALLBACK"
}:
    raise ValueError("review the named pathname constants")
for line in index.splitlines():
    if "if" not in line or "pathname" not in line:
        continue
    for path in re.findall(r"""url\.pathname\s*===\s*['"](/api/[^'"]+)['"]""", line):
        if path in ("/api/memory/items", "/api/memory/library"):
            continue
        method = re.search(r"""request\.method\s*===\s*['"](\w+)['"]""", line)
        if method:
            add(method[1], path)
        elif "isReadMethod" in line:
            add("GET HEAD", path)
        elif path in ("/api/events", "/api/state"):
            add("GET", path)
        elif path in ("/api/ext/v1/memory", "/api/ext/v1/todos", "/api/ext/v1/kb/books", "/api/finance/channel"):
            add("GET POST", path)
        elif path != "/api/memory/auto-context":
            add("POST", path)

for group in re.findall(r'\[([^\]\n]+)\]\.includes\(url.pathname\)', index):
    for path in re.findall(r'"(/api/[^"]+)"', group):
        add("POST", path)
for action in re.findall(r'action !== "([^"]+)"', index.split('const action = url.pathname.slice("/api/account/"', 1)[1].split("throw", 1)[0]):
    add("POST", "/api/account/" + action)
for op in re.findall(r'op === "([\w-]+)"', source("groups")):
    add("POST", "/api/groups/" + op)

# The external API uses named regular expressions rather than literal paths.
for name, expr in re.findall(r"const (\w+Match) = /\^(.+?)\$/\.exec\(url\.pathname\)", index):
    path = expr.replace(r"\/", "/")
    if not path.startswith("/api/ext/v1/"):
        continue
    path = path.replace("([^/]+)", "{book}" if "/kb/" in path else "{id}", 1)
    path = path.replace("([^/]+)", "{page}" if "/kb/" in path else "{file}")
    branch = re.search(rf'if \({name} && request.method === "(\w+)"', index)
    if branch:
        add(branch[1], path)
    else:
        add({"chatMatch": "GET POST", "kbPageMatch": "GET PATCH", "memMatch": "GET PATCH",
             "todoMatch": "GET PATCH", "secretItemMatch": "DELETE PATCH"}[name], path)

cli = source("cli-agents/routes")
# The sets are the admission gate. Some allowed paths use a default branch
# rather than a case label (notably hide and PUT supervision).
sets = re.findall(r"const (\w+)_ROUTES\s*=\s*new Set\(\[(.*?)\]\);", cli, re.S)
if {method for method, _ in sets} != {"GET", "PUT", "POST"}:
    raise ValueError("review the CLI method sets")
for method, entries in sets:
    for entry in entries.split(","):
        if entry.strip():
            path = re.fullmatch(r"""['"](/api/cli-agents(?:/[-\w/]+)?)['"]""", entry.strip())
            if not path:
                raise ValueError(f"unsupported entry in {method}_ROUTES: {entry}")
            add(method, path[1])

# Convert only the known capture syntax. Fail on a new matcher instead of
# silently emitting an incomplete or malformed route.
patterns = dict(re.findall(r"const (TEAM_\w+_RE)\s*=\s*/\^(.+?)\$/;", cli))
used = set(re.findall(r"(\w+_RE)\.exec\(pathname\)", cli))
if used != patterns.keys() or len(used) != 2:
    raise ValueError("review CLI team matchers")
for name, expr in patterns.items():
    prefix, _, actions = expr.replace(r"\/", "/").rpartition("/")
    fields = iter(["run", "name"])
    prefix = re.sub(r"\(\[[^]]+\]\{\d+,\d+\}\)", lambda _: "{" + next(fields) + "}", prefix)
    if not re.fullmatch(r"/api/cli-agents/teams/\{run\}(?:/workers/\{name\})?", prefix):
        raise ValueError(f"unsupported {name} prefix: {prefix}")
    choices = re.fullmatch(r"\(([-\w]+(?:\|[-\w]+)*)\)", actions)
    if not choices:
        raise ValueError(f"unsupported {name} actions: {actions}")
    for action in choices[1].split("|"):
        add("POST", f"{prefix}/{action}")

for method, suffix in re.findall(r'request.method === "(\w+)" && sub === "([^"]*)"', index):
    add(method, "/api/memory/items/" + suffix)
    if not suffix:
        add(method, "/api/memory/items")
for suffix in re.findall(r'if \(path === "(\w+)"\)', index):
    add("GET POST", "/api/memory/library/" + suffix)

shelf = source("memory-bookshelf").split("async handleWrite(", 1)[1]
add("GET", "/api/memory/library/")
feed = source("memory-feed")
write = feed.split("export async function writeMemory(", 1)[1].split("switch (path)", 1)[1].split("\n}", 1)[0]
cases_found = re.findall(r"""^\s*case\s+["']([a-z0-9-]+)["']\s*:""", write, re.M)
if (len(cases_found) < 10 or len(cases_found) != len(re.findall(r"\bcase\b", write))
        or "await writeMemory(" not in shelf or len(cases_found) != len(set(cases_found))):
    raise ValueError("review writeMemory dispatch")
for action in cases_found:
    add("POST", "/api/memory/library/" + action)
reads = {"", "shelf", "book"}
for method, path in re.findall(r'method === "(\w+)" && path === "([\w-]+)"', shelf):
    if method == "GET":
        reads.add(path)
for suffix in re.findall(r'path === "([\w-]*)"', shelf):
    add("GET" if suffix in reads else "POST", ("/api/memory/library/" + suffix).rstrip("/"))


# Constant declarations and dispatchers must agree. Omit no unknown upgrade
# branch when a fifth WebSocket or another callback is introduced.
def constant(module, name):
    found = re.search(rf"""(?:const|let)\s+{name}\s*=\s*["'](/[^'"]+)['"]""", source(module))
    if not found:
        raise ValueError(f"unrecognized {name} declaration")
    return found[1]


upgrade = source("upgrade")
channels = {
    "DEVICE_UPGRADE_PATH": "upgrade",
    "CLI_STREAM_PATH": "upgrade",
    "COMPUTER_STREAM_PATH": "shared/computer-preview",
    "DICTATION_PATH": "shared/dictation",
}
if set(re.findall(r"(?:pathname|request\.url)\s*===\s*(\w+)", upgrade)) != set(channels):
    raise ValueError("review upgraded sockets")
for name, module in channels.items():
    add("WS", constant(module, name))

for module, name in [("gmail-provider", "GOOGLE_CALLBACK"), ("github-provider", "GITHUB_CALLBACK")]:
    add("GET", constant(module, name))
add("GET HEAD", constant("linux-install", "LINUX_INSTALL_PATH"))
add("GET HEAD", constant("feishu/module", "feishuScanPrefix") + "{token}")
add("GET HEAD", constant("cli-agents/files", "SITE_PREFIX") + "{*path}")
add("GET HEAD", constant("shared/cli-images", "CLI_IMAGE_PREFIX") + "{id}")
for path in ["/health", "/connect/{guide}", "/api/attachments/{id}", "/api/bots/avatars/{id}"]:
    add("GET HEAD", path)
add("GET", "/html-preview.html")
add("GET", "/api/bots/lifecycle/operations/{id}")
add("POST", "/hooks/github/{monitor}")
add("GET PATCH DELETE", "/api/secrets/{id}")
for prefix, pattern in [
    ("secrets/{id}", r"itemActionMatch = .+?\((restore\|[^)]+)\)"),
    ("secret-requests/{id}", r"reqMatch = .+?\((submit\|[^)]+)\)"),
    ("agents/messages", r"messageAction = .+?\((delete\|[^)]+)\)"),
]:
    for action in re.search(pattern, index)[1].split("|"):
        add("POST", f"/api/{prefix}/{action}")

# Redirect platforms accept HEAD, while stored installer bodies only accept GET.
for name, methods, suffix in [
    ("downloadRedirect", "GET HEAD", "latest"),
    ("installer", "GET", "{file}"),
]:
    platforms = re.search(rf"const {name} = .+?installer\\/\(([^)]+)\)", index)[1]
    for platform in platforms.split("|"):
        add(methods, f"/api/client/installer/{platform}/{suffix}")

# Static files are one wildcard plus independent entry and cache branches.
for path in ["/", "/index.html", "/personal.html", "/assets/{*file}",
             "/companions/{*file}", "/feishu-avatars/{*file}", "/feishu-logo.png", "/{*file}"]:
    add("GET HEAD", path)


# Map delegated request, path, and upgrade consumers back to their sources.
# An unknown handoff must be reviewed even if regenerating the snapshot.
workspaces = source("workspaces")
handoffs = {
    "requestRouter": "workspaces", "route": "index", "target.handleRequest": "index",
    "body": "http-body", "requestBody": "http-body", "readCliAttachment": "cli-agents/routes",
    "cliRoutes.handle": "cli-agents/routes", "cliRoutes.files.serveSite": "cli-agents/files",
    "bookshelf.handle": "memory-bookshelf", "bookshelf.handleWrite": "memory-bookshelf",
    "groups.handle": "groups", "customAvatarId": "shared/personal-appearance",
    "cliImageId": "shared/cli-images", "feishuScanToken": "feishu/module",
    "feishuAccounts": "feishu/workspace-router", "externalEcosystem.handleMcp": "external-bot-ecosystem",
    "handleUpgrade": "upgrade", "primary.handleUpgrade": "upgrade",
    "target.gateway.handleUpgrade": "devices", "gateway.handleUpgrade": "devices",
    "cliStream.handleUpgrade": "cli-agents/stream", "computerPreview.handleUpgrade": "computer-preview",
    "dictation.handleUpgrade": "dictation/stream",
}
for caller, body in [("index", index), ("workspaces", workspaces)]:
    calls = set(re.findall(
        r"\b([\w.]+)(?:\?\.)?\s*\(\s*(?:request\s*[,)]|req\s*,|request\.method\b|url\.pathname\b|pathname\b)", body))
    calls |= set(re.findall(r"\b([\w.]+\.(?:handle[A-Z]\w*|handle|serveSite))\b", body))
    calls -= {"async", "if", "includes", "exec", "test", "response.end", "decodeURIComponent", "text"}
    if calls - handoffs.keys():
        raise ValueError(f"unreviewed route handoff in {caller}: {sorted(calls - handoffs.keys())}")
    for name in calls:
        source(handoffs[name])
for name in ["identity", "connectors", "stock-finance", "client-updates", "client-downloads",
             "shared/external-bots", "external-bots", "feishu/workspace-router"]:
    source(name)

# Reverse audit independent of the handler syntax. Prefixes ending in "/"
# are dispatch groups, not standalone API paths.
for filename, text in [("index", index), ("cli-agents/routes", cli),
                       ("workspaces", workspaces), ("upgrade", upgrade),
                       ("memory-bookshelf", shelf), ("memory-feed", feed)]:
    literals = set(re.findall(r"""["'`](/(?:api|hooks|dcp)/[-.\w/]+)["'`]""", text))
    missing = sorted(path for path in literals if not path.endswith("/") and path not in routes)
    if missing:
        raise ValueError(f"unclassified paths in {filename}: {missing}")


# These public endpoints are consumed by G, even if the request includes an
# old cookie. A session, ticket, device, or hook may select a different owner
# than the logged-in browser on routes that forward to W/N.
edge = {
    "/api/client/identity", "/api/client/login", "/api/client/logout",
    "/api/clients/revoke", "/api/account/delete", "/api/finance/exchange",
    "/api/client/update", "/api/client/downloads", "/api/client/linux/install.sh",
    "/api/feishu/accounts", "/api/feishu/accounts/bind", "/api/feishu/accounts/claim",
    "/api/feishu/accounts/unbind",
}
local_session = {
    "/api/session", "/api/auth/status", "/api/clients", "/api/clients/invite",
    "/api/user/profile", "/api/user/nickname",
}


def owners(path):
    if (path in edge or path.startswith("/api/client/installer/")
            or path.startswith("/api/auth/") and path != "/api/auth/status"
            or not path.startswith(("/api/", "/feishu/s/", "/dcp/", "/hooks/"))):
        return "G", "G"
    if path in local_session or path.startswith("/api/account/"):
        return "G", "N"
    return "W", "N"


out = HERE / "legacy-public.tsv"
# Flag a changed prefix, dynamic matcher or dispatcher even when none of
# its literal paths are new. Irrelevant commits need no fixture update.
guards = []
for text in [index, workspaces, cli, upgrade, source("groups"), shelf, feed]:
    guards.extend(line.strip() for line in text.splitlines()
                  if re.search(r"\b(?:pathname|route|request\.method|op ===|path ===|sub ===|case|switch)\b", line))
guards.extend(f"{p} {d}" for p, d in sorted(source_hashes.items()))
guards.extend(f"{m} {p} {owners(p)}" for p in sorted(routes) for m in sorted(routes[p]))
fingerprint = hashlib.sha256("\n".join(guards).encode()).hexdigest()
rows = [f"# route guards {fingerprint}\n"]
rows.extend(f"# source {path} {digest}\n" for path, digest in sorted(source_hashes.items()))
rows.append("# method\tpath\tprimary\tlegacy\n")
count = sum(map(len, routes.values()))
for path, methods in sorted(routes.items()):
    for method in sorted(methods):
        rows.append("\t".join((method, path, *owners(path))) + "\n")
if args.check or args.cutover_log:
    current = out.read_text(encoding="utf-8").splitlines(True)
    if current != rows:
        sys.stderr.writelines(difflib.unified_diff(current, rows, str(out), args.ref))
        sys.exit(1)
else:
    out.write_text("".join(rows), encoding="utf-8", newline="\n")
print(f"{sha} {count} public method/path pairs")


def cases(name):
    for line in (HERE / name).read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            yield line.split("\t")


for method, path, why in cases("legacy-404.tsv"):
    if not why or method not in routes.get(path, ()):
        raise ValueError(f"orphan legacy 404 annotation: {method} {path}")


def verify_composition():
    # Until the composition root lands on this branch, inspect its actual
    # source in Git. Never derive permission to skip a path from its prefix.
    base = HERE.parents[1]
    assembly = "crates/core-service/src/compose"
    ref = args.compose_ref
    if not ref and not (base / assembly / "legacy.rs").exists():
        ref = "origin/feat/core-rust-app"

    def read(name):
        if ref:
            return git("show", f"{ref}:server/core-rust/{name}")
        return (base / name).read_text(encoding="utf-8")

    legacy = read(f"{assembly}/legacy.rs")
    install = read(f"{assembly}/mod.rs")
    dispatcher = read("http/mod.rs")
    for source_text, needles in [
        (legacy, ["fn missing_routes()", "if !existing.contains(path)", "compatibility(path, &methods)",
                  "fixtures/D01/legacy-public.tsv", 'primary == "W"']),
        (install, ["legacy::missing_routes()", "disable_route(&mut unavailable, route.path(), domain)",
                   ".with_unavailable(unavailable)", "&placeholders"]),
        (dispatcher, ["state.unavailable(&parts.method, route.path)", "status: 503",
                      'Some("domain_unavailable")', "{domain}"]),
    ]:
        if not all(needle in source_text for needle in needles):
            raise ValueError("composition fallback changed; review the named 503 dispatch path")
    verbs = defaultdict(set)
    for line in read("fixtures/D01/legacy-public.tsv").splitlines():
        if line.startswith("#"):
            continue
        method, path, owner, _ = line.split("\t")
        if owner in {"G", "W"}:
            verbs[path].add("GET" if method in {"WS", "HEAD"} else method)
    table = {path: ",".join(sorted(methods)) for path, methods in verbs.items()}
    owner_rules = legacy.split("fn owner(", 1)[1].split("_ => return None", 1)[0]
    rules = re.findall(r'([^,]+?)\s*=>\s*\{?\s*"(D\d+) [^"]+"', owner_rules)
    problems = set()
    for path, methods in routes.items():
        if owners(path)[0] != "W":
            continue
        for verb in methods:
            wanted = "GET" if verb in {"WS", "HEAD"} else verb
            if wanted not in table.get(path, "").split(","):
                problems.add(f"missing workspace template {verb} {path}")
    for method, path, domain in cases("compose-503.tsv"):
        label = next((name for condition, name in rules if
                      any(path.startswith(p) for p in re.findall(r'starts_with\("([^"]+)"\)', condition))
                      or path in re.findall(r'(?<!\()"(\/[^"]+)"', condition)), None)
        methods = table.get(path, "")
        wanted = "GET" if method in {"WS", "HEAD"} else method
        if label != domain:
            problems.add(f"expected {domain}, got {label}: {method} {path}")
        if method not in routes.get(path, ()) or wanted not in methods.split(","):
            problems.add(f"missing workspace template {method} {path}")
        elif f'"{methods}" =>' not in legacy:
            problems.add(f"unsupported compatibility methods {methods} {path}")
    if problems:
        sys.exit("\n".join(sorted(problems)) + f"\n{len(problems)} composition gaps")
    print("named 503 registrations verified against", ref or "the current composition")


if args.check or args.compose_ref or args.cutover_log:
    verify_composition()
if args.cutover_log:
    data = args.cutover_log.read_text(encoding="utf-8-sig")
    result = re.findall(rf"ROUTE-AUDIT {fingerprint} {count} pending=(\d+)", data)
    if len(result) != 1 or "ROUTE-GAP " in data or "test result: FAILED" in data:
        sys.exit("missing, stale or failed routing probe")
    pending = [line for line in data.splitlines() if "ROUTE-PENDING " in line]
    if pending or int(result[0]):
        sys.exit("\n".join(pending) + f"\n{result[0]} named routes still unavailable")
