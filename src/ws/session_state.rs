use std::fmt;

use serde::{Deserialize, Serialize};

use crate::gemini::protocol::InteractionStatus;

/// Monotonic identifier for a single in-flight tool execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToolRunId(u64);

impl ToolRunId {
    /// Return the underlying numeric identifier.
    pub fn raw(self) -> u64 {
        self.0
    }
}

/// High-level backend activity state pushed to the browser client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerActivityState {
    Idle,
    Reconnecting,
    ToolRunning,
    Thinking,
}

/// Consolidated server activity payload pushed to the browser client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerActivity {
    pub state: ServerActivityState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl ServerActivity {
    /// Construct an `idle` activity payload.
    pub fn idle() -> Self {
        Self {
            state: ServerActivityState::Idle,
            tool: None,
            label: None,
        }
    }

    /// Construct a `reconnecting` activity payload.
    pub fn reconnecting() -> Self {
        Self {
            state: ServerActivityState::Reconnecting,
            tool: None,
            label: None,
        }
    }

    /// Construct a `tool_running` activity payload for the given tool name and display label.
    pub fn tool_running(tool: impl Into<String>, label: impl Into<String>) -> Self {
        let label = label.into();
        let label = if label.trim().is_empty() {
            None
        } else {
            Some(label)
        };
        Self {
            state: ServerActivityState::ToolRunning,
            tool: Some(tool.into()),
            label,
        }
    }

    /// Construct a `thinking` activity payload.
    pub fn thinking() -> Self {
        Self {
            state: ServerActivityState::Thinking,
            tool: None,
            label: None,
        }
    }
}

/// Action to take when Gemini sends a `GoAway` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoAwayDecision {
    DeferReconnect,
    ForwardToClient,
}

/// Result of registering a new in-flight tool execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolStartResult {
    pub run_id: ToolRunId,
    pub replaced_run_id: Option<ToolRunId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveTool {
    run_id: ToolRunId,
    call_id: Option<String>,
    tool_name: String,
    label: String,
}

/// Deterministic state machine for a WebSocket proxy session.
pub struct SessionState {
    session_gen: u64,
    next_tool_run_id: u64,
    enable_session_resumption: bool,
    resumption_handle: Option<String>,
    resumption_resumable: bool,
    reconnecting: bool,
    turn_in_progress: bool,
    interaction_in_progress: bool,
    pending_go_away_reconnect: bool,
    camera_active: bool,
    active_tools: Vec<ActiveTool>,
    last_emitted_activity: ServerActivity,
}

impl fmt::Debug for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_handle = self.resumption_handle.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("SessionState")
            .field("session_gen", &self.session_gen)
            .field("next_tool_run_id", &self.next_tool_run_id)
            .field("enable_session_resumption", &self.enable_session_resumption)
            .field("resumption_handle", &redacted_handle)
            .field("resumption_resumable", &self.resumption_resumable)
            .field("reconnecting", &self.reconnecting)
            .field("turn_in_progress", &self.turn_in_progress)
            .field("interaction_in_progress", &self.interaction_in_progress)
            .field("pending_go_away_reconnect", &self.pending_go_away_reconnect)
            .field("camera_active", &self.camera_active)
            .field("active_tools", &self.active_tools)
            .field("last_emitted_activity", &self.last_emitted_activity)
            .finish()
    }
}

impl SessionState {
    /// Create a new session state machine with initial resumption and camera settings.
    pub fn new(enable_session_resumption: bool, camera_active: bool) -> Self {
        Self {
            session_gen: 0,
            next_tool_run_id: 1,
            enable_session_resumption,
            resumption_handle: None,
            resumption_resumable: false,
            reconnecting: false,
            turn_in_progress: false,
            interaction_in_progress: false,
            pending_go_away_reconnect: false,
            camera_active,
            active_tools: Vec::new(),
            last_emitted_activity: ServerActivity::idle(),
        }
    }

    /// Return the current session generation counter.
    pub fn session_gen(&self) -> u64 {
        self.session_gen
    }

    /// Return whether the client camera is currently active.
    pub fn camera_active(&self) -> bool {
        self.camera_active
    }

    /// Update the camera active flag, returning `true` only if the value changed.
    pub fn set_camera_active(&mut self, active: bool) -> bool {
        if self.camera_active == active {
            return false;
        }
        self.camera_active = active;
        true
    }

    /// Return whether a reconnect is currently in progress.
    pub fn is_reconnecting(&self) -> bool {
        self.reconnecting
    }

    /// Return the number of currently active in-flight tools.
    pub fn active_tool_count(&self) -> usize {
        self.active_tools.len()
    }

    /// Record that the model emitted output during the current turn.
    pub fn on_model_output(&mut self) {
        self.turn_in_progress = true;
    }

    /// Record that the current model turn completed.
    ///
    /// Preserves `active_tools` and `interaction_in_progress` because non-blocking
    /// tools and background thinking can outlive an individual turn.
    pub fn on_turn_complete(&mut self) {
        self.turn_in_progress = false;
    }

    /// Record that the current model turn was interrupted by the user.
    ///
    /// Preserves `active_tools` because Gemini sends explicit
    /// `ToolCallCancellation` events when cancelling in-flight tools.
    pub fn on_interrupted(&mut self) {
        self.turn_in_progress = false;
        self.interaction_in_progress = false;
    }

    /// Update interaction progress from a Gemini `InteractionStatus` event.
    pub fn on_interaction_status(&mut self, status: InteractionStatus) {
        self.interaction_in_progress = matches!(status, InteractionStatus::InProgress);
    }

    /// Record a `SessionResumptionUpdate` from Gemini.
    pub fn on_resumption_update(&mut self, new_handle: Option<String>, resumable: bool) {
        if let Some(handle) = new_handle.filter(|s| !s.trim().is_empty()) {
            self.resumption_handle = Some(handle);
        }
        self.resumption_resumable = resumable;
    }

    /// Decide whether a `GoAway` event should defer into a reconnect or be forwarded.
    pub fn on_go_away(&mut self) -> GoAwayDecision {
        if self.enable_session_resumption && self.resumption_handle.is_some() {
            self.pending_go_away_reconnect = true;
            GoAwayDecision::DeferReconnect
        } else {
            GoAwayDecision::ForwardToClient
        }
    }

    /// Return whether session resumption is enabled and a handle is available.
    pub fn can_reconnect(&self) -> bool {
        self.enable_session_resumption && self.resumption_handle.is_some()
    }

    /// Return whether all preconditions are met to execute a deferred `GoAway` reconnect.
    pub fn should_reconnect_for_go_away(&self) -> bool {
        self.pending_go_away_reconnect
            && !self.reconnecting
            && !self.turn_in_progress
            && !self.interaction_in_progress
            && self.active_tools.is_empty()
            && self.resumption_resumable
            && self.resumption_handle.is_some()
    }

    /// Register a newly started tool execution, replacing any prior tool with the same `call_id`.
    pub fn start_tool(
        &mut self,
        call_id: Option<String>,
        tool_name: impl Into<String>,
        label: impl Into<String>,
    ) -> ToolStartResult {
        let call_id = call_id.filter(|id| !id.trim().is_empty());
        let replaced_run_id = call_id.as_deref().and_then(|id| {
            self.active_tools
                .iter()
                .position(|entry| entry.call_id.as_deref() == Some(id))
                .map(|pos| self.active_tools.remove(pos).run_id)
        });

        let run_id = ToolRunId(self.next_tool_run_id);
        let next = self.next_tool_run_id.wrapping_add(1);
        self.next_tool_run_id = if next == 0 { 1 } else { next };

        self.active_tools.push(ActiveTool {
            run_id,
            call_id,
            tool_name: tool_name.into(),
            label: label.into(),
        });

        ToolStartResult {
            run_id,
            replaced_run_id,
        }
    }

    /// Mark an in-flight tool run as finished if `session_gen` matches the current generation.
    pub fn finish_tool(&mut self, session_gen: u64, run_id: ToolRunId) -> bool {
        if session_gen != self.session_gen {
            return false;
        }
        if let Some(pos) = self.active_tools.iter().position(|t| t.run_id == run_id) {
            self.active_tools.remove(pos);
            true
        } else {
            false
        }
    }

    /// Cancel all active tools matching any non-empty ID in `call_ids`, returning their run IDs.
    pub fn cancel_tools(&mut self, call_ids: &[String]) -> Vec<ToolRunId> {
        let mut cancelled = Vec::new();
        let mut idx = 0;
        while idx < self.active_tools.len() {
            let matches = self.active_tools[idx]
                .call_id
                .as_deref()
                .is_some_and(|cid| call_ids.iter().any(|id| !id.trim().is_empty() && id == cid));
            if matches {
                cancelled.push(self.active_tools.remove(idx).run_id);
            } else {
                idx += 1;
            }
        }
        cancelled
    }

    /// Transition into reconnecting state by consuming the single-use resumption handle.
    pub fn begin_reconnect(&mut self) -> Option<String> {
        if !self.enable_session_resumption {
            return None;
        }
        let handle = self.resumption_handle.take()?;
        self.session_gen = self.session_gen.saturating_add(1);
        self.active_tools.clear();
        self.resumption_resumable = false;
        self.turn_in_progress = false;
        self.interaction_in_progress = false;
        self.pending_go_away_reconnect = false;
        self.reconnecting = true;
        Some(handle)
    }

    /// Clear the reconnecting flag after reconnection completes.
    pub fn finish_reconnect(&mut self) {
        self.reconnecting = false;
    }

    /// Compute the current consolidated server activity according to priority rules.
    pub fn current_activity(&self) -> ServerActivity {
        if self.reconnecting {
            ServerActivity::reconnecting()
        } else if let Some(active) = self.active_tools.last() {
            ServerActivity::tool_running(active.tool_name.clone(), active.label.clone())
        } else if self.interaction_in_progress {
            ServerActivity::thinking()
        } else {
            ServerActivity::idle()
        }
    }

    /// Return `Some(activity)` if `current_activity()` differs from the last emitted value.
    pub fn take_activity_update(&mut self) -> Option<ServerActivity> {
        let current = self.current_activity();
        if current != self.last_emitted_activity {
            self.last_emitted_activity = current.clone();
            Some(current)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_and_deduplication() {
        let mut state = SessionState::new(true, false);

        assert_eq!(state.session_gen(), 0);
        assert!(!state.camera_active());
        assert!(!state.is_reconnecting());
        assert_eq!(state.active_tool_count(), 0);
        assert!(!state.can_reconnect());
        assert!(!state.should_reconnect_for_go_away());
        assert_eq!(state.current_activity(), ServerActivity::idle());

        // Initial activity matches last_emitted_activity (Idle), so no update is emitted.
        assert_eq!(state.take_activity_update(), None);

        // Camera deduplication: false -> false is no-op, false -> true changes.
        assert!(!state.set_camera_active(false));
        assert!(state.set_camera_active(true));
        assert!(state.camera_active());
        assert!(!state.set_camera_active(true));

        // Transitioning Idle -> ToolRunning -> Idle without flushing yields None.
        let started = state.start_tool(
            Some("call-1".into()),
            "web_search",
            "Đang tra cứu thông tin...",
        );
        assert!(state.finish_tool(0, started.run_id));
        assert_eq!(state.take_activity_update(), None);

        // Emitting a real change deduplicates subsequent calls.
        state.on_interaction_status(InteractionStatus::InProgress);
        assert_eq!(
            state.take_activity_update(),
            Some(ServerActivity::thinking())
        );
        assert_eq!(state.take_activity_update(), None);
    }

    #[test]
    fn activity_priority_hierarchy() {
        let mut state = SessionState::new(true, false);
        state.on_resumption_update(Some("secret-handle".into()), true);

        // Idle -> Thinking
        state.on_interaction_status(InteractionStatus::InProgress);
        assert_eq!(state.current_activity(), ServerActivity::thinking());

        // ToolRunning overrides Thinking
        let started = state.start_tool(
            Some("call-1".into()),
            "web_search",
            "Đang tra cứu thông tin...",
        );
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("web_search", "Đang tra cứu thông tin...")
        );

        // Reconnecting overrides ToolRunning and Thinking
        assert_eq!(state.begin_reconnect(), Some("secret-handle".into()));
        assert_eq!(state.current_activity(), ServerActivity::reconnecting());

        // Finish reconnect -> Idle (since begin_reconnect cleared tools & interaction)
        state.finish_reconnect();
        assert_eq!(state.current_activity(), ServerActivity::idle());

        // Also verify Reconnecting > ToolRunning > Thinking when tools are started during reconnect
        state.on_resumption_update(Some("handle-2".into()), true);
        assert_eq!(state.begin_reconnect(), Some("handle-2".into()));
        state.on_interaction_status(InteractionStatus::InProgress);
        let _ = state.start_tool(
            Some("call-2".into()),
            "web_search",
            "Đang tra cứu thông tin...",
        );
        assert_eq!(state.current_activity(), ServerActivity::reconnecting());

        state.finish_reconnect();
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("web_search", "Đang tra cứu thông tin...")
        );
        assert!(!state.finish_tool(0, started.run_id));
    }

    #[test]
    fn non_blocking_tool_survives_turn_complete_and_interrupted() {
        let mut state = SessionState::new(true, true);
        state.on_interaction_status(InteractionStatus::InProgress);
        let started = state.start_tool(
            Some("call-nb".into()),
            "web_search",
            "Đang tra cứu thông tin...",
        );

        state.on_model_output();
        state.on_turn_complete();
        assert_eq!(state.active_tool_count(), 1);
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("web_search", "Đang tra cứu thông tin...")
        );
        assert_eq!(
            state.take_activity_update(),
            Some(ServerActivity::tool_running(
                "web_search",
                "Đang tra cứu thông tin..."
            ))
        );

        // Interrupted clears turn_in_progress & interaction_in_progress, NOT active_tools.
        state.on_interrupted();
        assert_eq!(state.active_tool_count(), 1);
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("web_search", "Đang tra cứu thông tin...")
        );

        // Finishing the tool transitions to Idle (since interaction_in_progress was cleared).
        assert!(state.finish_tool(state.session_gen(), started.run_id));
        assert_eq!(state.active_tool_count(), 0);
        assert_eq!(state.take_activity_update(), Some(ServerActivity::idle()));
    }

    #[test]
    fn parallel_tools_lifo_duplicate_call_id_and_untracked_tools() {
        let mut state = SessionState::new(false, false);
        state.on_interaction_status(InteractionStatus::InProgress);

        // Start two tracked tools in parallel
        let run1 = state.start_tool(Some("call-1".into()), "web_search", "Searching...");
        assert_eq!(run1.replaced_run_id, None);
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("web_search", "Searching...")
        );

        let run2 = state.start_tool(
            Some("call-2".into()),
            "weather_lookup",
            "Checking weather...",
        );
        assert_eq!(run2.replaced_run_id, None);
        assert_eq!(state.active_tool_count(), 2);
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("weather_lookup", "Checking weather...")
        );

        // Finishing run2 falls back to run1 (not Idle)
        assert!(state.finish_tool(0, run2.run_id));
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("web_search", "Searching...")
        );

        // Duplicate call_id replaces run1
        let run1_dup = state.start_tool(Some("call-1".into()), "web_search_v2", "Searching v2...");
        assert_eq!(run1_dup.replaced_run_id, Some(run1.run_id));
        assert_eq!(state.active_tool_count(), 1);
        assert!(!state.finish_tool(0, run1.run_id));
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("web_search_v2", "Searching v2...")
        );

        // Multiple untracked tools (call_id: None or whitespace-only)
        let untracked1 = state.start_tool(None, "tool_a", "Label A");
        let untracked2 = state.start_tool(Some("   ".into()), "tool_b", "Label B");
        assert_ne!(untracked1.run_id, untracked2.run_id);
        assert_eq!(state.active_tool_count(), 3);

        // Cancel does not touch untracked tools
        let cancelled = state.cancel_tools(&["call-1".into()]);
        assert_eq!(cancelled, vec![run1_dup.run_id]);
        assert_eq!(state.active_tool_count(), 2);
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("tool_b", "Label B")
        );

        assert!(state.finish_tool(0, untracked2.run_id));
        assert_eq!(
            state.current_activity(),
            ServerActivity::tool_running("tool_a", "Label A")
        );
        assert!(state.finish_tool(0, untracked1.run_id));

        // All tools finished -> falls back to Thinking because interaction_in_progress is true
        assert_eq!(state.current_activity(), ServerActivity::thinking());
    }

    #[test]
    fn tool_call_cancellation_behavior() {
        let mut state = SessionState::new(true, false);
        let r1 = state.start_tool(Some("call-1".into()), "web_search", "Searching...");
        let r2 = state.start_tool(Some("call-2".into()), "calculator", "Calculating...");
        let _r3 = state.start_tool(None, "untracked", "Running...");
        assert_eq!(
            state.take_activity_update(),
            Some(ServerActivity::tool_running("untracked", "Running..."))
        );

        // Unknown and empty IDs produce empty cancellation and no activity change
        assert!(
            state
                .cancel_tools(&["".into(), "  ".into(), "unknown".into()])
                .is_empty()
        );
        assert_eq!(state.take_activity_update(), None);

        // Cancel both tracked tools in one call; order follows active_tools order
        let cancelled = state.cancel_tools(&["call-2".into(), "call-1".into()]);
        assert_eq!(cancelled, vec![r1.run_id, r2.run_id]);
        assert_eq!(state.active_tool_count(), 1);
        assert_eq!(state.take_activity_update(), None);

        // Cancelling already-cancelled IDs returns empty Vec
        assert!(state.cancel_tools(&["call-1".into()]).is_empty());

        // Start a single tracked tool, flush, then cancel -> transitions cleanly to Idle
        let mut state2 = SessionState::new(true, false);
        let single = state2.start_tool(Some("call-9".into()), "web_search", "Searching...");
        assert_eq!(
            state2.take_activity_update(),
            Some(ServerActivity::tool_running("web_search", "Searching..."))
        );
        assert_eq!(state2.cancel_tools(&["call-9".into()]), vec![single.run_id]);
        assert_eq!(state2.take_activity_update(), Some(ServerActivity::idle()));
    }

    #[test]
    fn go_away_deferral_and_preconditions() {
        // Without resumption enabled or handle, GoAway forwards to client
        let mut disabled = SessionState::new(false, false);
        disabled.on_resumption_update(Some("h1".into()), true);
        assert_eq!(disabled.on_go_away(), GoAwayDecision::ForwardToClient);
        assert!(!disabled.can_reconnect());

        let mut no_handle = SessionState::new(true, false);
        no_handle.on_resumption_update(Some("   ".into()), true);
        assert_eq!(no_handle.on_go_away(), GoAwayDecision::ForwardToClient);
        assert!(!no_handle.can_reconnect());

        // With resumption enabled and handle present, GoAway defers reconnect
        let mut state = SessionState::new(true, false);
        state.on_resumption_update(Some("valid-handle".into()), false);
        assert!(state.can_reconnect());
        state.on_model_output();
        state.on_interaction_status(InteractionStatus::InProgress);
        let tool = state.start_tool(Some("call-1".into()), "web_search", "Searching...");

        assert_eq!(state.on_go_away(), GoAwayDecision::DeferReconnect);
        // Blocked by turn_in_progress, interaction_in_progress, active_tools, !resumable
        assert!(!state.should_reconnect_for_go_away());

        state.on_turn_complete();
        assert!(!state.should_reconnect_for_go_away());

        state.on_interaction_status(InteractionStatus::Idle);
        assert!(!state.should_reconnect_for_go_away());

        assert!(state.finish_tool(0, tool.run_id));
        assert!(!state.should_reconnect_for_go_away());

        state.on_resumption_update(None, true);
        assert!(state.should_reconnect_for_go_away());
    }

    #[test]
    fn reconnect_lifecycle_and_stale_tool_rejection() {
        let mut state = SessionState::new(true, false);
        state.on_resumption_update(Some("handle-1".into()), true);
        let old_tool = state.start_tool(Some("call-old".into()), "web_search", "Searching...");
        state.on_model_output();
        state.on_interaction_status(InteractionStatus::InProgress);
        assert_eq!(state.on_go_away(), GoAwayDecision::DeferReconnect);

        // begin_reconnect consumes handle (single-use), bumps session_gen, clears state
        assert_eq!(state.begin_reconnect(), Some("handle-1".into()));
        assert_eq!(state.session_gen(), 1);
        assert!(state.is_reconnecting());
        assert!(!state.can_reconnect());
        assert_eq!(state.active_tool_count(), 0);
        assert!(!state.should_reconnect_for_go_away());
        assert_eq!(state.begin_reconnect(), None);
        assert_eq!(
            state.take_activity_update(),
            Some(ServerActivity::reconnecting())
        );

        // Finish reconnect -> Idle
        state.finish_reconnect();
        assert!(!state.is_reconnecting());
        assert_eq!(state.take_activity_update(), Some(ServerActivity::idle()));

        // Start a new tool in generation 1 and verify stale gen 0 finish_tool is rejected
        let new_tool = state.start_tool(Some("call-new".into()), "web_search", "Searching...");
        assert!(!state.finish_tool(0, old_tool.run_id));
        assert!(!state.finish_tool(0, new_tool.run_id));
        assert_eq!(state.active_tool_count(), 1);
        assert!(state.finish_tool(1, new_tool.run_id));
        assert_eq!(state.active_tool_count(), 0);
    }

    #[test]
    fn debug_redacts_resumption_handle_and_activity_json_format() {
        let mut state = SessionState::new(true, false);
        let secret = "super-secret-resumption-token-12345";
        state.on_resumption_update(Some(secret.into()), true);

        let debug_str = format!("{state:?}");
        assert!(!debug_str.contains(secret));
        assert!(debug_str.contains("[REDACTED]"));

        let idle_json = serde_json::to_value(ServerActivity::idle()).expect("serialize idle");
        assert_eq!(idle_json, serde_json::json!({ "state": "idle" }));

        let tool_json = serde_json::to_value(ServerActivity::tool_running(
            "web_search",
            "Đang tra cứu thông tin...",
        ))
        .expect("serialize tool_running");
        assert_eq!(
            tool_json,
            serde_json::json!({
                "state": "tool_running",
                "tool": "web_search",
                "label": "Đang tra cứu thông tin..."
            })
        );

        let tool_blank_label_json =
            serde_json::to_value(ServerActivity::tool_running("web_search", "   "))
                .expect("serialize tool_running with blank label");
        assert_eq!(
            tool_blank_label_json,
            serde_json::json!({
                "state": "tool_running",
                "tool": "web_search"
            })
        );

        let reconnecting_json =
            serde_json::to_value(ServerActivity::reconnecting()).expect("serialize reconnecting");
        assert_eq!(
            reconnecting_json,
            serde_json::json!({ "state": "reconnecting" })
        );

        let thinking_json =
            serde_json::to_value(ServerActivity::thinking()).expect("serialize thinking");
        assert_eq!(thinking_json, serde_json::json!({ "state": "thinking" }));
    }
}
