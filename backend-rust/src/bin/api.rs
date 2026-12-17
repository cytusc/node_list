use node_explorer_backend::api::{ApiConfig, serve};

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("--hash-password") {
        let mut password = String::new();
        let read = std::io::stdin().read_line(&mut password);
        let password = password.trim_end_matches(['\r', '\n']);
        if read.is_err() || !(12..=72).contains(&password.len()) {
            eprintln!("Password must contain 12 to 72 UTF-8 bytes");
            std::process::exit(1);
        }
        match bcrypt::hash(password, bcrypt::DEFAULT_COST) {
            Ok(hash) => println!("{hash}"),
            Err(_) => {
                eprintln!("Password hash creation failed");
                std::process::exit(1);
            }
        }
        return;
    }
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
