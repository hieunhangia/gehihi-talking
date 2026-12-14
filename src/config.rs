use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::{Context, Result};

use crate::gemini::protocol::ThinkingLevel;

const DEFAULT_GEMINI_WS_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const DEFAULT_SERVER_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000);
const DEFAULT_TAVILY_API_URL: &str = "https://api.tavily.com/search";

#[derive(Clone)]
pub struct AppConfig {
    pub gemini_api_key: String,
    pub gemini_model: String,
    pub gemini_voice: String,
    pub gemini_ws_url: String,
    pub server_addr: SocketAddr,
    pub tavily_api_key: Option<String>,
    pub tavily_api_url: String,
    pub gemini_language_code: Option<String>,
    pub gemini_thinking_level: Option<ThinkingLevel>,
    pub gemini_proactive_video: bool,
    pub gemini_session_resumption: bool,
    pub gemini_greet_on_connect: bool,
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
            .field("tavily_api_key", &redacted_tavily_key)
            .field("tavily_api_url", &self.tavily_api_url)
            .field("gemini_language_code", &self.gemini_language_code)
            .field("gemini_thinking_level", &self.gemini_thinking_level)
            .field("gemini_proactive_video", &self.gemini_proactive_video)
            .field("gemini_session_resumption", &self.gemini_session_resumption)
            .field("gemini_greet_on_connect", &self.gemini_greet_on_connect)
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
            .context("GEMINI_MODEL is required and must not be empty")?;

        let gemini_voice = lookup_non_empty(&lookup, "GEMINI_VOICE")
            .context("GEMINI_VOICE is required and must not be empty")?;

        let gemini_ws_url = lookup_non_empty(&lookup, "GEMINI_WS_URL")
            .unwrap_or_else(|| DEFAULT_GEMINI_WS_URL.to_string());

        let server_addr = match lookup_non_empty(&lookup, "SERVER_ADDR") {
            Some(raw) => raw
                .parse::<SocketAddr>()
                .with_context(|| format!("Invalid SERVER_ADDR '{raw}'; expected host:port"))?,
            None => DEFAULT_SERVER_ADDR,
        };

        let tavily_api_key = lookup_non_empty(&lookup, "TAVILY_API_KEY");

        let tavily_api_url = lookup_non_empty(&lookup, "TAVILY_API_URL")
            .unwrap_or_else(|| DEFAULT_TAVILY_API_URL.to_string());

        let gemini_language_code = lookup_non_empty(&lookup, "GEMINI_LANGUAGE_CODE");

        let gemini_thinking_level = match lookup_non_empty(&lookup, "GEMINI_THINKING_LEVEL") {
            None => None,
            Some(raw) => match ThinkingLevel::parse_level(&raw) {
                Some(level) => Some(level),
                None => anyhow::bail!(
                    "Invalid GEMINI_THINKING_LEVEL '{raw}'; expected minimal, low, medium, or high"
                ),
            },
        };

        let gemini_proactive_video = lookup_bool(&lookup, "GEMINI_PROACTIVE_VIDEO", true)?;
        let gemini_session_resumption = lookup_bool(&lookup, "GEMINI_SESSION_RESUMPTION", true)?;
        let gemini_greet_on_connect = lookup_bool(&lookup, "GEMINI_GREET_ON_CONNECT", true)?;

        Ok(Self {
            gemini_api_key,
            gemini_model,
            gemini_voice,
            gemini_ws_url,
            server_addr,
            tavily_api_key,
            tavily_api_url,
            gemini_language_code,
            gemini_thinking_level,
            gemini_proactive_video,
            gemini_session_resumption,
            gemini_greet_on_connect,
        })
    }

    /// Whether a Tavily API key is configured, making web search available.
    pub fn web_search_available(&self) -> bool {
        self.tavily_api_key.is_some()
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

fn lookup_bool<F>(lookup: &F, key: &str, default: bool) -> Result<bool>
where
    F: Fn(&str) -> Option<String>,
{
    match lookup_non_empty(lookup, key) {
        None => Ok(default),
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            _ => anyhow::bail!("Invalid {key} '{raw}'; expected true/false"),
        },
    }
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
    fn required_model_and_voice_with_optional_defaults_load() {
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "test-secret-key"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
        ]))
        .expect("minimal config should succeed");

        assert_eq!(cfg.gemini_api_key, "test-secret-key");
        assert_eq!(cfg.gemini_model, "gemini-4-live");
        assert_eq!(cfg.gemini_voice, "Aoede");
        assert_eq!(cfg.gemini_ws_url, DEFAULT_GEMINI_WS_URL);
        assert_eq!(
            cfg.server_addr,
            "127.0.0.1:3000".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(cfg.tavily_api_key, None);
        assert_eq!(cfg.tavily_api_url, DEFAULT_TAVILY_API_URL);
        assert!(!cfg.web_search_available());
        assert_eq!(cfg.gemini_language_code, None);
        assert_eq!(cfg.gemini_thinking_level, None);
        assert!(cfg.gemini_proactive_video);
        assert!(cfg.gemini_session_resumption);
        assert!(cfg.gemini_greet_on_connect);
    }

    #[test]
    fn missing_or_blank_model_and_voice_returns_error() {
        for pairs in [
            vec![("GEMINI_API_KEY", "k"), ("GEMINI_VOICE", "Aoede")],
            vec![("GEMINI_API_KEY", "k"), ("GEMINI_MODEL", "gemini-4-live")],
            vec![
                ("GEMINI_API_KEY", "k"),
                ("GEMINI_MODEL", "  "),
                ("GEMINI_VOICE", "Aoede"),
            ],
            vec![
                ("GEMINI_API_KEY", "k"),
                ("GEMINI_MODEL", "gemini-4-live"),
                ("GEMINI_VOICE", "  "),
            ],
        ] {
            assert!(AppConfig::from_lookup(map_lookup(&pairs)).is_err());
        }
    }

    #[test]
    fn custom_env_overrides_all_fields_and_rejects_invalid_addr() {
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "  custom-key  "),
            ("GEMINI_MODEL", "gemini-4-live-custom"),
            ("GEMINI_VOICE", "Puck"),
            ("GEMINI_WS_URL", "wss://example.com/ws"),
            ("SERVER_ADDR", "0.0.0.0:8080"),
            ("TAVILY_API_KEY", "  tvly-secret-123  "),
            ("TAVILY_API_URL", "https://tavily.internal/search"),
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
        assert_eq!(cfg.tavily_api_key.as_deref(), Some("tvly-secret-123"));
        assert_eq!(cfg.tavily_api_url, "https://tavily.internal/search");
        assert!(cfg.web_search_available());

        let invalid_addr = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "custom-key"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
            ("SERVER_ADDR", "not-a-socket-addr"),
        ]));
        assert!(invalid_addr.is_err());
    }

    #[test]
    fn blank_tavily_key_becomes_none_and_disables_availability() {
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
            ("TAVILY_API_KEY", "   \n\t "),
        ]))
        .expect("blank tavily key should succeed as None");

        assert_eq!(cfg.tavily_api_key, None);
        assert!(!cfg.web_search_available());

        let with_key = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
            ("TAVILY_API_KEY", "tvly-key"),
        ]))
        .expect("non-empty tavily key should succeed");

        assert!(with_key.web_search_available());
    }

    #[test]
    fn debug_output_redacts_both_api_keys() {
        let raw_gemini_key = "AIzaSySuperSecretKeyValue12345";
        let raw_tavily_key = "tvly-SuperSecretTavilyKey98765";
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", raw_gemini_key),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
            ("TAVILY_API_KEY", raw_tavily_key),
        ]))
        .expect("config should succeed");

        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(raw_gemini_key));
        assert!(!debug_str.contains(raw_tavily_key));

        let cfg_without_tavily = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", raw_gemini_key),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
        ]))
        .expect("config without tavily should succeed");
        let debug_without_tavily = format!("{cfg_without_tavily:?}");
        assert!(debug_without_tavily.contains("tavily_api_key: None"));
        assert!(!debug_without_tavily.contains(raw_gemini_key));
    }

    #[test]
    fn gemini_4_live_optional_fields_default_on_whitespace_and_parse_overrides() {
        let whitespace_cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
            ("GEMINI_LANGUAGE_CODE", "   "),
            ("GEMINI_THINKING_LEVEL", " \t\n "),
            ("GEMINI_PROACTIVE_VIDEO", "  "),
            ("GEMINI_SESSION_RESUMPTION", ""),
            ("GEMINI_GREET_ON_CONNECT", "  "),
        ]))
        .expect("whitespace optional fields should fall back to defaults");

        assert_eq!(whitespace_cfg.gemini_language_code, None);
        assert_eq!(whitespace_cfg.gemini_thinking_level, None);
        assert!(whitespace_cfg.gemini_proactive_video);
        assert!(whitespace_cfg.gemini_session_resumption);
        assert!(whitespace_cfg.gemini_greet_on_connect);

        let override_cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "vi-vn-advisor-1"),
            ("GEMINI_LANGUAGE_CODE", " vi-VN "),
            ("GEMINI_THINKING_LEVEL", "MEDIUM"),
            ("GEMINI_PROACTIVE_VIDEO", "false"),
            ("GEMINI_SESSION_RESUMPTION", "0"),
            ("GEMINI_GREET_ON_CONNECT", "false"),
        ]))
        .expect("valid Gemini 4 Live overrides should succeed");

        assert_eq!(override_cfg.gemini_language_code.as_deref(), Some("vi-VN"));
        assert_eq!(
            override_cfg.gemini_thinking_level,
            Some(ThinkingLevel::Medium)
        );
        assert!(!override_cfg.gemini_proactive_video);
        assert!(!override_cfg.gemini_session_resumption);
        assert!(!override_cfg.gemini_greet_on_connect);

        let zero_greet_cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
            ("GEMINI_GREET_ON_CONNECT", "0"),
        ]))
        .expect("GEMINI_GREET_ON_CONNECT=0 should succeed");
        assert!(!zero_greet_cfg.gemini_greet_on_connect);
    }

    #[test]
    fn invalid_thinking_level_or_boolean_returns_error() {
        let invalid_thinking = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "k"),
            ("GEMINI_MODEL", "gemini-4-live"),
            ("GEMINI_VOICE", "Aoede"),
            ("GEMINI_THINKING_LEVEL", "ultra"),
        ]))
        .expect_err("invalid thinking level should fail");
        assert!(
            invalid_thinking
                .to_string()
                .contains("GEMINI_THINKING_LEVEL")
        );

        for key in [
            "GEMINI_PROACTIVE_VIDEO",
            "GEMINI_SESSION_RESUMPTION",
            "GEMINI_GREET_ON_CONNECT",
        ] {
            let err = AppConfig::from_lookup(map_lookup(&[
                ("GEMINI_API_KEY", "k"),
                ("GEMINI_MODEL", "gemini-4-live"),
                ("GEMINI_VOICE", "Aoede"),
                (key, "maybe"),
            ]))
            .expect_err("invalid bool should fail");
            assert!(err.to_string().contains(key));
        }
    }
}
