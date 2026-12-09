import { VoiceAudioEngine } from './audio/audio-engine.js';
import {
  CameraEngine,
  createCameraOffFrame,
  formatCameraErrorMessage,
} from './video/camera-engine.js';

export const MAX_WS_BUFFERED_BYTES_FOR_VIDEO = 512 * 1024;
export const MOBILE_LANDSCAPE_MAX_HEIGHT = 540;
export const DEFAULT_TOOL_BUSY_TEXT = 'Đang xử lý yêu cầu...';
export const DEFAULT_TOOL_ERROR_NOTICE =
  'Lúc này chưa thực hiện được thao tác này, trợ lý vẫn sẽ trả lời bạn.';

const VALID_SERVER_ACTIVITY_STATES = new Set([
  'idle',
  'reconnecting',
  'tool_running',
  'thinking',
]);

const FALLBACK_CONFIG = {
  model: 'gemini-4-live',
  defaultVoice: 'Aoede',
  webSearchAvailable: false,
  voices: ['Aoede', 'Charon', 'Fenrir', 'Kore', 'Puck', 'Leda', 'Orus', 'Zephyr'],
};

/**
 * Append an incremental transcript delta without introducing awkward double spaces
 * or breaking sub-word fragments.
 *
 * @param {string} existing
 * @param {string} delta
 * @returns {string}
 */
export function appendTranscriptChunk(existing, delta) {
  const base = typeof existing === 'string' ? existing : '';
  const chunk = typeof delta === 'string' ? delta : '';

  if (!chunk) {
    return base;
  }
  if (!base) {
    return chunk.replace(/^\s+/, '');
  }
  if (/\s$/.test(base) && /^\s/.test(chunk)) {
    return base + chunk.replace(/^\s+/, '');
  }
  return base + chunk;
}

/**
 * Check whether the WebSocket is ready and unblocked enough to send a video frame.
 *
 * @param {{ sessionState: string, wsReadyState: number, wsBufferedAmount?: number, openState?: number, isReconnecting?: boolean }} params
 * @returns {boolean}
 */
export function shouldSendVideoFrame({
  sessionState,
  wsReadyState,
  wsBufferedAmount = 0,
  openState = 1,
  isReconnecting = false,
}) {
  return (
    sessionState === 'active' &&
    !isReconnecting &&
    wsReadyState === openState &&
    Number.isFinite(wsBufferedAmount) &&
    wsBufferedAmount <= MAX_WS_BUFFERED_BYTES_FOR_VIDEO
  );
}

/**
 * Determine whether a `camera_state` control message should be sent to sync
 * backend Proactive Video context after a camera state transition.
 *
 * @param {{ wasCameraActive: boolean, isCameraActive: boolean, isSwitchingCamera?: boolean, sessionState: string }} params
 * @returns {boolean}
 */
export function shouldSendCameraState({
  wasCameraActive,
  isCameraActive,
  isSwitchingCamera = false,
  sessionState,
}) {
  return (
    Boolean(wasCameraActive) !== Boolean(isCameraActive) &&
    !isSwitchingCamera &&
    sessionState === 'active'
  );
}

/**
 * Determine whether a one-shot "CAMERA OFF" sentinel frame should be sent
 * after a camera state transition.
 *
 * @param {{ wasCameraActive: boolean, isCameraActive: boolean, isSwitchingCamera?: boolean, sessionState: string }} params
 * @returns {boolean}
 */
export function shouldSendCameraOffFrame({
  wasCameraActive,
  isCameraActive,
  isSwitchingCamera = false,
  sessionState,
}) {
  return (
    Boolean(wasCameraActive) &&
    !isCameraActive &&
    !isSwitchingCamera &&
    sessionState === 'active'
  );
}

/**
 * Normalize a raw server activity payload into a predictable shape.
 *
 * @param {{ state?: unknown, tool?: unknown, label?: unknown } | null | undefined} raw
 * @returns {{ state: 'idle' | 'reconnecting' | 'tool_running' | 'thinking', tool: string | null, label: string | null }}
 */
export function normalizeServerActivity(raw) {
  if (!raw || typeof raw !== 'object' || !VALID_SERVER_ACTIVITY_STATES.has(raw.state)) {
    return { state: 'idle', tool: null, label: null };
  }
  if (raw.state === 'tool_running') {
    const tool = typeof raw.tool === 'string' && raw.tool.trim() ? raw.tool.trim() : null;
    const label = typeof raw.label === 'string' && raw.label.trim() ? raw.label.trim() : null;
    return { state: 'tool_running', tool, label };
  }
  return { state: raw.state, tool: null, label: null };
}

/**
 * Create the initial session state object.
 *
 * @param {{ cameraActive?: boolean }} [options]
 * @returns {{ connection: 'idle' | 'connecting' | 'active' | 'stopping', isPlaying: boolean, isBargeInActive: boolean, cameraActive: boolean, serverActivity: { state: string, tool: string | null, label: string | null } }}
 */
export function createInitialSessionState({ cameraActive = false } = {}) {
  return {
    connection: 'idle', // 'idle' | 'connecting' | 'active' | 'stopping'
    isPlaying: false,
    isBargeInActive: false,
    cameraActive: Boolean(cameraActive),
    serverActivity: { state: 'idle', tool: null, label: null },
  };
}

/**
 * Pure reducer for session state transitions.
 *
 * @param {ReturnType<typeof createInitialSessionState>} state
 * @param {{ type: string, [key: string]: unknown } | null | undefined} action
 * @returns {ReturnType<typeof createInitialSessionState>}
 */
export function reduceSessionState(state, action) {
  if (!action || typeof action.type !== 'string') {
    return state;
  }

  switch (action.type) {
    case 'session_connect':
      return {
        ...state,
        connection: 'connecting',
        isPlaying: false,
        isBargeInActive: false,
        serverActivity: { state: 'idle', tool: null, label: null },
      };
    case 'session_ready':
      return {
        ...state,
        connection: 'active',
        serverActivity: { state: 'idle', tool: null, label: null },
      };
    case 'session_stopping':
      return {
        ...state,
        connection: 'stopping',
      };
    case 'session_stopped':
      return {
        ...state,
        connection: 'idle',
        isPlaying: false,
        isBargeInActive: false,
        serverActivity: { state: 'idle', tool: null, label: null },
      };
    case 'server_activity': {
      const nextActivity = normalizeServerActivity(action);
      const nextBargeIn = nextActivity.state === 'reconnecting' ? false : state.isBargeInActive;
      return {
        ...state,
        isBargeInActive: nextBargeIn,
        serverActivity: nextActivity,
      };
    }
    case 'playback_changed': {
      const playing = Boolean(action.playing);
      return {
        ...state,
        isPlaying: playing,
        isBargeInActive: playing ? state.isBargeInActive : false,
      };
    }
    case 'barge_in_changed':
      return {
        ...state,
        isBargeInActive: Boolean(action.active),
      };
    case 'server_interrupted':
      return {
        ...state,
        isBargeInActive: false,
      };
    case 'server_turn_complete':
      return {
        ...state,
        isBargeInActive: state.isPlaying ? state.isBargeInActive : false,
      };
    case 'camera_changed':
      return {
        ...state,
        cameraActive: Boolean(action.active),
      };
    default:
      return state;
  }
}

/**
 * Derive status banner and primary call button copy, state, and semantic tone from session state.
 *
 * @param {Partial<ReturnType<typeof createInitialSessionState>>} [sessionState]
 * @returns {{ state: string, tone: string, statusText: string, buttonLabel: string, showStopIcon: boolean, showInputLevel: boolean }}
 */
export function deriveUiStatus(sessionState = {}) {
  const stateObj = sessionState && typeof sessionState === 'object' ? sessionState : {};
  const connection = stateObj.connection;
  const isPlaying = Boolean(stateObj.isPlaying);
  const isBargeInActive = Boolean(stateObj.isBargeInActive);
  const cameraActive = Boolean(stateObj.cameraActive);
  const activity = normalizeServerActivity(stateObj.serverActivity);

  if (connection === 'connecting') {
    return {
      state: 'connecting',
      tone: 'connecting',
      statusText: 'Đang kết nối...',
      buttonLabel: 'Hủy kết nối',
      showStopIcon: true,
      showInputLevel: false,
    };
  }
  if (connection === 'stopping') {
    return {
      state: 'stopping',
      tone: 'stopping',
      statusText: 'Đang tắt...',
      buttonLabel: 'Đang tắt...',
      showStopIcon: true,
      showInputLevel: false,
    };
  }
  if (connection !== 'active') {
    return {
      state: 'idle',
      tone: 'idle',
      statusText: 'Sẵn sàng nói chuyện',
      buttonLabel: 'Bấm để nói',
      showStopIcon: false,
      showInputLevel: false,
    };
  }

  if (activity.state === 'reconnecting') {
    return {
      state: 'reconnecting',
      tone: 'connecting',
      statusText: 'Đang giữ kết nối...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    };
  }
  if (isBargeInActive) {
    return {
      state: 'listening',
      tone: 'listening',
      statusText: cameraActive ? 'Đang nghe và xem qua camera...' : 'Đang nghe bạn nói...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: true,
    };
  }
  if (isPlaying) {
    return {
      state: 'speaking',
      tone: 'speaking',
      statusText: 'Trợ lý đang trả lời...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    };
  }
  if (activity.state === 'tool_running') {
    return {
      state: 'tool_running',
      tone: 'busy',
      statusText: activity.label || DEFAULT_TOOL_BUSY_TEXT,
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    };
  }
  if (activity.state === 'thinking') {
    return {
      state: 'thinking',
      tone: 'busy',
      statusText: 'Trợ lý đang suy nghĩ...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    };
  }
  return {
    state: 'listening',
    tone: 'listening',
    statusText: cameraActive ? 'Đang nghe và xem qua camera...' : 'Đang nghe bạn nói...',
    buttonLabel: 'Bấm để dừng',
    showStopIcon: true,
    showInputLevel: true,
  };
}

/**
 * Advance the single-turn assistant subtitle state for an incoming transcript delta.
 *
 * @param {{ assistantTurnActive: boolean, usesOutputTranscript: boolean, subtitleText: string }} state
 * @param {string} delta
 * @param {'output_transcript' | 'text_delta'} source
 * @returns {{ assistantTurnActive: boolean, usesOutputTranscript: boolean, subtitleText: string }}
 */
export function updateSubtitleState(state, delta, source) {
  if (typeof delta !== 'string' || delta.length === 0) {
    return state;
  }
  if (state.assistantTurnActive && source === 'text_delta' && state.usesOutputTranscript) {
    return state;
  }

  const baseText = state.assistantTurnActive ? state.subtitleText : '';
  const usesOutputTranscript = state.assistantTurnActive
    ? state.usesOutputTranscript || source === 'output_transcript'
    : source === 'output_transcript';

  return {
    assistantTurnActive: true,
    usesOutputTranscript,
    subtitleText: appendTranscriptChunk(baseText, delta),
  };
}

/**
 * Map browser microphone/audio errors into calm, plain Vietnamese guidance.
 *
 * @param {unknown} err
 * @returns {string}
 */
export function formatMicErrorMessage(err) {
  const name = err && typeof err === 'object' ? err.name : '';
  const message =
    err && typeof err === 'object' && typeof err.message === 'string'
      ? err.message
      : String(err || '');

  if (message.includes('getUserMedia')) {
    return 'Chưa bật được micro vì trang web chưa mở ở địa chỉ an toàn (HTTPS hoặc localhost). Nhờ người thân mở lại đúng địa chỉ rồi thử lại.';
  }
  if (name === 'NotAllowedError' || name === 'PermissionDeniedError') {
    return 'Máy chưa cho phép dùng micro. Bạn hoặc người thân hãy bấm nút "Cho phép" micro trên màn hình rồi chạm lại nút nói chuyện.';
  }
  if (name === 'NotFoundError' || name === 'DevicesNotFoundError') {
    return 'Không thấy micro trên máy. Nhờ kiểm tra xem micro đã cắm hoặc bật chưa rồi thử lại.';
  }
  if (name === 'NotReadableError' || name === 'TrackStartError') {
    return 'Micro đang được ứng dụng khác sử dụng. Nhờ đóng các ứng dụng gọi điện hoặc ghi âm khác rồi thử lại.';
  }
  return 'Chưa mở được micro lúc này. Nhờ kiểm tra lại micro rồi bấm thử lại một lần nữa.';
}

/**
 * Scale and quantize an RMS microphone level to a 2-decimal CSS custom property string.
 *
 * @param {number} rms
 * @returns {string}
 */
export function formatAudioLevel(rms) {
  const numeric = typeof rms === 'number' && Number.isFinite(rms) ? rms : 0;
  const scaled = Math.min(1, Math.max(0, numeric * 6));
  return scaled <= 0.005 ? '0' : scaled.toFixed(2);
}

/**
 * Derive camera backdrop and overlay control visibility/state from runtime flags.
 *
 * @param {{ isCameraActive?: boolean, isSwitchingCamera?: boolean, sessionState?: string, canSwitchCamera?: boolean, cameraFacingMode?: string }} [flags]
 * @returns {{ showCameraBackdrop: boolean, isStreaming: boolean, showSwitchButton: boolean, isMirrored: boolean }}
 */
export function deriveCameraUiState({
  isCameraActive = false,
  isSwitchingCamera = false,
  sessionState = 'idle',
  canSwitchCamera = false,
  cameraFacingMode = 'environment',
} = {}) {
  const showCameraBackdrop = Boolean(isCameraActive) || Boolean(isSwitchingCamera);
  const isStreaming = Boolean(isCameraActive) && sessionState === 'active';
  return {
    showCameraBackdrop,
    isStreaming,
    showSwitchButton: Boolean(canSwitchCamera) && showCameraBackdrop,
    isMirrored: cameraFacingMode === 'user',
  };
}

/**
 * Determine whether the current viewport matches a mobile phone held in landscape orientation.
 * Desktop monitors, laptops (including touch laptops with a fine primary pointer), and tablets
 * with taller viewports return false.
 *
 * @param {{ width: number, height: number, isCoarsePointer: boolean, canHover: boolean }} [metrics]
 * @returns {boolean}
 */
export function isMobileLandscapeBlocked({
  width = 0,
  height = 0,
  isCoarsePointer = false,
  canHover = true,
} = {}) {
  if (
    !Number.isFinite(width) ||
    !Number.isFinite(height) ||
    width <= 0 ||
    height <= 0
  ) {
    return false;
  }
  return (
    Boolean(isCoarsePointer) &&
    !canHover &&
    width > height &&
    height <= MOBILE_LANDSCAPE_MAX_HEIGHT
  );
}

/**
 * Attempt to lock the screen orientation to portrait using the Screen Orientation API.
 * Always resolves to a boolean and fails silently on unsupported browsers/contexts.
 *
 * @param {{ orientation?: { lock?: (orientation: string) => Promise<void> } } | null} [screenObj]
 * @returns {Promise<boolean>}
 */
export async function tryLockPortraitOrientation(
  screenObj = typeof globalThis.screen !== 'undefined' ? globalThis.screen : null,
) {
  const orientation = screenObj && typeof screenObj === 'object' ? screenObj.orientation : null;
  if (!orientation || typeof orientation.lock !== 'function') {
    return false;
  }
  try {
    await orientation.lock('portrait');
    return true;
  } catch {
    return false;
  }
}

export function initApp() {
  const els = {
    appShell: document.getElementById('app-shell'),
    orientationGuard: document.getElementById('orientation-guard'),
    statusBanner: document.getElementById('status-banner'),
    statusText: document.getElementById('status-text'),
    noticeBanner: document.getElementById('notice-banner'),
    noticeText: document.getElementById('notice-text'),
    noticeDismiss: document.getElementById('notice-dismiss'),
    subtitleText: document.getElementById('subtitle-text'),
    callBtn: document.getElementById('call-btn'),
    callBtnLabel: document.getElementById('call-btn-label'),
    iconMic: document.querySelector('#call-btn .icon-mic'),
    iconStop: document.querySelector('#call-btn .icon-stop'),
    cameraPanel: document.getElementById('camera-panel'),
    cameraPreview: document.getElementById('camera-preview'),
    cameraControls: document.getElementById('camera-controls'),
    cameraSwitchBtn: document.getElementById('camera-switch-btn'),
    cameraBtn: document.getElementById('camera-btn'),
    cameraBtnLabel: document.getElementById('camera-btn-label'),
    iconCameraOn: document.querySelector('#camera-btn .icon-camera-on'),
    iconCameraOff: document.querySelector('#camera-btn .icon-camera-off'),
  };

  let appConfig = { ...FALLBACK_CONFIG };
  let session = createInitialSessionState();
  let cameraFacingMode = 'environment';
  let canSwitchCamera = false;
  let isCameraBusy = false;
  let isSwitchingCamera = false;
  let ws = null;
  let stopPromise = null;
  let cachedCameraOffPayload = null;
  let pendingLevelStr = '0';
  let appliedLevelStr = '0';
  let levelRafId = null;
  let subtitleRafId = null;
  let subtitleState = {
    assistantTurnActive: false,
    usesOutputTranscript: false,
    subtitleText: '',
  };

  function setText(el, value) {
    if (el && el.textContent !== value) {
      el.textContent = value;
    }
  }

  function setDataset(el, key, value) {
    if (el && el.dataset[key] !== value) {
      el.dataset[key] = value;
    }
  }

  function setHidden(el, hidden) {
    const next = Boolean(hidden);
    if (el && el.hidden !== next) {
      el.hidden = next;
    }
  }

  function setDisabled(el, disabled) {
    const next = Boolean(disabled);
    if (el && el.disabled !== next) {
      el.disabled = next;
    }
  }

  function setAttr(el, name, value) {
    if (el && el.getAttribute(name) !== value) {
      el.setAttribute(name, value);
    }
  }

  function dispatch(action) {
    session = reduceSessionState(session, action);
  }

  function isUpstreamReconnecting() {
    return session.serverActivity.state === 'reconnecting';
  }

  function flushLevelUpdate() {
    levelRafId = null;
    if (pendingLevelStr !== appliedLevelStr) {
      els.callBtn.style.setProperty('--level', pendingLevelStr);
      appliedLevelStr = pendingLevelStr;
    }
  }

  function scheduleLevelUpdate(nextLevelStr) {
    pendingLevelStr = nextLevelStr;
    if (pendingLevelStr === appliedLevelStr) {
      if (levelRafId !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(levelRafId);
        levelRafId = null;
      }
      return;
    }
    if (typeof requestAnimationFrame !== 'function') {
      flushLevelUpdate();
      return;
    }
    if (levelRafId === null) {
      levelRafId = requestAnimationFrame(flushLevelUpdate);
    }
  }

  function flushSubtitleDom() {
    subtitleRafId = null;
    setText(els.subtitleText, subtitleState.subtitleText);
    setDataset(els.subtitleText, 'empty', 'false');
    if (els.subtitleText.scrollHeight > els.subtitleText.clientHeight) {
      els.subtitleText.scrollTop = els.subtitleText.scrollHeight;
    }
  }

  function scheduleSubtitleFlush() {
    if (typeof requestAnimationFrame !== 'function') {
      flushSubtitleDom();
      return;
    }
    if (subtitleRafId === null) {
      subtitleRafId = requestAnimationFrame(flushSubtitleDom);
    }
  }

  function cancelPendingFrames({ flushSubtitles = false } = {}) {
    if (levelRafId !== null) {
      if (typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(levelRafId);
      }
      levelRafId = null;
    }
    if (subtitleRafId !== null) {
      if (typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(subtitleRafId);
      }
      subtitleRafId = null;
      if (flushSubtitles) {
        flushSubtitleDom();
      }
    }
  }

  const audioEngine = new VoiceAudioEngine({
    onPcmChunk(chunk) {
      if (
        ws &&
        ws.readyState === WebSocket.OPEN &&
        session.connection === 'active' &&
        !isUpstreamReconnecting()
      ) {
        ws.send(chunk);
      }
    },
    onInputLevel(rms) {
      const ui = deriveUiStatus(session);
      scheduleLevelUpdate(ui.showInputLevel ? formatAudioLevel(rms) : '0');
    },
    onPlaybackStateChange(playing) {
      dispatch({ type: 'playback_changed', playing });
      syncUi();
    },
    onBargeInStateChange(active) {
      dispatch({ type: 'barge_in_changed', active });
      syncUi();
    },
    onError(err) {
      if (session.connection === 'active' || session.connection === 'connecting') {
        showNotice(formatMicErrorMessage(err), 'error');
      }
    },
  });

  const cameraEngine = new CameraEngine({
    onFrame({ mimeType, data }) {
      if (
        ws &&
        shouldSendVideoFrame({
          sessionState: session.connection,
          wsReadyState: ws.readyState,
          wsBufferedAmount: ws.bufferedAmount,
          openState: WebSocket.OPEN,
          isReconnecting: isUpstreamReconnecting(),
        })
      ) {
        ws.send(JSON.stringify({ type: 'video_frame', mimeType, data }));
      }
    },
    onStateChange({ active, facingMode, canSwitchCamera: canSwitch }) {
      const wasCameraActive = session.cameraActive;
      dispatch({ type: 'camera_changed', active });
      cameraFacingMode = facingMode === 'user' ? 'user' : 'environment';
      canSwitchCamera = Boolean(canSwitch);
      if (
        shouldSendCameraState({
          wasCameraActive,
          isCameraActive: session.cameraActive,
          isSwitchingCamera,
          sessionState: session.connection,
        })
      ) {
        sendCameraState(session.cameraActive);
      }
      if (
        shouldSendCameraOffFrame({
          wasCameraActive,
          isCameraActive: session.cameraActive,
          isSwitchingCamera,
          sessionState: session.connection,
        })
      ) {
        sendCameraOffSentinel();
      }
      syncUi();
    },
    onError(err) {
      showNotice(formatCameraErrorMessage(err), 'error');
    },
  });

  function sendCameraState(active) {
    if (ws && ws.readyState === WebSocket.OPEN && session.connection === 'active') {
      ws.send(JSON.stringify({ type: 'camera_state', active: Boolean(active) }));
    }
  }

  function sendCameraOffSentinel() {
    if (
      !ws ||
      !shouldSendVideoFrame({
        sessionState: session.connection,
        wsReadyState: ws.readyState,
        wsBufferedAmount: ws.bufferedAmount,
        openState: WebSocket.OPEN,
        isReconnecting: isUpstreamReconnecting(),
      })
    ) {
      return;
    }

    if (!cachedCameraOffPayload) {
      const frame = createCameraOffFrame();
      if (!frame) {
        return;
      }
      cachedCameraOffPayload = JSON.stringify({
        type: 'video_frame',
        mimeType: frame.mimeType,
        data: frame.data,
      });
    }

    ws.send(cachedCameraOffPayload);
  }

  function showNotice(message, kind = 'info') {
    setText(els.noticeText, message);
    setDataset(els.noticeBanner, 'kind', kind);
    setHidden(els.noticeBanner, false);
  }

  function hideNotice() {
    setHidden(els.noticeBanner, true);
    setText(els.noticeText, '');
  }

  function readOrientationBlocked() {
    const width = window.innerWidth;
    const height = window.innerHeight;
    if (typeof window.matchMedia !== 'function') {
      return false;
    }
    const isCoarsePointer = window.matchMedia('(pointer: coarse)').matches;
    const canHover = window.matchMedia('(hover: hover)').matches;
    return isMobileLandscapeBlocked({ width, height, isCoarsePointer, canHover });
  }

  function syncOrientationGuard() {
    const blocked = readOrientationBlocked();
    setDataset(els.orientationGuard, 'blocked', blocked ? 'true' : 'false');
    setAttr(els.orientationGuard, 'aria-hidden', blocked ? 'false' : 'true');
    setDataset(els.appShell, 'orientationBlocked', blocked ? 'true' : 'false');
    if (els.appShell && 'inert' in els.appShell) {
      els.appShell.inert = blocked;
    }
  }

  function syncUi() {
    const status = deriveUiStatus(session);
    setDataset(els.statusBanner, 'state', status.state);
    setDataset(els.statusBanner, 'tone', status.tone);
    setText(els.statusText, status.statusText);

    setDataset(els.callBtn, 'state', status.state);
    setDataset(els.callBtn, 'tone', status.tone);
    setText(els.callBtnLabel, status.buttonLabel);
    setDisabled(els.callBtn, session.connection === 'stopping');

    setHidden(els.iconMic, status.showStopIcon);
    setHidden(els.iconStop, !status.showStopIcon);

    if (!status.showInputLevel) {
      scheduleLevelUpdate('0');
    }

    const cameraUi = deriveCameraUiState({
      isCameraActive: session.cameraActive,
      isSwitchingCamera,
      sessionState: session.connection,
      canSwitchCamera,
      cameraFacingMode,
    });
    setDataset(els.appShell, 'cameraActive', cameraUi.showCameraBackdrop ? 'true' : 'false');
    setHidden(els.cameraPanel, !cameraUi.showCameraBackdrop);
    setHidden(els.cameraControls, !cameraUi.showCameraBackdrop);
    setDataset(els.cameraPreview, 'mirrored', cameraUi.isMirrored ? 'true' : 'false');

    setHidden(els.cameraSwitchBtn, !cameraUi.showSwitchButton);
    setDisabled(els.cameraSwitchBtn, isCameraBusy || session.connection === 'stopping');

    setDataset(els.cameraBtn, 'active', session.cameraActive ? 'true' : 'false');
    setAttr(els.cameraBtn, 'aria-pressed', session.cameraActive ? 'true' : 'false');
    setDisabled(els.cameraBtn, isCameraBusy || session.connection === 'stopping');

    setHidden(els.iconCameraOn, session.cameraActive);
    setHidden(els.iconCameraOff, !session.cameraActive);

    setText(
      els.cameraBtnLabel,
      isCameraBusy && !session.cameraActive
        ? 'Đang mở...'
        : session.cameraActive
          ? 'Tắt camera'
          : 'Bật camera',
    );
  }

  function appendAssistantSubtitle(delta, source) {
    const nextState = updateSubtitleState(subtitleState, delta, source);
    if (nextState === subtitleState) {
      return;
    }
    subtitleState = nextState;
    scheduleSubtitleFlush();
  }

  function endAssistantTurn() {
    subtitleState = {
      ...subtitleState,
      assistantTurnActive: false,
      usesOutputTranscript: false,
    };
  }

  function applyConfig(config) {
    const webSearchAvailable =
      typeof config.webSearchAvailable === 'boolean' ? config.webSearchAvailable : false;
    appConfig = {
      model: config.model || FALLBACK_CONFIG.model,
      defaultVoice: config.defaultVoice || FALLBACK_CONFIG.defaultVoice,
      webSearchAvailable,
      voices:
        Array.isArray(config.voices) && config.voices.length > 0
          ? config.voices
          : FALLBACK_CONFIG.voices,
    };
  }

  async function loadConfig() {
    try {
      const response = await fetch('/api/config', { cache: 'no-store' });
      if (!response.ok) {
        throw new Error(`HTTP ${response.status}`);
      }
      const data = await response.json();
      applyConfig(data);
    } catch {
      applyConfig(FALLBACK_CONFIG);
      showNotice(
        'Không tải được cấu hình từ máy chủ, đang dùng cài đặt mặc định.',
        'warning',
      );
    }
  }

  function handleServerMessage(msg) {
    if (!msg || typeof msg.type !== 'string') {
      return;
    }

    switch (msg.type) {
      case 'ready':
        dispatch({ type: 'session_ready' });
        syncUi();
        if (cameraEngine.isActive) {
          cameraEngine.captureNow();
        }
        break;
      case 'activity': {
        const wasReconnecting = session.serverActivity.state === 'reconnecting';
        dispatch({
          type: 'server_activity',
          state: msg.state,
          tool: msg.tool,
          label: msg.label,
        });
        syncUi();
        if (
          wasReconnecting &&
          session.serverActivity.state !== 'reconnecting' &&
          session.connection === 'active' &&
          cameraEngine.isActive
        ) {
          cameraEngine.captureNow();
        }
        break;
      }
      case 'tool_error': {
        const message =
          typeof msg.message === 'string' && msg.message.trim()
            ? msg.message.trim()
            : DEFAULT_TOOL_ERROR_NOTICE;
        showNotice(message, 'warning');
        break;
      }
      case 'input_transcript':
        break;
      case 'output_transcript':
        appendAssistantSubtitle(msg.text || '', 'output_transcript');
        break;
      case 'text_delta':
        appendAssistantSubtitle(msg.text || '', 'text_delta');
        break;
      case 'interrupted':
        dispatch({ type: 'server_interrupted' });
        audioEngine.interruptPlayback();
        endAssistantTurn();
        syncUi();
        break;
      case 'turn_complete':
        dispatch({ type: 'server_turn_complete' });
        endAssistantTurn();
        syncUi();
        break;
      case 'go_away': {
        const suffix = msg.timeLeft ? ` (còn ${msg.timeLeft})` : '';
        showNotice(
          `Cuộc trò chuyện sắp tự làm mới${suffix}. Nếu bị ngắt, bạn chỉ cần bấm nói lại.`,
          'warning',
        );
        break;
      }
      case 'error':
        showNotice(msg.message || 'Có trục trặc kết nối từ máy chủ.', 'error');
        if (session.connection !== 'active') {
          void stopSession({ sendStop: false });
        }
        break;
      default:
        break;
    }
  }

  async function startSession() {
    if (session.connection !== 'idle') {
      return;
    }

    hideNotice();
    dispatch({ type: 'session_connect' });
    syncUi();

    try {
      await audioEngine.ensurePlaybackReady();
      await audioEngine.startCapture();
    } catch (err) {
      showNotice(formatMicErrorMessage(err), 'error');
      await stopSession({ sendStop: false });
      return;
    }

    if (session.connection !== 'connecting') {
      await audioEngine.stop();
      return;
    }

    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${protocol}//${window.location.host}/ws`;
    const socket = new WebSocket(wsUrl);
    socket.binaryType = 'arraybuffer';
    ws = socket;

    socket.onopen = () => {
      if (socket !== ws || session.connection !== 'connecting') {
        return;
      }
      socket.send(
        JSON.stringify({
          type: 'start',
          voice: appConfig.defaultVoice,
          cameraActive: Boolean(cameraEngine.isActive),
        }),
      );
    };

    socket.onmessage = (event) => {
      if (socket !== ws) {
        return;
      }
      if (event.data instanceof ArrayBuffer) {
        audioEngine.enqueuePcm24k(event.data);
        return;
      }
      if (typeof event.data === 'string') {
        try {
          const parsed = JSON.parse(event.data);
          handleServerMessage(parsed);
        } catch {
          // Ignore malformed JSON frames
        }
      }
    };

    socket.onerror = () => {
      if (socket !== ws || session.connection === 'stopping' || session.connection === 'idle') {
        return;
      }
      showNotice('Mất kết nối tới máy chủ. Bạn vui lòng bấm thử lại.', 'error');
    };

    socket.onclose = () => {
      if (socket !== ws) {
        return;
      }
      void stopSession({ sendStop: false });
    };
  }

  async function stopSession({ sendStop = true } = {}) {
    if (stopPromise) {
      return stopPromise;
    }
    if (session.connection === 'idle' && !ws) {
      syncUi();
      return;
    }

    stopPromise = (async () => {
      dispatch({ type: 'session_stopping' });
      syncUi();

      const socket = ws;
      ws = null;

      if (socket) {
        if (sendStop && socket.readyState === WebSocket.OPEN) {
          try {
            socket.send(JSON.stringify({ type: 'stop' }));
          } catch {
            // Ignore send errors while closing
          }
        }
        if (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING) {
          try {
            socket.close();
          } catch {
            // Ignore close errors
          }
        }
      }

      cameraEngine.stop();
      await audioEngine.stop();
      cancelPendingFrames({ flushSubtitles: true });
      endAssistantTurn();
      dispatch({ type: 'session_stopped' });
      syncUi();
    })();

    try {
      await stopPromise;
    } finally {
      stopPromise = null;
    }
  }

  els.noticeDismiss.addEventListener('click', hideNotice);

  els.callBtn.addEventListener('click', () => {
    void tryLockPortraitOrientation(window.screen);
    if (session.connection === 'idle') {
      void startSession();
    } else if (session.connection === 'connecting' || session.connection === 'active') {
      void stopSession({ sendStop: true });
    }
  });

  if (els.cameraBtn) {
    els.cameraBtn.addEventListener('click', async () => {
      void tryLockPortraitOrientation(window.screen);
      if (isCameraBusy || session.connection === 'stopping') {
        return;
      }
      isCameraBusy = true;
      syncUi();
      try {
        if (!cameraEngine.isActive) {
          await cameraEngine.start({ videoElement: els.cameraPreview });
        } else {
          cameraEngine.stop();
        }
      } catch (err) {
        showNotice(formatCameraErrorMessage(err), 'error');
      } finally {
        isCameraBusy = false;
        syncUi();
      }
    });
  }

  if (els.cameraSwitchBtn) {
    els.cameraSwitchBtn.addEventListener('click', async () => {
      if (isCameraBusy || !cameraEngine.isActive || session.connection === 'stopping') {
        return;
      }
      isCameraBusy = true;
      isSwitchingCamera = true;
      syncUi();
      try {
        await cameraEngine.switchCamera();
      } catch (err) {
        showNotice(formatCameraErrorMessage(err), 'error');
        if (!cameraEngine.isActive && session.connection === 'active') {
          sendCameraState(false);
          sendCameraOffSentinel();
        }
      } finally {
        isSwitchingCamera = false;
        isCameraBusy = false;
        syncUi();
      }
    });
  }

  window.addEventListener('beforeunload', () => {
    cancelPendingFrames({ flushSubtitles: false });
    if (ws && ws.readyState === WebSocket.OPEN) {
      try {
        ws.send(JSON.stringify({ type: 'stop' }));
        ws.close();
      } catch {
        // Ignore errors on unload
      }
    }
    cameraEngine.stop();
    void audioEngine.stop();
  });

  window.addEventListener('resize', syncOrientationGuard);
  window.addEventListener('orientationchange', syncOrientationGuard);
  if (window.screen?.orientation && typeof window.screen.orientation.addEventListener === 'function') {
    window.screen.orientation.addEventListener('change', syncOrientationGuard);
  }

  syncUi();
  syncOrientationGuard();
  void tryLockPortraitOrientation(window.screen);
  void loadConfig();
}

if (typeof document !== 'undefined') {
  initApp();
}
