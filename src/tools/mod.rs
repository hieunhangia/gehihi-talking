pub mod web_search;

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::config::AppConfig;
use crate::gemini::protocol::{
    FunctionBehavior, FunctionCall, FunctionDeclaration, FunctionResponseScheduling, ThinkingLevel,
};
use crate::tavily::TavilyClient;
use crate::tools::web_search::WebSearchTool;

/// Boxed future returned by asynchronous [`Tool`] operations.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const DEFAULT_TOOL_BUSY_STATUS_TEXT: &str = "Đang xử lý yêu cầu...";
pub const DEFAULT_TOOL_ERROR_NOTICE_TEXT: &str =
    "Lúc này chưa thực hiện được thao tác này, trợ lý vẫn sẽ trả lời bạn.";

/// Result returned by [`Tool::execute`], separating the JSON payload sent to
/// Gemini from whether a calm user-facing failure notice should be emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub response: Value,
    pub failed: bool,
}

impl ToolOutcome {
    /// Construct a successful tool execution outcome.
    pub fn ok(response: Value) -> Self {
        Self {
            response,
            failed: false,
        }
    }

    /// Construct a failed tool execution outcome carrying `{ "error": message }`.
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            response: json!({ "error": message.into() }),
            failed: true,
        }
    }
}

/// Contract implemented by every AI-callable tool registered in [`ToolRegistry`].
pub trait Tool: Send + Sync {
    /// Unique tool name used in Gemini `functionDeclarations` and `toolCall` dispatch.
    fn name(&self) -> &'static str;

    /// Gemini function declaration schema describing this tool and its arguments.
    fn declaration(&self) -> FunctionDeclaration;

    /// Optional guidance appended to Gemini's system instruction when this tool is enabled.
    fn system_instruction(&self) -> Option<&str> {
        None
    }

    /// Short, calm Vietnamese status text shown while this tool is running.
    fn busy_status_text(&self) -> &str {
        DEFAULT_TOOL_BUSY_STATUS_TEXT
    }

    /// Calm Vietnamese notice shown if this tool returns a failed [`ToolOutcome`].
    fn error_notice_text(&self) -> &str {
        DEFAULT_TOOL_ERROR_NOTICE_TEXT
    }

    /// Scheduling policy used for non-blocking tool responses in Fast mode
    /// (ignored automatically when background thinking is enabled).
    fn non_blocking_scheduling(&self) -> FunctionResponseScheduling {
        FunctionResponseScheduling::WhenIdle
    }

    /// Execute the tool for a Gemini function call and return a [`ToolOutcome`].
    fn execute<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, ToolOutcome>;
}

/// Centralized registry owning all AI-callable tools, their Gemini declarations,
/// system-prompt guidance, and runtime call dispatch.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    ordered: Vec<Arc<dyn Tool>>,
    by_name: HashMap<&'static str, Arc<dyn Tool>>,
}

impl fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.names())
            .finish()
    }
}

impl ToolRegistry {
    /// Build an empty [`ToolRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Centralized registration of all AI-callable tools enabled by [`AppConfig`].
    ///
    /// Register every new AI tool here so its Gemini declaration, system-prompt
    /// guidance, availability checks, and runtime execution stay wired from one place.
    pub fn from_config(config: &AppConfig) -> Result<Self> {
        let mut registry = Self::new();

        if let Some(api_key) = config.tavily_api_key.as_deref() {
            let tavily = TavilyClient::new(api_key, &config.tavily_api_url)?;
            registry.register(WebSearchTool::new(tavily))?;
        }

        Ok(registry)
    }

    /// Register a tool in deterministic declaration order.
    pub fn register<T: Tool + 'static>(&mut self, tool: T) -> Result<()> {
        self.register_arc(Arc::new(tool))
    }

    /// Register a pre-wrapped tool instance in deterministic declaration order.
    pub fn register_arc(&mut self, tool: Arc<dyn Tool>) -> Result<()> {
        let name = tool.name();
        if name.trim().is_empty() {
            bail!("Tool name must not be empty");
        }
        if self.by_name.contains_key(name) {
            bail!("Duplicate tool registration for '{name}'");
        }

        self.ordered.push(Arc::clone(&tool));
        self.by_name.insert(name, tool);
        Ok(())
    }

    /// Return whether no tools are currently registered.
    pub fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    /// Return the number of registered tools.
    pub fn len(&self) -> usize {
        self.ordered.len()
    }

    /// Check whether a tool with `name` is registered and enabled.
    pub fn contains(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// Return all registered tool names in deterministic order.
    pub fn names(&self) -> Vec<&'static str> {
        self.ordered.iter().map(|tool| tool.name()).collect()
    }

    /// Build Gemini `functionDeclarations` for all enabled tools.
    pub fn declarations(&self) -> Vec<FunctionDeclaration> {
        self.ordered.iter().map(|tool| tool.declaration()).collect()
    }

    /// Collect optional system-instruction guidance snippets for all enabled tools.
    pub fn system_instructions(&self) -> Vec<&str> {
        self.ordered
            .iter()
            .filter_map(|tool| tool.system_instruction())
            .collect()
    }

    /// Return the busy status text for `name`, falling back to [`DEFAULT_TOOL_BUSY_STATUS_TEXT`].
    pub fn busy_status_text(&self, name: &str) -> &str {
        self.by_name
            .get(name)
            .map_or(DEFAULT_TOOL_BUSY_STATUS_TEXT, |tool| {
                tool.busy_status_text()
            })
    }

    /// Return the calm error notice text for `name`, falling back to [`DEFAULT_TOOL_ERROR_NOTICE_TEXT`].
    pub fn error_notice_text(&self, name: &str) -> &str {
        self.by_name
            .get(name)
            .map_or(DEFAULT_TOOL_ERROR_NOTICE_TEXT, |tool| {
                tool.error_notice_text()
            })
    }

    /// Resolve the Gemini `FunctionResponseScheduling` policy for `name` given `thinking_level`.
    pub fn resolve_scheduling(
        &self,
        name: &str,
        thinking_level: Option<ThinkingLevel>,
    ) -> Option<FunctionResponseScheduling> {
        if thinking_level.is_some_and(ThinkingLevel::is_background_thinking) {
            return None;
        }

        let tool = self.by_name.get(name)?;
        if tool.declaration().behavior == Some(FunctionBehavior::NonBlocking) {
            Some(tool.non_blocking_scheduling())
        } else {
            None
        }
    }

    /// Dispatch and execute a single Gemini [`FunctionCall`].
    pub async fn execute(&self, call: &FunctionCall) -> ToolOutcome {
        let Some(tool) = self.by_name.get(call.name.as_str()) else {
            return ToolOutcome {
                response: json!({ "error": "Unsupported tool" }),
                failed: false,
            };
        };

        tool.execute(&call.args).await
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use serde_json::json;

    use super::*;
    use crate::tools::web_search::WEB_SEARCH_TOOL_NAME;

    struct DummyTool {
        name: &'static str,
        instruction: Option<&'static str>,
        behavior: Option<FunctionBehavior>,
        busy_text: Option<&'static str>,
        error_text: Option<&'static str>,
    }

    impl DummyTool {
        fn simple(name: &'static str, instruction: Option<&'static str>) -> Self {
            Self {
                name,
                instruction,
                behavior: None,
                busy_text: None,
                error_text: None,
            }
        }
    }

    impl Tool for DummyTool {
        fn name(&self) -> &'static str {
            self.name
        }

        fn declaration(&self) -> FunctionDeclaration {
            FunctionDeclaration {
                name: self.name.to_string(),
                description: format!("Description for {}", self.name),
                parameters: json!({
                    "type": "OBJECT",
                    "properties": {}
                }),
                behavior: self.behavior,
            }
        }

        fn system_instruction(&self) -> Option<&str> {
            self.instruction
        }

        fn busy_status_text(&self) -> &str {
            self.busy_text.unwrap_or(DEFAULT_TOOL_BUSY_STATUS_TEXT)
        }

        fn error_notice_text(&self) -> &str {
            self.error_text.unwrap_or(DEFAULT_TOOL_ERROR_NOTICE_TEXT)
        }

        fn execute<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, ToolOutcome> {
            Box::pin(async move {
                ToolOutcome::ok(json!({
                    "tool": self.name,
                    "args": args,
                }))
            })
        }
    }

    fn base_app_config(tavily_api_key: Option<&str>) -> AppConfig {
        AppConfig {
            gemini_api_key: "gemini-key".to_string(),
            gemini_model: "gemini-4-live".to_string(),
            gemini_voice: "Aoede".to_string(),
            gemini_ws_url: "wss://example.com/ws".to_string(),
            server_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000),
            tavily_api_key: tavily_api_key.map(ToOwned::to_owned),
            tavily_api_url: "https://api.tavily.com/search".to_string(),
            gemini_language_code: None,
            gemini_thinking_level: None,
            gemini_proactive_video: true,
            gemini_session_resumption: true,
            gemini_greet_on_connect: true,
        }
    }

    #[test]
    fn from_config_registers_web_search_only_when_tavily_configured() {
        let disabled = ToolRegistry::from_config(&base_app_config(None))
            .expect("registry without tavily should succeed");
        assert!(disabled.is_empty());
        assert_eq!(disabled.len(), 0);
        assert!(!disabled.contains(WEB_SEARCH_TOOL_NAME));
        assert!(disabled.declarations().is_empty());
        assert!(disabled.system_instructions().is_empty());

        let enabled = ToolRegistry::from_config(&base_app_config(Some("tvly-key")))
            .expect("registry with tavily should succeed");
        assert!(!enabled.is_empty());
        assert_eq!(enabled.len(), 1);
        assert!(enabled.contains(WEB_SEARCH_TOOL_NAME));
        assert_eq!(enabled.names(), vec![WEB_SEARCH_TOOL_NAME]);
        assert_eq!(enabled.declarations().len(), 1);
        assert_eq!(enabled.declarations()[0].name, WEB_SEARCH_TOOL_NAME);
        assert_eq!(enabled.system_instructions().len(), 1);
    }

    #[test]
    fn register_preserves_order_and_rejects_empty_or_duplicate_names() {
        let mut registry = ToolRegistry::new();
        registry
            .register(DummyTool::simple("alpha", Some("Use alpha")))
            .expect("alpha");
        registry
            .register(DummyTool::simple("beta", None))
            .expect("beta");

        assert_eq!(registry.names(), vec!["alpha", "beta"]);
        assert_eq!(
            registry
                .declarations()
                .into_iter()
                .map(|d| d.name)
                .collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );
        assert_eq!(registry.system_instructions(), vec!["Use alpha"]);

        let dup_err = registry
            .register(DummyTool::simple("alpha", None))
            .expect_err("duplicate tool name should fail");
        assert!(dup_err.to_string().contains("Duplicate"));

        let blank_err = registry
            .register(DummyTool::simple("   ", None))
            .expect_err("blank tool name should fail");
        assert!(blank_err.to_string().contains("empty"));
    }

    #[tokio::test]
    async fn execute_dispatches_to_registered_tool_and_handles_unknown_tool() {
        let mut registry = ToolRegistry::new();
        registry
            .register(DummyTool::simple("echo_tool", None))
            .expect("register echo_tool");

        let call = FunctionCall {
            id: Some("call-1".to_string()),
            name: "echo_tool".to_string(),
            args: json!({ "hello": "world" }),
        };

        let result = registry.execute(&call).await;
        assert_eq!(
            result,
            ToolOutcome::ok(json!({
                "tool": "echo_tool",
                "args": { "hello": "world" }
            }))
        );

        let unknown_call = FunctionCall {
            id: Some("call-2".to_string()),
            name: "missing_tool".to_string(),
            args: json!({}),
        };
        let unknown_result = registry.execute(&unknown_call).await;
        assert_eq!(
            unknown_result,
            ToolOutcome {
                response: json!({ "error": "Unsupported tool" }),
                failed: false,
            }
        );
    }

    #[test]
    fn copy_accessors_and_resolve_scheduling_respect_behavior_and_thinking_level() {
        let mut registry = ToolRegistry::new();
        registry
            .register(DummyTool {
                name: "blocking_tool",
                instruction: None,
                behavior: None,
                busy_text: Some("Đang kiểm tra..."),
                error_text: Some("Không kiểm tra được."),
            })
            .expect("register blocking_tool");
        registry
            .register(DummyTool {
                name: "async_tool",
                instruction: None,
                behavior: Some(FunctionBehavior::NonBlocking),
                busy_text: None,
                error_text: None,
            })
            .expect("register async_tool");

        assert_eq!(
            registry.busy_status_text("blocking_tool"),
            "Đang kiểm tra..."
        );
        assert_eq!(
            registry.error_notice_text("blocking_tool"),
            "Không kiểm tra được."
        );
        assert_eq!(
            registry.busy_status_text("async_tool"),
            DEFAULT_TOOL_BUSY_STATUS_TEXT
        );
        assert_eq!(
            registry.error_notice_text("async_tool"),
            DEFAULT_TOOL_ERROR_NOTICE_TEXT
        );
        assert_eq!(
            registry.busy_status_text("unknown"),
            DEFAULT_TOOL_BUSY_STATUS_TEXT
        );
        assert_eq!(
            registry.error_notice_text("unknown"),
            DEFAULT_TOOL_ERROR_NOTICE_TEXT
        );

        // Fast mode (None or Minimal): NonBlocking uses WhenIdle, blocking uses None.
        assert_eq!(
            registry.resolve_scheduling("async_tool", None),
            Some(FunctionResponseScheduling::WhenIdle)
        );
        assert_eq!(
            registry.resolve_scheduling("async_tool", Some(ThinkingLevel::Minimal)),
            Some(FunctionResponseScheduling::WhenIdle)
        );
        assert_eq!(registry.resolve_scheduling("blocking_tool", None), None);
        assert_eq!(registry.resolve_scheduling("unknown", None), None);

        // Deep Thinking mode (Low/Medium/High): scheduling is always None.
        assert_eq!(
            registry.resolve_scheduling("async_tool", Some(ThinkingLevel::Low)),
            None
        );
        assert_eq!(
            registry.resolve_scheduling("async_tool", Some(ThinkingLevel::Medium)),
            None
        );
        assert_eq!(
            registry.resolve_scheduling("async_tool", Some(ThinkingLevel::High)),
            None
        );
    }
}
