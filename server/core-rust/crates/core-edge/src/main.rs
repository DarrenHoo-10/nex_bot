use core_edge::{http, router};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 8800)).await?;
    let shutdown = CancellationToken::new();
    http::serve(listener, router(shutdown.clone()), shutdown).await
}
