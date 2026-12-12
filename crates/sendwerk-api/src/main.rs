use sendwerk_api::{filesystem_store, serve};
use sendwerk_db::Store;
use std::path::Path;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sendwerk_api=debug".into()),
        )
        .init();

    let address = std::env::var("SENDWERK_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let database = std::env::var("SENDWERK_DB").unwrap_or_else(|_| "data/sendwerk.sqlite".to_string());
    if let Some(parent) = Path::new(&database).parent() {
        std::fs::create_dir_all(parent)?;
    }

    let store = filesystem_store().await?;
    let transfers = Arc::new(
        Store::open(&database).map_err(|e| std::io::Error::other(e.to_string()))?,
    );

    serve(store, transfers, &address).await
}
