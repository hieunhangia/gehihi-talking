use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::{Context, Result};

const DEFAULT_GEMINI_MODEL: &str = "gemini-4-live";
const DEFAULT_GEMINI_VOICE: &str = "Aoede";
const DEFAULT_GEMINI_WS_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const DEFAULT_SERVER_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000);
const DEFAULT_SYSTEM_INSTRUCTION: &str = "Bạn là trợ lý giọng nói lịch sự, thân thiện. Khi nói tiếng Việt, hãy xưng \"tôi\" và gọi người dùng là \"bạn\" (nếu người dùng nói ngôn ngữ khác, hãy trả lời tự nhiên bằng ngôn ngữ đó). Trả lời ngắn gọn, rõ ràng và dễ nghe trong hội thoại: dùng câu ngắn, từ ngữ đời thường, tránh thuật ngữ chuyên môn, ký hiệu markdown, danh sách gạch đầu dòng hay đường link.";
const DEFAULT_TAVILY_API_URL: &str = "https://api.tavily.com/search";
const DEFAULT_ENABLE_WEB_SEARCH: bool = true;

#[derive(Clone)]
pub struct AppConfig {
    pub gemini_api_key: String,
    pub gemini_model: String,
    pub gemini_voice: String,
    pub gemini_ws_url: String,
    pub server_addr: SocketAddr,
    pub system_instruction: String,
    pub tavily_api_key: Option<String>,
    pub tavily_api_url: String,
    pub enable_web_search: bool,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_tavily_key = self.tavily_api_key.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("AppConfig")
            .field("gemini_api_key", &"[REDACTED]")
            .field("gemini_model", &self.gemini_model)
            .field("gemini_voice", &self.gemini_voice)
            .field("gemini_ws_url", &self.gemini_ws_url)
            .field("server_addr", &self.server_addr)
            .field("system_instruction", &self.system_instruction)
            .field("tavily_api_key", &redacted_tavily_key)
            .field("tavily_api_url", &self.tavily_api_url)
            .field("enable_web_search", &self.enable_web_search)
            .finish()
    }
}

impl AppConfig {
    /// Load configuration from `.env` (if present) and process environment variables.
    pub fn from_env() -> Result<Self> {
        dotenvy::dotenv().ok();
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Build configuration using an arbitrary key lookup function.
    pub fn from_lookup<F>(lookup: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let gemini_api_key = lookup_non_empty(&lookup, "GEMINI_API_KEY")
            .context("GEMINI_API_KEY is required and must not be empty")?;

        let gemini_model = lookup_non_empty(&lookup, "GEMINI_MODEL")
            .unwrap_or_else(|| DEFAULT_GEMINI_MODEL.to_string());

        let gemini_voice = lookup_non_empty(&lookup, "GEMINI_VOICE")
            .unwrap_or_else(|| DEFAULT_GEMINI_VOICE.to_string());

        let gemini_ws_url = lookup_non_empty(&lookup, "GEMINI_WS_URL")
            .unwrap_or_else(|| DEFAULT_GEMINI_WS_URL.to_string());

        let server_addr = match lookup_non_empty(&lookup, "SERVER_ADDR") {
            Some(raw) => raw
                .parse::<SocketAddr>()
                .with_context(|| format!("Invalid SERVER_ADDR '{raw}'; expected host:port"))?,
            None => DEFAULT_SERVER_ADDR,
        };

        let system_instruction = lookup_non_empty(&lookup, "GEMINI_SYSTEM_INSTRUCTION")
            .unwrap_or_else(|| DEFAULT_SYSTEM_INSTRUCTION.to_string());

        let tavily_api_key = lookup_non_empty(&lookup, "TAVILY_API_KEY");

        let tavily_api_url = lookup_non_empty(&lookup, "TAVILY_API_URL")
            .unwrap_or_else(|| DEFAULT_TAVILY_API_URL.to_string());

        let enable_web_search = match lookup_non_empty(&lookup, "ENABLE_WEB_SEARCH") {
            Some(raw) => parse_env_bool(&raw, "ENABLE_WEB_SEARCH")?,
            None => DEFAULT_ENABLE_WEB_SEARCH,
        };

        Ok(Self {
            gemini_api_key,
            gemini_model,
            gemini_voice,
            gemini_ws_url,
            server_addr,
            system_instruction,
            tavily_api_key,
            tavily_api_url,
            enable_web_search,
        })
    }

    /// Whether a Tavily API key is configured, making web search available.
    pub fn web_search_available(&self) -> bool {
        self.tavily_api_key.is_some()
    }

    /// Whether web search is enabled by default for new sessions.
    pub fn default_web_search_enabled(&self) -> bool {
        self.enable_web_search && self.tavily_api_key.is_some()
    }
}

fn parse_env_bool(raw: &str, key: &str) -> Result<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => {
            anyhow::bail!("Invalid {key} '{raw}'; expected one of true/false, 1/0, yes/no, on/off")
        }
    }
}

fn lookup_non_empty<F>(lookup: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .map(|val| val.trim().to_string())
        .filter(|val| !val.is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn map_lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn missing_or_blank_api_key_returns_error() {
        let missing = AppConfig::from_lookup(map_lookup(&[]));
        assert!(missing.is_err());

        let blank = AppConfig::from_lookup(map_lookup(&[("GEMINI_API_KEY", "   \t\n  ")]));
        assert!(blank.is_err());
    }

    #[test]
    fn valid_minimal_env_applies_defaults() {
        let cfg = AppConfig::from_lookup(map_lookup(&[("GEMINI_API_KEY", "test-secret-key")]))
            .expect("minimal config should succeed");

        assert_eq!(cfg.gemini_api_key, "test-secret-key");
        assert_eq!(cfg.gemini_model, "gemini-4-live");
        assert_eq!(cfg.gemini_voice, "Aoede");
        assert_eq!(cfg.gemini_ws_url, DEFAULT_GEMINI_WS_URL);
        assert_eq!(
            cfg.server_addr,
            "127.0.0.1:3000".parse::<SocketAddr>().unwrap()
        );
        assert!(!cfg.system_instruction.is_empty());
        assert_eq!(cfg.tavily_api_key, None);
        assert_eq!(cfg.tavily_api_url, DEFAULT_TAVILY_API_URL);
        assert!(cfg.enable_web_search);
        assert!(!cfg.web_search_available());
        assert!(!cfg.default_web_search_enabled());
    }

    #[test]
    fn custom_env_overrides_all_fields_and_rejects_invalid_addr() {
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "  custom-key  "),
            ("GEMINI_MODEL", "gemini-4-live-custom"),
            ("GEMINI_VOICE", "Puck"),
            ("GEMINI_WS_URL", "wss://example.com/ws"),
            ("SERVER_ADDR", "0.0.0.0:8080"),
            ("GEMINI_SYSTEM_INSTRUCTION", "Speak like a pirate."),
            ("TAVILY_API_KEY", "  tvly-secret-123  "),
            ("TAVILY_API_URL", "https://tavily.internal/search"),
            ("ENABLE_WEB_SEARCH", "false"),
        ]))
        .expect("custom config should succeed");

        assert_eq!(cfg.gemini_api_key, "custom-key");
        assert_eq!(cfg.gemini_model, "gemini-4-live-custom");
        assert_eq!(cfg.gemini_voice, "Puck");
        assert_eq!(cfg.gemini_ws_url, "wss://example.com/ws");
        assert_eq!(
            cfg.server_addr,
            "0.0.0.0:8080".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(cfg.system_instruction, "Speak like a pirate.");
        assert_eq!(cfg.tavily_api_key.as_deref(), Some("tvly-secret-123"));
        assert_eq!(cfg.tavily_api_url, "https://tavily.internal/search");
        assert!(!cfg.enable_web_search);
        assert!(cfg.web_search_available());
        assert!(!cfg.default_web_search_enabled());

        let invalid_addr = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "custom-key"),
            ("SERVER_ADDR", "not-a-socket-addr"),
        ]));
        assert!(invalid_addr.is_err());
    }

    #[test]
    fn blank_tavily_key_becomes_none_and_disables_availability() {
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("TAVILY_API_KEY", "   \n\t "),
        ]))
        .expect("blank tavily key should succeed as None");

        assert_eq!(cfg.tavily_api_key, None);
        assert!(!cfg.web_search_available());
        assert!(!cfg.default_web_search_enabled());

        let with_key = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("TAVILY_API_KEY", "tvly-key"),
        ]))
        .expect("non-empty tavily key should succeed");

        assert!(with_key.web_search_available());
        assert!(with_key.default_web_search_enabled());
    }

    #[test]
    fn enable_web_search_parses_boolean_variants_and_rejects_invalid_values() {
        let whitespace_default = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("ENABLE_WEB_SEARCH", "   \t "),
        ]))
        .expect("whitespace should fall back to default true");
        assert!(whitespace_default.enable_web_search);

        for raw in ["true", "TRUE", " 1 ", "yes", "On"] {
            let cfg = AppConfig::from_lookup(map_lookup(&[
                ("GEMINI_API_KEY", "k"),
                ("ENABLE_WEB_SEARCH", raw),
            ]))
            .unwrap_or_else(|err| panic!("expected '{raw}' to parse as true: {err}"));
            assert!(cfg.enable_web_search, "expected true for '{raw}'");
        }

        for raw in ["false", "FALSE", " 0 ", "No", "off"] {
            let cfg = AppConfig::from_lookup(map_lookup(&[
                ("GEMINI_API_KEY", "k"),
                ("ENABLE_WEB_SEARCH", raw),
            ]))
            .unwrap_or_else(|err| panic!("expected '{raw}' to parse as false: {err}"));
            assert!(!cfg.enable_web_search, "expected false for '{raw}'");
        }

        let invalid = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("ENABLE_WEB_SEARCH", "maybe"),
        ]));
        let err_msg = format!("{}", invalid.expect_err("invalid bool should fail"));
        assert!(err_msg.contains("ENABLE_WEB_SEARCH"));
        assert!(err_msg.contains("maybe"));
    }

    #[test]
    fn debug_output_redacts_both_api_keys() {
        let raw_gemini_key = "AIzaSySuperSecretKeyValue12345";
        let raw_tavily_key = "tvly-SuperSecretTavilyKey98765";
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", raw_gemini_key),
            ("TAVILY_API_KEY", raw_tavily_key),
        ]))
        .expect("config should succeed");

        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(raw_gemini_key));
        assert!(!debug_str.contains(raw_tavily_key));

        let cfg_without_tavily =
            AppConfig::from_lookup(map_lookup(&[("GEMINI_API_KEY", raw_gemini_key)]))
                .expect("config without tavily should succeed");
        let debug_without_tavily = format!("{cfg_without_tavily:?}");
        assert!(debug_without_tavily.contains("tavily_api_key: None"));
        assert!(!debug_without_tavily.contains(raw_gemini_key));
    }
}
