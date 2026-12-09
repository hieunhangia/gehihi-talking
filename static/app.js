import { VoiceAudioEngine } from './audio/audio-engine.js';
import {
  CameraEngine,
  createCameraOffFrame,
  formatCameraErrorMessage,
} from './video/camera-engine.js';

export const MAX_WS_BUFFERED_BYTES_FOR_VIDEO = 512 * 1024;
export const MOBILE_LANDSCAPE_MAX_HEIGHT = 540;

const FALLBACK_CONFIG = {
  model: 'gemini-4-live',
  defaultVoice: 'Aoede',
  defaultSystemInstruction:
    'Bạn là trợ lý giọng nói lịch sự, thân thiện. Khi nói tiếng Việt, hãy xưng "tôi" và gọi người dùng là "bạn". Trả lời ngắn gọn, rõ ràng bằng câu ngắn và từ ngữ đời thường, tránh thuật ngữ chuyên môn, ký hiệu markdown, gạch đầu dòng hay đường link.',
  webSearchAvailable: false,
  defaultEnableWebSearch: false,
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
 * @param {{ sessionState: string, wsReadyState: number, wsBufferedAmount?: number, openState?: number }} params
 * @returns {boolean}
 */
export function shouldSendVideoFrame({
  sessionState,
  wsReadyState,
  wsBufferedAmount = 0,
  openState = 1,
}) {
  return (
    sessionState === 'active' &&
    wsReadyState === openState &&
    Number.isFinite(wsBufferedAmount) &&
    wsBufferedAmount <= MAX_WS_BUFFERED_BYTES_FOR_VIDEO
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
 * Derive status banner and primary call button copy/state from session flags.
 *
 * @param {{ sessionState: string, isPlaying?: boolean, isSearching?: boolean, isBargeInActive?: boolean, isCameraActive?: boolean }} flags
 * @returns {{ state: string, statusText: string, buttonLabel: string, buttonHint: string, showStopIcon: boolean }}
 */
export function deriveUiStatus({
  sessionState,
  isPlaying = false,
  isSearching = false,
  isBargeInActive = false,
  isCameraActive = false,
}) {
  if (sessionState === 'connecting') {
    return {
      state: 'connecting',
      statusText: 'Đang kết nối...',
      buttonLabel: 'Hủy kết nối',
      buttonHint: 'Vui lòng chờ một chút',
      showStopIcon: true,
    };
  }
  if (sessionState === 'stopping') {
    return {
      state: 'stopping',
      statusText: 'Đang tắt...',
      buttonLabel: 'Đang tắt...',
      buttonHint: 'Vui lòng chờ...',
      showStopIcon: true,
    };
  }
  if (sessionState === 'active') {
    if (isSearching) {
      return {
        state: 'searching',
        statusText: 'Đang tra cứu thông tin...',
        buttonLabel: 'Bấm để dừng',
        buttonHint: 'Chạm 1 lần để kết thúc',
        showStopIcon: true,
      };
    }
    if (isPlaying && !isBargeInActive) {
      return {
        state: 'speaking',
        statusText: 'Trợ lý đang trả lời...',
        buttonLabel: 'Bấm để dừng',
        buttonHint: 'Bạn có thể nói chen bất cứ lúc nào',
        showStopIcon: true,
      };
    }
    return {
      state: 'listening',
      statusText: isCameraActive ? 'Đang nghe và xem qua camera...' : 'Đang nghe bạn nói...',
      buttonLabel: 'Bấm để dừng',
      buttonHint: 'Nói tự nhiên, chạm để dừng',
      showStopIcon: true,
    };
  }
  return {
    state: 'idle',
    statusText: 'Sẵn sàng nói chuyện',
    buttonLabel: 'Bấm để nói',
    buttonHint: 'Chạm 1 lần để bắt đầu',
    showStopIcon: false,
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
 * @returns {{ showCameraBackdrop: boolean, isStreaming: boolean, badgeText: string, showSwitchButton: boolean, isMirrored: boolean }}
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
    badgeText: isStreaming ? 'Đang chia sẻ camera' : 'Xem trước camera',
    showSwitchButton: Boolean(canSwitchCamera) && showCameraBackdrop,
    isMirrored: cameraFacingMode === 'user',
  };
}

/**
 * Map viewport pointer coordinates onto normalized `[0, 1]` video coordinates
 * matching `object-fit: contain; object-position: center;` (and optional X-mirroring).
 * Returns `null` when dimensions are invalid or the tap falls outside the rendered video rect.
 *
 * @param {{
 *   clientX: number,
 *   clientY: number,
 *   containerRect: { left: number, top: number, width: number, height: number } | null | undefined,
 *   videoWidth: number,
 *   videoHeight: number,
 *   isMirrored?: boolean
 * }} params
 * @returns {{ x: number, y: number } | null}
 */
export function mapViewportPointToNormalizedVideoPoint({
  clientX,
  clientY,
  containerRect,
  videoWidth,
  videoHeight,
  isMirrored = false,
}) {
  if (
    !containerRect ||
    !Number.isFinite(containerRect.width) ||
    !Number.isFinite(containerRect.height) ||
    containerRect.width <= 0 ||
    containerRect.height <= 0 ||
    !Number.isFinite(containerRect.left) ||
    !Number.isFinite(containerRect.top) ||
    !Number.isFinite(videoWidth) ||
    videoWidth <= 0 ||
    !Number.isFinite(videoHeight) ||
    videoHeight <= 0 ||
    !Number.isFinite(clientX) ||
    !Number.isFinite(clientY)
  ) {
    return null;
  }

  const containerAspect = containerRect.width / containerRect.height;
  const videoAspect = videoWidth / videoHeight;

  let renderedWidth;
  let renderedHeight;
  let offsetX;
  let offsetY;

  if (videoAspect > containerAspect) {
    renderedWidth = containerRect.width;
    renderedHeight = containerRect.width / videoAspect;
    offsetX = containerRect.left;
    offsetY = containerRect.top + (containerRect.height - renderedHeight) / 2;
  } else {
    renderedHeight = containerRect.height;
    renderedWidth = containerRect.height * videoAspect;
    offsetX = containerRect.left + (containerRect.width - renderedWidth) / 2;
    offsetY = containerRect.top;
  }

  if (
    clientX < offsetX ||
    clientX > offsetX + renderedWidth ||
    clientY < offsetY ||
    clientY > offsetY + renderedHeight
  ) {
    return null;
  }

  const rawX = (clientX - offsetX) / renderedWidth;
  const rawY = (clientY - offsetY) / renderedHeight;
  const mappedX = isMirrored ? 1 - rawX : rawX;

  return {
    x: Number(Math.min(1, Math.max(0, mappedX)).toFixed(4)),
    y: Number(Math.min(1, Math.max(0, rawY)).toFixed(4)),
  };
}

/**
 * Determine whether a tap target belongs to interactive UI chrome or subtitle overlays
 * that should not trigger camera tap-to-focus.
 *
 * @param {EventTarget | null | undefined} target
 * @returns {boolean}
 */
export function isTapFocusBlockedTarget(target) {
  if (!target || typeof target.closest !== 'function') {
    return true;
  }
  return Boolean(
    target.closest(
      'button, a, input, select, textarea, [role="button"], .status-banner, .notice-banner, .camera-badge, .camera-switch-btn, .subtitle-card, .action-stage, .orientation-guard',
    ),
  );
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
    callBtnHint: document.getElementById('call-btn-hint'),
    iconMic: document.querySelector('#call-btn .icon-mic'),
    iconStop: document.querySelector('#call-btn .icon-stop'),
    cameraPanel: document.getElementById('camera-panel'),
    cameraPreview: document.getElementById('camera-preview'),
    cameraFocusRing: document.getElementById('camera-focus-ring'),
    cameraControls: document.getElementById('camera-controls'),
    cameraBadge: document.getElementById('camera-badge'),
    cameraBadgeText: document.getElementById('camera-badge-text'),
    cameraSwitchBtn: document.getElementById('camera-switch-btn'),
    cameraBtn: document.getElementById('camera-btn'),
    cameraBtnLabel: document.getElementById('camera-btn-label'),
    cameraBtnHint: document.getElementById('camera-btn-hint'),
    iconCameraOn: document.querySelector('#camera-btn .icon-camera-on'),
    iconCameraOff: document.querySelector('#camera-btn .icon-camera-off'),
  };

  let appConfig = { ...FALLBACK_CONFIG };
  let sessionState = 'idle'; // 'idle' | 'connecting' | 'active' | 'stopping'
  let isPlaying = false;
  let isSearching = false;
  let isBargeInActive = false;
  let isCameraActive = false;
  let cameraFacingMode = 'environment';
  let canSwitchCamera = false;
  let canFocusCamera = false;
  let focusRingTimerId = null;
  let focusReqSeq = 0;
  let activePointerTap = null;
  let isCameraBusy = false;
  let isSwitchingCamera = false;
  let isOrientationBlocked = false;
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

  function hideFocusRing() {
    if (focusRingTimerId !== null) {
      clearTimeout(focusRingTimerId);
      focusRingTimerId = null;
    }
    if (els.cameraFocusRing) {
      els.cameraFocusRing.dataset.animating = 'false';
      setHidden(els.cameraFocusRing, true);
    }
  }

  function showFocusRing(clientX, clientY) {
    if (!els.cameraFocusRing || !els.cameraPanel) {
      return;
    }
    if (focusRingTimerId !== null) {
      clearTimeout(focusRingTimerId);
      focusRingTimerId = null;
    }
    const panelRect = els.cameraPanel.getBoundingClientRect();
    els.cameraFocusRing.style.setProperty('--focus-x', `${Math.round(clientX - panelRect.left)}px`);
    els.cameraFocusRing.style.setProperty('--focus-y', `${Math.round(clientY - panelRect.top)}px`);
    els.cameraFocusRing.dataset.animating = 'false';
    setHidden(els.cameraFocusRing, false);
    void els.cameraFocusRing.offsetWidth;
    els.cameraFocusRing.dataset.animating = 'true';
    focusRingTimerId = setTimeout(hideFocusRing, 900);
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
      if (ws && ws.readyState === WebSocket.OPEN && sessionState === 'active') {
        ws.send(chunk);
      }
    },
    onInputLevel(rms) {
      const nextLevelStr =
        sessionState === 'active' && !isSearching && (!isPlaying || isBargeInActive)
          ? formatAudioLevel(rms)
          : '0';
      scheduleLevelUpdate(nextLevelStr);
    },
    onPlaybackStateChange(playing) {
      isPlaying = Boolean(playing);
      if (!isPlaying) {
        isBargeInActive = false;
      }
      syncUi();
    },
    onBargeInStateChange(active) {
      isBargeInActive = Boolean(active);
      syncUi();
    },
    onError(err) {
      if (sessionState === 'active' || sessionState === 'connecting') {
        showNotice(formatMicErrorMessage(err), 'error');
      }
    },
  });

  const cameraEngine = new CameraEngine({
    onFrame({ mimeType, data }) {
      if (
        ws &&
        shouldSendVideoFrame({
          sessionState,
          wsReadyState: ws.readyState,
          wsBufferedAmount: ws.bufferedAmount,
          openState: WebSocket.OPEN,
        })
      ) {
        ws.send(JSON.stringify({ type: 'video_frame', mimeType, data }));
      }
    },
    onStateChange({ active, facingMode, canSwitchCamera: canSwitch, canFocus }) {
      const wasCameraActive = isCameraActive;
      isCameraActive = Boolean(active);
      cameraFacingMode = facingMode === 'user' ? 'user' : 'environment';
      canSwitchCamera = Boolean(canSwitch);
      canFocusCamera = Boolean(canFocus);
      if (!isCameraActive || !canFocusCamera) {
        focusReqSeq += 1;
        hideFocusRing();
      }
      if (
        shouldSendCameraOffFrame({
          wasCameraActive,
          isCameraActive,
          isSwitchingCamera,
          sessionState,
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

  function sendCameraOffSentinel() {
    if (
      !ws ||
      !shouldSendVideoFrame({
        sessionState,
        wsReadyState: ws.readyState,
        wsBufferedAmount: ws.bufferedAmount,
        openState: WebSocket.OPEN,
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
    isOrientationBlocked = blocked;
    setDataset(els.orientationGuard, 'blocked', blocked ? 'true' : 'false');
    setAttr(els.orientationGuard, 'aria-hidden', blocked ? 'false' : 'true');
    setDataset(els.appShell, 'orientationBlocked', blocked ? 'true' : 'false');
    if (els.appShell && 'inert' in els.appShell) {
      els.appShell.inert = blocked;
    }
    if (blocked) {
      activePointerTap = null;
      focusReqSeq += 1;
      hideFocusRing();
    }
  }

  function syncUi() {
    const status = deriveUiStatus({
      sessionState,
      isPlaying,
      isSearching,
      isBargeInActive,
      isCameraActive,
    });
    setDataset(els.statusBanner, 'state', status.state);
    setText(els.statusText, status.statusText);

    setDataset(els.callBtn, 'state', status.state);
    setText(els.callBtnLabel, status.buttonLabel);
    setText(els.callBtnHint, status.buttonHint);
    setDisabled(els.callBtn, sessionState === 'stopping');

    setHidden(els.iconMic, status.showStopIcon);
    setHidden(els.iconStop, !status.showStopIcon);

    if (sessionState !== 'active' || isSearching || (isPlaying && !isBargeInActive)) {
      scheduleLevelUpdate('0');
    }

    const cameraUi = deriveCameraUiState({
      isCameraActive,
      isSwitchingCamera,
      sessionState,
      canSwitchCamera,
      cameraFacingMode,
    });
    setDataset(els.appShell, 'cameraActive', cameraUi.showCameraBackdrop ? 'true' : 'false');
    setHidden(els.cameraPanel, !cameraUi.showCameraBackdrop);
    setHidden(els.cameraControls, !cameraUi.showCameraBackdrop);
    setDataset(els.cameraPreview, 'mirrored', cameraUi.isMirrored ? 'true' : 'false');

    setDataset(els.cameraBadge, 'streaming', cameraUi.isStreaming ? 'true' : 'false');
    setText(els.cameraBadgeText, cameraUi.badgeText);

    setHidden(els.cameraSwitchBtn, !cameraUi.showSwitchButton);
    setDisabled(els.cameraSwitchBtn, isCameraBusy || sessionState === 'stopping');

    setDataset(els.cameraBtn, 'active', isCameraActive ? 'true' : 'false');
    setAttr(els.cameraBtn, 'aria-pressed', isCameraActive ? 'true' : 'false');
    setDisabled(els.cameraBtn, isCameraBusy || sessionState === 'stopping');

    setHidden(els.iconCameraOn, isCameraActive);
    setHidden(els.iconCameraOff, !isCameraActive);

    setText(
      els.cameraBtnLabel,
      isCameraBusy && !isCameraActive
        ? 'Đang mở...'
        : isCameraActive
          ? 'Tắt camera'
          : 'Bật camera',
    );
    setText(els.cameraBtnHint, isCameraActive ? 'Đang bật' : 'Cho trợ lý nhìn thấy');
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
    const defaultEnableWebSearch =
      webSearchAvailable && typeof config.defaultEnableWebSearch === 'boolean'
        ? config.defaultEnableWebSearch
        : false;

    appConfig = {
      model: config.model || FALLBACK_CONFIG.model,
      defaultVoice: config.defaultVoice || FALLBACK_CONFIG.defaultVoice,
      defaultSystemInstruction:
        typeof config.defaultSystemInstruction === 'string'
          ? config.defaultSystemInstruction
          : FALLBACK_CONFIG.defaultSystemInstruction,
      webSearchAvailable,
      defaultEnableWebSearch,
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
        sessionState = 'active';
        isSearching = false;
        syncUi();
        if (cameraEngine.isActive) {
          cameraEngine.captureNow();
        }
        break;
      case 'tool_status':
        if (msg.status === 'searching') {
          isSearching = true;
          syncUi();
        } else if (msg.status === 'done') {
          isSearching = false;
          syncUi();
        } else if (msg.status === 'error') {
          isSearching = false;
          syncUi();
          showNotice(
            'Lúc này chưa tra cứu thêm được thông tin, trợ lý vẫn sẽ trả lời bạn.',
            'warning',
          );
        }
        break;
      case 'input_transcript':
        break;
      case 'output_transcript':
        appendAssistantSubtitle(msg.text || '', 'output_transcript');
        break;
      case 'text_delta':
        appendAssistantSubtitle(msg.text || '', 'text_delta');
        break;
      case 'interrupted':
        isSearching = false;
        isBargeInActive = false;
        audioEngine.interruptPlayback();
        endAssistantTurn();
        syncUi();
        break;
      case 'turn_complete':
        isSearching = false;
        if (!isPlaying) {
          isBargeInActive = false;
        }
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
        if (sessionState !== 'active') {
          void stopSession({ sendStop: false });
        }
        break;
      default:
        break;
    }
  }

  async function startSession() {
    if (sessionState !== 'idle') {
      return;
    }

    hideNotice();
    isSearching = false;
    isPlaying = false;
    isBargeInActive = false;
    sessionState = 'connecting';
    syncUi();

    try {
      await audioEngine.ensurePlaybackReady();
      await audioEngine.startCapture();
    } catch (err) {
      showNotice(formatMicErrorMessage(err), 'error');
      await stopSession({ sendStop: false });
      return;
    }

    if (sessionState !== 'connecting') {
      await audioEngine.stop();
      return;
    }

    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${protocol}//${window.location.host}/ws`;
    const socket = new WebSocket(wsUrl);
    socket.binaryType = 'arraybuffer';
    ws = socket;

    socket.onopen = () => {
      if (socket !== ws || sessionState !== 'connecting') {
        return;
      }
      socket.send(
        JSON.stringify({
          type: 'start',
          voice: appConfig.defaultVoice,
          systemInstruction: appConfig.defaultSystemInstruction,
          enableWebSearch: Boolean(appConfig.webSearchAvailable && appConfig.defaultEnableWebSearch),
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
      if (socket !== ws || sessionState === 'stopping' || sessionState === 'idle') {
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
    if (sessionState === 'idle' && !ws) {
      syncUi();
      return;
    }

    stopPromise = (async () => {
      sessionState = 'stopping';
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

      focusReqSeq += 1;
      hideFocusRing();
      cameraEngine.stop();
      await audioEngine.stop();
      cancelPendingFrames({ flushSubtitles: true });
      endAssistantTurn();
      isSearching = false;
      isPlaying = false;
      isBargeInActive = false;
      sessionState = 'idle';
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
    if (sessionState === 'idle') {
      void startSession();
    } else if (sessionState === 'connecting' || sessionState === 'active') {
      void stopSession({ sendStop: true });
    }
  });

  if (els.cameraBtn) {
    els.cameraBtn.addEventListener('click', async () => {
      void tryLockPortraitOrientation(window.screen);
      if (isCameraBusy || sessionState === 'stopping') {
        return;
      }
      isCameraBusy = true;
      syncUi();
      try {
        if (!cameraEngine.isActive) {
          await cameraEngine.start({ videoElement: els.cameraPreview });
        } else {
          focusReqSeq += 1;
      hideFocusRing();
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
      if (isCameraBusy || !cameraEngine.isActive || sessionState === 'stopping') {
        return;
      }
      isCameraBusy = true;
      isSwitchingCamera = true;
      syncUi();
      try {
        await cameraEngine.switchCamera();
      } catch (err) {
        showNotice(formatCameraErrorMessage(err), 'error');
        if (!cameraEngine.isActive && sessionState === 'active') {
          sendCameraOffSentinel();
        }
      } finally {
        isSwitchingCamera = false;
        isCameraBusy = false;
        syncUi();
      }
    });
  }

  if (els.appShell) {
    els.appShell.addEventListener('pointerdown', (event) => {
      if (isOrientationBlocked) {
        activePointerTap = null;
        return;
      }
      if (
        event.isPrimary === false ||
        (event.pointerType === 'mouse' && event.button !== 0) ||
        isTapFocusBlockedTarget(event.target)
      ) {
        activePointerTap = null;
        return;
      }
      activePointerTap = {
        pointerId: event.pointerId,
        startX: event.clientX,
        startY: event.clientY,
      };
    });

    els.appShell.addEventListener('pointercancel', (event) => {
      if (activePointerTap && event.pointerId === activePointerTap.pointerId) {
        activePointerTap = null;
      }
    });

    els.appShell.addEventListener('pointerup', async (event) => {
      if (isOrientationBlocked) {
        activePointerTap = null;
        return;
      }
      if (!activePointerTap || event.pointerId !== activePointerTap.pointerId) {
        return;
      }
      const { startX, startY } = activePointerTap;
      activePointerTap = null;

      if (Math.hypot(event.clientX - startX, event.clientY - startY) > 12) {
        return;
      }
      if (
        !isCameraActive ||
        isCameraBusy ||
        isSwitchingCamera ||
        !canFocusCamera ||
        sessionState === 'stopping'
      ) {
        return;
      }
      if (isTapFocusBlockedTarget(event.target) || !els.cameraPanel || !els.cameraPreview) {
        return;
      }

      const normalized = mapViewportPointToNormalizedVideoPoint({
        clientX: event.clientX,
        clientY: event.clientY,
        containerRect: els.cameraPanel.getBoundingClientRect(),
        videoWidth: els.cameraPreview.videoWidth,
        videoHeight: els.cameraPreview.videoHeight,
        isMirrored: cameraFacingMode === 'user',
      });
      if (!normalized) {
        return;
      }

      const reqSeq = ++focusReqSeq;
      const focused = await cameraEngine.focusAtPoint(normalized);
      if (focused && reqSeq === focusReqSeq && isCameraActive && canFocusCamera) {
        showFocusRing(event.clientX, event.clientY);
      }
    });
  }

  window.addEventListener('beforeunload', () => {
    cancelPendingFrames({ flushSubtitles: false });
    focusReqSeq += 1;
    hideFocusRing();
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
