use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESULTS: usize = 4;
const MAX_CONTENT_CHARS: usize = 450;

/// A single web search result item returned by Tavily.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub title: String,
    pub url: String,
    pub content: String,
}

/// Structured web search response returned to the Gemini tool caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResponse {
    pub query: String,
    pub answer: Option<String>,
    pub results: Vec<SearchResultItem>,
}

#[derive(Debug, Deserialize)]
struct TavilyApiResponse {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    results: Vec<TavilyApiResultItem>,
}

#[derive(Debug, Deserialize)]
struct TavilyApiResultItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
}

/// Reusable, clonable HTTP client for the Tavily Search API.
#[derive(Clone)]
pub struct TavilyClient {
    http: Client,
    api_key: String,
    api_url: String,
}

impl fmt::Debug for TavilyClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TavilyClient")
            .field("api_key", &"[REDACTED]")
            .field("api_url", &self.api_url)
            .finish()
    }
}

impl TavilyClient {
    /// Create a new [`TavilyClient`] with a 10-second request timeout.
    pub fn new(api_key: impl Into<String>, api_url: impl Into<String>) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            bail!("Tavily API key must not be empty");
        }

        let api_url = api_url.into();
        if api_url.trim().is_empty() {
            bail!("Tavily API URL must not be empty");
        }

        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();

        let http = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("Failed to build Tavily HTTP client")?;

        Ok(Self {
            http,
            api_key,
            api_url,
        })
    }

    /// Execute a Tavily web search for `query` and return truncated results.
    pub async fn search(&self, query: &str) -> Result<WebSearchResponse> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            bail!("Search query must not be empty");
        }

        let body = json!({
            "query": trimmed,
            "search_depth": "basic",
            "topic": "general",
            "max_results": MAX_RESULTS,
            "include_answer": true,
        });

        let response = self
            .http
            .post(&self.api_url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .context("Failed to send Tavily search request")?;

        let status = response.status();
        if !status.is_success() {
            bail!("Tavily API returned HTTP status {status}");
        }

        let parsed: TavilyApiResponse = response
            .json()
            .await
            .context("Failed to parse Tavily API response JSON")?;

        let results = parsed
            .results
            .into_iter()
            .map(|item| SearchResultItem {
                title: item.title,
                url: item.url,
                content: truncate_at_char_boundary(&item.content, MAX_CONTENT_CHARS),
            })
            .collect();

        Ok(WebSearchResponse {
            query: parsed.query.unwrap_or_else(|| trimmed.to_string()),
            answer: parsed.answer,
            results,
        })
    }
}

fn truncate_at_char_boundary(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}...", text[..idx].trim_end()),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use axum::{Json, response::IntoResponse};
    use serde_json::Value;
    use tokio::net::TcpListener;

    use super::*;

    #[derive(Clone)]
    struct MockState {
        captured_auth: Arc<Mutex<Option<String>>>,
        captured_body: Arc<Mutex<Option<Value>>>,
        status: StatusCode,
        response_json: Value,
    }

    async fn mock_tavily_handler(
        State(state): State<MockState>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let auth = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        *state.captured_auth.lock().unwrap() = auth;
        *state.captured_body.lock().unwrap() = Some(body);
        (state.status, Json(state.response_json))
    }

    async fn spawn_mock_server(
        status: StatusCode,
        response_json: Value,
    ) -> (String, MockState, tokio::task::JoinHandle<()>) {
        let state = MockState {
            captured_auth: Arc::new(Mutex::new(None)),
            captured_body: Arc::new(Mutex::new(None)),
            status,
            response_json,
        };
        let app = Router::new()
            .route("/search", post(mock_tavily_handler))
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock tavily server");
        let addr = listener.local_addr().expect("local addr");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock tavily");
        });

        (format!("http://{addr}/search"), state, handle)
    }

    #[test]
    fn debug_redacts_api_key() {
        let client = TavilyClient::new("tvly-super-secret-999", "https://api.tavily.com/search")
            .expect("client should build");
        let debug_str = format!("{client:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains("tvly-super-secret-999"));
    }

    #[tokio::test]
    async fn search_rejects_blank_query() {
        let client = TavilyClient::new("tvly-key", "http://127.0.0.1:1/search")
            .expect("client should build");
        let err = client
            .search("   \n\t ")
            .await
            .expect_err("blank query should fail");
        assert!(format!("{err}").contains("empty"));
    }

    #[tokio::test]
    async fn search_sends_bearer_auth_and_parses_truncated_results() {
        let long_content = "á".repeat(500);
        let (url, state, handle) = spawn_mock_server(
            StatusCode::OK,
            json!({
                "query": "weather in Tokyo",
                "answer": "It is 22C and sunny in Tokyo.",
                "results": [
                    {
                        "title": "Tokyo Forecast",
                        "url": "https://example.com/tokyo",
                        "content": long_content
                    },
                    {
                        "title": "Short Result",
                        "url": "https://example.com/short",
                        "content": "Clear skies."
                    }
                ]
            }),
        )
        .await;

        let client = TavilyClient::new("tvly-test-key-123", url).expect("client should build");
        let res = client
            .search("  weather in Tokyo  ")
            .await
            .expect("search should succeed");

        assert_eq!(
            state.captured_auth.lock().unwrap().as_deref(),
            Some("Bearer tvly-test-key-123")
        );
        assert_eq!(
            *state.captured_body.lock().unwrap(),
            Some(json!({
                "query": "weather in Tokyo",
                "search_depth": "basic",
                "topic": "general",
                "max_results": 4,
                "include_answer": true,
            }))
        );

        assert_eq!(res.query, "weather in Tokyo");
        assert_eq!(res.answer.as_deref(), Some("It is 22C and sunny in Tokyo."));
        assert_eq!(res.results.len(), 2);
        assert!(res.results[0].content.ends_with("..."));
        assert_eq!(
            res.results[0].content.chars().count(),
            MAX_CONTENT_CHARS + 3
        );
        assert_eq!(res.results[1].content, "Clear skies.");

        handle.abort();
    }

    #[tokio::test]
    async fn search_returns_error_on_non_2xx_without_leaking_api_key() {
        let secret_key = "tvly-super-secret-do-not-leak";
        let (url, _state, handle) = spawn_mock_server(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "invalid api key" }),
        )
        .await;

        let client = TavilyClient::new(secret_key, url).expect("client should build");
        let err = client
            .search("latest news")
            .await
            .expect_err("non-2xx status should fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("401"));
        assert!(!msg.contains(secret_key));

        handle.abort();
    }
}
