#[tokio::main]
async fn main() -> anyhow::Result<()> {
    webui_identity::host::serve().await
}
