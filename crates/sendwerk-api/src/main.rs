use sendwerk_api::{filesystem_store, serve};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sendwerk_api=debug".into()),
        )
        .init();

    let address = std::env::var("SENDWERK_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let store = filesystem_store().await?;
    serve(store, &address).await
}
