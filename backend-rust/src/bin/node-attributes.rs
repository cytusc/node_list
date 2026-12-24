fn init() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
}

#[tokio::main]
async fn main() {
    init();
    if std::env::args().any(|arg| arg == "-health") {
        let ok = node_explorer_backend::store::check_health("exit-attributes").await;
        std::process::exit(if ok { 0 } else { 1 });
    }
    if let Err(err) = node_explorer_backend::attributes::run().await {
        tracing::error!(error = %err, "node-attributes stopped");
        std::process::exit(1);
    }
}
