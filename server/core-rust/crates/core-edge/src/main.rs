#[tokio::main]
async fn main() -> std::io::Result<()> {
    core_edge::compose::start().await
}
