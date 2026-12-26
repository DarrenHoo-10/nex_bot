use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::MethodRouter,
};
use core_domain::{CoreError, ports::Call};
use core_wire::public::{LegacyResponse, PublicError, RouteId};
use serde::Serialize;
use std::{error::Error, io, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

pub mod jobs;
mod state;
mod streams;
pub use state::{AppState, Config, RequestAuth};
pub use streams::{Drain, websocket};

#[derive(Clone, Copy)]
enum Access {
    Protected,
    Write,
    Public,
}

pub struct Route {
    path: &'static str,
    methods: fn() -> MethodRouter<AppState>,
    access: Access,
}
impl Route {
    pub const fn new(path: &'static str, methods: fn() -> MethodRouter<AppState>) -> Self {
        Self {
            path,
            methods,
            access: Access::Protected,
        }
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
        // The route layer supplies the template before rendering this error.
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

async fn missing(uri: Uri) -> Response {
    if uri.path().starts_with("/api/") {
        public_error(CoreError::NotFound.public(RouteId::UNKNOWN))
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

pub fn router(registry: &[&[Route]], state: AppState) -> Router {
    let mut app = Router::new();
    for route in registry.iter().flat_map(|routes| routes.iter()) {
        let id = RouteId(route.path);
        let methods = (route.methods)()
            .route_layer(DefaultBodyLimit::max(id.body_limit()))
            .route_layer(middleware::from_fn_with_state(
                (id, route.access, state.clone()),
                bounded,
            ));
        app = app.route(route.path, methods);
    }
    app.method_not_allowed_fallback(missing)
        .fallback(missing)
        .layer(middleware::from_fn(request_id))
        .with_state(state)
}

async fn request_id(mut request: Request, next: Next) -> Response {
    let id = Uuid::new_v4();
    let value = HeaderValue::from_str(&id.to_string());
    request.extensions_mut().insert(RequestId(id));
    request.headers_mut().remove("x-request-id");
    let mut response = next.run(request).await;
    if let Ok(value) = value {
        response.headers_mut().insert("x-request-id", value);
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn bounded(
    State((route, access, state)): State<(RouteId, Access, AppState)>,
    mut request: Request,
    next: Next,
) -> Response {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let cancel = state.shutdown.child_token();
    let guard = cancel.clone().drop_guard();
    let call = Call {
        deadline,
        cancel: cancel.clone(),
    };
    request.extensions_mut().insert(call.clone());
    request.extensions_mut().insert(route);
    // Limit acquisition of the initial response only. Never buffer, re-encode
    // or append an error to an already started upgrade, download or SSE stream.
    match timeout_at(
        deadline,
        dispatch(route, access, &state, &call, request, next),
    )
    .await
    {
        Ok(response) => {
            guard.disarm();
            streams::close_sse(response, cancel)
        }
        Err(_) => public_error(CoreError::Timeout.public(route)),
    }
}

fn oversized(route: RouteId) -> Response {
    if route.0.starts_with("/hooks/github/") {
        return legacy(LegacyResponse {
            status: 413,
            body: serde_json::json!({"accepted":false, "reason":"payload too large"}),
        });
    }
    public_error(CoreError::TooLarge.public(route))
}

async fn dispatch(
    route: RouteId,
    access: Access,
    state: &AppState,
    call: &Call,
    request: Request,
    next: Next,
) -> Response {
    let limit = route.body_limit();
    let (mut parts, body) = request.into_parts();
    if let Some(size) = parts.headers.get(header::CONTENT_LENGTH) {
        match size.to_str().ok().and_then(|s| s.parse::<u64>().ok()) {
            Some(n) if n > limit as u64 => return oversized(route),
            None => return public_error(CoreError::Invalid.public(route)),
            _ => {}
        }
    }
    // Also enforce the cap on chunked requests. Replay exactly the signed bytes.
    let bytes = match to_bytes(body, limit).await {
        Ok(bytes) => bytes,
        Err(error)
            if error
                .source()
                .is_some_and(|e| e.is::<http_body_util::LengthLimitError>()) =>
        {
            return oversized(route);
        }
        Err(_) => return public_error(CoreError::Invalid.public(route)),
    };
    if !matches!(access, Access::Public) {
        let ctx = match state.authorize(route, &parts, &bytes, call).await {
            Ok(ctx) => ctx,
            Err(error) => return public_error(error.public(route)),
        };
        if matches!(access, Access::Write)
            || !matches!(
                parts.method,
                axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
            )
        {
            let claim = async { ctx.claim(state.store()?, call).await };
            match claim.await {
                Ok(fence) => {
                    parts.extensions.insert(fence);
                }
                Err(error) => return public_error(error.public(route)),
            }
        }
        parts.extensions.insert(ctx);
    }
    let mut response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    if let Some(error) = response.extensions_mut().remove::<CoreError>() {
        return public_error(error.public(route));
    }
    // Axum extractor errors can echo request data. Only intentional legacy
    // responses keep their own code (including the CLI translation 422).
    if response.status().is_client_error() || response.status().is_server_error() {
        let plain = response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"text/plain"));
        if plain {
            return match response.status() {
                StatusCode::PAYLOAD_TOO_LARGE => oversized(route),
                status if status.is_server_error() => {
                    public_error(CoreError::Internal.public(route))
                }
                StatusCode::UNPROCESSABLE_ENTITY
                | StatusCode::UNSUPPORTED_MEDIA_TYPE
                | StatusCode::BAD_REQUEST => public_error(CoreError::Invalid.public(route)),
                _ => response,
            };
        }
    }
    response
}

pub async fn serve<L>(listener: L, router: Router, shutdown: CancellationToken) -> io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: std::fmt::Debug,
{
    let (sender, mut drain) = tokio::sync::mpsc::channel(1);
    let router = router.layer(axum::Extension(Drain(sender)));
    let server = axum::serve(listener, router.into_make_service())
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => { result?; shutdown.cancel(); return timeout(DRAIN_TIMEOUT,drain.recv()).await.map(|_|()).map_err(|_|io::ErrorKind::TimedOut.into()); },
        result = stop_signal() => result?,
        () = shutdown.cancelled() => {}
    }
    shutdown.cancel();
    timeout(DRAIN_TIMEOUT, async {
        server.await?;
        drain.recv().await;
        Ok(())
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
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
