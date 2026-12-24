use node_explorer_backend::api::{ApiConfig, serve};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let config = ApiConfig::from_env();
    if let Err(err) = serve(config).await {
        tracing::error!(error = %err, "api stopped");
        std::process::exit(1);
    }
}
