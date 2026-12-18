use radar_core::chain::ingestion::stream_logs;
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().init();
    let url =
        std::env::var("PUBLIC_RPC_WS").unwrap_or_else(|_| std::env::var("ALCHEMY_WS").unwrap());
    let factory: alloy::primitives::Address =
        "0x1f7d7550B1b028f7571E69A784071F0205FD2EfA".parse()?;
    let (tx, mut rx) = mpsc::channel(100);
    tokio::spawn(stream_logs(url, factory, tx));
    for _ in 0..3 {
        if let Some(log) = rx.recv().await {
            println!(
                "log: block={:?} topics={:?}",
                log.block_number,
                log.topics()
            );
        }
    }
    Ok(())
}
