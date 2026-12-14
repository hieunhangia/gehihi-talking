use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use crate::config::AppConfig;
use crate::gemini::protocol::{
    AUDIO_STREAM_END_JSON, FunctionDeclaration, FunctionResponsePayload, GeminiEvent, SetupOptions,
    ThinkingLevel, build_client_text_message, build_context_update_message,
    build_setup_message_with_options, build_tool_response_message, encode_realtime_audio_json,
    encode_realtime_video_base64_json, encode_realtime_video_json, parse_server_message,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SETUP_TIMEOUT: Duration = Duration::from_secs(15);
const UPSTREAM_MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;
const UPSTREAM_MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Configuration for establishing a Gemini Live WebSocket session.
#[derive(Clone)]
pub struct GeminiSessionConfig {
    pub ws_url: String,
    pub api_key: String,
    pub model: String,
    pub voice: String,
    pub language_code: Option<String>,
    pub system_instruction: String,
    pub tool_declarations: Vec<FunctionDeclaration>,
    pub thinking_level: Option<ThinkingLevel>,
    pub proactive_video: bool,
    pub enable_session_resumption: bool,
    pub session_resumption_handle: Option<String>,
}

impl fmt::Debug for GeminiSessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tool_names: Vec<&str> = self
            .tool_declarations
            .iter()
            .map(|decl| decl.name.as_str())
            .collect();
        let redacted_handle = self
            .session_resumption_handle
            .as_ref()
            .map(|_| "[REDACTED]");
        f.debug_struct("GeminiSessionConfig")
            .field("ws_url", &self.ws_url)
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("voice", &self.voice)
            .field("language_code", &self.language_code)
            .field("system_instruction", &self.system_instruction)
            .field("tools", &tool_names)
            .field("thinking_level", &self.thinking_level)
            .field("proactive_video", &self.proactive_video)
            .field("enable_session_resumption", &self.enable_session_resumption)
            .field("session_resumption_handle", &redacted_handle)
            .finish()
    }
}

impl From<&AppConfig> for GeminiSessionConfig {
    fn from(cfg: &AppConfig) -> Self {
        Self {
            ws_url: cfg.gemini_ws_url.clone(),
            api_key: cfg.gemini_api_key.clone(),
            model: cfg.gemini_model.clone(),
            voice: cfg.gemini_voice.clone(),
            language_code: cfg.gemini_language_code.clone(),
            system_instruction: String::new(),
            tool_declarations: Vec::new(),
            thinking_level: cfg.gemini_thinking_level,
            proactive_video: cfg.gemini_proactive_video,
            enable_session_resumption: cfg.gemini_session_resumption,
            session_resumption_handle: None,
        }
    }
}

/// Outgoing WebSocket sender for a connected Gemini Live session.
pub struct GeminiSender {
    sink: SplitSink<WsStream, Message>,
}

impl GeminiSender {
    /// Send a chunk of 16kHz PCM audio to Gemini.
    pub async fn send_audio_pcm(&mut self, pcm_bytes: &[u8]) -> Result<()> {
        let payload = encode_realtime_audio_json(pcm_bytes);
        self.send_text_frame(payload.into()).await
    }

    /// Send a single video frame (e.g., JPEG/PNG/WebP) to Gemini.
    pub async fn send_video_frame(&mut self, mime_type: &str, image_bytes: &[u8]) -> Result<()> {
        if image_bytes.is_empty() || mime_type.trim().is_empty() {
            return Ok(());
        }
        let payload = encode_realtime_video_json(mime_type, image_bytes)?;
        self.send_text_frame(payload.into()).await
    }

    /// Send a single pre-encoded base64 video frame (e.g., JPEG/PNG/WebP) to Gemini.
    pub async fn send_video_frame_base64(
        &mut self,
        mime_type: &str,
        base64_data: &str,
    ) -> Result<()> {
        if base64_data.is_empty() || mime_type.trim().is_empty() {
            return Ok(());
        }
        let payload = encode_realtime_video_base64_json(mime_type, base64_data)?;
        self.send_text_frame(payload.into()).await
    }

    /// Signal the end of the current user audio stream.
    pub async fn send_audio_stream_end(&mut self) -> Result<()> {
        self.send_text_frame(Utf8Bytes::from_static(AUDIO_STREAM_END_JSON))
            .await
    }

    /// Send a completed user text turn to Gemini.
    pub async fn send_text(&mut self, text: &str) -> Result<()> {
        let msg = build_client_text_message(text);
        self.send_json(&msg).await
    }

    /// Send one or more tool execution responses back to Gemini.
    pub async fn send_tool_response(
        &mut self,
        responses: &[FunctionResponsePayload],
    ) -> Result<()> {
        let msg = build_tool_response_message(responses);
        self.send_json(&msg).await
    }

    /// Send a mid-session `BidiGenerateContentContextUpdate` to update system instruction and/or tools.
    pub async fn send_context_update(
        &mut self,
        system_instruction: Option<&str>,
        tools: Option<&[FunctionDeclaration]>,
    ) -> Result<()> {
        let effective_instruction = system_instruction
            .map(str::trim)
            .filter(|text| !text.is_empty());
        if effective_instruction.is_none() && tools.is_none() {
            return Ok(());
        }
        let msg = build_context_update_message(effective_instruction, tools);
        self.send_json(&msg).await
    }

    /// Gracefully close the WebSocket sink.
    pub async fn close(&mut self) -> Result<()> {
        self.sink
            .send(Message::Close(None))
            .await
            .context("Failed to send WebSocket close frame")?;
        self.sink
            .close()
            .await
            .context("Failed to close WebSocket sink")
    }

    async fn send_json(&mut self, value: &serde_json::Value) -> Result<()> {
        let payload =
            serde_json::to_string(value).context("Failed to serialize Gemini client message")?;
        self.send_text_frame(payload.into()).await
    }

    async fn send_text_frame(&mut self, payload: Utf8Bytes) -> Result<()> {
        self.sink
            .send(Message::Text(payload))
            .await
            .context("Failed to send WebSocket text message")
    }
}

/// Incoming WebSocket receiver for a connected Gemini Live session.
pub struct GeminiReceiver {
    stream: SplitStream<WsStream>,
    buffered_events: Vec<GeminiEvent>,
}

impl GeminiReceiver {
    /// Receive the next non-empty batch of [`GeminiEvent`]s, or `None` on clean stream close.
    pub async fn next_events(&mut self) -> Result<Option<Vec<GeminiEvent>>> {
        if !self.buffered_events.is_empty() {
            return Ok(Some(std::mem::take(&mut self.buffered_events)));
        }

        loop {
            match self.stream.next().await {
                None => return Ok(None),
                Some(Err(err)) => return Err(err).context("WebSocket receive error"),
                Some(Ok(Message::Text(text))) => {
                    let events = parse_server_message(text.as_bytes())?;
                    if !events.is_empty() {
                        return Ok(Some(events));
                    }
                }
                Some(Ok(Message::Binary(bytes))) => {
                    let events = parse_server_message(&bytes)?;
                    if !events.is_empty() {
                        return Ok(Some(events));
                    }
                }
                Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
            }
        }
    }
}

/// Connect to the Gemini Live WebSocket endpoint, perform the `setup` handshake,
/// and return split sender and receiver handles.
pub async fn connect_session(cfg: &GeminiSessionConfig) -> Result<(GeminiSender, GeminiReceiver)> {
    let mut request = cfg
        .ws_url
        .as_str()
        .into_client_request()
        .context("Invalid Gemini WebSocket URL")?;

    let api_key_header = HeaderValue::from_str(&cfg.api_key)
        .map_err(|_| anyhow::anyhow!("Invalid Gemini API key header value"))?;
    request
        .headers_mut()
        .insert("x-goog-api-key", api_key_header);

    tracing::debug!(ws_url = %cfg.ws_url, model = %cfg.model, voice = %cfg.voice, "Connecting to Gemini Live WebSocket");

    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(UPSTREAM_MAX_MESSAGE_SIZE))
        .max_frame_size(Some(UPSTREAM_MAX_FRAME_SIZE));

    let (ws_stream, _response) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect_async_with_config(request, Some(ws_config), true),
    )
    .await
    .context("Timed out connecting to Gemini Live WebSocket")?
    .context("Failed to connect to Gemini Live WebSocket")?;

    let (mut sink, mut stream) = ws_stream.split();

    let setup_payload = serde_json::to_string(&build_setup_message_with_options(&SetupOptions {
        model: &cfg.model,
        voice: &cfg.voice,
        language_code: cfg.language_code.as_deref(),
        system_instruction: &cfg.system_instruction,
        tools: &cfg.tool_declarations,
        thinking_level: cfg.thinking_level,
        proactive_video: cfg.proactive_video,
        enable_session_resumption: cfg.enable_session_resumption,
        session_resumption_handle: cfg.session_resumption_handle.as_deref(),
    }))
    .context("Failed to serialize Gemini setup message")?;

    tokio::time::timeout(
        CONNECT_TIMEOUT,
        sink.send(Message::Text(setup_payload.into())),
    )
    .await
    .context("Timed out sending Gemini setup message")?
    .context("Failed to send Gemini setup message")?;

    let buffered_events = tokio::time::timeout(SETUP_TIMEOUT, wait_for_setup_complete(&mut stream))
        .await
        .context("Timed out waiting for Gemini setupComplete")??;

    Ok((
        GeminiSender { sink },
        GeminiReceiver {
            stream,
            buffered_events,
        },
    ))
}

async fn wait_for_setup_complete(stream: &mut SplitStream<WsStream>) -> Result<Vec<GeminiEvent>> {
    let mut buffered_events = Vec::new();

    loop {
        match stream.next().await {
            None => bail!("Gemini WebSocket closed before setupComplete was received"),
            Some(Err(err)) => {
                return Err(err).context("WebSocket error while waiting for setupComplete");
            }
            Some(Ok(Message::Close(frame))) => {
                bail!("{}", format_close_error(frame.as_ref()));
            }
            Some(Ok(Message::Text(text))) => {
                let events = parse_server_message(text.as_bytes())?;
                if let Some(pos) = events
                    .iter()
                    .position(|ev| matches!(ev, GeminiEvent::SetupComplete))
                {
                    for (idx, ev) in events.into_iter().enumerate() {
                        if idx != pos {
                            buffered_events.push(ev);
                        }
                    }
                    return Ok(buffered_events);
                }
                buffered_events.extend(events);
            }
            Some(Ok(Message::Binary(bytes))) => {
                let events = parse_server_message(&bytes)?;
                if let Some(pos) = events
                    .iter()
                    .position(|ev| matches!(ev, GeminiEvent::SetupComplete))
                {
                    for (idx, ev) in events.into_iter().enumerate() {
                        if idx != pos {
                            buffered_events.push(ev);
                        }
                    }
                    return Ok(buffered_events);
                }
                buffered_events.extend(events);
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
        }
    }
}

fn format_close_error(frame: Option<&CloseFrame>) -> String {
    match frame {
        Some(close) if !close.reason.is_empty() => format!(
            "Gemini WebSocket closed before setupComplete (code: {}, reason: {})",
            close.code, close.reason
        ),
        Some(close) => format!(
            "Gemini WebSocket closed before setupComplete (code: {})",
            close.code
        ),
        None => "Gemini WebSocket closed before setupComplete without close frame".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    use super::*;
    use crate::gemini::protocol::FunctionCall;

    fn sample_tool_declaration() -> FunctionDeclaration {
        FunctionDeclaration {
            name: "web_search".to_string(),
            description: "Search the web".to_string(),
            parameters: json!({
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING" }
                },
                "required": ["query"]
            }),
            behavior: None,
        }
    }

    fn test_config(ws_url: String) -> GeminiSessionConfig {
        GeminiSessionConfig {
            ws_url,
            api_key: "secret-test-api-key".to_string(),
            model: "gemini-4-live".to_string(),
            voice: "Aoede".to_string(),
            language_code: None,
            system_instruction: "Be brief.".to_string(),
            tool_declarations: vec![sample_tool_declaration()],
            thinking_level: None,
            proactive_video: false,
            enable_session_resumption: false,
            session_resumption_handle: None,
        }
    }

    #[test]
    fn debug_redacts_api_key_and_converts_from_app_config() {
        let app_cfg = AppConfig {
            gemini_api_key: "secret-key-abc".to_string(),
            gemini_model: "gemini-4-live".to_string(),
            gemini_voice: "Aoede".to_string(),
            gemini_ws_url: "wss://example.com/ws".to_string(),
            server_addr: "127.0.0.1:3000".parse().unwrap(),
            tavily_api_key: Some("tvly-key".to_string()),
            tavily_api_url: "https://api.tavily.com/search".to_string(),
            gemini_language_code: Some("vi-VN".to_string()),
            gemini_thinking_level: Some(ThinkingLevel::Low),
            gemini_proactive_video: true,
            gemini_session_resumption: true,
            gemini_greet_on_connect: true,
        };

        let mut session_cfg = GeminiSessionConfig::from(&app_cfg);
        assert_eq!(session_cfg.ws_url, "wss://example.com/ws");
        assert_eq!(session_cfg.api_key, "secret-key-abc");
        assert!(session_cfg.tool_declarations.is_empty());
        assert_eq!(session_cfg.language_code.as_deref(), Some("vi-VN"));
        assert_eq!(session_cfg.thinking_level, Some(ThinkingLevel::Low));
        assert!(session_cfg.proactive_video);
        assert!(session_cfg.enable_session_resumption);
        assert_eq!(session_cfg.session_resumption_handle, None);

        session_cfg.session_resumption_handle = Some("secret-resumption-handle-xyz".to_string());
        let debug_str = format!("{session_cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains("secret-key-abc"));
        assert!(!debug_str.contains("secret-resumption-handle-xyz"));
    }

    #[tokio::test]
    async fn connect_session_sends_setup_and_streams_events_with_binary_frames() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock ws listener");
        let addr = listener.local_addr().expect("get local addr");

        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept client");
            let mut captured_api_key: Option<String> = None;

            let mut ws = accept_hdr_async(stream, |req: &Request, res: Response| {
                captured_api_key = req
                    .headers()
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                Ok(res)
            })
            .await
            .expect("ws handshake");

            assert_eq!(captured_api_key.as_deref(), Some("secret-test-api-key"));

            // Receive and validate setup message.
            let setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            let setup_json: Value = match setup_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };
            assert_eq!(setup_json["setup"]["model"], json!("models/gemini-4-live"));
            assert_eq!(
                setup_json["setup"]["systemInstruction"]["parts"][0]["text"],
                json!("Be brief.")
            );
            assert_eq!(
                setup_json["setup"]["tools"][0]["functionDeclarations"][0]["name"],
                json!("web_search")
            );

            // Reply with setupComplete inside a Binary WebSocket frame.
            ws.send(Message::Binary(br#"{"setupComplete":{}}"#.to_vec().into()))
                .await
                .expect("send binary setupComplete");

            // Receive client audio frame.
            let audio_frame = ws.next().await.expect("audio frame").expect("valid frame");
            let audio_json: Value = match audio_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid audio json"),
                other => panic!("expected text audio frame, got {other:?}"),
            };
            assert_eq!(
                audio_json["realtimeInput"]["audio"]["mimeType"],
                json!("audio/pcm;rate=16000")
            );
            assert_eq!(
                audio_json["realtimeInput"]["audio"]["data"],
                json!(STANDARD.encode([1_u8, 2, 3, 4]))
            );

            // Receive client video frame.
            let video_frame = ws.next().await.expect("video frame").expect("valid frame");
            let video_json: Value = match video_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid video json"),
                other => panic!("expected text video frame, got {other:?}"),
            };
            assert_eq!(
                video_json["realtimeInput"]["video"]["mimeType"],
                json!("image/jpeg")
            );
            assert_eq!(
                video_json["realtimeInput"]["video"]["data"],
                json!(STANDARD.encode([0xFF_u8, 0xD8, 0xFF, 0xE0]))
            );

            // Receive client text turn.
            let text_frame = ws.next().await.expect("text frame").expect("valid frame");
            let text_json: Value = match text_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid text json"),
                other => panic!("expected text turn frame, got {other:?}"),
            };
            assert_eq!(
                text_json["clientContent"]["turns"][0]["parts"][0]["text"],
                json!("Hello Gemini")
            );
            assert_eq!(text_json["clientContent"]["turnComplete"], json!(true));

            // Send toolCall and toolCallCancellation frames.
            let tool_call_payload = serde_json::to_string(&json!({
                "toolCall": {
                    "functionCalls": [
                        {
                            "id": "call-1",
                            "name": "web_search",
                            "args": { "query": "weather in Paris" }
                        }
                    ]
                }
            }))
            .unwrap();
            ws.send(Message::Text(tool_call_payload.into()))
                .await
                .expect("send toolCall");

            // Receive toolResponse from client.
            let tool_resp_frame = ws
                .next()
                .await
                .expect("toolResponse frame")
                .expect("valid frame");
            let tool_resp_json: Value = match tool_resp_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid toolResponse json"),
                other => panic!("expected text toolResponse frame, got {other:?}"),
            };
            assert_eq!(
                tool_resp_json,
                json!({
                    "toolResponse": {
                        "functionResponses": [
                            {
                                "id": "call-1",
                                "name": "web_search",
                                "response": { "answer": "Sunny" }
                            }
                        ]
                    }
                })
            );

            // Send back audio chunk + outputTranscription + interrupted + turnComplete.
            let reply_pcm = vec![9_u8, 8, 7, 6];
            let server_payload = serde_json::to_vec(&json!({
                "serverContent": {
                    "interrupted": true,
                    "modelTurn": {
                        "parts": [
                            {
                                "inlineData": {
                                    "mimeType": "audio/pcm;rate=24000",
                                    "data": STANDARD.encode(&reply_pcm)
                                }
                            }
                        ]
                    },
                    "outputTranscription": { "text": "Hi user" },
                    "turnComplete": true
                }
            }))
            .unwrap();
            ws.send(Message::Binary(server_payload.into()))
                .await
                .expect("send server response");

            // Wait for client close.
            let _ = ws.next().await;
        });

        let cfg = test_config(format!("ws://{addr}"));
        let (mut sender, mut receiver) = connect_session(&cfg).await.expect("connect_session");

        sender
            .send_audio_pcm(&[1, 2, 3, 4])
            .await
            .expect("send audio");
        // Empty image bytes or blank MIME type should be ignored without sending.
        sender
            .send_video_frame("image/jpeg", &[])
            .await
            .expect("ignore empty video bytes");
        sender
            .send_video_frame("   ", &[0xFF, 0xD8])
            .await
            .expect("ignore blank video mime type");
        sender
            .send_video_frame("image/jpeg", &[0xFF, 0xD8, 0xFF, 0xE0])
            .await
            .expect("send video");
        sender.send_text("Hello Gemini").await.expect("send text");

        let tool_events = receiver
            .next_events()
            .await
            .expect("receive toolCall events")
            .expect("non-empty toolCall batch");
        assert_eq!(
            tool_events,
            vec![GeminiEvent::ToolCall {
                function_calls: vec![FunctionCall {
                    id: Some("call-1".to_string()),
                    name: "web_search".to_string(),
                    args: json!({ "query": "weather in Paris" }),
                }],
            }]
        );

        sender
            .send_tool_response(&[FunctionResponsePayload {
                id: Some("call-1".to_string()),
                name: "web_search".to_string(),
                response: json!({ "answer": "Sunny" }),
                scheduling: None,
            }])
            .await
            .expect("send tool response");

        let events = receiver
            .next_events()
            .await
            .expect("receive events")
            .expect("non-empty batch");

        assert_eq!(
            events,
            vec![
                GeminiEvent::Interrupted,
                GeminiEvent::AudioChunk {
                    mime_type: "audio/pcm;rate=24000".to_string(),
                    pcm_data: vec![9, 8, 7, 6],
                },
                GeminiEvent::OutputTranscript {
                    text: "Hi user".to_string(),
                },
                GeminiEvent::TurnComplete,
            ]
        );

        sender.close().await.expect("close sender");
        server_task.await.expect("server task");
    }

    #[tokio::test]
    async fn connect_session_returns_close_error_without_leaking_api_key() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock ws listener");
        let addr = listener.local_addr().expect("get local addr");

        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept client");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("ws handshake");

            // Read setup message then immediately close with reason.
            let _ = ws.next().await;
            ws.send(Message::Close(Some(CloseFrame {
                code: CloseCode::Policy,
                reason: "invalid model".into(),
            })))
            .await
            .expect("send close");
        });

        let cfg = test_config(format!("ws://{addr}"));
        let err = match connect_session(&cfg).await {
            Ok(_) => panic!("expected error on early close"),
            Err(err) => err,
        };
        let err_msg = format!("{err:#}");

        assert!(
            err_msg.contains("invalid model"),
            "expected close reason in error, got: {err_msg}"
        );
        assert!(
            !err_msg.contains(&cfg.api_key),
            "error message must not leak api_key"
        );

        server_task.await.expect("server task");
    }

    #[tokio::test]
    async fn connect_session_omits_tools_when_declarations_empty() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock ws listener");
        let addr = listener.local_addr().expect("get local addr");

        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept client");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("ws handshake");

            let setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            let setup_json: Value = match setup_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };
            assert!(
                setup_json["setup"].get("tools").is_none(),
                "tools must be omitted when tool_declarations is empty"
            );

            ws.send(Message::Text(r#"{"setupComplete":{}}"#.to_string().into()))
                .await
                .expect("send setupComplete");
            let _ = ws.next().await;
        });

        let mut cfg = test_config(format!("ws://{addr}"));
        cfg.tool_declarations.clear();
        let (mut sender, _receiver) = connect_session(&cfg)
            .await
            .expect("connect_session with tools disabled");
        sender.close().await.expect("close sender");
        server_task.await.expect("server task");
    }

    #[tokio::test]
    async fn connect_session_sends_gemini_4_live_options_and_context_update() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock ws listener");
        let addr = listener.local_addr().expect("get local addr");

        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept client");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("ws handshake");

            let setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            let setup_json: Value = match setup_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };

            assert_eq!(
                setup_json["setup"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
                json!("HIGH")
            );
            assert_eq!(
                setup_json["setup"]["generationConfig"]["speechConfig"]["languageCode"],
                json!("vi-VN")
            );
            assert_eq!(
                setup_json["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]["voice"],
                json!("voice_elderly_warm")
            );
            assert_eq!(
                setup_json["setup"]["proactivity"]["proactiveVideo"],
                json!(true)
            );
            assert_eq!(
                setup_json["setup"]["realtimeInputConfig"]["turnCoverage"],
                json!("TURN_INCLUDES_AUDIO_ACTIVITY_AND_ALL_VIDEO")
            );
            assert_eq!(
                setup_json["setup"]["sessionResumption"]["handle"],
                json!("resume-handle-42")
            );

            ws.send(Message::Text(r#"{"setupComplete":{}}"#.to_string().into()))
                .await
                .expect("send setupComplete");

            let update_frame = ws
                .next()
                .await
                .expect("contextUpdate frame")
                .expect("valid frame");
            let update_json: Value = match update_frame {
                Message::Text(txt) => serde_json::from_str(&txt).expect("valid contextUpdate json"),
                other => panic!("expected text contextUpdate frame, got {other:?}"),
            };
            assert_eq!(
                update_json,
                json!({
                    "contextUpdate": {
                        "systemInstruction": {
                            "parts": [{ "text": "Speak slowly and warmly." }]
                        },
                        "tools": [
                            {
                                "functionDeclarations": [
                                    {
                                        "name": "web_search",
                                        "description": "Search the web",
                                        "parameters": {
                                            "type": "OBJECT",
                                            "properties": {
                                                "query": { "type": "STRING" }
                                            },
                                            "required": ["query"]
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                })
            );

            let next_frame = ws.next().await.expect("close frame").expect("valid frame");
            assert!(
                matches!(next_frame, Message::Close(_)),
                "blank contextUpdate must be a no-op; expected Close, got {next_frame:?}"
            );
        });

        let mut cfg = test_config(format!("ws://{addr}"));
        cfg.voice = "voice_elderly_warm".to_string();
        cfg.language_code = Some("vi-VN".to_string());
        cfg.thinking_level = Some(ThinkingLevel::High);
        cfg.proactive_video = true;
        cfg.enable_session_resumption = true;
        cfg.session_resumption_handle = Some("resume-handle-42".to_string());

        let (mut sender, _receiver) = connect_session(&cfg)
            .await
            .expect("connect_session with Gemini 4 Live options");

        // Blank system instruction with no tools must be a no-op.
        sender
            .send_context_update(Some("   "), None)
            .await
            .expect("blank context update should succeed as no-op");
        sender
            .send_context_update(None, None)
            .await
            .expect("empty context update should succeed as no-op");

        let tools = vec![sample_tool_declaration()];
        sender
            .send_context_update(Some("  Speak slowly and warmly. "), Some(&tools))
            .await
            .expect("send context update");

        sender.close().await.expect("close sender");
        server_task.await.expect("server task");
    }
}
