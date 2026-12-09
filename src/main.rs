mod config;

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio::net::TcpListener;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

use crate::config::AppConfig;

pub struct AppState {
    pub config: AppConfig,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    model: String,
    voice: String,
}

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

    let state = Arc::new(AppState { config });
    let app = build_router(state);

    let listener = TcpListener::bind(listen_addr)
        .await
        .with_context(|| format!("Failed to bind TCP listener on {listen_addr}"))?;

    tracing::info!("Listening on http://{listen_addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("Server error")?;

    Ok(())
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .fallback_service(ServeDir::new("static"))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn health_handler(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        model: state.config.gemini_model.clone(),
        voice: state.config.gemini_voice.clone(),
    })
}

async fn shutdown_signal() {
    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::error!("Failed to install Ctrl+C handler: {err}");
    }
    tracing::info!("Shutdown signal received, stopping server");
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;

    #[tokio::test]
    async fn health_endpoint_returns_ok_without_leaking_api_key() {
        let secret_key = "super-secret-gemini-key-should-not-leak";
        let config = AppConfig {
            gemini_api_key: secret_key.to_string(),
            gemini_model: "gemini-4-live".to_string(),
            gemini_voice: "Aoede".to_string(),
            server_addr: "127.0.0.1:0".parse().unwrap(),
            system_instruction: "Be helpful.".to_string(),
        };

        let state = Arc::new(AppState { config });
        let app = build_router(state);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("get local addr");

        let server_handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve app");
        });

        let mut stream = TcpStream::connect(addr)
            .await
            .expect("connect to test server");
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .expect("send HTTP request");

        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .expect("read HTTP response");

        server_handle.abort();

        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "expected HTTP 200 OK, got:\n{response}"
        );
        assert!(
            response.contains(r#""status":"ok""#),
            "expected status ok in body, got:\n{response}"
        );
        assert!(
            response.contains(r#""model":"gemini-4-live""#),
            "expected model in body, got:\n{response}"
        );
        assert!(
            response.contains(r#""voice":"Aoede""#),
            "expected voice in body, got:\n{response}"
        );
        assert!(
            !response.contains(secret_key),
            "response must not leak API key"
        );
    }
}
