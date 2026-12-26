"""Regenerate the local composition's legacy HTTP fixture from git, without executing Node."""
from collections import defaultdict
from pathlib import Path
import re
import subprocess
import sys

ref = sys.argv[1] if len(sys.argv) > 1 else "origin/dev"
sha = subprocess.check_output(["git", "rev-parse", "--verify", ref], text=True).strip()


def source(name):
    path = f"{sha}:server/personal-os/{name}.ts"
    return subprocess.check_output(["git", "show", path], encoding="utf-8")


routes = defaultdict(set)


def add(method, path):
    routes[path].update(method.split())


index = source("index")
for line in index.splitlines():
    if "if" not in line or "pathname" not in line:
        continue
    for path in re.findall(r"""url\.pathname\s*===\s*['"](/api/[^'"]+)['"]""", line):
        if path in ("/api/memory/items", "/api/memory/library"):
            continue
        method = re.search(r"""request\.method\s*===\s*['"](\w+)['"]""", line)
        if method:
            add(method[1], path)
        elif "isReadMethod" in line or path in ("/api/events", "/api/state"):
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
    fields = iter(["runId", "workerName"])
    prefix = re.sub(r"\(\[[^]]+\]\{\d+,\d+\}\)", lambda _: "{" + next(fields) + "}", prefix)
    if not re.fullmatch(r"/api/cli-agents/teams/\{runId\}(?:/workers/\{workerName\})?", prefix):
        raise ValueError(f"unsupported {name} prefix: {prefix}")
    choices = re.fullmatch(r"\(([-\w]+(?:\|[-\w]+)*)\)", actions)
    if not choices:
        raise ValueError(f"unsupported {name} actions: {actions}")
    for action in choices[1].split("|"):
        add("POST", f"{prefix}/{action}")

for method, suffix in re.findall(r'request.method === "(\w+)" && sub === "([^"]*)"', index):
    add(method, ("/api/memory/items/" + suffix).rstrip("/"))
for suffix in re.findall(r'if \(path === "(\w+)"\)', index):
    add("GET POST", "/api/memory/library/" + suffix)

shelf = source("memory-bookshelf").split("async handleWrite(", 1)[1]
reads = {"", "shelf", "book"}
for method, path in re.findall(r'method === "(\w+)" && path === "([\w-]+)"', shelf):
    if method == "GET":
        reads.add(path)
for suffix in re.findall(r'path === "([\w-]*)"', shelf):
    add("GET" if suffix in reads else "POST", ("/api/memory/library/" + suffix).rstrip("/"))

# Prefix, upgrade, callback and grouped action matchers are not literal equality branches.
for path in [
    "/health", "/connect/{guide}", "/html-preview.html", "/api/client/linux/install.sh",
    "/api/client/installer/{platform}/{file}", "/api/attachments/{id}", "/api/bots/avatars/{id}",
    "/api/bots/lifecycle/operations/{id}", "/feishu/s/{token}", "/dcp/v1/connect",
    "/api/cli-agents/stream", "/api/computer/stream", "/api/dictation/stream",
    "/api/cli-agents/images/{id}", "/api/cli-agents/site/{*path}",
    "/api/connectors/oauth/google/callback", "/api/connectors/oauth/github/callback",
]:
    add("GET", path)
add("POST", "/hooks/github/{monitor}")
add("GET PATCH DELETE", "/api/secrets/{id}")
for group, actions in [("secrets/{id}", "restore reveal-ticket"),
                       ("secret-requests/{id}", "submit dismiss reveal"),
                       ("agents/messages", "delete export forward")]:
    for action in actions.split():
        add("POST", f"/api/{group}/{action}")
add("POST", "/api/auth/register/code")

# Reverse audit independent of the handler syntax. Prefixes ending in "/"
# are dispatch groups, not standalone API paths.
for filename, text in [("index", index), ("cli-agents/routes", cli)]:
    literals = set(re.findall(r"""["'`](/api/[-.\w/]+)["'`]""", text))
    missing = sorted(path for path in literals if not path.endswith("/") and path not in routes)
    if missing:
        raise ValueError(f"unclassified paths in {filename}: {missing}")

out = Path(__file__).with_name("legacy-routes.txt")
out.write_text(f"# {sha}\n" + "".join(
    f"{path} {','.join(sorted(methods))}\n" for path, methods in sorted(routes.items())
), encoding="utf-8", newline="\n")
