use std::borrow::Cow;

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const AUDIO_PCM_MIME_TYPE: &str = "audio/pcm;rate=16000";
const REALTIME_AUDIO_PREFIX: &str =
    r#"{"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":""#;
const REALTIME_VIDEO_PREFIX: &str = r#"{"realtimeInput":{"video":{"mimeType":"#;
const REALTIME_VIDEO_DATA_SEP: &str = r#","data":""#;
const REALTIME_MEDIA_SUFFIX: &str = r#""}}}"#;

/// Pre-serialized JSON payload for signaling the end of an audio stream.
pub const AUDIO_STREAM_END_JSON: &str = r#"{"realtimeInput":{"audioStreamEnd":true}}"#;

/// Reasoning depth for Gemini 4 Live thinking configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThinkingLevel {
    Minimal,
    Low,
    Medium,
    High,
}

impl ThinkingLevel {
    /// Return whether this level enables background thinking (`LOW`, `MEDIUM`, `HIGH`).
    pub fn is_background_thinking(self) -> bool {
        matches!(self, Self::Low | Self::Medium | Self::High)
    }

    /// Parse a case-insensitive thinking level string (`"minimal"`, `"low"`, `"medium"`, `"high"`).
    pub fn parse_level(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("minimal") {
            Some(Self::Minimal)
        } else if trimmed.eq_ignore_ascii_case("low") {
            Some(Self::Low)
        } else if trimmed.eq_ignore_ascii_case("medium") {
            Some(Self::Medium)
        } else if trimmed.eq_ignore_ascii_case("high") {
            Some(Self::High)
        } else {
            None
        }
    }
}

/// Execution behavior of a declared function tool in Gemini 4 Live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FunctionBehavior {
    Blocking,
    NonBlocking,
}

/// Scheduling mode for an asynchronous function response in Gemini 4 Live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FunctionResponseScheduling {
    Silent,
    WhenIdle,
    Interrupt,
}

/// Server-reported interaction status for Gemini 4 Live turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InteractionStatus {
    InProgress,
    Idle,
}

/// Declaration of a function-calling tool sent to Gemini Live in `setup.tools`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionDeclaration {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behavior: Option<FunctionBehavior>,
}

/// A single function call requested by the Gemini Live server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionCall {
    pub id: Option<String>,
    pub name: String,
    pub args: Value,
}

/// Outgoing function response payload sent back to Gemini Live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionResponsePayload {
    pub id: Option<String>,
    pub name: String,
    pub response: Value,
    pub scheduling: Option<FunctionResponseScheduling>,
}

/// Events emitted by the Gemini Live API server (`BidiGenerateContent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeminiEvent {
    SetupComplete,
    AudioChunk {
        mime_type: String,
        pcm_data: Vec<u8>,
    },
    InputTranscript {
        text: String,
    },
    OutputTranscript {
        text: String,
    },
    TextDelta {
        text: String,
    },
    ToolCall {
        function_calls: Vec<FunctionCall>,
    },
    ToolCallCancellation {
        ids: Vec<String>,
    },
    InteractionStatus {
        status: InteractionStatus,
    },
    SessionResumptionUpdate {
        new_handle: Option<String>,
        resumable: bool,
    },
    Interrupted,
    TurnComplete,
    GoAway {
        time_left: Option<String>,
    },
}

/// Normalize a Gemini model identifier by ensuring it has the `models/` prefix.
pub fn normalize_model_name(model: &str) -> String {
    if model.starts_with("models/") {
        model.to_string()
    } else {
        format!("models/{model}")
    }
}

/// Options for building a Gemini 4 Live `setup` message.
#[derive(Debug, Clone)]
pub struct SetupOptions<'a> {
    pub model: &'a str,
    pub voice: &'a str,
    pub language_code: Option<&'a str>,
    pub system_instruction: &'a str,
    pub tools: &'a [FunctionDeclaration],
    pub thinking_level: Option<ThinkingLevel>,
    pub proactive_video: bool,
    pub enable_session_resumption: bool,
    pub session_resumption_handle: Option<&'a str>,
}

/// Build the initial `setup` message for a `BidiGenerateContent` WebSocket session
/// using full Gemini 4 Live [`SetupOptions`].
pub fn build_setup_message_with_options(opts: &SetupOptions<'_>) -> Value {
    let mut setup = Map::new();
    setup.insert("model".to_string(), json!(normalize_model_name(opts.model)));

    let voice = opts.voice.trim();
    let voice_config = if voice.starts_with("voice_") || voice.starts_with("voicekey_") {
        json!({ "voice": voice })
    } else {
        json!({ "prebuiltVoiceConfig": { "voiceName": voice } })
    };

    let mut speech_config = Map::new();
    speech_config.insert("voiceConfig".to_string(), voice_config);
    if let Some(code) = opts.language_code.map(str::trim).filter(|c| !c.is_empty()) {
        speech_config.insert("languageCode".to_string(), json!(code));
    }

    let mut generation_config = Map::new();
    generation_config.insert("responseModalities".to_string(), json!(["AUDIO"]));
    generation_config.insert("speechConfig".to_string(), Value::Object(speech_config));
    if let Some(level) = opts.thinking_level {
        generation_config.insert(
            "thinkingConfig".to_string(),
            json!({ "thinkingLevel": level }),
        );
    }

    setup.insert(
        "generationConfig".to_string(),
        Value::Object(generation_config),
    );

    if !opts.system_instruction.trim().is_empty() {
        setup.insert(
            "systemInstruction".to_string(),
            json!({
                "parts": [{ "text": opts.system_instruction }]
            }),
        );
    }

    if !opts.tools.is_empty() {
        setup.insert(
            "tools".to_string(),
            json!([
                {
                    "functionDeclarations": opts.tools
                }
            ]),
        );
    }

    setup.insert("inputAudioTranscription".to_string(), json!({}));
    setup.insert("outputAudioTranscription".to_string(), json!({}));
    setup.insert(
        "contextWindowCompression".to_string(),
        json!({ "slidingWindow": {} }),
    );

    if opts.proactive_video {
        setup.insert("proactivity".to_string(), json!({ "proactiveVideo": true }));
        setup.insert(
            "realtimeInputConfig".to_string(),
            json!({ "turnCoverage": "TURN_INCLUDES_AUDIO_ACTIVITY_AND_ALL_VIDEO" }),
        );
    }

    if let Some(handle) = opts
        .session_resumption_handle
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        setup.insert("sessionResumption".to_string(), json!({ "handle": handle }));
    } else if opts.enable_session_resumption {
        setup.insert("sessionResumption".to_string(), json!({}));
    }

    json!({ "setup": Value::Object(setup) })
}

/// Build the initial `setup` message for a `BidiGenerateContent` WebSocket session.
pub fn build_setup_message(
    model: &str,
    voice: &str,
    system_instruction: &str,
    tools: &[FunctionDeclaration],
) -> Value {
    build_setup_message_with_options(&SetupOptions {
        model,
        voice,
        language_code: None,
        system_instruction,
        tools,
        thinking_level: None,
        proactive_video: false,
        enable_session_resumption: false,
        session_resumption_handle: None,
    })
}

/// Build a mid-session `contextUpdate` message (`BidiGenerateContentContextUpdate`).
pub fn build_context_update_message(
    system_instruction: Option<&str>,
    tools: Option<&[FunctionDeclaration]>,
) -> Value {
    let mut context_update = Map::new();

    if let Some(text) = system_instruction.filter(|s| !s.trim().is_empty()) {
        context_update.insert(
            "systemInstruction".to_string(),
            json!({
                "parts": [{ "text": text }]
            }),
        );
    }

    if let Some(decls) = tools {
        if decls.is_empty() {
            context_update.insert("tools".to_string(), json!([]));
        } else {
            context_update.insert(
                "tools".to_string(),
                json!([
                    {
                        "functionDeclarations": decls
                    }
                ]),
            );
        }
    }

    json!({ "contextUpdate": Value::Object(context_update) })
}

/// Build a `realtimeInput` message carrying 16kHz PCM audio bytes.
pub fn build_realtime_audio_message(pcm_bytes: &[u8]) -> Value {
    let encoded = STANDARD.encode(pcm_bytes);
    json!({
        "realtimeInput": {
            "audio": {
                "mimeType": AUDIO_PCM_MIME_TYPE,
                "data": encoded
            }
        }
    })
}

/// Directly encode a `realtimeInput.audio` JSON frame into a single pre-allocated `String`.
pub fn encode_realtime_audio_json(pcm_bytes: &[u8]) -> String {
    let encoded_len =
        base64::encoded_len(pcm_bytes.len(), true).expect("PCM audio size overflows base64 length");
    let mut out = String::with_capacity(
        REALTIME_AUDIO_PREFIX.len() + encoded_len + REALTIME_MEDIA_SUFFIX.len(),
    );
    out.push_str(REALTIME_AUDIO_PREFIX);
    STANDARD.encode_string(pcm_bytes, &mut out);
    out.push_str(REALTIME_MEDIA_SUFFIX);
    out
}

fn is_json_safe_ascii(s: &str) -> bool {
    s.bytes()
        .all(|b| b >= 0x20 && b != b'"' && b != b'\\' && b < 0x7f)
}

fn encode_realtime_video_header(mime_type: &str, data_len: usize) -> Result<String> {
    if is_json_safe_ascii(mime_type) {
        let mut out = String::with_capacity(
            REALTIME_VIDEO_PREFIX.len()
                + 1
                + mime_type.len()
                + 1
                + REALTIME_VIDEO_DATA_SEP.len()
                + data_len
                + REALTIME_MEDIA_SUFFIX.len(),
        );
        out.push_str(REALTIME_VIDEO_PREFIX);
        out.push('"');
        out.push_str(mime_type);
        out.push('"');
        out.push_str(REALTIME_VIDEO_DATA_SEP);
        Ok(out)
    } else {
        let escaped_mime =
            serde_json::to_string(mime_type).context("Failed to serialize video mimeType")?;
        let mut out = String::with_capacity(
            REALTIME_VIDEO_PREFIX.len()
                + escaped_mime.len()
                + REALTIME_VIDEO_DATA_SEP.len()
                + data_len
                + REALTIME_MEDIA_SUFFIX.len(),
        );
        out.push_str(REALTIME_VIDEO_PREFIX);
        out.push_str(&escaped_mime);
        out.push_str(REALTIME_VIDEO_DATA_SEP);
        Ok(out)
    }
}

/// Directly encode a `realtimeInput.video` JSON frame from an already base64-encoded payload.
pub fn encode_realtime_video_base64_json(mime_type: &str, base64_data: &str) -> Result<String> {
    let mut out = encode_realtime_video_header(mime_type, base64_data.len())?;
    out.push_str(base64_data);
    out.push_str(REALTIME_MEDIA_SUFFIX);
    Ok(out)
}

/// Directly encode a `realtimeInput.video` JSON frame from raw image bytes into a single `String`.
pub fn encode_realtime_video_json(mime_type: &str, image_bytes: &[u8]) -> Result<String> {
    let encoded_len = base64::encoded_len(image_bytes.len(), true)
        .context("Video frame size overflows base64 length")?;
    let mut out = encode_realtime_video_header(mime_type, encoded_len)?;
    STANDARD.encode_string(image_bytes, &mut out);
    out.push_str(REALTIME_MEDIA_SUFFIX);
    Ok(out)
}

/// Build a `realtimeInput` message carrying a single video frame.
pub fn build_realtime_video_message(mime_type: &str, image_bytes: &[u8]) -> Value {
    let encoded = STANDARD.encode(image_bytes);
    json!({
        "realtimeInput": {
            "video": {
                "mimeType": mime_type,
                "data": encoded
            }
        }
    })
}

/// Build a `realtimeInput` message signaling the end of an audio stream.
pub fn build_audio_stream_end_message() -> Value {
    json!({
        "realtimeInput": {
            "audioStreamEnd": true
        }
    })
}

/// Build a `clientContent` message representing a completed user text turn.
pub fn build_client_text_message(text: &str) -> Value {
    json!({
        "clientContent": {
            "turns": [{
                "role": "user",
                "parts": [{ "text": text }]
            }],
            "turnComplete": true
        }
    })
}

/// Build a `toolResponse` message carrying one or more function execution results.
pub fn build_tool_response_message(responses: &[FunctionResponsePayload]) -> Value {
    let function_responses: Vec<Value> = responses
        .iter()
        .map(|item| {
            let mut obj = Map::new();
            if let Some(id) = item.id.as_deref().filter(|id| !id.is_empty()) {
                obj.insert("id".to_string(), json!(id));
            }
            obj.insert("name".to_string(), json!(item.name));
            obj.insert("response".to_string(), item.response.clone());
            if let Some(scheduling) = item.scheduling {
                obj.insert("scheduling".to_string(), json!(scheduling));
            }
            Value::Object(obj)
        })
        .collect();

    json!({
        "toolResponse": {
            "functionResponses": function_responses
        }
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerEnvelope<'a> {
    setup_complete: Option<IgnoredAny>,
    #[serde(borrow)]
    server_content: Option<ServerContent<'a>>,
    tool_call: Option<ServerToolCall>,
    tool_call_cancellation: Option<ServerToolCallCancellation>,
    #[serde(borrow)]
    go_away: Option<GoAway<'a>>,
    #[serde(borrow)]
    session_resumption_update: Option<SessionResumptionUpdate<'a>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerToolCall {
    #[serde(default)]
    function_calls: Vec<ServerFunctionCall>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerFunctionCall {
    id: Option<String>,
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerToolCallCancellation {
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerContent<'a> {
    interrupted: Option<bool>,
    #[serde(borrow)]
    model_turn: Option<ModelTurn<'a>>,
    #[serde(borrow)]
    input_transcription: Option<Transcription<'a>>,
    #[serde(borrow)]
    output_transcription: Option<Transcription<'a>>,
    turn_complete: Option<bool>,
    #[serde(borrow)]
    interaction_status: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelTurn<'a> {
    #[serde(default, borrow)]
    parts: Vec<Part<'a>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part<'a> {
    thought: Option<bool>,
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
    #[serde(borrow)]
    inline_data: Option<InlineData<'a>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InlineData<'a> {
    #[serde(borrow)]
    mime_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    data: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transcription<'a> {
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoAway<'a> {
    #[serde(borrow)]
    time_left: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionResumptionUpdate<'a> {
    #[serde(borrow)]
    new_handle: Option<Cow<'a, str>>,
    resumable: Option<bool>,
}

/// Parse a raw JSON server frame from Gemini Live API into zero or more [`GeminiEvent`]s.
pub fn parse_server_message(raw_json: &[u8]) -> Result<Vec<GeminiEvent>> {
    let envelope: ServerEnvelope<'_> =
        serde_json::from_slice(raw_json).context("Failed to parse Gemini server JSON message")?;

    let mut events = Vec::with_capacity(2);

    if envelope.setup_complete.is_some() {
        events.push(GeminiEvent::SetupComplete);
    }

    if let Some(content) = envelope.server_content {
        if content.interrupted == Some(true) {
            events.push(GeminiEvent::Interrupted);
        }

        if let Some(model_turn) = content.model_turn {
            for part in model_turn.parts {
                if part.thought == Some(true) {
                    continue;
                }

                if let Some(inline) = part.inline_data
                    && let (Some(mime_type), Some(data)) = (inline.mime_type, inline.data)
                    && mime_type.starts_with("audio/")
                {
                    let pcm_data = STANDARD
                        .decode(data.as_ref())
                        .context("Failed to decode base64 audio inlineData")?;
                    events.push(GeminiEvent::AudioChunk {
                        mime_type: mime_type.into_owned(),
                        pcm_data,
                    });
                }

                if let Some(text) = part.text
                    && !text.is_empty()
                {
                    events.push(GeminiEvent::TextDelta {
                        text: text.into_owned(),
                    });
                }
            }
        }

        if let Some(text) = content
            .input_transcription
            .and_then(|t| t.text)
            .filter(|t| !t.is_empty())
        {
            events.push(GeminiEvent::InputTranscript {
                text: text.into_owned(),
            });
        }

        if let Some(text) = content
            .output_transcription
            .and_then(|t| t.text)
            .filter(|t| !t.is_empty())
        {
            events.push(GeminiEvent::OutputTranscript {
                text: text.into_owned(),
            });
        }

        if content.turn_complete == Some(true) {
            events.push(GeminiEvent::TurnComplete);
        }

        if let Some(status_raw) = content.interaction_status.as_deref() {
            match status_raw {
                "IN_PROGRESS" => events.push(GeminiEvent::InteractionStatus {
                    status: InteractionStatus::InProgress,
                }),
                "IDLE" => events.push(GeminiEvent::InteractionStatus {
                    status: InteractionStatus::Idle,
                }),
                _ => {}
            }
        }
    }

    if let Some(tool_call) = envelope.tool_call {
        let function_calls: Vec<FunctionCall> = tool_call
            .function_calls
            .into_iter()
            .map(|fc| FunctionCall {
                id: fc.id.filter(|id| !id.is_empty()),
                name: fc.name,
                args: fc.args,
            })
            .collect();
        if !function_calls.is_empty() {
            events.push(GeminiEvent::ToolCall { function_calls });
        }
    }

    if let Some(cancellation) = envelope.tool_call_cancellation {
        let ids: Vec<String> = cancellation
            .ids
            .into_iter()
            .filter(|id| !id.is_empty())
            .collect();
        if !ids.is_empty() {
            events.push(GeminiEvent::ToolCallCancellation { ids });
        }
    }

    if let Some(go_away) = envelope.go_away {
        events.push(GeminiEvent::GoAway {
            time_left: go_away.time_left.map(Cow::into_owned),
        });
    }

    if let Some(update) = envelope.session_resumption_update {
        events.push(GeminiEvent::SessionResumptionUpdate {
            new_handle: update
                .new_handle
                .map(Cow::into_owned)
                .filter(|s| !s.is_empty()),
            resumable: update.resumable.unwrap_or(false),
        });
    }

    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_model_name_adds_prefix_only_when_missing() {
        assert_eq!(
            normalize_model_name("gemini-4-live"),
            "models/gemini-4-live"
        );
        assert_eq!(
            normalize_model_name("models/gemini-4-live"),
            "models/gemini-4-live"
        );
    }

    #[test]
    fn build_setup_message_includes_and_omits_system_instruction_and_tools() {
        let sample_tool = FunctionDeclaration {
            name: "web_search".to_string(),
            description: "Search the web".to_string(),
            parameters: json!({
                "type": "OBJECT",
                "properties": {
                    "query": {
                        "type": "STRING",
                        "description": "Search query"
                    }
                },
                "required": ["query"]
            }),
            behavior: None,
        };

        let with_instruction_and_tools =
            build_setup_message("gemini-4-live", "Aoede", "Be concise.", &[sample_tool]);
        assert_eq!(
            with_instruction_and_tools["setup"]["model"],
            json!("models/gemini-4-live")
        );
        assert_eq!(
            with_instruction_and_tools["setup"]["generationConfig"]["responseModalities"],
            json!(["AUDIO"])
        );
        assert_eq!(
            with_instruction_and_tools["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]
                ["prebuiltVoiceConfig"]["voiceName"],
            json!("Aoede")
        );
        assert_eq!(
            with_instruction_and_tools["setup"]["systemInstruction"]["parts"][0]["text"],
            json!("Be concise.")
        );
        let decl = &with_instruction_and_tools["setup"]["tools"][0]["functionDeclarations"][0];
        assert_eq!(decl["name"], json!("web_search"));
        assert_eq!(decl["parameters"]["type"], json!("OBJECT"));
        assert_eq!(
            decl["parameters"]["properties"]["query"]["type"],
            json!("STRING")
        );
        assert_eq!(decl["parameters"]["required"], json!(["query"]));
        assert_eq!(
            with_instruction_and_tools["setup"]["inputAudioTranscription"],
            json!({})
        );
        assert_eq!(
            with_instruction_and_tools["setup"]["outputAudioTranscription"],
            json!({})
        );
        assert_eq!(
            with_instruction_and_tools["setup"]["contextWindowCompression"],
            json!({ "slidingWindow": {} })
        );

        let without_instruction_or_tools =
            build_setup_message("models/gemini-4-live", "Puck", "   \n\t ", &[]);
        assert_eq!(
            without_instruction_or_tools["setup"]["model"],
            json!("models/gemini-4-live")
        );
        assert_eq!(
            without_instruction_or_tools["setup"]["contextWindowCompression"],
            json!({ "slidingWindow": {} })
        );
        assert!(
            without_instruction_or_tools["setup"]
                .get("systemInstruction")
                .is_none()
        );
        assert!(without_instruction_or_tools["setup"].get("tools").is_none());
    }

    #[test]
    fn build_realtime_text_and_tool_response_messages_match_protocol_shape() {
        let audio_msg = build_realtime_audio_message(&[1, 2, 3, 4]);
        assert_eq!(
            audio_msg,
            json!({
                "realtimeInput": {
                    "audio": {
                        "mimeType": "audio/pcm;rate=16000",
                        "data": STANDARD.encode([1, 2, 3, 4])
                    }
                }
            })
        );

        let video_msg = build_realtime_video_message("image/jpeg", &[0xFF, 0xD8, 0xFF, 0xE0]);
        assert_eq!(
            video_msg,
            json!({
                "realtimeInput": {
                    "video": {
                        "mimeType": "image/jpeg",
                        "data": STANDARD.encode([0xFF, 0xD8, 0xFF, 0xE0])
                    }
                }
            })
        );

        assert_eq!(
            build_audio_stream_end_message(),
            json!({ "realtimeInput": { "audioStreamEnd": true } })
        );

        assert_eq!(
            build_client_text_message("Hello!"),
            json!({
                "clientContent": {
                    "turns": [{
                        "role": "user",
                        "parts": [{ "text": "Hello!" }]
                    }],
                    "turnComplete": true
                }
            })
        );

        let tool_resp = build_tool_response_message(&[
            FunctionResponsePayload {
                id: Some("call-123".to_string()),
                name: "web_search".to_string(),
                response: json!({ "answer": "Sunny, 24C" }),
                scheduling: None,
            },
            FunctionResponsePayload {
                id: Some(String::new()),
                name: "web_search".to_string(),
                response: json!({ "error": "timeout" }),
                scheduling: None,
            },
            FunctionResponsePayload {
                id: None,
                name: "web_search".to_string(),
                response: json!({ "ok": true }),
                scheduling: None,
            },
        ]);
        assert_eq!(
            tool_resp,
            json!({
                "toolResponse": {
                    "functionResponses": [
                        {
                            "id": "call-123",
                            "name": "web_search",
                            "response": { "answer": "Sunny, 24C" }
                        },
                        {
                            "name": "web_search",
                            "response": { "error": "timeout" }
                        },
                        {
                            "name": "web_search",
                            "response": { "ok": true }
                        }
                    ]
                }
            })
        );
    }

    #[test]
    fn parse_server_message_setup_complete_and_unknown_fields() {
        let raw = br#"{"setupComplete":{},"usageMetadata":{"totalTokenCount":42}}"#;
        let events = parse_server_message(raw).expect("parse setupComplete");
        assert_eq!(events, vec![GeminiEvent::SetupComplete]);
    }

    #[test]
    fn parse_server_message_audio_transcripts_and_thought_filtering() {
        let pcm = vec![0x10, 0x20, 0x30, 0x40];
        let encoded = STANDARD.encode(&pcm);
        let raw = serde_json::to_vec(&json!({
            "serverContent": {
                "modelTurn": {
                    "parts": [
                        { "thought": true, "text": "internal reasoning" },
                        { "inlineData": { "mimeType": "audio/pcm;rate=24000", "data": encoded } },
                        { "inlineData": { "mimeType": "image/png", "data": "ignored" } },
                        { "text": "Hello there" },
                        { "text": "" }
                    ]
                },
                "inputTranscription": { "text": "Hi Gemini", "finished": true },
                "outputTranscription": { "text": "Hello there" },
                "extraField": { "nested": 123 }
            }
        }))
        .unwrap();

        let events = parse_server_message(&raw).expect("parse serverContent");
        assert_eq!(
            events,
            vec![
                GeminiEvent::AudioChunk {
                    mime_type: "audio/pcm;rate=24000".to_string(),
                    pcm_data: pcm,
                },
                GeminiEvent::TextDelta {
                    text: "Hello there".to_string(),
                },
                GeminiEvent::InputTranscript {
                    text: "Hi Gemini".to_string(),
                },
                GeminiEvent::OutputTranscript {
                    text: "Hello there".to_string(),
                },
            ]
        );
    }

    #[test]
    fn parse_server_message_tool_call_and_cancellation() {
        let raw = br#"{
            "toolCall": {
                "functionCalls": [
                    {
                        "id": "fc-1",
                        "name": "web_search",
                        "args": { "query": "Tokyo weather today" }
                    },
                    {
                        "name": "web_search",
                        "args": { "query": "USD to JPY" }
                    }
                ]
            },
            "toolCallCancellation": {
                "ids": ["fc-0", ""]
            }
        }"#;

        let events = parse_server_message(raw).expect("parse toolCall and cancellation");
        assert_eq!(
            events,
            vec![
                GeminiEvent::ToolCall {
                    function_calls: vec![
                        FunctionCall {
                            id: Some("fc-1".to_string()),
                            name: "web_search".to_string(),
                            args: json!({ "query": "Tokyo weather today" }),
                        },
                        FunctionCall {
                            id: None,
                            name: "web_search".to_string(),
                            args: json!({ "query": "USD to JPY" }),
                        },
                    ],
                },
                GeminiEvent::ToolCallCancellation {
                    ids: vec!["fc-0".to_string()],
                },
            ]
        );
    }

    #[test]
    fn parse_server_message_bundled_interrupted_turn_complete_and_go_away() {
        let raw = br#"{
            "serverContent": {
                "interrupted": true,
                "outputTranscription": { "text": "Cut off" },
                "turnComplete": true
            },
            "goAway": { "timeLeft": "30s" }
        }"#;

        let events = parse_server_message(raw).expect("parse bundled frame");
        assert_eq!(
            events,
            vec![
                GeminiEvent::Interrupted,
                GeminiEvent::OutputTranscript {
                    text: "Cut off".to_string(),
                },
                GeminiEvent::TurnComplete,
                GeminiEvent::GoAway {
                    time_left: Some("30s".to_string()),
                },
            ]
        );
    }

    #[test]
    fn parse_server_message_empty_frame_yields_no_events() {
        let raw = br#"{"serverContent":{"generationComplete":true}}"#;
        let events = parse_server_message(raw).expect("parse empty serverContent");
        assert!(events.is_empty());
    }

    #[test]
    fn direct_realtime_encoders_match_build_value_outputs() {
        let pcm = [0_u8, 1, 2, 127, 128, 255];
        let encoded_audio: Value =
            serde_json::from_str(&encode_realtime_audio_json(&pcm)).expect("valid audio json");
        assert_eq!(encoded_audio, build_realtime_audio_message(&pcm));

        let empty_audio: Value =
            serde_json::from_str(&encode_realtime_audio_json(&[])).expect("valid empty audio json");
        assert_eq!(empty_audio, build_realtime_audio_message(&[]));

        let image = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let encoded_video: Value =
            serde_json::from_str(&encode_realtime_video_json("image/jpeg", &image).unwrap())
                .expect("valid video json");
        assert_eq!(
            encoded_video,
            build_realtime_video_message("image/jpeg", &image)
        );

        let image_b64 = STANDARD.encode(image);
        let encoded_video_b64: Value = serde_json::from_str(
            &encode_realtime_video_base64_json("image/jpeg", &image_b64).unwrap(),
        )
        .expect("valid video b64 json");
        assert_eq!(
            encoded_video_b64,
            build_realtime_video_message("image/jpeg", &image)
        );

        // Ensure special characters in mime_type are escaped into valid JSON.
        let special_mime = "image/png;x=\"a\\b\"";
        let encoded_special: Value =
            serde_json::from_str(&encode_realtime_video_json(special_mime, &image).unwrap())
                .expect("valid escaped mime video json");
        assert_eq!(
            encoded_special,
            build_realtime_video_message(special_mime, &image)
        );
        let encoded_special_b64: Value = serde_json::from_str(
            &encode_realtime_video_base64_json(special_mime, &image_b64).unwrap(),
        )
        .expect("valid escaped mime video b64 json");
        assert_eq!(
            encoded_special_b64,
            build_realtime_video_message(special_mime, &image)
        );

        let stream_end: Value =
            serde_json::from_str(AUDIO_STREAM_END_JSON).expect("valid stream end json");
        assert_eq!(stream_end, build_audio_stream_end_message());
    }

    #[test]
    fn thinking_level_parse_and_background_check() {
        assert_eq!(
            ThinkingLevel::parse_level("minimal"),
            Some(ThinkingLevel::Minimal)
        );
        assert_eq!(
            ThinkingLevel::parse_level(" LOW "),
            Some(ThinkingLevel::Low)
        );
        assert_eq!(
            ThinkingLevel::parse_level("MeDiUm"),
            Some(ThinkingLevel::Medium)
        );
        assert_eq!(
            ThinkingLevel::parse_level("high"),
            Some(ThinkingLevel::High)
        );
        assert_eq!(ThinkingLevel::parse_level("unknown"), None);
        assert_eq!(ThinkingLevel::parse_level("   "), None);

        assert!(!ThinkingLevel::Minimal.is_background_thinking());
        assert!(ThinkingLevel::Low.is_background_thinking());
        assert!(ThinkingLevel::Medium.is_background_thinking());
        assert!(ThinkingLevel::High.is_background_thinking());
    }

    #[test]
    fn build_setup_message_with_options_thinking_proactive_resumption_and_voice() {
        let non_blocking_tool = FunctionDeclaration {
            name: "web_search".to_string(),
            description: "Search the web".to_string(),
            parameters: json!({ "type": "OBJECT", "properties": {} }),
            behavior: Some(FunctionBehavior::NonBlocking),
        };
        let blocking_omitted_tool = FunctionDeclaration {
            name: "other_tool".to_string(),
            description: "Other".to_string(),
            parameters: json!({ "type": "OBJECT", "properties": {} }),
            behavior: None,
        };

        // Case 1: thinking_level LOW, proactive_video true, replicated voice_, languageCode, handle precedence.
        let msg1 = build_setup_message_with_options(&SetupOptions {
            model: "gemini-4-live",
            voice: "voice_123",
            language_code: Some(" vi-VN "),
            system_instruction: "Be helpful.",
            tools: &[non_blocking_tool.clone(), blocking_omitted_tool.clone()],
            thinking_level: Some(ThinkingLevel::Low),
            proactive_video: true,
            enable_session_resumption: false,
            session_resumption_handle: Some(" tok-123 "),
        });

        let gen1 = &msg1["setup"]["generationConfig"];
        assert_eq!(gen1["thinkingConfig"], json!({ "thinkingLevel": "LOW" }));
        assert!(gen1.get("thinkingBudget").is_none());
        assert_eq!(
            gen1["speechConfig"]["voiceConfig"],
            json!({ "voice": "voice_123" })
        );
        assert_eq!(gen1["speechConfig"]["languageCode"], json!("vi-VN"));
        assert_eq!(
            msg1["setup"]["proactivity"],
            json!({ "proactiveVideo": true })
        );
        assert!(msg1["setup"]["proactivity"].get("proactiveAudio").is_none());
        assert!(msg1["setup"].get("enableAffectiveDialog").is_none());
        assert_eq!(
            msg1["setup"]["realtimeInputConfig"],
            json!({ "turnCoverage": "TURN_INCLUDES_AUDIO_ACTIVITY_AND_ALL_VIDEO" })
        );
        assert_eq!(
            msg1["setup"]["sessionResumption"],
            json!({ "handle": "tok-123" })
        );
        let decls = &msg1["setup"]["tools"][0]["functionDeclarations"];
        assert_eq!(decls[0]["behavior"], json!("NON_BLOCKING"));
        assert!(decls[1].get("behavior").is_none());

        // Case 2: thinking_level HIGH, voicekey_abc, enable_session_resumption true with whitespace handle.
        let msg2 = build_setup_message_with_options(&SetupOptions {
            model: "gemini-4-live",
            voice: "voicekey_abc",
            language_code: Some("   "),
            system_instruction: "",
            tools: &[],
            thinking_level: Some(ThinkingLevel::High),
            proactive_video: false,
            enable_session_resumption: true,
            session_resumption_handle: Some("   "),
        });

        let gen2 = &msg2["setup"]["generationConfig"];
        assert_eq!(gen2["thinkingConfig"], json!({ "thinkingLevel": "HIGH" }));
        assert_eq!(
            gen2["speechConfig"]["voiceConfig"],
            json!({ "voice": "voicekey_abc" })
        );
        assert!(gen2["speechConfig"].get("languageCode").is_none());
        assert!(msg2["setup"].get("proactivity").is_none());
        assert!(msg2["setup"].get("realtimeInputConfig").is_none());
        assert_eq!(msg2["setup"]["sessionResumption"], json!({}));

        // Case 3: prebuilt extended voice, thinking_level None, resumption disabled.
        let msg3 = build_setup_message_with_options(&SetupOptions {
            model: "gemini-4-live",
            voice: "vi-vn-advisor-1",
            language_code: None,
            system_instruction: "",
            tools: &[],
            thinking_level: None,
            proactive_video: false,
            enable_session_resumption: false,
            session_resumption_handle: None,
        });

        let gen3 = &msg3["setup"]["generationConfig"];
        assert!(gen3.get("thinkingConfig").is_none());
        assert_eq!(
            gen3["speechConfig"]["voiceConfig"],
            json!({ "prebuiltVoiceConfig": { "voiceName": "vi-vn-advisor-1" } })
        );
        assert!(msg3["setup"].get("sessionResumption").is_none());
    }

    #[test]
    fn build_tool_response_message_includes_and_omits_scheduling() {
        let msg = build_tool_response_message(&[
            FunctionResponsePayload {
                id: Some("c1".to_string()),
                name: "web_search".to_string(),
                response: json!({ "ok": true }),
                scheduling: Some(FunctionResponseScheduling::WhenIdle),
            },
            FunctionResponsePayload {
                id: Some("c2".to_string()),
                name: "web_search".to_string(),
                response: json!({ "ok": false }),
                scheduling: None,
            },
        ]);

        let responses = &msg["toolResponse"]["functionResponses"];
        assert_eq!(responses[0]["scheduling"], json!("WHEN_IDLE"));
        assert!(responses[1].get("scheduling").is_none());
    }

    #[test]
    fn build_context_update_message_handles_instruction_and_tools() {
        let tool = FunctionDeclaration {
            name: "web_search".to_string(),
            description: "Search".to_string(),
            parameters: json!({ "type": "OBJECT" }),
            behavior: Some(FunctionBehavior::Blocking),
        };

        let sys_only = build_context_update_message(Some("New prompt"), None);
        assert_eq!(
            sys_only,
            json!({
                "contextUpdate": {
                    "systemInstruction": { "parts": [{ "text": "New prompt" }] }
                }
            })
        );

        let tools_only =
            build_context_update_message(Some("   "), Some(std::slice::from_ref(&tool)));
        assert_eq!(
            tools_only,
            json!({
                "contextUpdate": {
                    "tools": [{ "functionDeclarations": [tool] }]
                }
            })
        );

        let empty_tools = build_context_update_message(None, Some(&[]));
        assert_eq!(
            empty_tools,
            json!({
                "contextUpdate": {
                    "tools": []
                }
            })
        );

        let both = build_context_update_message(Some("Updated"), Some(&[tool]));
        assert!(both["contextUpdate"].get("systemInstruction").is_some());
        assert!(both["contextUpdate"].get("tools").is_some());
    }

    #[test]
    fn parse_server_message_interaction_status_and_session_resumption_update() {
        let raw_in_progress = br#"{
            "serverContent": {
                "interactionStatus": "IN_PROGRESS"
            }
        }"#;
        assert_eq!(
            parse_server_message(raw_in_progress).unwrap(),
            vec![GeminiEvent::InteractionStatus {
                status: InteractionStatus::InProgress,
            }]
        );

        let raw_idle_and_unknown = br#"{
            "serverContent": {
                "interactionStatus": "IDLE"
            }
        }"#;
        assert_eq!(
            parse_server_message(raw_idle_and_unknown).unwrap(),
            vec![GeminiEvent::InteractionStatus {
                status: InteractionStatus::Idle,
            }]
        );

        let raw_unknown_status = br#"{
            "serverContent": {
                "interactionStatus": "SOME_FUTURE_STATUS"
            }
        }"#;
        assert!(parse_server_message(raw_unknown_status).unwrap().is_empty());

        let raw_resumable = br#"{
            "sessionResumptionUpdate": {
                "newHandle": "resume-tok-42",
                "resumable": true
            }
        }"#;
        assert_eq!(
            parse_server_message(raw_resumable).unwrap(),
            vec![GeminiEvent::SessionResumptionUpdate {
                new_handle: Some("resume-tok-42".to_string()),
                resumable: true,
            }]
        );

        let raw_non_resumable_empty_handle = br#"{
            "sessionResumptionUpdate": {
                "newHandle": ""
            }
        }"#;
        assert_eq!(
            parse_server_message(raw_non_resumable_empty_handle).unwrap(),
            vec![GeminiEvent::SessionResumptionUpdate {
                new_handle: None,
                resumable: false,
            }]
        );
    }
}
