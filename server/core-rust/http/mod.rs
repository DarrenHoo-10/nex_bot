use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::MethodRouter,
};
use core_domain::{CoreError, ports::Call};
use core_wire::public::{LegacyResponse, PublicError, RouteId};
use serde::Serialize;
use std::{io, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

pub mod errors;
mod extract;
mod finance;
pub mod jobs;
mod lease;
pub use lease::{supervise, supervise_checked, supervise_with};
#[cfg(unix)]
pub mod private_socket;
#[cfg(unix)]
pub mod site;
pub use extract::{BoundedBody, LegacyJson, LegacyPath, LegacyQuery, Required, VaultJson};
mod state;
mod streams;
pub use state::{AppState, Config, RequestAuth, UnavailableRoutes};
use streams::Drain;
pub use streams::{StreamContext, websocket};

#[derive(Clone, Copy)]
enum Access {
    Protected,
    AuthenticateOnly,
    Write,
    Public,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    Normal,
    Long,
    Upload,
    Stream,
}
impl Timeout {
    fn initial(self) -> Duration {
        match self {
            Self::Normal | Self::Stream => REQUEST_TIMEOUT,
            // Allow the upstream 300 s timeout plus transport and cleanup.
            Self::Long => Duration::from_secs(330),
            Self::Upload => Duration::from_secs(600),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Csrf {
    SameSite(&'static str),
    Json(&'static str),
}

#[derive(Clone, Copy)]
pub struct Route {
    path: &'static str,
    methods: fn() -> MethodRouter<AppState>,
    access: Access,
    timeout: Timeout,
    limit: usize,
    csrf: Option<Csrf>,
    render: fn(CoreError) -> Response,
}
impl Route {
    pub const fn new(
        path: &'static str,
        timeout: Timeout,
        methods: fn() -> MethodRouter<AppState>,
    ) -> Self {
        Self {
            path,
            methods,
            access: Access::Protected,
            timeout,
            limit: 256_000,
            csrf: None,
            render: errors::api,
        }
    }
    pub const fn path(&self) -> &'static str {
        self.path
    }
    pub const fn body_limit(mut self, bytes: usize) -> Self {
        self.limit = bytes;
        self
    }
    pub const fn errors(mut self, render: fn(CoreError) -> Response) -> Self {
        self.render = render;
        self
    }
    pub const fn csrf(mut self, policy: Csrf) -> Self {
        self.csrf = Some(policy);
        self
    }
    /// For authenticated forwarding or rejection without a local mutation.
    pub const fn authenticate_only(mut self) -> Self {
        self.access = Access::AuthenticateOnly;
        self
    }
    pub const fn public(mut self) -> Self {
        self.access = Access::Public;
        self
    }
    pub const fn write(mut self) -> Self {
        self.access = Access::Write;
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RequestId(pub Uuid);

pub struct ApiError(pub CoreError);

impl From<CoreError> for ApiError {
    fn from(error: CoreError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if matches!(self.0, CoreError::MissingService) {
            return errors::api(self.0);
        }
        // Only this typed marker opts into the route renderer.
        let mut response = StatusCode::BAD_REQUEST.into_response();
        response.extensions_mut().insert(self.0);
        response
    }
}

pub fn legacy<T: Serialize>(value: LegacyResponse<T>) -> Response {
    let status = StatusCode::from_u16(value.status).unwrap_or(StatusCode::BAD_REQUEST);
    let mut response = match serde_json::to_vec(&value.body) {
        Ok(bytes) => (status, bytes).into_response(),
        // Never return a serialization diagnostic; it can contain user input.
        Err(_) => (StatusCode::BAD_REQUEST, r#"{"error":"请求失败"}"#).into_response(),
    };
    response.extensions_mut().insert(streams::Buffered);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub fn public_error(error: PublicError) -> Response {
    legacy(error.into())
}

pub(crate) async fn missing(uri: Uri) -> Response {
    if uri.path() == "/api" || uri.path().starts_with("/api/") {
        errors::api(CoreError::NotFound)
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

pub fn router(registry: &[&[Route]], state: AppState) -> Router {
    with_request_ids(
        routes(registry, &state)
            .method_not_allowed_fallback(missing)
            .fallback(missing),
    )
}

fn bounded_methods(route: Route, state: &AppState) -> MethodRouter<AppState> {
    (route.methods)().layer(middleware::from_fn_with_state(
        (route, state.clone()),
        bounded,
    ))
}

pub(crate) fn routes(registry: &[&[Route]], state: &AppState) -> Router {
    let entries = registry.iter().flat_map(|routes| routes.iter().copied());
    // Axum resolves a static path before it tests the method. W also allows
    // an action name to be a real resource ID. Only a method miss may fall
    // through, never a handler's rejection or 404.
    let mut items = std::collections::HashMap::new();
    if crate::OWNER == jobs::Owner::Workspace {
        for route in entries.clone() {
            if let Some((prefix, segment)) = route.path.rsplit_once('/')
                && !prefix.contains('{')
                && segment.starts_with('{')
                && !segment.starts_with("{*")
                && segment.ends_with('}')
            {
                items.insert(prefix, route);
            }
        }
    }
    let mut app = Router::new();
    for route in entries {
        let mut methods = bounded_methods(route, state);
        if !route.path.contains('{')
            && let Some((prefix, _)) = route.path.rsplit_once('/')
            && let Some(&item) = items.get(prefix)
        {
            let fallback = Router::new()
                .route(item.path, bounded_methods(item, state))
                .method_not_allowed_fallback(missing)
                .with_state(state.clone());
            // This is a fresh match on the original URI, not a nested path.
            // Keep the query, signed headers, request ID and untouched body.
            let retry = axum::routing::any_service::<_, ()>(fallback).layer(
                middleware::map_request(|mut req: Request| async move {
                    req.extensions_mut().remove::<axum::extract::MatchedPath>();
                    req
                }),
            );
            methods = methods.fallback_service(retry);
        }
        app = app.route(route.path, methods);
    }
    app.with_state(state.clone())
}

pub(crate) fn with_request_ids(app: Router) -> Router {
    app.layer(middleware::from_fn(request_id))
}

async fn request_id(mut request: Request, next: Next) -> Response {
    let id = Uuid::new_v4();
    request.extensions_mut().insert(RequestId(id));
    request.headers_mut().remove("x-request-id");
    let mut response = next.run(request).await;
    let RequestId(id) = response.extensions_mut().remove().unwrap_or(RequestId(id));
    if let Ok(value) = HeaderValue::from_str(&id.to_string()) {
        response.headers_mut().insert("x-request-id", value);
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn bounded(
    State((route, state)): State<(Route, AppState)>,
    request: Request,
    next: Next,
) -> Response {
    let call = Call {
        deadline: Instant::now() + route.timeout.initial(),
        cancel: state.shutdown.child_token(),
    };
    let guard = call.cancel.clone().drop_guard();
    let mut verified_id = None;
    let mut response = match timeout_at(
        call.deadline,
        dispatch(route, &state, &call, request, next, &mut verified_id),
    )
    .await
    {
        Ok(Ok(mut response)) => {
            if let Some(error) = response.extensions_mut().remove::<CoreError>() {
                (route.render)(error)
            } else {
                guard.disarm();
                streams::watch_body(
                    response,
                    StreamContext::for_state(call.cancel, &state, None),
                )
            }
        }
        Ok(Err(error)) => (route.render)(error),
        Err(_) => (route.render)(CoreError::Timeout),
    };
    if let Some(id) = verified_id {
        response.extensions_mut().insert(id);
    }
    response
}

fn media_type(headers: &axum::http::HeaderMap, expected: &[u8]) -> bool {
    headers.get(header::CONTENT_TYPE).is_some_and(|v| {
        v.as_bytes()
            .split(|b| *b == b';')
            .next()
            .is_some_and(|mime| mime.trim_ascii().eq_ignore_ascii_case(expected))
    })
}

async fn dispatch(
    route: Route,
    state: &AppState,
    call: &Call,
    request: Request,
    next: Next,
    verified_id: &mut Option<RequestId>,
) -> core_domain::Result<Response> {
    use axum::http::Method;
    let (mut parts, body) = request.into_parts();
    let id = RouteId(route.path);
    let mutating = !matches!(parts.method, Method::GET | Method::HEAD);
    let context = if matches!(route.access, Access::Public) {
        None
    } else {
        let ctx = state.authorize(id, &parts, call).await?;
        if crate::OWNER == jobs::Owner::Workspace {
            let trusted = RequestId(ctx.request_id());
            parts.extensions.insert(trusted);
            *verified_id = Some(trusted);
        }
        Some(ctx)
    };
    // Check the actual URI before route-specific errors, service gates, or
    // write claims. This includes HEAD, upgrades and streaming downloads.
    let body = if crate::OWNER == jobs::Owner::Workspace
        && let Some(ctx) = context.as_ref()
    {
        match finance::admit(state, ctx, &parts, body, route.limit).await {
            Ok(body) => body,
            Err(err) => return Ok(errors::api(err)),
        }
    } else {
        body
    };
    if mutating && let Some(policy) = route.csrf {
        let cross_site = parts
            .headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"));
        let json = media_type(&parts.headers, b"application/json");
        if cross_site || (matches!(policy, Csrf::Json(_)) && !json) {
            let (Csrf::Json(message) | Csrf::SameSite(message)) = policy;
            return Err(CoreError::Legacy {
                status: 403,
                message: message.into(),
                code: None,
            });
        }
    }
    if let Some(domain) = state.unavailable(&parts.method, route.path) {
        // Route-specific renderers (e.g. GitHub hooks) can collapse
        // unrelated failures to 400. Missing dependencies always use 503.
        return Ok(errors::api(CoreError::Legacy {
            status: 503,
            message: format!("{domain} 服务不可用").into(),
            code: Some("domain_unavailable"),
        }));
    }
    if let Some(ctx) = context {
        if matches!(route.access, Access::Write)
            || (matches!(route.access, Access::Protected)
                && mutating
                && parts.method != Method::OPTIONS)
        {
            parts
                .extensions
                .insert(ctx.claim(state.store()?, call).await?);
        }
        parts.extensions.insert(ctx);
    }
    if route.timeout == Timeout::Stream {
        let drain = parts.extensions.remove::<Drain>();
        parts
            .extensions
            .insert(StreamContext::for_state(call.cancel.clone(), state, drain));
    } else {
        parts.extensions.insert(call.clone());
    }
    parts.extensions.insert(id);
    parts.extensions.insert(extract::BodyLimit(route.limit));
    // Enforce the same cap for streaming proxies and buffered extractors.
    // Limited checks each frame lazily, without polling the body here.
    let body = Body::new(http_body_util::Limited::new(body, route.limit));
    Ok(next.run(Request::from_parts(parts, body)).await)
}

pub fn listen_addr(variable: &'static str, default_port: u16) -> io::Result<std::net::SocketAddr> {
    parse_addr(variable, default_port, std::env::var(variable))
}

fn parse_addr(
    variable: &'static str,
    default_port: u16,
    configured: Result<String, std::env::VarError>,
) -> io::Result<std::net::SocketAddr> {
    match configured {
        Ok(addr) => addr
            .parse()
            .map_err(|_| io::Error::other(format!("invalid {variable}"))),
        Err(std::env::VarError::NotPresent) => Ok(([127, 0, 0, 1], default_port).into()),
        Err(_) => Err(io::Error::other(format!("invalid {variable}"))),
    }
}

#[cfg(not(unix))]
pub async fn local_listener(
    variable: &'static str,
    port: u16,
) -> io::Result<tokio::net::TcpListener> {
    let addr = listen_addr(variable, port)?;
    bind_loopback(addr).await
}

#[cfg(not(unix))]
async fn bind_loopback(addr: std::net::SocketAddr) -> io::Result<tokio::net::TcpListener> {
    if !addr.ip().is_loopback() {
        return Err(io::Error::other(
            "private listener requires a loopback address",
        ));
    }
    tokio::net::TcpListener::bind(addr).await
}

pub async fn serve<L>(listener: L, router: Router, shutdown: CancellationToken) -> io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: std::fmt::Debug,
{
    let (sender, drain) = tokio::sync::mpsc::channel(1);
    let router = router.layer(axum::Extension(Drain { _sender: sender }));
    let server = axum::serve(listener, router.into_make_service())
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future();
    drain_server(server, drain, shutdown).await
}

/// G needs the real peer before it can trust any proxy header.
pub async fn serve_tcp(
    listener: tokio::net::TcpListener,
    router: Router,
    shutdown: CancellationToken,
) -> io::Result<()> {
    let (sender, drain) = tokio::sync::mpsc::channel(1);
    let router = router.layer(axum::Extension(Drain { _sender: sender }));
    let server = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
    .into_future();
    drain_server(server, drain, shutdown).await
}

async fn drain_server(
    server: impl Future<Output = io::Result<()>>,
    mut drain: tokio::sync::mpsc::Receiver<()>,
    shutdown: CancellationToken,
) -> io::Result<()> {
    tokio::pin!(server);
    let completed = tokio::select! {
        result = &mut server => Some(result),
        result = stop_signal() => { result?; None },
        () = shutdown.cancelled() => None,
    };
    shutdown.cancel();
    drain_until_timeout(async {
        match completed {
            Some(result) => result?,
            None => server.await?,
        }
        drain.recv().await;
        Ok(())
    })
    .await
}

async fn drain_until_timeout(work: impl Future<Output = io::Result<()>>) -> io::Result<()> {
    match timeout(DRAIN_TIMEOUT, work).await {
        Ok(result) => result,
        Err(_) => {
            eprintln!(
                "WARN: HTTP shutdown drain timed out after {}s",
                DRAIN_TIMEOUT.as_secs()
            );
            Ok(())
        }
    }
}

async fn stop_signal() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = term.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

#[cfg(test)]
mod tests;
