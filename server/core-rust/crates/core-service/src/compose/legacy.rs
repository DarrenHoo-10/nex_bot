//! The legacy fixture is generated without running the old server. Exact
//! workspace registrations take precedence as each domain is integrated.
use super::{
    domains,
    http::{AppState, Csrf, Route, Timeout},
};
use axum::routing::{MethodRouter, get, post};
use std::collections::HashSet;

pub const LEGACY: &str = include_str!("../../../../fixtures/compose/legacy-routes.txt");

fn owner(path: &str) -> Option<&'static str> {
    Some(match path {
        "/api/resume" | "/api/cancel" => "D08 runtime",
        "/feishu/s/{token}" => "D18 shared_feishu",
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
    LEGACY
        .lines()
        .filter(|line| line.starts_with('/'))
        .filter_map(|line| {
            let (path, methods) = line.split_once(' ')?;
            let domain = owner(path)?;
            (!existing.contains(path)).then(|| (compatibility(path, methods), domain))
        })
        .collect()
}

/// G signs the same template W matches, including static siblings of
/// parameters such as /cli/sessions/start. Never sign a client header.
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
