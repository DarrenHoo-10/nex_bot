#[tokio::main]
async fn main() -> std::io::Result<()> {
    core_service::compose::start().await
}
