#[cfg(not(feature = "local-compose"))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::other(
        "controller admission is not configured",
    ))
}

#[cfg(feature = "local-compose")]
#[tokio::main]
async fn main() -> std::io::Result<()> {
    core_service::compose::start().await
}
