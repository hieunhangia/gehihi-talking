use std::sync::Arc;

use anyhow::{Context, Result};
use axum::serve::ListenerExt;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use gehihi_talking::config::AppConfig;
use gehihi_talking::{AppState, build_router};

#[tokio::main]
async fn main() -> Result<()> {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,gehihi_talking=debug"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let config = AppConfig::from_env().context("Failed to load application configuration")?;
    let listen_addr = config.server_addr;

    tracing::debug!(?config, "Loaded configuration");

    let state = Arc::new(AppState::new(config).context("Failed to initialize application state")?);
    let app = build_router(state);

    let listener = TcpListener::bind(listen_addr)
        .await
        .with_context(|| format!("Failed to bind TCP listener on {listen_addr}"))?
        .tap_io(|tcp_stream| {
            let _ = tcp_stream.set_nodelay(true);
        });

    tracing::info!("Listening on http://{listen_addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("Server error")?;

    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::error!("Failed to install SIGTERM handler: {err}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            if let Err(err) = result {
                tracing::error!("Failed to install Ctrl+C handler: {err}");
            }
            tracing::info!("Ctrl+C received, stopping server");
        }
        _ = terminate => {
            tracing::info!("SIGTERM received, stopping server");
        }
    }
}
