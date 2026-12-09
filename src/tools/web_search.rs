use serde_json::{Value, json};

use crate::gemini::protocol::{FunctionBehavior, FunctionDeclaration};
use crate::tavily::TavilyClient;
use crate::tools::{BoxFuture, Tool, ToolOutcome};

/// Name of the function-calling tool for live web search.
pub const WEB_SEARCH_TOOL_NAME: &str = "web_search";

const WEB_SEARCH_DESCRIPTION: &str = "Search the live web for real-time or up-to-date information (weather, news, dates, prices, events, schedules) or any factual question you are uncertain about or lack verified knowledge for. Always call this tool rather than guessing or refusing to check.";

const WEB_SEARCH_SYSTEM_INSTRUCTION: &str = "You have access to the non-blocking `web_search` tool. You MUST call `web_search` for any question requiring current or real-time information (weather, news, dates, prices, events, schedules) OR whenever you are uncertain or lack verified knowledge, rather than guessing or declining to check. Because `web_search` runs asynchronously in the background, briefly reassure the user in a natural, polite sentence while waiting (for example, letting them know you are checking right away) instead of going silent, then share the verified answer concisely in natural spoken language without reading raw URLs aloud.";

/// Live web-search tool backed by [`TavilyClient`].
pub struct WebSearchTool {
    client: TavilyClient,
}

impl WebSearchTool {
    /// Create a new [`WebSearchTool`] backed by `client`.
    pub fn new(client: TavilyClient) -> Self {
        Self { client }
    }
}

impl Tool for WebSearchTool {
    fn name(&self) -> &'static str {
        WEB_SEARCH_TOOL_NAME
    }

    fn declaration(&self) -> FunctionDeclaration {
        FunctionDeclaration {
            name: WEB_SEARCH_TOOL_NAME.to_string(),
            description: WEB_SEARCH_DESCRIPTION.to_string(),
            parameters: json!({
                "type": "OBJECT",
                "properties": {
                    "query": {
                        "type": "STRING",
                        "description": "A concise, specific search query including relevant location, entity, or date."
                    }
                },
                "required": ["query"]
            }),
            behavior: Some(FunctionBehavior::NonBlocking),
        }
    }

    fn system_instruction(&self) -> Option<&str> {
        Some(WEB_SEARCH_SYSTEM_INSTRUCTION)
    }

    fn busy_status_text(&self) -> &str {
        "Đang tra cứu thông tin..."
    }

    fn error_notice_text(&self) -> &str {
        "Lúc này chưa tra cứu thêm được thông tin, trợ lý vẫn sẽ trả lời bạn."
    }

    fn execute<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|q| !q.is_empty());

            let Some(query) = query else {
                return ToolOutcome::err("Missing or empty 'query' argument");
            };

            match self.client.search(query).await {
                Ok(res) => match serde_json::to_value(res) {
                    Ok(val) => ToolOutcome::ok(val),
                    Err(err) => {
                        ToolOutcome::err(format!("Failed to serialize search results: {err}"))
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "Tavily web search failed");
                    ToolOutcome::err(format!("Web search failed: {err}"))
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::*;

    async fn spawn_mock_tavily(
        status: StatusCode,
        body: Value,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route(
                "/search",
                post(
                    move |State((code, payload)): State<(StatusCode, Value)>| async move {
                        (code, Json(payload))
                    },
                ),
            )
            .with_state((status, body));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock tavily");
        let addr = listener.local_addr().expect("mock addr");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock tavily");
        });
        (format!("http://{addr}/search"), handle)
    }

    #[tokio::test]
    async fn execute_rejects_missing_or_blank_query_and_returns_failed_outcome() {
        let client = TavilyClient::new("tvly-key", "http://127.0.0.1:1/search").unwrap();
        let tool = WebSearchTool::new(client);

        let outcome = tool.execute(&json!({ "query": "   " })).await;
        assert!(outcome.failed);
        assert_eq!(
            outcome.response,
            json!({ "error": "Missing or empty 'query' argument" })
        );
    }

    #[tokio::test]
    async fn execute_returns_ok_outcome_on_success() {
        let (url, handle) = spawn_mock_tavily(
            StatusCode::OK,
            json!({
                "query": "weather in Hanoi",
                "answer": "Warm and sunny.",
                "results": []
            }),
        )
        .await;

        let client = TavilyClient::new("tvly-key", url).unwrap();
        let tool = WebSearchTool::new(client);

        let outcome = tool
            .execute(&json!({ "query": " weather in Hanoi " }))
            .await;
        assert!(!outcome.failed);
        assert_eq!(outcome.response["answer"], json!("Warm and sunny."));

        handle.abort();
    }

    #[tokio::test]
    async fn execute_returns_failed_outcome_on_upstream_failure() {
        let (url, handle) = spawn_mock_tavily(StatusCode::BAD_GATEWAY, json!({})).await;

        let client = TavilyClient::new("tvly-key", url).unwrap();
        let tool = WebSearchTool::new(client);

        let outcome = tool.execute(&json!({ "query": "latest news" })).await;
        assert!(outcome.failed);
        assert!(
            outcome.response["error"]
                .as_str()
                .unwrap()
                .contains("Web search failed")
        );

        handle.abort();
    }

    #[test]
    fn declaration_uses_non_blocking_behavior_and_has_vietnamese_copy() {
        let client = TavilyClient::new("tvly-key", "http://127.0.0.1:1/search").unwrap();
        let tool = WebSearchTool::new(client);
        let decl = tool.declaration();
        assert_eq!(decl.behavior, Some(FunctionBehavior::NonBlocking));
        assert_eq!(tool.busy_status_text(), "Đang tra cứu thông tin...");
        assert_eq!(
            tool.error_notice_text(),
            "Lúc này chưa tra cứu thêm được thông tin, trợ lý vẫn sẽ trả lời bạn."
        );
    }
}
