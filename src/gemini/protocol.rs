use std::borrow::Cow;

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};

const AUDIO_PCM_MIME_TYPE: &str = "audio/pcm;rate=16000";
const REALTIME_AUDIO_PREFIX: &str =
    r#"{"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":""#;
const REALTIME_VIDEO_PREFIX: &str = r#"{"realtimeInput":{"video":{"mimeType":"#;
const REALTIME_VIDEO_DATA_SEP: &str = r#","data":""#;
const REALTIME_MEDIA_SUFFIX: &str = r#""}}}"#;

/// Pre-serialized JSON payload for signaling the end of an audio stream.
pub const AUDIO_STREAM_END_JSON: &str = r#"{"realtimeInput":{"audioStreamEnd":true}}"#;

/// Name of the function-calling tool for live web search.
pub const WEB_SEARCH_TOOL_NAME: &str = "web_search";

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

/// Build the initial `setup` message for a `BidiGenerateContent` WebSocket session.
pub fn build_setup_message(
    model: &str,
    voice: &str,
    system_instruction: &str,
    enable_web_search: bool,
) -> Value {
    let mut setup = Map::new();
    setup.insert("model".to_string(), json!(normalize_model_name(model)));
    setup.insert(
        "generationConfig".to_string(),
        json!({
            "responseModalities": ["AUDIO"],
            "speechConfig": {
                "voiceConfig": {
                    "prebuiltVoiceConfig": {
                        "voiceName": voice
                    }
                }
            }
        }),
    );

    if !system_instruction.trim().is_empty() {
        setup.insert(
            "systemInstruction".to_string(),
            json!({
                "parts": [{ "text": system_instruction }]
            }),
        );
    }

    if enable_web_search {
        setup.insert(
            "tools".to_string(),
            json!([
                {
                    "functionDeclarations": [
                        {
                            "name": WEB_SEARCH_TOOL_NAME,
                            "description": "Search the live web for real-time or up-to-date information (weather, news, dates, prices, events, schedules) or any factual question you are uncertain about or lack verified knowledge for. Always call this tool rather than guessing or refusing to check.",
                            "parameters": {
                                "type": "OBJECT",
                                "properties": {
                                    "query": {
                                        "type": "STRING",
                                        "description": "A concise, specific search query including relevant location, entity, or date."
                                    }
                                },
                                "required": ["query"]
                            }
                        }
                    ]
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

    json!({ "setup": Value::Object(setup) })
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
        let with_instruction_and_search =
            build_setup_message("gemini-4-live", "Aoede", "Be concise.", true);
        assert_eq!(
            with_instruction_and_search["setup"]["model"],
            json!("models/gemini-4-live")
        );
        assert_eq!(
            with_instruction_and_search["setup"]["generationConfig"]["responseModalities"],
            json!(["AUDIO"])
        );
        assert_eq!(
            with_instruction_and_search["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]
                ["prebuiltVoiceConfig"]["voiceName"],
            json!("Aoede")
        );
        assert_eq!(
            with_instruction_and_search["setup"]["systemInstruction"]["parts"][0]["text"],
            json!("Be concise.")
        );
        let decl = &with_instruction_and_search["setup"]["tools"][0]["functionDeclarations"][0];
        assert_eq!(decl["name"], json!(WEB_SEARCH_TOOL_NAME));
        assert_eq!(decl["parameters"]["type"], json!("OBJECT"));
        assert_eq!(
            decl["parameters"]["properties"]["query"]["type"],
            json!("STRING")
        );
        assert_eq!(decl["parameters"]["required"], json!(["query"]));
        assert_eq!(
            with_instruction_and_search["setup"]["inputAudioTranscription"],
            json!({})
        );
        assert_eq!(
            with_instruction_and_search["setup"]["outputAudioTranscription"],
            json!({})
        );
        assert_eq!(
            with_instruction_and_search["setup"]["contextWindowCompression"],
            json!({ "slidingWindow": {} })
        );

        let without_instruction_or_search =
            build_setup_message("models/gemini-4-live", "Puck", "   \n\t ", false);
        assert_eq!(
            without_instruction_or_search["setup"]["model"],
            json!("models/gemini-4-live")
        );
        assert_eq!(
            without_instruction_or_search["setup"]["contextWindowCompression"],
            json!({ "slidingWindow": {} })
        );
        assert!(
            without_instruction_or_search["setup"]
                .get("systemInstruction")
                .is_none()
        );
        assert!(
            without_instruction_or_search["setup"]
                .get("tools")
                .is_none()
        );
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
                name: WEB_SEARCH_TOOL_NAME.to_string(),
                response: json!({ "answer": "Sunny, 24C" }),
            },
            FunctionResponsePayload {
                id: Some(String::new()),
                name: WEB_SEARCH_TOOL_NAME.to_string(),
                response: json!({ "error": "timeout" }),
            },
            FunctionResponsePayload {
                id: None,
                name: WEB_SEARCH_TOOL_NAME.to_string(),
                response: json!({ "ok": true }),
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
}
