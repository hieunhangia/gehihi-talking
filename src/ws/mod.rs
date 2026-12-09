use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use base64::engine::general_purpose::STANDARD;
use base64::read::DecoderReader;
use chrono::{DateTime, Local};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::AppState;
use crate::gemini::client::{self, GeminiReceiver, GeminiSender, GeminiSessionConfig};
use crate::gemini::protocol::{
    FunctionCall, FunctionResponsePayload, GeminiEvent, WEB_SEARCH_TOOL_NAME,
};
use crate::tavily::TavilyClient;

const START_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const CHANNEL_CAPACITY: usize = 64;
const MAX_VIDEO_FRAME_BYTES: usize = 1024 * 1024;
const MAX_VIDEO_FRAME_BASE64_LEN: usize = MAX_VIDEO_FRAME_BYTES.div_ceil(3) * 4;
const MAX_CLIENT_WS_MESSAGE_BYTES: usize = 2 * 1024 * 1024;

/// Control messages sent from the browser client to the backend over WebSocket.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientControlMessage {
    Start {
        voice: Option<String>,
        #[serde(rename = "systemInstruction")]
        system_instruction: Option<String>,
        #[serde(rename = "enableWebSearch")]
        enable_web_search: Option<bool>,
    },
    Text {
        text: String,
    },
    VideoFrame {
        #[serde(rename = "mimeType")]
        mime_type: String,
        data: String,
    },
    AudioStreamEnd,
    Stop,
}

/// Event messages sent from the backend to the browser client over WebSocket.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEventMessage {
    Ready {
        model: String,
        voice: String,
        #[serde(rename = "webSearchEnabled")]
        web_search_enabled: bool,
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
    ToolStatus {
        status: String,
        tool: String,
        query: Option<String>,
    },
    Interrupted,
    TurnComplete,
    GoAway {
        #[serde(rename = "timeLeft")]
        time_left: Option<String>,
    },
    Error {
        message: String,
    },
}

enum StartWaitOutcome {
    Start {
        voice: Option<String>,
        system_instruction: Option<String>,
        enable_web_search: Option<bool>,
    },
    ClientClosed,
    ProtocolError(String),
}

enum GeminiCommand {
    AudioPcm(Bytes),
    VideoFrame {
        mime_type: &'static str,
        base64_data: String,
    },
    AudioStreamEnd,
    Text(String),
    ToolResponse(Vec<FunctionResponsePayload>),
    Close,
}

/// Axum handler that upgrades incoming `GET /ws` requests to a WebSocket session.
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    ws.max_message_size(MAX_CLIENT_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_CLIENT_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| handle_socket(socket, state))
}

/// Augment the base system instruction with current local date/time and, when enabled,
/// guidance to call `web_search` for current or uncertain facts.
pub fn build_effective_system_instruction(
    base: &str,
    web_search_enabled: bool,
    now: DateTime<Local>,
) -> String {
    let trimmed_base = base.trim();
    let timestamp = now.format("%A, %Y-%m-%d %H:%M %:z");
    let mut sections = Vec::new();

    if !trimmed_base.is_empty() {
        sections.push(trimmed_base.to_string());
    }

    sections.push(format!("Current local date and time: {timestamp}."));

    sections.push(
        "When the user shares live camera frames, combine what is visible in the frames with their spoken request to answer naturally and concisely. If the most recent video frame shows a dark screen labeled \"CAMERA OFF\", the user has turned off their camera and you can no longer see them or their surroundings—do NOT describe earlier frames as if you currently see them; if asked what you see right now, clearly state that the camera is currently off and invite them to turn it back on, and resume describing live visuals once normal camera frames arrive again. If they ask you to look at something while no camera frames have been received, politely ask them to turn on the camera."
            .to_string(),
    );

    if web_search_enabled {
        sections.push(format!(
            "You have access to the `{WEB_SEARCH_TOOL_NAME}` tool. You MUST call `{WEB_SEARCH_TOOL_NAME}` for any question requiring current or real-time information (weather, news, dates, prices, events, schedules) OR whenever you are uncertain or lack verified knowledge, rather than guessing or declining to check. After receiving search results, answer concisely in natural spoken language without reading raw URLs aloud."
        ));
    }

    sections.join("\n\n")
}

async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let (voice, system_instruction, requested_web_search) =
        match tokio::time::timeout(START_TIMEOUT, wait_for_start(&mut socket)).await {
            Ok(StartWaitOutcome::Start {
                voice,
                system_instruction,
                enable_web_search,
            }) => (voice, system_instruction, enable_web_search),
            Ok(StartWaitOutcome::ClientClosed) => return,
            Ok(StartWaitOutcome::ProtocolError(message)) => {
                let _ = send_error_and_close(&mut socket, &message).await;
                return;
            }
            Err(_) => {
                let _ = send_error_and_close(
                    &mut socket,
                    "Timed out waiting for 'start' control message",
                )
                .await;
                return;
            }
        };

    let mut session_cfg = GeminiSessionConfig::from(&state.config);
    if let Some(v) = voice.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        session_cfg.voice = v.to_string();
    }

    let base_instruction = system_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&session_cfg.system_instruction);

    let web_search_enabled =
        requested_web_search.unwrap_or(state.config.enable_web_search) && state.tavily.is_some();
    session_cfg.enable_web_search = web_search_enabled;
    session_cfg.system_instruction =
        build_effective_system_instruction(base_instruction, web_search_enabled, Local::now());

    let (mut gemini_tx, gemini_rx) = match client::connect_session(&session_cfg).await {
        Ok(session) => session,
        Err(err) => {
            tracing::warn!(error = %err, "Failed to connect to Gemini Live session");
            let _ =
                send_error_and_close(&mut socket, "Failed to connect to Gemini Live session").await;
            return;
        }
    };

    let ready_msg = ServerEventMessage::Ready {
        model: session_cfg.model.clone(),
        voice: session_cfg.voice.clone(),
        web_search_enabled,
    };
    if send_server_event(&mut socket, &ready_msg).await.is_err() {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, gemini_tx.close()).await;
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, socket.close()).await;
        return;
    }

    let (ws_tx, ws_rx) = socket.split();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (gemini_cmd_tx, gemini_cmd_rx) = mpsc::channel::<GeminiCommand>(CHANNEL_CAPACITY);
    let (ws_out_tx, ws_out_rx) = mpsc::channel::<Message>(CHANNEL_CAPACITY);

    let gemini_writer_handle = tokio::spawn(run_gemini_writer_loop(
        gemini_tx,
        gemini_cmd_rx,
        shutdown_tx.clone(),
    ));
    let ws_writer_handle = tokio::spawn(run_ws_writer_loop(ws_tx, ws_out_rx, shutdown_tx.clone()));

    let outbound_handle = tokio::spawn(run_outbound_loop(
        gemini_rx,
        ws_out_tx.clone(),
        gemini_cmd_tx.clone(),
        state.tavily.clone(),
        shutdown_tx.clone(),
        shutdown_rx.clone(),
    ));
    let inbound_handle = tokio::spawn(run_inbound_loop(
        ws_rx,
        gemini_cmd_tx.clone(),
        shutdown_tx,
        shutdown_rx,
    ));

    let _ = tokio::join!(inbound_handle, outbound_handle);

    let _ = gemini_cmd_tx.try_send(GeminiCommand::Close);
    drop(gemini_cmd_tx);
    drop(ws_out_tx);

    let _ = gemini_writer_handle.await;
    let _ = ws_writer_handle.await;
}

async fn wait_for_start(socket: &mut WebSocket) -> StartWaitOutcome {
    loop {
        match socket.recv().await {
            None | Some(Ok(Message::Close(_))) => return StartWaitOutcome::ClientClosed,
            Some(Err(err)) => {
                tracing::debug!("Browser WebSocket error before start: {err}");
                return StartWaitOutcome::ClientClosed;
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Binary(_))) => {
                return StartWaitOutcome::ProtocolError(
                    "Expected 'start' control message before binary audio".to_string(),
                );
            }
            Some(Ok(Message::Text(text))) => {
                match serde_json::from_str::<ClientControlMessage>(&text) {
                    Ok(ClientControlMessage::Start {
                        voice,
                        system_instruction,
                        enable_web_search,
                    }) => {
                        return StartWaitOutcome::Start {
                            voice,
                            system_instruction,
                            enable_web_search,
                        };
                    }
                    Ok(_) => {
                        return StartWaitOutcome::ProtocolError(
                            "First control message must have type 'start'".to_string(),
                        );
                    }
                    Err(_) => {
                        return StartWaitOutcome::ProtocolError(
                            "Invalid JSON control message".to_string(),
                        );
                    }
                }
            }
        }
    }
}

async fn run_gemini_writer_loop(
    mut gemini_tx: GeminiSender,
    mut cmd_rx: mpsc::Receiver<GeminiCommand>,
    shutdown_tx: watch::Sender<bool>,
) {
    while let Some(cmd) = cmd_rx.recv().await {
        let result = match cmd {
            GeminiCommand::AudioPcm(pcm) => {
                tokio::time::timeout(WRITE_TIMEOUT, gemini_tx.send_audio_pcm(&pcm)).await
            }
            GeminiCommand::VideoFrame {
                mime_type,
                base64_data,
            } => {
                tokio::time::timeout(
                    WRITE_TIMEOUT,
                    gemini_tx.send_video_frame_base64(mime_type, &base64_data),
                )
                .await
            }
            GeminiCommand::AudioStreamEnd => {
                tokio::time::timeout(WRITE_TIMEOUT, gemini_tx.send_audio_stream_end()).await
            }
            GeminiCommand::Text(text) => {
                tokio::time::timeout(WRITE_TIMEOUT, gemini_tx.send_text(&text)).await
            }
            GeminiCommand::ToolResponse(responses) => {
                tokio::time::timeout(WRITE_TIMEOUT, gemini_tx.send_tool_response(&responses)).await
            }
            GeminiCommand::Close => {
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, gemini_tx.close()).await;
                return;
            }
        };

        match result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "Failed to send command to Gemini Live session");
                let _ = shutdown_tx.send(true);
                break;
            }
            Err(_) => {
                tracing::debug!("Timed out sending command to Gemini Live session");
                let _ = shutdown_tx.send(true);
                break;
            }
        }
    }

    let _ = tokio::time::timeout(CLOSE_TIMEOUT, gemini_tx.close()).await;
}

async fn run_ws_writer_loop(
    mut ws_tx: SplitSink<WebSocket, Message>,
    mut out_rx: mpsc::Receiver<Message>,
    shutdown_tx: watch::Sender<bool>,
) {
    while let Some(msg) = out_rx.recv().await {
        match tokio::time::timeout(WRITE_TIMEOUT, ws_tx.send(msg)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "Failed to send message to browser WebSocket");
                let _ = shutdown_tx.send(true);
                break;
            }
            Err(_) => {
                tracing::debug!("Timed out sending message to browser WebSocket");
                let _ = shutdown_tx.send(true);
                break;
            }
        }
    }

    let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
        let _ = ws_tx.send(Message::Close(None)).await;
        let _ = ws_tx.close().await;
    })
    .await;
}

async fn run_outbound_loop(
    mut gemini_rx: GeminiReceiver,
    ws_out_tx: mpsc::Sender<Message>,
    gemini_cmd_tx: mpsc::Sender<GeminiCommand>,
    tavily: Option<TavilyClient>,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut in_flight_tools: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut untracked_tools: Vec<JoinHandle<()>> = Vec::new();

    loop {
        let events_res = tokio::select! {
            _ = shutdown_rx.wait_for(|stopped| *stopped) => break,
            res = gemini_rx.next_events() => res,
        };

        match events_res {
            Ok(Some(events)) => {
                for event in events {
                    match event {
                        GeminiEvent::ToolCall { function_calls } => {
                            in_flight_tools.retain(|_, handle| !handle.is_finished());
                            untracked_tools.retain(|handle| !handle.is_finished());

                            for call in function_calls {
                                let call_id = call.id.clone();
                                let handle = spawn_tool_call(
                                    call,
                                    tavily.clone(),
                                    ws_out_tx.clone(),
                                    gemini_cmd_tx.clone(),
                                );

                                if let Some(id) = call_id {
                                    if let Some(prev) = in_flight_tools.insert(id, handle) {
                                        prev.abort();
                                    }
                                } else {
                                    untracked_tools.push(handle);
                                }
                            }
                        }
                        GeminiEvent::ToolCallCancellation { ids } => {
                            for id in ids {
                                if let Some(handle) = in_flight_tools.remove(&id) {
                                    handle.abort();
                                }
                            }
                        }
                        other => {
                            if let Some(msg) = map_gemini_event(other)
                                && ws_out_tx.send(msg).await.is_err()
                            {
                                let _ = shutdown_tx.send(true);
                                abort_all_tools(&mut in_flight_tools, &mut untracked_tools);
                                return;
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                let _ = shutdown_tx.send(true);
                break;
            }
            Err(err) => {
                tracing::warn!(error = %err, "Error receiving from Gemini Live session");
                let err_msg = ServerEventMessage::Error {
                    message: "Upstream Gemini session error".to_string(),
                };
                if let Ok(payload) = serde_json::to_string(&err_msg) {
                    let _ = ws_out_tx.send(Message::Text(payload.into())).await;
                }
                let _ = shutdown_tx.send(true);
                break;
            }
        }
    }

    abort_all_tools(&mut in_flight_tools, &mut untracked_tools);
}

fn abort_all_tools(
    in_flight_tools: &mut HashMap<String, JoinHandle<()>>,
    untracked_tools: &mut Vec<JoinHandle<()>>,
) {
    for (_, handle) in in_flight_tools.drain() {
        handle.abort();
    }
    for handle in untracked_tools.drain(..) {
        handle.abort();
    }
}

fn spawn_tool_call(
    call: FunctionCall,
    tavily: Option<TavilyClient>,
    ws_out_tx: mpsc::Sender<Message>,
    gemini_cmd_tx: mpsc::Sender<GeminiCommand>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let response = if call.name == WEB_SEARCH_TOOL_NAME {
            execute_web_search_call(&call, tavily.as_ref(), &ws_out_tx).await
        } else {
            json!({ "error": "Unsupported tool" })
        };

        let payload = FunctionResponsePayload {
            id: call.id,
            name: call.name,
            response,
        };
        let _ = gemini_cmd_tx
            .send(GeminiCommand::ToolResponse(vec![payload]))
            .await;
    })
}

async fn execute_web_search_call(
    call: &FunctionCall,
    tavily: Option<&TavilyClient>,
    ws_out_tx: &mpsc::Sender<Message>,
) -> Value {
    let query = call
        .args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty());

    let Some(query) = query else {
        send_tool_status(ws_out_tx, "error", WEB_SEARCH_TOOL_NAME, None).await;
        return json!({ "error": "Missing or empty 'query' argument" });
    };

    let Some(client) = tavily else {
        send_tool_status(
            ws_out_tx,
            "error",
            WEB_SEARCH_TOOL_NAME,
            Some(query.to_string()),
        )
        .await;
        return json!({ "error": "Web search is not configured" });
    };

    send_tool_status(
        ws_out_tx,
        "searching",
        WEB_SEARCH_TOOL_NAME,
        Some(query.to_string()),
    )
    .await;

    match client.search(query).await {
        Ok(res) => {
            send_tool_status(
                ws_out_tx,
                "done",
                WEB_SEARCH_TOOL_NAME,
                Some(query.to_string()),
            )
            .await;
            serde_json::to_value(res).unwrap_or_else(
                |err| json!({ "error": format!("Failed to serialize search results: {err}") }),
            )
        }
        Err(err) => {
            tracing::warn!(error = %err, "Tavily web search failed");
            send_tool_status(
                ws_out_tx,
                "error",
                WEB_SEARCH_TOOL_NAME,
                Some(query.to_string()),
            )
            .await;
            json!({ "error": format!("Web search failed: {err}") })
        }
    }
}

async fn send_tool_status(
    ws_out_tx: &mpsc::Sender<Message>,
    status: &str,
    tool: &str,
    query: Option<String>,
) {
    let event = ServerEventMessage::ToolStatus {
        status: status.to_string(),
        tool: tool.to_string(),
        query,
    };
    if let Ok(payload) = serde_json::to_string(&event) {
        let _ = ws_out_tx.send(Message::Text(payload.into())).await;
    }
}

async fn run_inbound_loop(
    mut ws_rx: SplitStream<WebSocket>,
    gemini_cmd_tx: mpsc::Sender<GeminiCommand>,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        let msg_opt = tokio::select! {
            _ = shutdown_rx.wait_for(|stopped| *stopped) => break,
            msg = ws_rx.next() => msg,
        };

        match msg_opt {
            None | Some(Ok(Message::Close(_))) => {
                let _ = shutdown_tx.send(true);
                break;
            }
            Some(Err(err)) => {
                tracing::debug!("Browser WebSocket receive error: {err}");
                let _ = shutdown_tx.send(true);
                break;
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Binary(pcm_bytes))) => {
                if !pcm_bytes.is_empty()
                    && gemini_cmd_tx
                        .send(GeminiCommand::AudioPcm(pcm_bytes))
                        .await
                        .is_err()
                {
                    let _ = shutdown_tx.send(true);
                    break;
                }
            }
            Some(Ok(Message::Text(text))) => {
                match serde_json::from_str::<ClientControlMessage>(&text) {
                    Ok(ClientControlMessage::Text { text }) => {
                        let trimmed = text.trim();
                        if !trimmed.is_empty()
                            && gemini_cmd_tx
                                .send(GeminiCommand::Text(trimmed.to_string()))
                                .await
                                .is_err()
                        {
                            let _ = shutdown_tx.send(true);
                            break;
                        }
                    }
                    Ok(ClientControlMessage::VideoFrame { mime_type, data }) => {
                        match validate_video_frame(&mime_type, data) {
                            Ok((mime_type, base64_data)) => {
                                match gemini_cmd_tx.try_send(GeminiCommand::VideoFrame {
                                    mime_type,
                                    base64_data,
                                }) {
                                    Ok(()) => {}
                                    Err(mpsc::error::TrySendError::Full(_)) => {
                                        tracing::debug!(
                                            "Dropping video frame due to upstream backpressure"
                                        );
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => {
                                        let _ = shutdown_tx.send(true);
                                        break;
                                    }
                                }
                            }
                            Err(reason) => {
                                tracing::debug!(reason, "Ignoring invalid video frame");
                            }
                        }
                    }
                    Ok(ClientControlMessage::AudioStreamEnd) => {
                        if gemini_cmd_tx
                            .send(GeminiCommand::AudioStreamEnd)
                            .await
                            .is_err()
                        {
                            let _ = shutdown_tx.send(true);
                            break;
                        }
                    }
                    Ok(ClientControlMessage::Stop) => {
                        let _ = shutdown_tx.send(true);
                        break;
                    }
                    Ok(ClientControlMessage::Start { .. }) => {
                        tracing::debug!("Ignoring duplicate 'start' control message");
                    }
                    Err(err) => {
                        tracing::debug!("Ignoring invalid client control JSON: {err}");
                    }
                }
            }
        }
    }
}

fn validate_video_frame(
    mime_type: &str,
    base64_data: String,
) -> Result<(&'static str, String), &'static str> {
    let trimmed_mime = mime_type.trim();
    let normalized_mime = if trimmed_mime.eq_ignore_ascii_case("image/jpeg") {
        "image/jpeg"
    } else if trimmed_mime.eq_ignore_ascii_case("image/png") {
        "image/png"
    } else if trimmed_mime.eq_ignore_ascii_case("image/webp") {
        "image/webp"
    } else {
        return Err("unsupported video frame mimeType");
    };

    let trimmed_data = base64_data.trim();
    if trimmed_data.is_empty() {
        return Err("empty video frame payload");
    }
    if trimmed_data.len() > MAX_VIDEO_FRAME_BASE64_LEN {
        return Err("video frame base64 payload exceeds maximum length");
    }

    let mut reader = DecoderReader::new(trimmed_data.as_bytes(), &STANDARD);
    let mut scratch = [0_u8; 4096];
    let mut decoded_len = 0_usize;
    loop {
        match reader.read(&mut scratch) {
            Ok(0) => break,
            Ok(n) => {
                decoded_len = decoded_len.saturating_add(n);
                if decoded_len > MAX_VIDEO_FRAME_BYTES {
                    return Err("decoded video frame exceeds maximum byte size");
                }
            }
            Err(_) => return Err("invalid base64 video frame payload"),
        }
    }
    if decoded_len == 0 {
        return Err("decoded video frame payload is empty");
    }

    let owned_trimmed = if trimmed_data.len() == base64_data.len() {
        base64_data
    } else {
        trimmed_data.to_string()
    };

    Ok((normalized_mime, owned_trimmed))
}

fn map_gemini_event(event: GeminiEvent) -> Option<Message> {
    let server_event = match event {
        GeminiEvent::AudioChunk { pcm_data, .. } => {
            return Some(Message::Binary(pcm_data.into()));
        }
        GeminiEvent::InputTranscript { text } => ServerEventMessage::InputTranscript { text },
        GeminiEvent::OutputTranscript { text } => ServerEventMessage::OutputTranscript { text },
        GeminiEvent::TextDelta { text } => ServerEventMessage::TextDelta { text },
        GeminiEvent::Interrupted => ServerEventMessage::Interrupted,
        GeminiEvent::TurnComplete => ServerEventMessage::TurnComplete,
        GeminiEvent::GoAway { time_left } => ServerEventMessage::GoAway { time_left },
        GeminiEvent::SetupComplete
        | GeminiEvent::ToolCall { .. }
        | GeminiEvent::ToolCallCancellation { .. } => return None,
    };

    serde_json::to_string(&server_event)
        .ok()
        .map(|payload| Message::Text(payload.into()))
}

async fn send_server_event(socket: &mut WebSocket, event: &ServerEventMessage) -> Result<(), ()> {
    let payload = serde_json::to_string(event).map_err(|_| ())?;
    tokio::time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(payload.into())))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn send_error_and_close(socket: &mut WebSocket, message: &str) -> Result<(), ()> {
    let err_event = ServerEventMessage::Error {
        message: message.to_string(),
    };
    let _ = send_server_event(socket, &err_event).await;
    tokio::time::timeout(CLOSE_TIMEOUT, async {
        let _ = socket.send(Message::Close(None)).await;
        socket.close().await
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::http::HeaderMap;
    use axum::routing::post;
    use axum::{Json, Router};
    use base64::Engine;
    use chrono::TimeZone;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message as TungsteniteMessage;
    use tokio_tungstenite::{accept_hdr_async, connect_async};

    use super::*;
    use crate::build_router;
    use crate::config::AppConfig;

    fn test_app_config(
        ws_url: String,
        secret_key: &str,
        tavily_api_key: Option<&str>,
        tavily_api_url: String,
    ) -> AppConfig {
        AppConfig {
            gemini_api_key: secret_key.to_string(),
            gemini_model: "gemini-4-live".to_string(),
            gemini_voice: "Aoede".to_string(),
            gemini_ws_url: ws_url,
            server_addr: "127.0.0.1:0".parse().unwrap(),
            system_instruction: "Default instruction.".to_string(),
            tavily_api_key: tavily_api_key.map(ToOwned::to_owned),
            tavily_api_url,
            enable_web_search: true,
        }
    }

    async fn spawn_axum_server(
        config: AppConfig,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let state = Arc::new(AppState::new(config).expect("AppState::new"));
        let app = build_router(state);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind axum listener");
        let addr = listener.local_addr().expect("axum local addr");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve axum app");
        });
        (addr, handle)
    }

    #[test]
    fn build_effective_system_instruction_injects_time_and_conditional_search_guidance() {
        let fixed_now = Local.with_ymd_and_hms(2026, 12, 9, 14, 30, 0).unwrap();

        let with_search = build_effective_system_instruction("Be concise.", true, fixed_now);
        assert!(with_search.contains("Be concise."));
        assert!(with_search.contains("Current local date and time: Wednesday, 2026-12-09 14:30"));
        assert!(with_search.contains("CAMERA OFF"));
        assert!(with_search.contains("web_search"));
        assert!(with_search.contains("MUST call"));

        let without_search = build_effective_system_instruction("Be concise.", false, fixed_now);
        assert!(without_search.contains("Be concise."));
        assert!(
            without_search.contains("Current local date and time: Wednesday, 2026-12-09 14:30")
        );
        assert!(without_search.contains("CAMERA OFF"));
        assert!(!without_search.contains("web_search"));
    }

    #[tokio::test]
    async fn ws_proxy_happy_path_end_to_end() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept gemini conn");
            let mut ws = accept_hdr_async(
                stream,
                |_req: &tokio_tungstenite::tungstenite::handshake::server::Request, res| Ok(res),
            )
            .await
            .expect("gemini ws handshake");

            // 1. Verify setup message has custom voice "Kore", injected date/time, and no tools.
            let setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            let setup_json: Value = match setup_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };
            assert_eq!(
                setup_json["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]
                    ["voiceName"],
                json!("Kore")
            );
            let sys_text = setup_json["setup"]["systemInstruction"]["parts"][0]["text"]
                .as_str()
                .expect("systemInstruction text");
            assert!(sys_text.starts_with("Be brief"));
            assert!(sys_text.contains("Current local date and time:"));
            assert!(
                setup_json["setup"].get("tools").is_none(),
                "tools must be omitted when enableWebSearch is overridden to false"
            );
            assert_eq!(
                setup_json["setup"]["contextWindowCompression"]["slidingWindow"],
                json!({})
            );

            // 2. Reply with setupComplete.
            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            // 3. Receive realtimeInput.audio.
            let audio_frame = ws.next().await.expect("audio frame").expect("valid frame");
            let audio_json: Value = match audio_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("audio json"),
                other => panic!("expected text audio frame, got {other:?}"),
            };
            assert_eq!(
                audio_json["realtimeInput"]["audio"]["data"],
                json!(STANDARD.encode([1_u8, 2, 3, 4]))
            );

            // 4. Receive realtimeInput.audioStreamEnd.
            let stream_end_frame = ws
                .next()
                .await
                .expect("audioStreamEnd frame")
                .expect("valid frame");
            let stream_end_json: Value = match stream_end_frame {
                TungsteniteMessage::Text(txt) => {
                    serde_json::from_str(&txt).expect("audioStreamEnd json")
                }
                other => panic!("expected text audioStreamEnd frame, got {other:?}"),
            };
            assert_eq!(
                stream_end_json["realtimeInput"]["audioStreamEnd"],
                json!(true)
            );

            // 5. Receive clientContent text turn.
            let text_frame = ws.next().await.expect("text frame").expect("valid frame");
            let text_json: Value = match text_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("text json"),
                other => panic!("expected text clientContent frame, got {other:?}"),
            };
            assert_eq!(
                text_json["clientContent"]["turns"][0]["parts"][0]["text"],
                json!("Hello")
            );

            // 6. Send back audio chunk + inputTranscription + outputTranscription + interrupted + turnComplete.
            let reply_pcm = vec![0xAA_u8, 0xBB, 0xCC, 0xDD];
            let server_payload = serde_json::to_string(&json!({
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
                    "inputTranscription": { "text": "Hello" },
                    "outputTranscription": { "text": "Hi there!" },
                    "turnComplete": true
                }
            }))
            .unwrap();
            ws.send(TungsteniteMessage::Text(server_payload.into()))
                .await
                .expect("send serverContent");

            // 7. Wait for proxy close.
            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let (axum_addr, axum_handle) = spawn_axum_server(test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            Some("tvly-test-key"),
            "http://127.0.0.1:1/search".to_string(),
        ))
        .await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        // Send start control message overriding enableWebSearch to false.
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"start","voice":"Kore","systemInstruction":"Be brief","enableWebSearch":false}"#
                    .to_string()
                    .into(),
            ))
            .await
            .expect("send start");

        // Expect ready event.
        let ready_frame = client_ws
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");
        let ready_event: ServerEventMessage = match ready_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("ready json"),
            other => panic!("expected text ready frame, got {other:?}"),
        };
        assert_eq!(
            ready_event,
            ServerEventMessage::Ready {
                model: "gemini-4-live".to_string(),
                voice: "Kore".to_string(),
                web_search_enabled: false,
            }
        );

        // Send binary PCM, audio_stream_end, and text turn.
        client_ws
            .send(TungsteniteMessage::Binary(vec![1, 2, 3, 4].into()))
            .await
            .expect("send binary audio");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"audio_stream_end"}"#.to_string().into(),
            ))
            .await
            .expect("send audio_stream_end");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"text","text":"Hello"}"#.to_string().into(),
            ))
            .await
            .expect("send text");

        // Receive interrupted, binary PCM, input_transcript, output_transcript, turn_complete.
        let mut received_binary: Option<Vec<u8>> = None;
        let mut received_events = Vec::new();
        for _ in 0..5 {
            let frame = client_ws
                .next()
                .await
                .expect("expected server frame")
                .expect("valid frame");
            match frame {
                TungsteniteMessage::Binary(bytes) => {
                    received_binary = Some(bytes.to_vec());
                }
                TungsteniteMessage::Text(txt) => {
                    let ev: ServerEventMessage = serde_json::from_str(&txt).expect("event json");
                    received_events.push(ev);
                }
                other => panic!("unexpected frame: {other:?}"),
            }
        }

        assert_eq!(received_binary, Some(vec![0xAA, 0xBB, 0xCC, 0xDD]));
        assert_eq!(
            received_events,
            vec![
                ServerEventMessage::Interrupted,
                ServerEventMessage::InputTranscript {
                    text: "Hello".to_string(),
                },
                ServerEventMessage::OutputTranscript {
                    text: "Hi there!".to_string(),
                },
                ServerEventMessage::TurnComplete,
            ]
        );

        // Send stop and verify clean close.
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"stop"}"#.to_string().into(),
            ))
            .await
            .expect("send stop");

        let close_frame = client_ws.next().await;
        match close_frame {
            None | Some(Ok(TungsteniteMessage::Close(_))) => {}
            other => panic!("expected clean close after stop, got {other:?}"),
        }

        mock_gemini_task.await.expect("mock gemini task");
        axum_handle.abort();
    }

    #[tokio::test]
    async fn ws_proxy_rejects_binary_audio_before_start() {
        let (axum_addr, axum_handle) = spawn_axum_server(test_app_config(
            "ws://127.0.0.1:1".to_string(),
            "secret-api-key",
            None,
            "http://127.0.0.1:1/search".to_string(),
        ))
        .await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        client_ws
            .send(TungsteniteMessage::Binary(vec![1, 2, 3].into()))
            .await
            .expect("send binary before start");

        let err_frame = client_ws
            .next()
            .await
            .expect("expected error frame")
            .expect("valid frame");
        let err_event: ServerEventMessage = match err_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("error json"),
            other => panic!("expected text error frame, got {other:?}"),
        };
        assert!(matches!(err_event, ServerEventMessage::Error { .. }));

        let close_frame = client_ws.next().await;
        match close_frame {
            None | Some(Ok(TungsteniteMessage::Close(_))) => {}
            other => panic!("expected close after error, got {other:?}"),
        }

        axum_handle.abort();
    }

    #[tokio::test]
    async fn ws_proxy_handles_upstream_handshake_failure_without_leaking_api_key() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept gemini conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("gemini ws handshake");
            let _ = ws.next().await;
            let _ = ws.send(TungsteniteMessage::Close(None)).await;
        });

        let secret_key = "super-secret-api-key-12345";
        let (axum_addr, axum_handle) = spawn_axum_server(test_app_config(
            format!("ws://{mock_addr}"),
            secret_key,
            None,
            "http://127.0.0.1:1/search".to_string(),
        ))
        .await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"start"}"#.to_string().into(),
            ))
            .await
            .expect("send start");

        let err_frame = client_ws
            .next()
            .await
            .expect("expected error frame")
            .expect("valid frame");
        let raw_err_text = match err_frame {
            TungsteniteMessage::Text(txt) => txt.to_string(),
            other => panic!("expected text error frame, got {other:?}"),
        };
        assert!(
            !raw_err_text.contains(secret_key),
            "error must not leak API key"
        );
        let err_event: ServerEventMessage =
            serde_json::from_str(&raw_err_text).expect("error json");
        assert!(matches!(err_event, ServerEventMessage::Error { .. }));

        let close_frame = client_ws.next().await;
        match close_frame {
            None | Some(Ok(TungsteniteMessage::Close(_))) => {}
            other => panic!("expected close after upstream failure, got {other:?}"),
        }

        mock_gemini_task.await.expect("mock gemini task");
        axum_handle.abort();
    }

    #[tokio::test]
    async fn ws_proxy_web_search_end_to_end_with_mock_tavily() {
        type CapturedTavilyRequest = Arc<Mutex<Option<(Option<String>, Value)>>>;

        // 1. Start mock Tavily HTTP server.
        let captured_tavily_req: CapturedTavilyRequest = Arc::new(Mutex::new(None));
        let captured_clone = captured_tavily_req.clone();

        let tavily_app = Router::new().route(
            "/search",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let captured = captured_clone.clone();
                async move {
                    let auth = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    *captured.lock().unwrap() = Some((auth, body));
                    Json(json!({
                        "query": "weather in Tokyo today",
                        "answer": "It is sunny and 22C in Tokyo.",
                        "results": [
                            {
                                "title": "Tokyo Weather",
                                "url": "https://weather.example.com/tokyo",
                                "content": "Clear skies with light breeze."
                            }
                        ]
                    }))
                }
            }),
        );
        let tavily_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock tavily");
        let tavily_addr = tavily_listener.local_addr().expect("tavily addr");
        let tavily_handle = tokio::spawn(async move {
            axum::serve(tavily_listener, tavily_app)
                .await
                .expect("serve mock tavily");
        });

        // 2. Start mock Gemini WebSocket server.
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept gemini conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("gemini ws handshake");

            // Verify setup includes web_search functionDeclaration and injected instructions.
            let setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            let setup_json: Value = match setup_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };
            assert_eq!(
                setup_json["setup"]["tools"][0]["functionDeclarations"][0]["name"],
                json!("web_search")
            );
            let sys_text = setup_json["setup"]["systemInstruction"]["parts"][0]["text"]
                .as_str()
                .expect("systemInstruction text");
            assert!(sys_text.contains("Current local date and time:"));
            assert!(sys_text.contains("web_search"));

            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            // Emit a toolCall for web_search.
            let tool_call_msg = serde_json::to_string(&json!({
                "toolCall": {
                    "functionCalls": [
                        {
                            "id": "call-tokyo-1",
                            "name": "web_search",
                            "args": { "query": "weather in Tokyo today" }
                        }
                    ]
                }
            }))
            .unwrap();
            ws.send(TungsteniteMessage::Text(tool_call_msg.into()))
                .await
                .expect("send toolCall");

            // Expect toolResponse containing the Tavily search results.
            let tool_resp_frame = ws
                .next()
                .await
                .expect("toolResponse frame")
                .expect("valid frame");
            let tool_resp_json: Value = match tool_resp_frame {
                TungsteniteMessage::Text(txt) => {
                    serde_json::from_str(&txt).expect("toolResponse json")
                }
                other => panic!("expected text toolResponse frame, got {other:?}"),
            };
            let func_resp = &tool_resp_json["toolResponse"]["functionResponses"][0];
            assert_eq!(func_resp["id"], json!("call-tokyo-1"));
            assert_eq!(func_resp["name"], json!("web_search"));
            assert_eq!(
                func_resp["response"]["answer"],
                json!("It is sunny and 22C in Tokyo.")
            );
            assert_eq!(
                func_resp["response"]["results"][0]["title"],
                json!("Tokyo Weather")
            );

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let mut cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            Some("tvly-e2e-key"),
            format!("http://{tavily_addr}/search"),
        );
        cfg.enable_web_search = false;
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        // Client overrides enableWebSearch to true.
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"start","enableWebSearch":true}"#.to_string().into(),
            ))
            .await
            .expect("send start");

        let ready_frame = client_ws
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");
        let ready_event: ServerEventMessage = match ready_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("ready json"),
            other => panic!("expected text ready frame, got {other:?}"),
        };
        assert_eq!(
            ready_event,
            ServerEventMessage::Ready {
                model: "gemini-4-live".to_string(),
                voice: "Aoede".to_string(),
                web_search_enabled: true,
            }
        );

        // Expect tool_status searching, then tool_status done.
        let searching_frame = client_ws
            .next()
            .await
            .expect("searching status")
            .expect("valid frame");
        let searching_ev: ServerEventMessage = match searching_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("searching json"),
            other => panic!("expected text searching frame, got {other:?}"),
        };
        assert_eq!(
            searching_ev,
            ServerEventMessage::ToolStatus {
                status: "searching".to_string(),
                tool: "web_search".to_string(),
                query: Some("weather in Tokyo today".to_string()),
            }
        );

        let done_frame = client_ws
            .next()
            .await
            .expect("done status")
            .expect("valid frame");
        let done_ev: ServerEventMessage = match done_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("done json"),
            other => panic!("expected text done frame, got {other:?}"),
        };
        assert_eq!(
            done_ev,
            ServerEventMessage::ToolStatus {
                status: "done".to_string(),
                tool: "web_search".to_string(),
                query: Some("weather in Tokyo today".to_string()),
            }
        );

        // Verify mock Tavily received the expected auth header and query.
        let (auth, body) = captured_tavily_req
            .lock()
            .unwrap()
            .clone()
            .expect("tavily should have been called");
        assert_eq!(auth.as_deref(), Some("Bearer tvly-e2e-key"));
        assert_eq!(body["query"], json!("weather in Tokyo today"));

        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"stop"}"#.to_string().into(),
            ))
            .await
            .expect("send stop");
        let _ = client_ws.next().await;

        mock_gemini_task.await.expect("mock gemini task");
        tavily_handle.abort();
        axum_handle.abort();
    }

    #[tokio::test]
    async fn ws_proxy_disables_web_search_when_tavily_unconfigured() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept gemini conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("gemini ws handshake");

            let setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            let setup_json: Value = match setup_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };
            assert!(
                setup_json["setup"].get("tools").is_none(),
                "tools must be omitted when tavily_api_key is None"
            );

            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            None,
            "http://127.0.0.1:1/search".to_string(),
        );
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        // Even if client requests enableWebSearch: true, it must resolve to false without Tavily.
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"start","enableWebSearch":true}"#.to_string().into(),
            ))
            .await
            .expect("send start");

        let ready_frame = client_ws
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");
        let ready_event: ServerEventMessage = match ready_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("ready json"),
            other => panic!("expected text ready frame, got {other:?}"),
        };
        assert_eq!(
            ready_event,
            ServerEventMessage::Ready {
                model: "gemini-4-live".to_string(),
                voice: "Aoede".to_string(),
                web_search_enabled: false,
            }
        );

        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"stop"}"#.to_string().into(),
            ))
            .await
            .expect("send stop");
        let _ = client_ws.next().await;

        mock_gemini_task.await.expect("mock gemini task");
        axum_handle.abort();
    }

    #[test]
    fn validate_video_frame_accepts_valid_and_rejects_invalid_inputs() {
        let payload = vec![0xFF_u8, 0xD8, 0xFF, 0xE0];
        let encoded = STANDARD.encode(&payload);

        assert_eq!(
            validate_video_frame("  IMAGE/JPEG ", encoded.clone()),
            Ok(("image/jpeg", encoded.clone()))
        );
        assert_eq!(
            validate_video_frame("image/png", encoded.clone()),
            Ok(("image/png", encoded.clone()))
        );
        assert_eq!(
            validate_video_frame("image/webp", encoded.clone()),
            Ok(("image/webp", encoded.clone()))
        );
        assert_eq!(
            validate_video_frame("image/jpeg", format!("  {encoded}\n")),
            Ok(("image/jpeg", encoded.clone()))
        );

        assert!(validate_video_frame("image/gif", encoded.clone()).is_err());
        assert!(validate_video_frame("video/mp4", encoded).is_err());
        assert!(validate_video_frame("image/jpeg", "   ".to_string()).is_err());
        assert!(validate_video_frame("image/jpeg", "not!valid!base64".to_string()).is_err());

        // Oversized before decode (string length guard).
        let huge_b64 = "A".repeat(MAX_VIDEO_FRAME_BASE64_LEN + 4);
        assert!(validate_video_frame("image/jpeg", huge_b64).is_err());

        // Oversized after decode (decoded byte length guard: 1 MiB + 1 byte).
        let over_limit_bytes = vec![0xAB_u8; MAX_VIDEO_FRAME_BYTES + 1];
        let over_limit_b64 = STANDARD.encode(&over_limit_bytes);
        assert_eq!(over_limit_b64.len(), MAX_VIDEO_FRAME_BASE64_LEN);
        assert!(validate_video_frame("image/jpeg", over_limit_b64).is_err());

        // Exactly at 1 MiB limit succeeds.
        let exact_limit_bytes = vec![0xAB_u8; MAX_VIDEO_FRAME_BYTES];
        let exact_limit_b64 = STANDARD.encode(&exact_limit_bytes);
        assert_eq!(
            validate_video_frame("image/jpeg", exact_limit_b64.clone())
                .expect("1 MiB frame should be accepted"),
            ("image/jpeg", exact_limit_b64)
        );
    }

    #[tokio::test]
    async fn ws_proxy_video_frame_forwarding_and_invalid_frame_resilience() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let expected_video_bytes = vec![0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let expected_video_b64 = STANDARD.encode(&expected_video_bytes);
        let expected_video_b64_clone = expected_video_b64.clone();

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept gemini conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("gemini ws handshake");

            let _setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            // 1. Expect valid realtimeInput.video frame.
            let video_frame = ws.next().await.expect("video frame").expect("valid frame");
            let video_json: Value = match video_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("video json"),
                other => panic!("expected text video frame, got {other:?}"),
            };
            assert_eq!(
                video_json,
                json!({
                    "realtimeInput": {
                        "video": {
                            "mimeType": "image/jpeg",
                            "data": expected_video_b64_clone
                        }
                    }
                })
            );

            // 2. Invalid video frames must have been dropped; next frames are audio and text.
            let audio_frame = ws.next().await.expect("audio frame").expect("valid frame");
            let audio_json: Value = match audio_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("audio json"),
                other => panic!("expected text audio frame, got {other:?}"),
            };
            assert_eq!(
                audio_json["realtimeInput"]["audio"]["data"],
                json!(STANDARD.encode([5_u8, 6, 7, 8]))
            );

            let text_frame = ws.next().await.expect("text frame").expect("valid frame");
            let text_json: Value = match text_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("text json"),
                other => panic!("expected text turn frame, got {other:?}"),
            };
            assert_eq!(
                text_json["clientContent"]["turns"][0]["parts"][0]["text"],
                json!("What do you see?")
            );

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let (axum_addr, axum_handle) = spawn_axum_server(test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            None,
            "http://127.0.0.1:1/search".to_string(),
        ))
        .await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"start"}"#.to_string().into(),
            ))
            .await
            .expect("send start");

        let _ready_frame = client_ws
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");

        // Send valid video_frame.
        let valid_video_msg = serde_json::to_string(&json!({
            "type": "video_frame",
            "mimeType": "image/jpeg",
            "data": expected_video_b64
        }))
        .unwrap();
        client_ws
            .send(TungsteniteMessage::Text(valid_video_msg.into()))
            .await
            .expect("send valid video_frame");

        // Send invalid video_frame messages (unsupported MIME type, invalid base64).
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"video_frame","mimeType":"image/gif","data":"AAAA"}"#
                    .to_string()
                    .into(),
            ))
            .await
            .expect("send unsupported mime video_frame");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"video_frame","mimeType":"image/jpeg","data":"!!!invalid!!!"}"#
                    .to_string()
                    .into(),
            ))
            .await
            .expect("send invalid base64 video_frame");

        // Subsequent binary audio and text turn in the same session must still succeed.
        client_ws
            .send(TungsteniteMessage::Binary(vec![5, 6, 7, 8].into()))
            .await
            .expect("send binary audio");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"text","text":"What do you see?"}"#.to_string().into(),
            ))
            .await
            .expect("send text");

        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"stop"}"#.to_string().into(),
            ))
            .await
            .expect("send stop");
        let _ = client_ws.next().await;

        mock_gemini_task.await.expect("mock gemini task");
        axum_handle.abort();
    }

    #[tokio::test]
    async fn ws_proxy_rejects_oversized_frame_without_affecting_subsequent_session() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept gemini conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("gemini ws handshake");

            let _setup_frame = ws.next().await.expect("setup frame").expect("valid frame");
            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let (axum_addr, axum_handle) = spawn_axum_server(test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            None,
            "http://127.0.0.1:1/search".to_string(),
        ))
        .await;

        // 1. First client sends an oversized frame (> MAX_CLIENT_WS_MESSAGE_BYTES) and is closed.
        let (mut bad_client, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect bad client");

        let oversized_payload = vec![0x41_u8; MAX_CLIENT_WS_MESSAGE_BYTES + 1];
        let _ = bad_client
            .send(TungsteniteMessage::Binary(oversized_payload.into()))
            .await;

        let bad_next = tokio::time::timeout(Duration::from_secs(5), bad_client.next())
            .await
            .expect("oversized frame should close promptly");
        match bad_next {
            None | Some(Err(_)) | Some(Ok(TungsteniteMessage::Close(_))) => {}
            Some(Ok(other)) => panic!("expected close or error for oversized frame, got {other:?}"),
        }

        // 2. Subsequent valid session on the same server succeeds cleanly.
        let (mut good_client, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect good client");

        good_client
            .send(TungsteniteMessage::Text(
                r#"{"type":"start"}"#.to_string().into(),
            ))
            .await
            .expect("send start");

        let ready_frame = good_client
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");
        let ready_event: ServerEventMessage = match ready_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("ready json"),
            other => panic!("expected text ready frame, got {other:?}"),
        };
        assert_eq!(
            ready_event,
            ServerEventMessage::Ready {
                model: "gemini-4-live".to_string(),
                voice: "Aoede".to_string(),
                web_search_enabled: false,
            }
        );

        good_client
            .send(TungsteniteMessage::Text(
                r#"{"type":"stop"}"#.to_string().into(),
            ))
            .await
            .expect("send stop");
        let _ = good_client.next().await;

        mock_gemini_task.await.expect("mock gemini task");
        axum_handle.abort();
    }
}
