use core_edge::{http, internal_router, router};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let public = TcpListener::bind(http::listen_addr("CORE_EDGE_ADDR", 8800)?).await?;
    #[cfg(unix)]
    let (private, _socket) = http::private_socket::bind("CORE_EDGE_INTERNAL_SOCKET").await?;
    #[cfg(not(unix))]
    let private = http::local_listener("CORE_EDGE_INTERNAL_ADDR", 8802).await?;

    let shutdown = CancellationToken::new();
    let state = http::AppState::locked(shutdown.clone());
    http::supervise(&state, async {
        tokio::try_join!(
            http::serve(public, router(state.clone()), shutdown.clone()),
            http::serve(private, internal_router(state.clone()), shutdown),
        )?;
        Ok(())
    })
    .await
}
