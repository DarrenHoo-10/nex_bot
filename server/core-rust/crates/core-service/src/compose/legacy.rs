//! The legacy fixture is generated without running the old server. Exact
//! workspace registrations take precedence as each domain is integrated.
use super::{
    domains,
    http::{AppState, Csrf, Route, Timeout},
};
use axum::routing::{MethodRouter, get, post};
use std::collections::HashSet;

pub const LEGACY: &str = include_str!("../../../../fixtures/D01/legacy-public.tsv");

/// Only primary-workspace routes are signed by G. D01 records upgrades as
/// WS and downloads as HEAD. Both use the same GET matcher on the server.
fn manifest() -> impl Iterator<Item = (&'static str, &'static str)> {
    LEGACY
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut fields = l.split('\t');
            let method = fields.next()?;
            let path = fields.next()?;
            let primary = fields.next()?;
            (primary == "W").then_some((
                match method {
                    "HEAD" | "WS" => "GET",
                    m => m,
                },
                path,
            ))
        })
}

fn owner(path: &str) -> Option<&'static str> {
    Some(match path {
        "/api/resume" | "/api/cancel" => "D08 runtime",
        "/api/feishu/accounts"
        | "/api/feishu/accounts/bind"
        | "/api/feishu/accounts/claim"
        | "/api/feishu/accounts/unbind" => "D18 shared_feishu",
        "/feishu/s/{token}" => "D19 feishu",
        p if p.starts_with("/api/feishu/") => "D19 feishu",
        p if p == "/api/wecom" || p.starts_with("/api/wecom/") => "D20 wecom",
        p if p == "/api/agents/finance" || p.starts_with("/api/finance/") => "D21 finance",
        p if p.starts_with("/api/bots/collaborations")
            || p.starts_with("/api/bots/dispatches/") =>
        {
            "D23 teams"
        }
        p if p == "/api/cli-agents" || p.starts_with("/api/cli-agents/") => "D25 cli_sessions",
        p if p.starts_with("/api/memory/library") => "D26 library",
        p if p == "/api/memory" || p.starts_with("/api/memory/") => "D27 memory",
        _ => return None,
    })
}

async fn reject() -> crate::http::ApiError {
    super::missing("workspace").into()
}

fn compatibility(path: &'static str, methods: &str) -> Route {
    let handler: fn() -> MethodRouter<AppState> = match methods {
        "GET" => || get(reject),
        "POST" => || post(reject),
        "GET,POST" => || get(reject).post(reject),
        "GET,PUT" => || get(reject).put(reject),
        _ => panic!("unsupported legacy route methods at {path}"),
    };
    let policy = if path.starts_with("/api/memory/") {
        Csrf::Json("Invalid request")
    } else {
        Csrf::SameSite("Invalid request")
    };
    Route::new(path, Timeout::Normal, handler)
        .authenticate_only()
        .csrf(policy)
}

pub(super) fn missing_routes() -> Vec<(Route, &'static str)> {
    let existing: HashSet<_> = domains::REGISTRY
        .iter()
        .flat_map(|routes| routes.iter().map(Route::path))
        .collect();
    let mut pending = std::collections::BTreeMap::<_, std::collections::BTreeSet<_>>::new();
    for (method, path) in manifest() {
        if !existing.contains(path) {
            pending.entry(path).or_default().insert(method);
        }
    }
    pending
        .into_iter()
        .filter_map(|(path, verbs)| {
            let domain = owner(path)?;
            let methods = verbs.into_iter().collect::<Vec<_>>().join(",");
            Some((compatibility(path, &methods), domain))
        })
        .collect()
}

/// Each method uses its own signed template, including static siblings.
pub fn workspace_routes() -> Vec<(&'static str, &'static str)> {
    let paths = workspace_paths();
    let mut routes: Vec<_> = manifest()
        .filter(|(_, path)| paths.binary_search(path).is_ok())
        .collect();
    // These operator routes were introduced after the SQLite snapshot.
    for path in ["/api/bots/lifecycle/recheck", "/api/models/operations"] {
        if paths.binary_search(&path).is_ok() {
            routes.extend([("GET", path), ("POST", path)]);
        }
    }
    routes.push(("POST", "/api/cli-agents/harnesses/close"));
    // Additional operators belong to Rust only. They are absent from Node's manifest.
    routes.extend([
        ("POST", "/api/cli-agents/sessions/worker-history"),
        ("POST", "/api/groups/board/list"),
        ("POST", "/api/groups/board/write"),
        ("POST", "/api/groups/work"),
        ("GET", "/api/ext/v1/groups/{id}/board"),
        ("POST", "/api/ext/v1/groups/{id}/board"),
        ("POST", "/api/ext/v1/groups/{id}/work"),
        ("GET", "/api/memory/library/unknown"),
        ("POST", "/api/memory/library/close-unknown"),
        ("POST", "/api/agents/client-timing"),
    ]);
    routes.sort_unstable();
    routes.dedup();
    routes
}

/// Inventory both the domain registry and the legacy placeholders.
pub fn workspace_paths() -> Vec<&'static str> {
    let mut paths: Vec<_> = domains::REGISTRY
        .iter()
        .flat_map(|routes| routes.iter().map(Route::path))
        .collect();
    paths.extend(missing_routes().into_iter().map(|(route, _)| route.path()));
    paths.sort_unstable();
    paths.dedup();
    paths
}
