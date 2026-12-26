use core_service::{http, router};
use std::io;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> io::Result<()> {
    let shutdown = CancellationToken::new();
    #[cfg(unix)]
    let (listener, _socket) = http::private_socket::bind("CORE_SERVICE_SOCKET").await?;
    // Windows development only. The production listener is a private socket.
    #[cfg(not(unix))]
    let listener = http::local_listener("CORE_SERVICE_ADDR", 8801).await?;
    let state = http::AppState::locked(shutdown.clone());
    http::supervise(
        &state,
        http::serve(listener, router(state.clone()), shutdown),
    )
    .await
}
