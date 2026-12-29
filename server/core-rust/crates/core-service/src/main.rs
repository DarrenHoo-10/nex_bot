#[cfg(not(feature = "site"))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::other(
        "controller admission is not configured",
    ))
}

#[cfg(feature = "site")]
#[tokio::main]
async fn main() -> std::io::Result<()> {
    core_service::compose::start().await
}
