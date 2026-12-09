use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::{Context, Result};

const DEFAULT_GEMINI_MODEL: &str = "gemini-4-live";
const DEFAULT_GEMINI_VOICE: &str = "Aoede";
const DEFAULT_SERVER_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000);
const DEFAULT_SYSTEM_INSTRUCTION: &str = "You are a warm, concise conversational partner. Reply naturally in the user's spoken language, keeping responses brief and easy to follow in voice conversation.";

#[derive(Clone)]
pub struct AppConfig {
    pub gemini_api_key: String,
    pub gemini_model: String,
    pub gemini_voice: String,
    pub server_addr: SocketAddr,
    pub system_instruction: String,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("gemini_api_key", &"[REDACTED]")
            .field("gemini_model", &self.gemini_model)
            .field("gemini_voice", &self.gemini_voice)
            .field("server_addr", &self.server_addr)
            .field("system_instruction", &self.system_instruction)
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

        let server_addr = match lookup_non_empty(&lookup, "SERVER_ADDR") {
            Some(raw) => raw
                .parse::<SocketAddr>()
                .with_context(|| format!("Invalid SERVER_ADDR '{raw}'; expected host:port"))?,
            None => DEFAULT_SERVER_ADDR,
        };

        let system_instruction = lookup_non_empty(&lookup, "GEMINI_SYSTEM_INSTRUCTION")
            .unwrap_or_else(|| DEFAULT_SYSTEM_INSTRUCTION.to_string());

        Ok(Self {
            gemini_api_key,
            gemini_model,
            gemini_voice,
            server_addr,
            system_instruction,
        })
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
        assert_eq!(
            cfg.server_addr,
            "127.0.0.1:3000".parse::<SocketAddr>().unwrap()
        );
        assert!(!cfg.system_instruction.is_empty());
    }

    #[test]
    fn custom_env_overrides_all_fields_and_rejects_invalid_addr() {
        let cfg = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "  custom-key  "),
            ("GEMINI_MODEL", "gemini-4-live-custom"),
            ("GEMINI_VOICE", "Puck"),
            ("SERVER_ADDR", "0.0.0.0:8080"),
            ("GEMINI_SYSTEM_INSTRUCTION", "Speak like a pirate."),
        ]))
        .expect("custom config should succeed");

        assert_eq!(cfg.gemini_api_key, "custom-key");
        assert_eq!(cfg.gemini_model, "gemini-4-live-custom");
        assert_eq!(cfg.gemini_voice, "Puck");
        assert_eq!(
            cfg.server_addr,
            "0.0.0.0:8080".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(cfg.system_instruction, "Speak like a pirate.");

        let invalid_addr = AppConfig::from_lookup(map_lookup(&[
            ("GEMINI_API_KEY", "custom-key"),
            ("SERVER_ADDR", "not-a-socket-addr"),
        ]));
        assert!(invalid_addr.is_err());
    }

    #[test]
    fn debug_output_redacts_api_key() {
        let raw_key = "AIzaSySuperSecretKeyValue12345";
        let cfg = AppConfig::from_lookup(map_lookup(&[("GEMINI_API_KEY", raw_key)]))
            .expect("config should succeed");

        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(raw_key));
    }
}
