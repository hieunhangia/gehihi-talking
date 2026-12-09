pub mod config;
pub mod gemini;
pub mod tavily;
pub mod ws;

use std::sync::Arc;

use anyhow::Result;
use axum::extract::State;
use axum::http::{HeaderValue, header};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::config::AppConfig;
use crate::tavily::TavilyClient;

const AVAILABLE_VOICES: &[&str] = &[
    "Aoede", "Charon", "Fenrir", "Kore", "Puck", "Leda", "Orus", "Zephyr",
];

pub struct AppState {
    pub config: AppConfig,
    pub tavily: Option<TavilyClient>,
}

impl AppState {
    /// Build [`AppState`] from [`AppConfig`], initializing [`TavilyClient`] when configured.
    pub fn new(config: AppConfig) -> Result<Self> {
        let tavily = config
            .tavily_api_key
            .as_deref()
            .map(|key| TavilyClient::new(key, &config.tavily_api_url))
            .transpose()?;

        Ok(Self { config, tavily })
    }
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    model: String,
    voice: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigResponse {
    model: String,
    default_voice: String,
    default_system_instruction: String,
    web_search_available: bool,
    default_enable_web_search: bool,
    voices: &'static [&'static str],
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let static_assets = Router::new()
        .fallback_service(ServeDir::new("static"))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .layer(CompressionLayer::new().gzip(true));

    Router::new()
        .route("/health", get(health_handler))
        .route("/api/config", get(config_handler))
        .route("/ws", get(ws::ws_handler))
        .fallback_service(static_assets)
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

async fn config_handler(State(state): State<Arc<AppState>>) -> Json<ConfigResponse> {
    Json(ConfigResponse {
        model: state.config.gemini_model.clone(),
        default_voice: state.config.gemini_voice.clone(),
        default_system_instruction: state.config.system_instruction.clone(),
        web_search_available: state.config.web_search_available(),
        default_enable_web_search: state.config.default_web_search_enabled(),
        voices: AVAILABLE_VOICES,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    fn test_config(secret_key: &str, tavily_key: Option<&str>) -> AppConfig {
        AppConfig {
            gemini_api_key: secret_key.to_string(),
            gemini_model: "gemini-4-live".to_string(),
            gemini_voice: "Aoede".to_string(),
            gemini_ws_url: "wss://example.com/ws".to_string(),
            server_addr: "127.0.0.1:0".parse().unwrap(),
            system_instruction: "Be helpful.".to_string(),
            tavily_api_key: tavily_key.map(ToOwned::to_owned),
            tavily_api_url: "https://tavily.example.com/search".to_string(),
            enable_web_search: true,
        }
    }

    async fn send_http_get_bytes(
        app: Router,
        path: &str,
        extra_headers: &[(&str, &str)],
    ) -> Vec<u8> {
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
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        for (name, value) in extra_headers {
            req.push_str(&format!("{name}: {value}\r\n"));
        }
        req.push_str("\r\n");

        stream
            .write_all(req.as_bytes())
            .await
            .expect("send HTTP request");

        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("read HTTP response");

        server_handle.abort();
        response
    }

    async fn send_http_get(app: Router, path: &str) -> String {
        let bytes = send_http_get_bytes(app, path, &[]).await;
        String::from_utf8(bytes).expect("valid UTF-8 HTTP response")
    }

    fn decode_chunked_if_needed(headers_lower: &str, body: &[u8]) -> Vec<u8> {
        if !headers_lower.contains("transfer-encoding: chunked") {
            return body.to_vec();
        }

        let mut decoded = Vec::new();
        let mut cursor = body;
        loop {
            let line_end = cursor
                .windows(2)
                .position(|window| window == b"\r\n")
                .expect("valid chunked size line");
            let size_str = std::str::from_utf8(&cursor[..line_end])
                .expect("valid UTF-8 chunk size")
                .split(';')
                .next()
                .expect("chunk size before extension")
                .trim();
            let chunk_len = usize::from_str_radix(size_str, 16).expect("valid hex chunk size");
            cursor = &cursor[line_end + 2..];
            if chunk_len == 0 {
                break;
            }
            decoded.extend_from_slice(&cursor[..chunk_len]);
            cursor = &cursor[chunk_len + 2..];
        }
        decoded
    }
    fn split_http_response(response: &[u8]) -> (String, &[u8]) {
        let separator = b"\r\n\r\n";
        let pos = response
            .windows(separator.len())
            .position(|window| window == separator)
            .expect("HTTP response should have header/body separator");
        let headers = String::from_utf8(response[..pos].to_vec()).expect("valid UTF-8 headers");
        let body = &response[pos + separator.len()..];
        (headers, body)
    }

    #[tokio::test]
    async fn health_endpoint_returns_ok_without_leaking_api_key() {
        let secret_key = "super-secret-gemini-key-should-not-leak";
        let state = Arc::new(AppState::new(test_config(secret_key, None)).unwrap());
        let response = send_http_get(build_router(state), "/health").await;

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

    #[tokio::test]
    async fn api_config_returns_defaults_without_leaking_secrets_or_urls() {
        let secret_key = "super-secret-gemini-key-should-not-leak";
        let tavily_key = "tvly-secret-key-should-not-leak";
        let state = Arc::new(AppState::new(test_config(secret_key, Some(tavily_key))).unwrap());
        let response = send_http_get(build_router(state), "/api/config").await;

        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "expected HTTP 200 OK, got:\n{response}"
        );
        assert!(
            !response.contains(secret_key),
            "response must not leak Gemini API key"
        );
        assert!(
            !response.contains(tavily_key),
            "response must not leak Tavily API key"
        );
        assert!(
            !response.contains("wss://example.com/ws"),
            "response must not leak gemini_ws_url"
        );
        assert!(
            !response.contains("https://tavily.example.com/search"),
            "response must not leak tavily_api_url"
        );

        let body = response
            .split("\r\n\r\n")
            .nth(1)
            .expect("HTTP response should have a body");
        let json: Value = serde_json::from_str(body).expect("valid JSON body");

        assert_eq!(json["model"], "gemini-4-live");
        assert_eq!(json["defaultVoice"], "Aoede");
        assert_eq!(json["defaultSystemInstruction"], "Be helpful.");
        assert_eq!(json["webSearchAvailable"], true);
        assert_eq!(json["defaultEnableWebSearch"], true);
        assert!(json.get("defaultEnableGoogleSearch").is_none());
        assert_eq!(
            json["voices"],
            serde_json::json!([
                "Aoede", "Charon", "Fenrir", "Kore", "Puck", "Leda", "Orus", "Zephyr"
            ])
        );

        // When Tavily API key is absent, both availability and default should be false.
        let unavailable_state = Arc::new(AppState::new(test_config(secret_key, None)).unwrap());
        let unavailable_resp = send_http_get(build_router(unavailable_state), "/api/config").await;
        let unavailable_body = unavailable_resp
            .split("\r\n\r\n")
            .nth(1)
            .expect("HTTP response should have a body");
        let unavailable_json: Value = serde_json::from_str(unavailable_body).expect("valid JSON");
        assert_eq!(unavailable_json["webSearchAvailable"], false);
        assert_eq!(unavailable_json["defaultEnableWebSearch"], false);
    }

    #[tokio::test]
    async fn static_assets_have_no_cache_and_gzip_compression() {
        let state = Arc::new(AppState::new(test_config("secret", None)).unwrap());

        let uncompressed_raw =
            send_http_get_bytes(build_router(state.clone()), "/app.js", &[]).await;
        let (uncompressed_headers, uncompressed_body) = split_http_response(&uncompressed_raw);
        let uncompressed_headers_lower = uncompressed_headers.to_ascii_lowercase();

        assert!(
            uncompressed_headers.starts_with("HTTP/1.1 200 OK"),
            "expected HTTP 200 OK for /app.js, got:\n{uncompressed_headers}"
        );
        assert!(
            uncompressed_headers_lower.contains("cache-control: no-cache"),
            "expected cache-control: no-cache, got:\n{uncompressed_headers}"
        );
        assert!(
            !uncompressed_headers_lower.contains("content-encoding: gzip"),
            "did not expect gzip without Accept-Encoding, got:\n{uncompressed_headers}"
        );

        let compressed_raw = send_http_get_bytes(
            build_router(state.clone()),
            "/app.js",
            &[("Accept-Encoding", "gzip")],
        )
        .await;
        let (compressed_headers, compressed_body_raw) = split_http_response(&compressed_raw);
        let compressed_headers_lower = compressed_headers.to_ascii_lowercase();
        let compressed_body =
            decode_chunked_if_needed(&compressed_headers_lower, compressed_body_raw);

        assert!(
            compressed_headers.starts_with("HTTP/1.1 200 OK"),
            "expected HTTP 200 OK for gzipped /app.js, got:\n{compressed_headers}"
        );
        assert!(
            compressed_headers_lower.contains("cache-control: no-cache"),
            "expected cache-control: no-cache on gzipped response, got:\n{compressed_headers}"
        );
        assert!(
            compressed_headers_lower.contains("content-encoding: gzip"),
            "expected content-encoding: gzip, got:\n{compressed_headers}"
        );
        assert!(
            compressed_body.starts_with(&[0x1f, 0x8b]),
            "expected gzip magic header bytes"
        );
        assert!(
            compressed_body.len() < uncompressed_body.len(),
            "expected compressed body ({}) to be smaller than uncompressed ({})",
            compressed_body.len(),
            uncompressed_body.len()
        );

        // Verify /health is not affected by static asset cache-control or gzip layers.
        let health_raw = send_http_get_bytes(
            build_router(state),
            "/health",
            &[("Accept-Encoding", "gzip")],
        )
        .await;
        let (health_headers, _) = split_http_response(&health_raw);
        let health_headers_lower = health_headers.to_ascii_lowercase();
        assert!(health_headers.starts_with("HTTP/1.1 200 OK"));
        assert!(!health_headers_lower.contains("cache-control: no-cache"));
        assert!(!health_headers_lower.contains("content-encoding: gzip"));
    }
}
