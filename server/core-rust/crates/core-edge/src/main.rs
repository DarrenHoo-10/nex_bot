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
    // Supply distinct authenticators here: browser/API credentials outside,
    // signed service requests only inside. Share the same store and permit.
    let public_state = http::AppState::locked(shutdown.clone());
    let internal_state = http::AppState::locked(shutdown.clone());
    let listeners = serve_pair(
        shutdown.clone(),
        core_edge::domains::identity::serve_public(
            public,
            router(public_state.clone()),
            shutdown.clone(),
        ),
        http::serve(private, internal_router(internal_state), shutdown),
    );
    http::supervise(&public_state, listeners).await
}

async fn serve_pair(
    shutdown: CancellationToken,
    public: impl Future<Output = std::io::Result<()>>,
    private: impl Future<Output = std::io::Result<()>>,
) -> std::io::Result<()> {
    // Even an error before a listener enters graceful shutdown must wake its
    // peer. Keep polling both futures until both have drained.
    let (a, b) = tokio::join!(
        async {
            let result = public.await;
            shutdown.cancel();
            result
        },
        async {
            let result = private.await;
            shutdown.cancel();
            result
        },
    );
    a.and(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn listener_error_waits_for_peer_in_both_directions() {
        for public_fails in [false, true] {
            let shutdown = CancellationToken::new();
            let start = tokio::time::Instant::now();
            let fail = async { Err(std::io::Error::other("listener failed")) };
            let peer = async {
                shutdown.cancelled().await;
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                Ok(())
            };
            let result = if public_fails {
                serve_pair(shutdown.clone(), fail, peer).await
            } else {
                serve_pair(shutdown.clone(), peer, fail).await
            };
            assert!(result.is_err());
            assert_eq!(start.elapsed().as_secs(), 3);
        }
    }
}
