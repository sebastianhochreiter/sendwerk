use sendwerk_api::{chunk_store, serve};
use sendwerk_db::Store;
use std::path::Path;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    init_logging();

    let address = std::env::var("SENDWERK_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let database = std::env::var("SENDWERK_DB").unwrap_or_else(|_| "data/transfers.db".to_string());
    if let Some(parent) = Path::new(&database).parent() {
        std::fs::create_dir_all(parent)?;
    }

    let store = chunk_store().await?;
    let db = Arc::new(Store::open(&database).map_err(|e| std::io::Error::other(e.to_string()))?);

    serve(store, db, &address).await
}

#[cfg(not(feature = "advanced-logging"))]
fn init_logging() {
    use tracing_subscriber::filter::Targets;
    use tracing_subscriber::prelude::*;

    let targets = std::env::var("RUST_LOG")
        .ok()
        .and_then(|value| value.parse::<Targets>().ok())
        .unwrap_or_else(|| {
            Targets::new()
                .with_default(tracing::Level::INFO)
                .with_target("sendwerk_api", tracing::Level::DEBUG)
        });
    tracing_subscriber::registry()
        .with(targets)
        .with(tracing_subscriber::fmt::layer())
        .init();
}

#[cfg(feature = "advanced-logging")]
fn init_logging() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sendwerk_api=debug".into()),
        )
        .init();
}
