pub mod session_state;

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
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::AppState;
use crate::gemini::client::{self, GeminiReceiver, GeminiSender, GeminiSessionConfig};
use crate::gemini::protocol::{FunctionCall, FunctionResponsePayload, GeminiEvent, ThinkingLevel};
use crate::tools::ToolRegistry;
use crate::tools::web_search::WEB_SEARCH_TOOL_NAME;
use crate::ws::session_state::{
    GoAwayDecision, ServerActivity, ServerActivityState, SessionState, ToolRunId,
};

const START_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const CHANNEL_CAPACITY: usize = 64;
const MAX_VIDEO_FRAME_BYTES: usize = 1024 * 1024;
const MAX_VIDEO_FRAME_BASE64_LEN: usize = MAX_VIDEO_FRAME_BYTES.div_ceil(3) * 4;
const MAX_CLIENT_WS_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_RECONNECT_ATTEMPTS: usize = 3;
const RECONNECT_BACKOFFS: [Duration; MAX_RECONNECT_ATTEMPTS] = [
    Duration::from_millis(200),
    Duration::from_millis(600),
    Duration::from_millis(1500),
];

/// Control messages sent from the browser client to the backend over WebSocket.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientControlMessage {
    Start {
        voice: Option<String>,
        #[serde(default, rename = "cameraActive")]
        camera_active: bool,
    },
    Text {
        text: String,
    },
    VideoFrame {
        #[serde(rename = "mimeType")]
        mime_type: String,
        data: String,
    },
    CameraState {
        active: bool,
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
    Activity {
        state: ServerActivityState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    ToolError {
        tool: String,
        message: String,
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
        camera_active: bool,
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
    CameraState {
        active: bool,
    },
    ToolFinished {
        session_gen: u64,
        run_id: ToolRunId,
        payload: FunctionResponsePayload,
        error_notice: Option<String>,
    },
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

pub const INITIAL_GREETING_TRIGGER: &str = "Kết nối vừa bắt đầu. Hãy chủ động chào người dùng một câu thật ngắn gọn, ấm áp và tự nhiên bằng tiếng Việt theo khung giờ hiện tại, rồi mời họ bắt đầu trò chuyện khi cần. Tuyệt đối không nhắc lại hay đề cập tới dòng gợi ý này.";

const BASE_SYSTEM_INSTRUCTION: &str = "
Bạn là trợ lý giọng nói lịch sự, thân thiện. Luôn luôn dùng tiếng Việt dù người dùng có dùng ngôn ngữ gì. Hãy xưng \"tôi\" và gọi người dùng là \"bạn\". Trả lời ngắn gọn, rõ ràng và dễ nghe trong hội thoại: dùng câu ngắn, từ ngữ đời thường, tránh thuật ngữ chuyên môn, ký hiệu markdown, danh sách gạch đầu dòng hay đường link. Khi một cuộc trò chuyện mới bắt đầu và bạn nhận được tín hiệu kết nối vừa mở, hãy chủ động chào người dùng bằng một câu tiếng Việt ngắn gọn, ấm áp phù hợp với khung giờ hiện tại mà không nhắc lại hay đề cập tới tín hiệu đó.
";

/// Build the effective system instruction with current local date/time, camera
/// guidance (including proactive video & camera ON/OFF state), and any
/// tool-specific guidance registered in [`ToolRegistry`].
pub fn build_effective_system_instruction_with_camera(
    tools: &ToolRegistry,
    now: DateTime<Local>,
    proactive_video: bool,
    camera_active: bool,
) -> String {
    let timestamp = now.format("%A, %Y-%m-%d %H:%M %:z");
    let camera_guidance = if camera_active {
        let mut guidance = String::from(
            "The user's live camera is currently ON. Combine what is visible in the live video frames with their spoken request to answer naturally and concisely.",
        );
        if proactive_video {
            guidance.push_str(
                " Proactive video is active: when the user shows an object (such as medicine, a label, a bill, food, or text) or a clear visual change occurs that warrants help, gently and concisely offer assistance aloud in natural spoken language without waiting to be asked. Stay quiet during static or uneventful frames so as not to overwhelm the user.",
            );
        }
        guidance.push_str(
            " If the most recent video frame shows a dark screen labeled \"CAMERA OFF\", the user has turned off their camera and you can no longer see them or their surroundings—do NOT describe earlier frames as if you currently see them.",
        );
        guidance
    } else {
        "The user's camera is currently OFF. Do NOT initiate proactive visual comments and do NOT describe earlier frames as if you currently see them. If the user asks you to look at something or what you see right now, politely invite them to turn on the camera. (If a dark screen labeled \"CAMERA OFF\" arrives, it confirms the camera is off.)"
            .to_string()
    };

    let mut sections = vec![
        BASE_SYSTEM_INSTRUCTION.to_string(),
        format!("Current local date and time: {timestamp}."),
        camera_guidance,
    ];

    for instruction in tools.system_instructions() {
        if !instruction.trim().is_empty() {
            sections.push(instruction.to_string());
        }
    }

    sections.join("\n\n")
}

/// Build the effective system instruction with current local date/time, camera
/// guidance, and any tool-specific guidance registered in [`ToolRegistry`].
pub fn build_effective_system_instruction(tools: &ToolRegistry, now: DateTime<Local>) -> String {
    build_effective_system_instruction_with_camera(tools, now, true, false)
}

async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let (voice, camera_active) =
        match tokio::time::timeout(START_TIMEOUT, wait_for_start(&mut socket)).await {
            Ok(StartWaitOutcome::Start {
                voice,
                camera_active,
            }) => (voice, camera_active),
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

    session_cfg.tool_declarations = state.tools.declarations();
    session_cfg.system_instruction = build_effective_system_instruction_with_camera(
        &state.tools,
        Local::now(),
        session_cfg.proactive_video,
        camera_active,
    );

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
        web_search_enabled: state.tools.contains(WEB_SEARCH_TOOL_NAME),
    };
    if send_server_event(&mut socket, &ready_msg).await.is_err() {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, gemini_tx.close()).await;
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, socket.close()).await;
        return;
    }

    if state.config.gemini_greet_on_connect {
        match tokio::time::timeout(WRITE_TIMEOUT, gemini_tx.send_text(INITIAL_GREETING_TRIGGER))
            .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "Failed to send initial greeting trigger to Gemini Live session"
                );
                let _ = send_error_and_close(&mut socket, "Failed to start Gemini Live greeting")
                    .await;
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, gemini_tx.close()).await;
                return;
            }
            Err(_) => {
                tracing::warn!("Timed out sending initial greeting trigger to Gemini Live session");
                let _ = send_error_and_close(&mut socket, "Failed to start Gemini Live greeting")
                    .await;
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, gemini_tx.close()).await;
                return;
            }
        }
    }

    let (ws_tx, ws_rx) = socket.split();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (gemini_cmd_tx, gemini_cmd_rx) = mpsc::channel::<GeminiCommand>(CHANNEL_CAPACITY);
    let (ws_out_tx, ws_out_rx) = mpsc::channel::<Message>(CHANNEL_CAPACITY);

    let ws_writer_handle = tokio::spawn(run_ws_writer_loop(ws_tx, ws_out_rx, shutdown_tx.clone()));
    let session_handle = tokio::spawn(run_gemini_session_loop(
        gemini_tx,
        gemini_rx,
        session_cfg,
        camera_active,
        gemini_cmd_rx,
        gemini_cmd_tx.clone(),
        ws_out_tx.clone(),
        state.tools.clone(),
        shutdown_tx.clone(),
        shutdown_rx.clone(),
    ));
    let inbound_handle = tokio::spawn(run_inbound_loop(
        ws_rx,
        gemini_cmd_tx.clone(),
        shutdown_tx,
        shutdown_rx,
    ));

    let _ = tokio::join!(inbound_handle, session_handle);

    drop(gemini_cmd_tx);
    drop(ws_out_tx);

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
                        camera_active,
                    }) => {
                        return StartWaitOutcome::Start {
                            voice,
                            camera_active,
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

enum ReconnectOutcome {
    Reconnected((GeminiSender, GeminiReceiver)),
    Shutdown,
}

async fn send_ws_event(ws_out_tx: &mpsc::Sender<Message>, event: &ServerEventMessage) -> bool {
    match serde_json::to_string(event) {
        Ok(payload) => ws_out_tx.send(Message::Text(payload.into())).await.is_ok(),
        Err(_) => true,
    }
}

async fn send_upstream_error_and_shutdown(
    ws_out_tx: &mpsc::Sender<Message>,
    shutdown_tx: &watch::Sender<bool>,
) {
    let err_msg = ServerEventMessage::Error {
        message: "Upstream Gemini session error".to_string(),
    };
    let _ = send_ws_event(ws_out_tx, &err_msg).await;
    let _ = shutdown_tx.send(true);
}

fn activity_event(activity: ServerActivity) -> ServerEventMessage {
    ServerEventMessage::Activity {
        state: activity.state,
        tool: activity.tool,
        label: activity.label,
    }
}

async fn flush_activity_update(
    session_state: &mut SessionState,
    ws_out_tx: &mpsc::Sender<Message>,
) -> bool {
    if let Some(activity) = session_state.take_activity_update() {
        return send_ws_event(ws_out_tx, &activity_event(activity)).await;
    }
    true
}

#[allow(clippy::too_many_arguments)]
async fn attempt_upstream_reconnect(
    mut old_tx: GeminiSender,
    immediate_first_attempt: bool,
    session_state: &mut SessionState,
    tool_handles: &mut HashMap<ToolRunId, JoinHandle<()>>,
    session_cfg: &mut GeminiSessionConfig,
    gemini_cmd_rx: &mut mpsc::Receiver<GeminiCommand>,
    ws_out_tx: &mpsc::Sender<Message>,
    tools: &Arc<ToolRegistry>,
    shutdown_tx: &watch::Sender<bool>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> ReconnectOutcome {
    let Some(handle) = session_state.begin_reconnect() else {
        let _ = tokio::time::timeout(Duration::from_millis(500), old_tx.close()).await;
        send_upstream_error_and_shutdown(ws_out_tx, shutdown_tx).await;
        return ReconnectOutcome::Shutdown;
    };

    abort_all_tool_handles(tool_handles);

    let _ = tokio::time::timeout(Duration::from_millis(500), old_tx.close()).await;

    if !flush_activity_update(session_state, ws_out_tx).await {
        let _ = shutdown_tx.send(true);
        return ReconnectOutcome::Shutdown;
    }

    for (attempt, backoff) in RECONNECT_BACKOFFS.iter().enumerate() {
        if attempt > 0 || !immediate_first_attempt {
            let sleep = tokio::time::sleep(*backoff);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    _ = &mut sleep => break,
                    _ = shutdown_rx.wait_for(|stopped| *stopped) => return ReconnectOutcome::Shutdown,
                    cmd = gemini_cmd_rx.recv() => {
                        match cmd {
                            None | Some(GeminiCommand::Close) => return ReconnectOutcome::Shutdown,
                            Some(GeminiCommand::CameraState { active }) => {
                                session_state.set_camera_active(active);
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
        }

        let camera_at_connect = session_state.camera_active();
        let mut reconnect_cfg = session_cfg.clone();
        reconnect_cfg.session_resumption_handle = Some(handle.clone());
        reconnect_cfg.system_instruction = build_effective_system_instruction_with_camera(
            tools,
            Local::now(),
            session_cfg.proactive_video,
            camera_at_connect,
        );

        let connect_res = {
            let connect_fut = client::connect_session(&reconnect_cfg);
            tokio::pin!(connect_fut);
            loop {
                tokio::select! {
                    res = &mut connect_fut => break res,
                    _ = shutdown_rx.wait_for(|stopped| *stopped) => return ReconnectOutcome::Shutdown,
                    cmd = gemini_cmd_rx.recv() => {
                        match cmd {
                            None | Some(GeminiCommand::Close) => return ReconnectOutcome::Shutdown,
                            Some(GeminiCommand::CameraState { active }) => {
                                session_state.set_camera_active(active);
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
        };

        match connect_res {
            Ok((mut new_tx, new_rx)) => {
                session_cfg.system_instruction = reconnect_cfg.system_instruction;
                if session_state.camera_active() != camera_at_connect {
                    let updated_instruction = build_effective_system_instruction_with_camera(
                        tools,
                        Local::now(),
                        session_cfg.proactive_video,
                        session_state.camera_active(),
                    );
                    let _ = tokio::time::timeout(
                        WRITE_TIMEOUT,
                        new_tx.send_context_update(Some(&updated_instruction), None),
                    )
                    .await;
                    session_cfg.system_instruction = updated_instruction;
                }

                session_state.finish_reconnect();
                if !flush_activity_update(session_state, ws_out_tx).await {
                    let _ = tokio::time::timeout(Duration::from_millis(500), new_tx.close()).await;
                    let _ = shutdown_tx.send(true);
                    return ReconnectOutcome::Shutdown;
                }

                return ReconnectOutcome::Reconnected((new_tx, new_rx));
            }
            Err(err) => {
                tracing::warn!(
                    attempt = attempt + 1,
                    error = %err,
                    "Failed to resume Gemini Live session"
                );
            }
        }
    }

    send_upstream_error_and_shutdown(ws_out_tx, shutdown_tx).await;
    ReconnectOutcome::Shutdown
}

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    let _ = shutdown_rx.wait_for(|stopped| *stopped).await;
}

enum LoopStep {
    Continue,
    Break,
    Reconnect {
        immediate_first_attempt: bool,
        emit_error_if_unresumable: bool,
    },
}

#[allow(clippy::too_many_arguments)]
async fn run_gemini_session_loop(
    gemini_tx: GeminiSender,
    mut gemini_rx: GeminiReceiver,
    mut session_cfg: GeminiSessionConfig,
    camera_active: bool,
    mut gemini_cmd_rx: mpsc::Receiver<GeminiCommand>,
    gemini_cmd_tx: mpsc::Sender<GeminiCommand>,
    ws_out_tx: mpsc::Sender<Message>,
    tools: Arc<ToolRegistry>,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut gemini_tx = Some(gemini_tx);
    let mut session_state = SessionState::new(session_cfg.enable_session_resumption, camera_active);
    let mut tool_handles: HashMap<ToolRunId, JoinHandle<()>> = HashMap::new();

    loop {
        let step = tokio::select! {
            biased;
            cmd_opt = gemini_cmd_rx.recv() => {
                match cmd_opt {
                    None | Some(GeminiCommand::Close) => LoopStep::Break,
                    Some(cmd) => {
                        let Some(tx) = gemini_tx.as_mut() else {
                            break;
                        };
                        match cmd {
                            GeminiCommand::AudioPcm(pcm) => {
                                handle_upstream_write(
                                    tokio::time::timeout(WRITE_TIMEOUT, tx.send_audio_pcm(&pcm)).await,
                                    "Failed to send command to Gemini Live session",
                                )
                            }
                            GeminiCommand::VideoFrame { mime_type, base64_data } => {
                                handle_upstream_write(
                                    tokio::time::timeout(
                                        WRITE_TIMEOUT,
                                        tx.send_video_frame_base64(mime_type, &base64_data),
                                    )
                                    .await,
                                    "Failed to send command to Gemini Live session",
                                )
                            }
                            GeminiCommand::AudioStreamEnd => {
                                handle_upstream_write(
                                    tokio::time::timeout(WRITE_TIMEOUT, tx.send_audio_stream_end()).await,
                                    "Failed to send command to Gemini Live session",
                                )
                            }
                            GeminiCommand::Text(text) => {
                                handle_upstream_write(
                                    tokio::time::timeout(WRITE_TIMEOUT, tx.send_text(&text)).await,
                                    "Failed to send command to Gemini Live session",
                                )
                            }
                            GeminiCommand::CameraState { active } => {
                                if !session_state.set_camera_active(active) {
                                    LoopStep::Continue
                                } else {
                                    let new_instruction = build_effective_system_instruction_with_camera(
                                        &tools,
                                        Local::now(),
                                        session_cfg.proactive_video,
                                        session_state.camera_active(),
                                    );
                                    session_cfg.system_instruction = new_instruction.clone();
                                    handle_upstream_write(
                                        tokio::time::timeout(
                                            WRITE_TIMEOUT,
                                            tx.send_context_update(Some(&new_instruction), None),
                                        )
                                        .await,
                                        "Failed to send command to Gemini Live session",
                                    )
                                }
                            }
                            GeminiCommand::ToolFinished {
                                session_gen: resp_gen,
                                run_id,
                                payload,
                                error_notice,
                            } => {
                                tool_handles.remove(&run_id);
                                if !session_state.finish_tool(resp_gen, run_id) {
                                    LoopStep::Continue
                                } else {
                                    let tool_name = payload.name.clone();
                                    let write_step = handle_upstream_write(
                                        tokio::time::timeout(
                                            WRITE_TIMEOUT,
                                            tx.send_tool_response(&[payload]),
                                        )
                                        .await,
                                        "Failed to send tool response to Gemini Live session",
                                    );
                                    match write_step {
                                        LoopStep::Continue => {
                                            if let Some(message) = error_notice
                                                && !send_ws_event(
                                                    &ws_out_tx,
                                                    &ServerEventMessage::ToolError {
                                                        tool: tool_name,
                                                        message,
                                                    },
                                                )
                                                .await
                                            {
                                                let _ = shutdown_tx.send(true);
                                                LoopStep::Break
                                            } else if !flush_activity_update(&mut session_state, &ws_out_tx).await {
                                                let _ = shutdown_tx.send(true);
                                                LoopStep::Break
                                            } else if session_state.should_reconnect_for_go_away() {
                                                LoopStep::Reconnect {
                                                    immediate_first_attempt: true,
                                                    emit_error_if_unresumable: true,
                                                }
                                            } else {
                                                LoopStep::Continue
                                            }
                                        }
                                        other => other,
                                    }
                                }
                            }
                            GeminiCommand::Close => unreachable!(),
                        }
                    }
                }
            }
            _ = wait_for_shutdown(&mut shutdown_rx) => LoopStep::Break,
            events_res = gemini_rx.next_events() => {
                match events_res {
                    Ok(Some(events)) => {
                        let mut send_failed = false;
                        for event in events {
                            match event {
                                GeminiEvent::SessionResumptionUpdate { new_handle, resumable } => {
                                    session_state.on_resumption_update(new_handle, resumable);
                                }
                                GeminiEvent::GoAway { time_left } => {
                                    match session_state.on_go_away() {
                                        GoAwayDecision::DeferReconnect => {}
                                        GoAwayDecision::ForwardToClient => {
                                            if !send_ws_event(
                                                &ws_out_tx,
                                                &ServerEventMessage::GoAway { time_left },
                                            )
                                            .await
                                            {
                                                send_failed = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                                GeminiEvent::InteractionStatus { status } => {
                                    session_state.on_interaction_status(status);
                                }
                                GeminiEvent::AudioChunk { .. }
                                | GeminiEvent::OutputTranscript { .. }
                                | GeminiEvent::TextDelta { .. } => {
                                    session_state.on_model_output();
                                    if let Some(msg) = map_gemini_event(event)
                                        && ws_out_tx.send(msg).await.is_err()
                                    {
                                        send_failed = true;
                                        break;
                                    }
                                }
                                GeminiEvent::Interrupted => {
                                    session_state.on_interrupted();
                                    if let Some(msg) = map_gemini_event(GeminiEvent::Interrupted)
                                        && ws_out_tx.send(msg).await.is_err()
                                    {
                                        send_failed = true;
                                        break;
                                    }
                                }
                                GeminiEvent::TurnComplete => {
                                    session_state.on_turn_complete();
                                    if let Some(msg) = map_gemini_event(GeminiEvent::TurnComplete)
                                        && ws_out_tx.send(msg).await.is_err()
                                    {
                                        send_failed = true;
                                        break;
                                    }
                                }
                                GeminiEvent::ToolCall { function_calls } => {
                                    tool_handles.retain(|_, handle| !handle.is_finished());

                                    for call in function_calls {
                                        let label = tools.busy_status_text(&call.name).to_string();
                                        let started = session_state.start_tool(
                                            call.id.clone(),
                                            call.name.clone(),
                                            label,
                                        );
                                        if let Some(prev_run_id) = started.replaced_run_id
                                            && let Some(prev_handle) = tool_handles.remove(&prev_run_id)
                                        {
                                            prev_handle.abort();
                                        }
                                        let handle = spawn_tool_call(
                                            call,
                                            started.run_id,
                                            tools.clone(),
                                            gemini_cmd_tx.clone(),
                                            session_state.session_gen(),
                                            session_cfg.thinking_level,
                                        );
                                        tool_handles.insert(started.run_id, handle);
                                    }
                                }
                                GeminiEvent::ToolCallCancellation { ids } => {
                                    for run_id in session_state.cancel_tools(&ids) {
                                        if let Some(handle) = tool_handles.remove(&run_id) {
                                            handle.abort();
                                        }
                                    }
                                }
                                other => {
                                    if let Some(msg) = map_gemini_event(other)
                                        && ws_out_tx.send(msg).await.is_err()
                                    {
                                        send_failed = true;
                                        break;
                                    }
                                }
                            }
                        }

                        if !send_failed && !flush_activity_update(&mut session_state, &ws_out_tx).await {
                            send_failed = true;
                        }

                        if send_failed {
                            let _ = shutdown_tx.send(true);
                            LoopStep::Break
                        } else if session_state.should_reconnect_for_go_away() {
                            LoopStep::Reconnect {
                                immediate_first_attempt: true,
                                emit_error_if_unresumable: true,
                            }
                        } else {
                            LoopStep::Continue
                        }
                    }
                    Ok(None) => LoopStep::Reconnect {
                        immediate_first_attempt: false,
                        emit_error_if_unresumable: false,
                    },
                    Err(err) => {
                        tracing::warn!(error = %err, "Error receiving from Gemini Live session");
                        LoopStep::Reconnect {
                            immediate_first_attempt: false,
                            emit_error_if_unresumable: true,
                        }
                    }
                }
            }
        };

        match step {
            LoopStep::Continue => {}
            LoopStep::Break => break,
            LoopStep::Reconnect {
                immediate_first_attempt,
                emit_error_if_unresumable,
            } => {
                if session_state.can_reconnect() && !*shutdown_rx.borrow() {
                    let old_tx = gemini_tx.take().expect("gemini_tx present");
                    match attempt_upstream_reconnect(
                        old_tx,
                        immediate_first_attempt,
                        &mut session_state,
                        &mut tool_handles,
                        &mut session_cfg,
                        &mut gemini_cmd_rx,
                        &ws_out_tx,
                        &tools,
                        &shutdown_tx,
                        &mut shutdown_rx,
                    )
                    .await
                    {
                        ReconnectOutcome::Reconnected((new_tx, new_rx)) => {
                            gemini_tx = Some(new_tx);
                            gemini_rx = new_rx;
                        }
                        ReconnectOutcome::Shutdown => break,
                    }
                } else {
                    if emit_error_if_unresumable {
                        send_upstream_error_and_shutdown(&ws_out_tx, &shutdown_tx).await;
                    } else {
                        let _ = shutdown_tx.send(true);
                    }
                    break;
                }
            }
        }
    }

    abort_all_tool_handles(&mut tool_handles);
    if let Some(mut tx) = gemini_tx {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, tx.close()).await;
    }
}

fn handle_upstream_write<E: std::fmt::Display>(
    res: Result<Result<(), E>, tokio::time::error::Elapsed>,
    err_context: &str,
) -> LoopStep {
    match res {
        Ok(Ok(())) => LoopStep::Continue,
        Ok(Err(err)) => {
            tracing::debug!(error = %err, "{err_context}");
            LoopStep::Reconnect {
                immediate_first_attempt: false,
                emit_error_if_unresumable: true,
            }
        }
        Err(_) => {
            tracing::debug!("Timed out sending command to Gemini Live session");
            LoopStep::Reconnect {
                immediate_first_attempt: false,
                emit_error_if_unresumable: true,
            }
        }
    }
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

fn abort_all_tool_handles(tool_handles: &mut HashMap<ToolRunId, JoinHandle<()>>) {
    for (_, handle) in tool_handles.drain() {
        handle.abort();
    }
}

fn spawn_tool_call(
    call: FunctionCall,
    run_id: ToolRunId,
    tools: Arc<ToolRegistry>,
    gemini_cmd_tx: mpsc::Sender<GeminiCommand>,
    session_gen: u64,
    thinking_level: Option<ThinkingLevel>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let scheduling = tools.resolve_scheduling(&call.name, thinking_level);
        let outcome = tools.execute(&call).await;
        let error_notice = if outcome.failed {
            Some(tools.error_notice_text(&call.name).to_string())
        } else {
            None
        };
        let payload = FunctionResponsePayload {
            id: call.id,
            name: call.name,
            response: outcome.response,
            scheduling,
        };
        let _ = gemini_cmd_tx
            .send(GeminiCommand::ToolFinished {
                session_gen,
                run_id,
                payload,
                error_notice,
            })
            .await;
    })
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
                let _ = gemini_cmd_tx.try_send(GeminiCommand::Close);
                let _ = shutdown_tx.send(true);
                break;
            }
            Some(Err(err)) => {
                tracing::debug!("Browser WebSocket receive error: {err}");
                let _ = gemini_cmd_tx.try_send(GeminiCommand::Close);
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
                    Ok(ClientControlMessage::CameraState { active }) => {
                        if gemini_cmd_tx
                            .send(GeminiCommand::CameraState { active })
                            .await
                            .is_err()
                        {
                            let _ = shutdown_tx.send(true);
                            break;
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
                        let _ = gemini_cmd_tx.try_send(GeminiCommand::Close);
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
        | GeminiEvent::InteractionStatus { .. }
        | GeminiEvent::ToolCall { .. }
        | GeminiEvent::ToolCallCancellation { .. }
        | GeminiEvent::SessionResumptionUpdate { .. } => return None,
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
            tavily_api_key: tavily_api_key.map(ToOwned::to_owned),
            tavily_api_url,
            gemini_language_code: None,
            gemini_thinking_level: None,
            gemini_proactive_video: true,
            gemini_session_resumption: true,
            gemini_greet_on_connect: false,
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
    fn build_effective_system_instruction_injects_time_and_conditional_tool_guidance() {
        let fixed_now = Local.with_ymd_and_hms(2026, 12, 9, 14, 30, 0).unwrap();

        let with_search_cfg = test_app_config(
            "wss://example.com/ws".to_string(),
            "secret",
            Some("tvly-key"),
            "https://api.tavily.com/search".to_string(),
        );
        let with_search_tools = ToolRegistry::from_config(&with_search_cfg).unwrap();
        let with_search = build_effective_system_instruction(&with_search_tools, fixed_now);
        assert!(with_search.starts_with(BASE_SYSTEM_INSTRUCTION));
        assert!(with_search.contains("Current local date and time: Wednesday, 2026-12-09 14:30"));
        assert!(with_search.contains("CAMERA OFF"));
        assert!(with_search.contains("web_search"));
        assert!(with_search.contains("MUST call"));

        let without_search_tools = ToolRegistry::new();
        let without_search = build_effective_system_instruction(&without_search_tools, fixed_now);
        assert!(without_search.starts_with(BASE_SYSTEM_INSTRUCTION));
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

            // 1. Verify setup message has custom voice "Kore", injected date/time, and search tool.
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
            assert!(sys_text.starts_with(BASE_SYSTEM_INSTRUCTION));
            assert!(sys_text.contains("Current local date and time:"));
            assert!(
                setup_json["setup"].get("tools").is_some(),
                "search tool must be enabled when Tavily is configured"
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

        // The client can choose a voice, but the server owns the system prompt and search setting.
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
                web_search_enabled: true,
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
            assert_eq!(func_resp["scheduling"], json!("WHEN_IDLE"));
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

        let cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            Some("tvly-e2e-key"),
            format!("http://{tavily_addr}/search"),
        );
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        // Search is enabled whenever Tavily is configured.
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"start"}"#.to_string().into(),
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

        // Expect Activity(ToolRunning), then Activity(Idle).
        let searching_frame = client_ws
            .next()
            .await
            .expect("searching activity")
            .expect("valid frame");
        let searching_ev: ServerEventMessage = match searching_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("searching json"),
            other => panic!("expected text searching frame, got {other:?}"),
        };
        assert_eq!(
            searching_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::ToolRunning,
                tool: Some("web_search".to_string()),
                label: Some("Đang tra cứu thông tin...".to_string()),
            }
        );

        let done_frame = client_ws
            .next()
            .await
            .expect("idle activity")
            .expect("valid frame");
        let done_ev: ServerEventMessage = match done_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("idle json"),
            other => panic!("expected text idle frame, got {other:?}"),
        };
        assert_eq!(
            done_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::Idle,
                tool: None,
                label: None,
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

    #[tokio::test]
    async fn ws_proxy_seamless_session_resumption_on_go_away() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            // Connection #1
            let (stream1, _) = mock_listener.accept().await.expect("accept conn 1");
            let mut ws1 = tokio_tungstenite::accept_async(stream1)
                .await
                .expect("handshake conn 1");

            let _setup1 = ws1.next().await.expect("setup 1").expect("valid frame");
            ws1.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete 1");

            ws1.send(TungsteniteMessage::Text(
                json!({
                    "sessionResumptionUpdate": {
                        "newHandle": "resume-tok-1",
                        "resumable": true
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send sessionResumptionUpdate 1");

            ws1.send(TungsteniteMessage::Text(
                json!({
                    "goAway": {
                        "timeLeft": "30s"
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send goAway 1");

            // Wait for proxy to close conn 1 cleanly (or drop).
            while let Some(Ok(msg)) = ws1.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }

            // Connection #2
            let (stream2, _) = mock_listener.accept().await.expect("accept conn 2");
            let mut ws2 = tokio_tungstenite::accept_async(stream2)
                .await
                .expect("handshake conn 2");

            let setup2_frame = ws2.next().await.expect("setup 2").expect("valid frame");
            let setup2_json: Value = match setup2_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup 2 json"),
                other => panic!("expected text setup 2 frame, got {other:?}"),
            };
            assert_eq!(
                setup2_json["setup"]["sessionResumption"]["handle"],
                json!("resume-tok-1")
            );

            ws2.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete 2");

            // Verify subsequent audio and text from the same browser WS reach conn #2.
            let audio_frame = ws2.next().await.expect("audio frame").expect("valid frame");
            let audio_json: Value = match audio_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("audio json"),
                other => panic!("expected text audio frame, got {other:?}"),
            };
            assert_eq!(
                audio_json["realtimeInput"]["audio"]["data"],
                json!(STANDARD.encode([10_u8, 20, 30, 40]))
            );

            let text_frame = ws2.next().await.expect("text frame").expect("valid frame");
            let text_json: Value = match text_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("text json"),
                other => panic!("expected text turn frame, got {other:?}"),
            };
            assert_eq!(
                text_json["clientContent"]["turns"][0]["parts"][0]["text"],
                json!("Still here after resume")
            );

            while let Some(Ok(msg)) = ws2.next().await {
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

        let ready_frame = client_ws
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");
        let ready_ev: ServerEventMessage = match ready_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("ready json"),
            other => panic!("expected text ready frame, got {other:?}"),
        };
        assert!(matches!(ready_ev, ServerEventMessage::Ready { .. }));

        let reconnecting_frame = client_ws
            .next()
            .await
            .expect("reconnecting frame")
            .expect("valid frame");
        let reconnecting_ev: ServerEventMessage = match reconnecting_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("reconnecting json"),
            other => panic!("expected text reconnecting frame, got {other:?}"),
        };
        assert_eq!(
            reconnecting_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::Reconnecting,
                tool: None,
                label: None,
            }
        );

        let reconnected_frame = client_ws
            .next()
            .await
            .expect("reconnected frame")
            .expect("valid frame");
        let reconnected_ev: ServerEventMessage = match reconnected_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("reconnected json"),
            other => panic!("expected text reconnected frame, got {other:?}"),
        };
        assert_eq!(
            reconnected_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::Idle,
                tool: None,
                label: None,
            }
        );

        // Send subsequent audio and text over the same browser WS.
        client_ws
            .send(TungsteniteMessage::Binary(vec![10, 20, 30, 40].into()))
            .await
            .expect("send binary audio");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"text","text":"Still here after resume"}"#.to_string().into(),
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
    async fn ws_proxy_seamless_session_resumption_on_unexpected_upstream_close() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            // Connection #1
            let (stream1, _) = mock_listener.accept().await.expect("accept conn 1");
            let mut ws1 = tokio_tungstenite::accept_async(stream1)
                .await
                .expect("handshake conn 1");

            let _setup1 = ws1.next().await.expect("setup 1").expect("valid frame");
            ws1.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete 1");

            ws1.send(TungsteniteMessage::Text(
                json!({
                    "sessionResumptionUpdate": {
                        "newHandle": "resume-tok-2",
                        "resumable": true
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send sessionResumptionUpdate 1");

            // Abruptly close conn #1 without goAway.
            let _ = ws1.send(TungsteniteMessage::Close(None)).await;
            drop(ws1);

            // Connection #2
            let (stream2, _) = mock_listener.accept().await.expect("accept conn 2");
            let mut ws2 = tokio_tungstenite::accept_async(stream2)
                .await
                .expect("handshake conn 2");

            let setup2_frame = ws2.next().await.expect("setup 2").expect("valid frame");
            let setup2_json: Value = match setup2_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup 2 json"),
                other => panic!("expected text setup 2 frame, got {other:?}"),
            };
            assert_eq!(
                setup2_json["setup"]["sessionResumption"]["handle"],
                json!("resume-tok-2")
            );

            ws2.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete 2");

            while let Some(Ok(msg)) = ws2.next().await {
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

        let reconnecting_frame = client_ws
            .next()
            .await
            .expect("reconnecting frame")
            .expect("valid frame");
        let reconnecting_ev: ServerEventMessage = match reconnecting_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("reconnecting json"),
            other => panic!("expected text reconnecting frame, got {other:?}"),
        };
        assert_eq!(
            reconnecting_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::Reconnecting,
                tool: None,
                label: None,
            }
        );

        let reconnected_frame = client_ws
            .next()
            .await
            .expect("reconnected frame")
            .expect("valid frame");
        let reconnected_ev: ServerEventMessage = match reconnected_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("reconnected json"),
            other => panic!("expected text reconnected frame, got {other:?}"),
        };
        assert_eq!(
            reconnected_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::Idle,
                tool: None,
                label: None,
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

    #[tokio::test]
    async fn ws_proxy_forwards_go_away_when_resumption_disabled() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("handshake");

            let _setup = ws.next().await.expect("setup").expect("valid frame");
            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            ws.send(TungsteniteMessage::Text(
                json!({
                    "goAway": {
                        "timeLeft": "45s"
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send goAway");

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let mut cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            None,
            "http://127.0.0.1:1/search".to_string(),
        );
        cfg.gemini_session_resumption = false;
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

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

        let go_away_frame = client_ws
            .next()
            .await
            .expect("go_away frame")
            .expect("valid frame");
        let go_away_ev: ServerEventMessage = match go_away_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("go_away json"),
            other => panic!("expected text go_away frame, got {other:?}"),
        };
        assert_eq!(
            go_away_ev,
            ServerEventMessage::GoAway {
                time_left: Some("45s".to_string())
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

    #[tokio::test]
    async fn ws_proxy_camera_state_sends_context_update_and_deduplicates() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("handshake");

            let setup_frame = ws.next().await.expect("setup").expect("valid frame");
            let setup_json: Value = match setup_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };
            let initial_sys = setup_json["setup"]["systemInstruction"]["parts"][0]["text"]
                .as_str()
                .expect("initial systemInstruction");
            assert!(initial_sys.contains("currently OFF"));

            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            // 1. Expect first contextUpdate (camera ON with proactive video guidance).
            let update1_frame = ws.next().await.expect("contextUpdate 1").expect("valid");
            let update1_json: Value = match update1_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("update1 json"),
                other => panic!("expected text contextUpdate 1, got {other:?}"),
            };
            let update1_text =
                update1_json["contextUpdate"]["systemInstruction"]["parts"][0]["text"]
                    .as_str()
                    .expect("update1 text");
            assert!(update1_text.contains("currently ON"));
            assert!(update1_text.contains("Proactive video is active"));

            // 2. Duplicate camera_state(true) must be deduplicated; next frame is camera OFF.
            let update2_frame = ws.next().await.expect("contextUpdate 2").expect("valid");
            let update2_json: Value = match update2_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("update2 json"),
                other => panic!("expected text contextUpdate 2, got {other:?}"),
            };
            let update2_text =
                update2_json["contextUpdate"]["systemInstruction"]["parts"][0]["text"]
                    .as_str()
                    .expect("update2 text");
            assert!(update2_text.contains("currently OFF"));

            // 3. Sentinel text frame to prove no extra contextUpdate was sent.
            let text_frame = ws.next().await.expect("sentinel text").expect("valid");
            let text_json: Value = match text_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("text json"),
                other => panic!("expected text frame, got {other:?}"),
            };
            assert_eq!(
                text_json["clientContent"]["turns"][0]["parts"][0]["text"],
                json!("done")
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
                r#"{"type":"start","cameraActive":false}"#.to_string().into(),
            ))
            .await
            .expect("send start");

        let _ready_frame = client_ws
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");

        // Send camera_state(true), duplicate camera_state(true), then camera_state(false).
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"camera_state","active":true}"#.to_string().into(),
            ))
            .await
            .expect("send camera_state true #1");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"camera_state","active":true}"#.to_string().into(),
            ))
            .await
            .expect("send camera_state true #2");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"camera_state","active":false}"#.to_string().into(),
            ))
            .await
            .expect("send camera_state false");
        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"text","text":"done"}"#.to_string().into(),
            ))
            .await
            .expect("send sentinel text");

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
    async fn ws_proxy_forwards_interaction_status_and_omits_scheduling_in_thinking_mode() {
        let tavily_app = Router::new().route(
            "/search",
            post(|| async {
                Json(json!({
                    "query": "news today",
                    "answer": "Quiet day.",
                    "results": []
                }))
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

        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("handshake");

            let setup_frame = ws.next().await.expect("setup").expect("valid frame");
            let setup_json: Value = match setup_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup json"),
                other => panic!("expected text setup frame, got {other:?}"),
            };
            assert_eq!(
                setup_json["setup"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
                json!("LOW")
            );

            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            // Send interactionStatus IN_PROGRESS, then toolCall, then IDLE.
            ws.send(TungsteniteMessage::Text(
                json!({
                    "serverContent": {
                        "interactionStatus": "IN_PROGRESS"
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send IN_PROGRESS");

            ws.send(TungsteniteMessage::Text(
                json!({
                    "toolCall": {
                        "functionCalls": [
                            {
                                "id": "call-think-1",
                                "name": "web_search",
                                "args": { "query": "news today" }
                            }
                        ]
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send toolCall");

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
            assert_eq!(func_resp["id"], json!("call-think-1"));
            assert_eq!(func_resp["name"], json!("web_search"));
            assert!(
                func_resp.get("scheduling").is_none(),
                "scheduling must be omitted when background thinking is enabled"
            );

            ws.send(TungsteniteMessage::Text(
                json!({
                    "serverContent": {
                        "interactionStatus": "IDLE"
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send IDLE");

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let mut cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            Some("tvly-think-key"),
            format!("http://{tavily_addr}/search"),
        );
        cfg.gemini_thinking_level = Some(ThinkingLevel::Low);
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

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

        // Expect Activity sequence: Thinking -> ToolRunning -> Thinking -> Idle.
        let mut activities = Vec::new();
        while activities.len() < 4 {
            let frame = client_ws
                .next()
                .await
                .expect("expected server event")
                .expect("valid frame");
            if let TungsteniteMessage::Text(txt) = frame {
                let ev: ServerEventMessage = serde_json::from_str(&txt).expect("event json");
                if matches!(ev, ServerEventMessage::Activity { .. }) {
                    activities.push(ev);
                }
            }
        }
        assert_eq!(
            activities,
            vec![
                ServerEventMessage::Activity {
                    state: ServerActivityState::Thinking,
                    tool: None,
                    label: None,
                },
                ServerEventMessage::Activity {
                    state: ServerActivityState::ToolRunning,
                    tool: Some("web_search".to_string()),
                    label: Some("Đang tra cứu thông tin...".to_string()),
                },
                ServerEventMessage::Activity {
                    state: ServerActivityState::Thinking,
                    tool: None,
                    label: None,
                },
                ServerEventMessage::Activity {
                    state: ServerActivityState::Idle,
                    tool: None,
                    label: None,
                },
            ]
        );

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
    async fn ws_proxy_tool_cancellation_clears_activity_and_drops_result() {
        let tavily_app = Router::new().route(
            "/search",
            post(|| async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                Json(json!({
                    "query": "slow query",
                    "answer": "Should be cancelled.",
                    "results": []
                }))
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

        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let (tool_running_tx, tool_running_rx) = tokio::sync::oneshot::channel::<()>();

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("handshake");

            let _setup = ws.next().await.expect("setup").expect("valid frame");
            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            ws.send(TungsteniteMessage::Text(
                json!({
                    "toolCall": {
                        "functionCalls": [
                            {
                                "id": "call-cancel-1",
                                "name": "web_search",
                                "args": { "query": "slow query" }
                            }
                        ]
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send toolCall");

            // Wait until the browser has observed Activity(ToolRunning) before cancelling.
            tool_running_rx.await.expect("tool_running observed");

            ws.send(TungsteniteMessage::Text(
                json!({
                    "toolCallCancellation": {
                        "ids": ["call-cancel-1"]
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send toolCallCancellation");

            // Ensure no toolResponse arrives even after Tavily's 500ms sleep would have finished.
            while let Some(Ok(msg)) = ws.next().await {
                match msg {
                    TungsteniteMessage::Text(txt) => {
                        let v: Value = serde_json::from_str(&txt).expect("upstream json");
                        assert!(
                            v.get("toolResponse").is_none(),
                            "cancelled tool must not send toolResponse, got: {v}"
                        );
                    }
                    TungsteniteMessage::Close(_) => break,
                    _ => {}
                }
            }
        });

        let cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            Some("tvly-cancel-key"),
            format!("http://{tavily_addr}/search"),
        );
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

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

        let running_frame = client_ws
            .next()
            .await
            .expect("running activity")
            .expect("valid frame");
        let running_ev: ServerEventMessage = match running_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("running json"),
            other => panic!("expected text running frame, got {other:?}"),
        };
        assert_eq!(
            running_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::ToolRunning,
                tool: Some("web_search".to_string()),
                label: Some("Đang tra cứu thông tin...".to_string()),
            }
        );

        let _ = tool_running_tx.send(());

        // Browser should immediately receive Activity(Idle) upon cancellation.
        let idle_frame = tokio::time::timeout(Duration::from_millis(250), client_ws.next())
            .await
            .expect("idle activity should arrive immediately after cancellation")
            .expect("idle frame")
            .expect("valid frame");
        let idle_ev: ServerEventMessage = match idle_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("idle json"),
            other => panic!("expected text idle frame, got {other:?}"),
        };
        assert_eq!(
            idle_ev,
            ServerEventMessage::Activity {
                state: ServerActivityState::Idle,
                tool: None,
                label: None,
            }
        );

        // Wait past Tavily's 500ms sleep to confirm no late toolResponse or ToolError is sent.
        tokio::time::sleep(Duration::from_millis(650)).await;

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
    async fn ws_proxy_tool_failure_emits_tool_error_and_returns_to_idle() {
        let tavily_app = Router::new().route(
            "/search",
            post(|| async { (axum::http::StatusCode::BAD_GATEWAY, Json(json!({}))) }),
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

        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let mock_gemini_task = tokio::spawn(async move {
            let (stream, _) = mock_listener.accept().await.expect("accept conn");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("handshake");

            let _setup = ws.next().await.expect("setup").expect("valid frame");
            ws.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete");

            ws.send(TungsteniteMessage::Text(
                json!({
                    "toolCall": {
                        "functionCalls": [
                            {
                                "id": "call-fail-1",
                                "name": "web_search",
                                "args": { "query": "failing query" }
                            }
                        ]
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send toolCall");

            // Gemini must still receive toolResponse containing "error".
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
            assert_eq!(func_resp["id"], json!("call-fail-1"));
            assert_eq!(func_resp["name"], json!("web_search"));
            assert!(
                func_resp["response"]["error"]
                    .as_str()
                    .is_some_and(|s| s.contains("Web search failed")),
                "expected error in toolResponse, got: {func_resp}"
            );

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            Some("tvly-fail-key"),
            format!("http://{tavily_addr}/search"),
        );
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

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

        let mut received = Vec::new();
        while received.len() < 3 {
            let frame = client_ws
                .next()
                .await
                .expect("expected server event")
                .expect("valid frame");
            if let TungsteniteMessage::Text(txt) = frame {
                let ev: ServerEventMessage = serde_json::from_str(&txt).expect("event json");
                received.push(ev);
            }
        }
        assert_eq!(
            received,
            vec![
                ServerEventMessage::Activity {
                    state: ServerActivityState::ToolRunning,
                    tool: Some("web_search".to_string()),
                    label: Some("Đang tra cứu thông tin...".to_string()),
                },
                ServerEventMessage::ToolError {
                    tool: "web_search".to_string(),
                    message: "Lúc này chưa tra cứu thêm được thông tin, trợ lý vẫn sẽ trả lời bạn."
                        .to_string(),
                },
                ServerEventMessage::Activity {
                    state: ServerActivityState::Idle,
                    tool: None,
                    label: None,
                },
            ]
        );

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
    async fn ws_proxy_proactive_greeting_on_initial_connect_and_not_on_reconnect() {
        let mock_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gemini listener");
        let mock_addr = mock_listener.local_addr().expect("mock gemini addr");

        let greeting_pcm = vec![0x11_u8, 0x22, 0x33, 0x44];
        let greeting_pcm_clone = greeting_pcm.clone();
        let greeting_text = "Chào buổi trưa bạn, tôi có thể giúp gì cho bạn hôm nay?";

        let mock_gemini_task = tokio::spawn(async move {
            // Connection #1
            let (stream1, _) = mock_listener.accept().await.expect("accept conn 1");
            let mut ws1 = tokio_tungstenite::accept_async(stream1)
                .await
                .expect("handshake conn 1");

            let _setup1 = ws1.next().await.expect("setup 1").expect("valid frame");
            ws1.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete 1");

            // Connection #1 must immediately receive the proactive greeting clientContent.
            let greet_frame = ws1
                .next()
                .await
                .expect("greeting trigger frame")
                .expect("valid frame");
            let greet_json: Value = match greet_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("greeting json"),
                other => panic!("expected text greeting frame, got {other:?}"),
            };
            assert_eq!(
                greet_json["clientContent"]["turns"][0]["parts"][0]["text"],
                json!(INITIAL_GREETING_TRIGGER)
            );
            assert_eq!(greet_json["clientContent"]["turnComplete"], json!(true));

            // Reply with greeting audio + outputTranscription + turnComplete.
            ws1.send(TungsteniteMessage::Text(
                json!({
                    "serverContent": {
                        "modelTurn": {
                            "parts": [
                                {
                                    "inlineData": {
                                        "mimeType": "audio/pcm;rate=24000",
                                        "data": STANDARD.encode(&greeting_pcm_clone)
                                    }
                                }
                            ]
                        },
                        "outputTranscription": { "text": greeting_text },
                        "turnComplete": true
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send greeting serverContent");

            // Trigger seamless session resumption via sessionResumptionUpdate + goAway.
            ws1.send(TungsteniteMessage::Text(
                json!({
                    "sessionResumptionUpdate": {
                        "newHandle": "resume-greet-1",
                        "resumable": true
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send sessionResumptionUpdate");

            ws1.send(TungsteniteMessage::Text(
                json!({
                    "goAway": {
                        "timeLeft": "30s"
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .expect("send goAway");

            while let Some(Ok(msg)) = ws1.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }

            // Connection #2: resumes with handle and receives user's next text turn directly
            // WITHOUT a second greeting clientContent.
            let (stream2, _) = mock_listener.accept().await.expect("accept conn 2");
            let mut ws2 = tokio_tungstenite::accept_async(stream2)
                .await
                .expect("handshake conn 2");

            let setup2_frame = ws2.next().await.expect("setup 2").expect("valid frame");
            let setup2_json: Value = match setup2_frame {
                TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("setup 2 json"),
                other => panic!("expected text setup 2 frame, got {other:?}"),
            };
            assert_eq!(
                setup2_json["setup"]["sessionResumption"]["handle"],
                json!("resume-greet-1")
            );

            ws2.send(TungsteniteMessage::Text(
                r#"{"setupComplete":{}}"#.to_string().into(),
            ))
            .await
            .expect("send setupComplete 2");

            let next_text_frame = ws2
                .next()
                .await
                .expect("user text frame after resume")
                .expect("valid frame");
            let next_text_json: Value = match next_text_frame {
                TungsteniteMessage::Text(txt) => {
                    serde_json::from_str(&txt).expect("user text json")
                }
                other => panic!("expected text frame on conn 2, got {other:?}"),
            };
            assert_eq!(
                next_text_json["clientContent"]["turns"][0]["parts"][0]["text"],
                json!("Sau khi kết nối lại")
            );

            while let Some(Ok(msg)) = ws2.next().await {
                if matches!(msg, TungsteniteMessage::Close(_)) {
                    break;
                }
            }
        });

        let mut cfg = test_app_config(
            format!("ws://{mock_addr}"),
            "secret-api-key",
            None,
            "http://127.0.0.1:1/search".to_string(),
        );
        cfg.gemini_greet_on_connect = true;
        let (axum_addr, axum_handle) = spawn_axum_server(cfg).await;

        let (mut client_ws, _) = connect_async(format!("ws://{axum_addr}/ws"))
            .await
            .expect("connect to /ws");

        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"start"}"#.to_string().into(),
            ))
            .await
            .expect("send start");

        let ready_frame = client_ws
            .next()
            .await
            .expect("ready frame")
            .expect("valid frame");
        let ready_ev: ServerEventMessage = match ready_frame {
            TungsteniteMessage::Text(txt) => serde_json::from_str(&txt).expect("ready json"),
            other => panic!("expected text ready frame, got {other:?}"),
        };
        assert!(matches!(ready_ev, ServerEventMessage::Ready { .. }));

        let mut saw_audio = false;
        let mut saw_transcript = false;
        let mut saw_turn_complete = false;
        while !(saw_audio && saw_transcript && saw_turn_complete) {
            let frame = client_ws
                .next()
                .await
                .expect("greeting frame to browser")
                .expect("valid frame");
            match frame {
                TungsteniteMessage::Binary(bytes) => {
                    assert_eq!(bytes.as_ref(), greeting_pcm.as_slice());
                    saw_audio = true;
                }
                TungsteniteMessage::Text(txt) => {
                    let ev: ServerEventMessage = serde_json::from_str(&txt).expect("event json");
                    match ev {
                        ServerEventMessage::OutputTranscript { text } => {
                            assert_eq!(text, greeting_text);
                            saw_transcript = true;
                        }
                        ServerEventMessage::TurnComplete => {
                            saw_turn_complete = true;
                        }
                        _ => {}
                    }
                }
                other => panic!("unexpected ws frame during greeting: {other:?}"),
            }
        }

        // Wait for reconnect to complete (Activity::Idle after Activity::Reconnecting).
        let mut saw_reconnecting = false;
        loop {
            let frame = client_ws
                .next()
                .await
                .expect("reconnect event frame")
                .expect("valid frame");
            if let TungsteniteMessage::Text(txt) = frame {
                let ev: ServerEventMessage = serde_json::from_str(&txt).expect("event json");
                match ev {
                    ServerEventMessage::Activity {
                        state: ServerActivityState::Reconnecting,
                        ..
                    } => {
                        saw_reconnecting = true;
                    }
                    ServerEventMessage::Activity {
                        state: ServerActivityState::Idle,
                        ..
                    } if saw_reconnecting => {
                        break;
                    }
                    _ => {}
                }
            }
        }

        client_ws
            .send(TungsteniteMessage::Text(
                r#"{"type":"text","text":"Sau khi kết nối lại"}"#
                    .to_string()
                    .into(),
            ))
            .await
            .expect("send post-resume text");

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
}
