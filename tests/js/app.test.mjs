import test from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_TOOL_BUSY_TEXT,
  MAX_WS_BUFFERED_BYTES_FOR_VIDEO,
  MOBILE_LANDSCAPE_MAX_HEIGHT,
  appendTranscriptChunk,
  createInitialSessionState,
  deriveCameraUiState,
  deriveUiStatus,
  normalizeServerActivity,
  reduceSessionState,
  shouldSendVideoFrame,
  shouldSendCameraOffFrame,
  shouldSendCameraState,
  updateSubtitleState,
  formatMicErrorMessage,
  formatAudioLevel,
  isMobileLandscapeBlocked,
  tryLockPortraitOrientation,
} from '../../static/app.js';

test('normalizeServerActivity normalizes valid states, trims tool/label, and falls back safely', () => {
  assert.deepEqual(normalizeServerActivity(null), {
    state: 'idle',
    tool: null,
    label: null,
  });
  assert.deepEqual(normalizeServerActivity(undefined), {
    state: 'idle',
    tool: null,
    label: null,
  });
  assert.deepEqual(normalizeServerActivity({ state: 'unknown_future_state', tool: 'foo' }), {
    state: 'idle',
    tool: null,
    label: null,
  });

  assert.deepEqual(
    normalizeServerActivity({
      state: 'tool_running',
      tool: '  web_search  ',
      label: '  Đang tra cứu thông tin...  ',
    }),
    {
      state: 'tool_running',
      tool: 'web_search',
      label: 'Đang tra cứu thông tin...',
    },
  );

  assert.deepEqual(
    normalizeServerActivity({
      state: 'tool_running',
      tool: '   ',
      label: '',
    }),
    {
      state: 'tool_running',
      tool: null,
      label: null,
    },
  );

  for (const state of ['idle', 'reconnecting', 'thinking']) {
    assert.deepEqual(
      normalizeServerActivity({
        state,
        tool: 'web_search',
        label: 'Ignored label',
      }),
      {
        state,
        tool: null,
        label: null,
      },
    );
  }
});

test('reduceSessionState handles full session lifecycle while preserving cameraActive', () => {
  const initial = createInitialSessionState({ cameraActive: true });
  assert.deepEqual(initial, {
    connection: 'idle',
    isPlaying: false,
    isBargeInActive: false,
    cameraActive: true,
    serverActivity: { state: 'idle', tool: null, label: null },
  });

  const connecting = reduceSessionState(initial, { type: 'session_connect' });
  assert.deepEqual(connecting, {
    connection: 'connecting',
    isPlaying: false,
    isBargeInActive: false,
    cameraActive: true,
    serverActivity: { state: 'idle', tool: null, label: null },
  });

  const active = reduceSessionState(connecting, { type: 'session_ready' });
  assert.deepEqual(active, {
    connection: 'active',
    isPlaying: false,
    isBargeInActive: false,
    cameraActive: true,
    serverActivity: { state: 'idle', tool: null, label: null },
  });

  const busy = reduceSessionState(active, {
    type: 'server_activity',
    state: 'tool_running',
    tool: 'web_search',
    label: 'Đang tra cứu thông tin...',
  });
  const stopping = reduceSessionState(busy, { type: 'session_stopping' });
  assert.equal(stopping.connection, 'stopping');

  const stopped = reduceSessionState(stopping, { type: 'session_stopped' });
  assert.deepEqual(stopped, {
    connection: 'idle',
    isPlaying: false,
    isBargeInActive: false,
    cameraActive: true,
    serverActivity: { state: 'idle', tool: null, label: null },
  });

  assert.equal(reduceSessionState(stopped, null), stopped);
  assert.equal(reduceSessionState(stopped, { type: 'unknown_action' }), stopped);
});

test('reduceSessionState keeps NON_BLOCKING tool_running across filler playback and turn_complete', () => {
  let state = createInitialSessionState();
  state = reduceSessionState(state, { type: 'session_connect' });
  state = reduceSessionState(state, { type: 'session_ready' });

  state = reduceSessionState(state, {
    type: 'server_activity',
    state: 'tool_running',
    tool: 'web_search',
    label: 'Đang tra cứu thông tin...',
  });
  state = reduceSessionState(state, { type: 'playback_changed', playing: true });
  assert.equal(deriveUiStatus(state).state, 'speaking');

  state = reduceSessionState(state, { type: 'playback_changed', playing: false });
  assert.equal(deriveUiStatus(state).state, 'tool_running');

  state = reduceSessionState(state, { type: 'server_turn_complete' });
  assert.equal(state.serverActivity.state, 'tool_running');
  assert.equal(state.serverActivity.tool, 'web_search');
  assert.equal(deriveUiStatus(state).state, 'tool_running');
});

test('reduceSessionState handles false-alarm barge-in recovery, server_interrupted, reconnecting, and camera_changed', () => {
  let state = reduceSessionState(createInitialSessionState(), { type: 'session_ready' });
  state = reduceSessionState(state, { type: 'playback_changed', playing: true });
  state = reduceSessionState(state, { type: 'barge_in_changed', active: true });
  assert.equal(deriveUiStatus(state).state, 'listening');

  // False-alarm barge-in ends while audio is still playing -> returns to speaking
  state = reduceSessionState(state, { type: 'barge_in_changed', active: false });
  assert.equal(state.isPlaying, true);
  assert.equal(deriveUiStatus(state).state, 'speaking');

  // Playback ends -> clears both isPlaying and isBargeInActive
  state = reduceSessionState(state, { type: 'barge_in_changed', active: true });
  state = reduceSessionState(state, { type: 'playback_changed', playing: false });
  assert.equal(state.isPlaying, false);
  assert.equal(state.isBargeInActive, false);

  // server_interrupted clears isBargeInActive without wiping serverActivity
  state = reduceSessionState(state, {
    type: 'server_activity',
    state: 'thinking',
  });
  state = reduceSessionState(state, { type: 'barge_in_changed', active: true });
  state = reduceSessionState(state, { type: 'server_interrupted' });
  assert.equal(state.isBargeInActive, false);
  assert.equal(state.serverActivity.state, 'thinking');

  // server_activity(reconnecting) clears isBargeInActive; subsequent idle restores idle
  state = reduceSessionState(state, { type: 'barge_in_changed', active: true });
  state = reduceSessionState(state, { type: 'server_activity', state: 'reconnecting' });
  assert.equal(state.isBargeInActive, false);
  assert.equal(state.serverActivity.state, 'reconnecting');

  state = reduceSessionState(state, { type: 'server_activity', state: 'idle' });
  assert.equal(state.serverActivity.state, 'idle');

  // camera_changed toggles cameraActive without disturbing connection or serverActivity
  state = reduceSessionState(state, {
    type: 'server_activity',
    state: 'tool_running',
    tool: 'web_search',
    label: 'Đang tìm...',
  });
  state = reduceSessionState(state, { type: 'camera_changed', active: true });
  assert.equal(state.cameraActive, true);
  assert.equal(state.connection, 'active');
  assert.equal(state.serverActivity.state, 'tool_running');
});

test('deriveUiStatus handles idle, connecting, stopping, and active states including barge-in', () => {
  assert.deepEqual(deriveUiStatus(), {
    state: 'idle',
    tone: 'idle',
    statusText: 'Sẵn sàng nói chuyện',
    buttonLabel: 'Bấm để nói',
    showStopIcon: false,
    showInputLevel: false,
  });

  assert.deepEqual(deriveUiStatus({ connection: 'idle' }), {
    state: 'idle',
    tone: 'idle',
    statusText: 'Sẵn sàng nói chuyện',
    buttonLabel: 'Bấm để nói',
    showStopIcon: false,
    showInputLevel: false,
  });

  assert.deepEqual(deriveUiStatus({ connection: 'connecting' }), {
    state: 'connecting',
    tone: 'connecting',
    statusText: 'Đang kết nối...',
    buttonLabel: 'Hủy kết nối',
    showStopIcon: true,
    showInputLevel: false,
  });

  assert.deepEqual(deriveUiStatus({ connection: 'stopping' }), {
    state: 'stopping',
    tone: 'stopping',
    statusText: 'Đang tắt...',
    buttonLabel: 'Đang tắt...',
    showStopIcon: true,
    showInputLevel: false,
  });

  const listeningExpected = {
    state: 'listening',
    tone: 'listening',
    statusText: 'Đang nghe bạn nói...',
    buttonLabel: 'Bấm để dừng',
    showStopIcon: true,
    showInputLevel: true,
  };

  assert.deepEqual(
    deriveUiStatus({ connection: 'active', isPlaying: false }),
    listeningExpected,
  );

  // Active barge-in during tool_running + playback switches UI immediately to listening
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: true,
      isBargeInActive: true,
      serverActivity: {
        state: 'tool_running',
        tool: 'web_search',
        label: 'Đang tra cứu thông tin...',
      },
    }),
    listeningExpected,
  );

  // While tool_running + isPlaying (filler speech), UI shows speaking
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: true,
      isBargeInActive: false,
      serverActivity: {
        state: 'tool_running',
        tool: 'web_search',
        label: 'Đang tra cứu thông tin...',
      },
    }),
    {
      state: 'speaking',
      tone: 'speaking',
      statusText: 'Trợ lý đang trả lời...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    },
  );

  // When filler speech finishes and tool_running is still active, UI shows tool_running with custom label
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: false,
      serverActivity: {
        state: 'tool_running',
        tool: 'web_search',
        label: 'Đang tra cứu thông tin...',
      },
    }),
    {
      state: 'tool_running',
      tone: 'busy',
      statusText: 'Đang tra cứu thông tin...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    },
  );

  // Fallback label when tool_running has no label
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: false,
      serverActivity: {
        state: 'tool_running',
        tool: 'custom_tool',
        label: null,
      },
    }),
    {
      state: 'tool_running',
      tone: 'busy',
      statusText: DEFAULT_TOOL_BUSY_TEXT,
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    },
  );
});

test('appendTranscriptChunk handles empty inputs, leading whitespace, double spaces, and sub-word chunks', () => {
  assert.equal(appendTranscriptChunk(null, undefined), '');
  assert.equal(appendTranscriptChunk('Xin chào', ''), 'Xin chào');
  assert.equal(appendTranscriptChunk('', '   Xin chào'), 'Xin chào');
  assert.equal(appendTranscriptChunk('Xin chào ', '   bạn'), 'Xin chào bạn');
  assert.equal(appendTranscriptChunk('Xin ', 'chào'), 'Xin chào');
  assert.equal(appendTranscriptChunk('trợ', ' lý'), 'trợ lý');
});

test('updateSubtitleState manages turn boundaries and transcript source precedence', () => {
  const initial = {
    assistantTurnActive: false,
    usesOutputTranscript: false,
    subtitleText: 'Câu trả lời cũ',
  };

  // Empty or non-string delta returns exact state reference
  assert.equal(updateSubtitleState(initial, '', 'output_transcript'), initial);
  assert.equal(updateSubtitleState(initial, null, 'text_delta'), initial);

  // New turn resets old subtitle text
  const turnStart = updateSubtitleState(initial, '  Chào bạn', 'text_delta');
  assert.deepEqual(turnStart, {
    assistantTurnActive: true,
    usesOutputTranscript: false,
    subtitleText: 'Chào bạn',
  });

  // Output transcript upgrades usesOutputTranscript and appends
  const upgraded = updateSubtitleState(turnStart, ' hôm nay', 'output_transcript');
  assert.deepEqual(upgraded, {
    assistantTurnActive: true,
    usesOutputTranscript: true,
    subtitleText: 'Chào bạn hôm nay',
  });

  // Subsequent text_delta is ignored once output_transcript is active in the turn
  assert.equal(updateSubtitleState(upgraded, ' (ignored)', 'text_delta'), upgraded);
});

test('formatMicErrorMessage maps browser media errors to clear Vietnamese guidance', () => {
  assert.match(
    formatMicErrorMessage(new Error('Microphone capture requires navigator.mediaDevices.getUserMedia')),
    /HTTPS hoặc localhost/,
  );
  assert.match(formatMicErrorMessage({ name: 'NotAllowedError', message: 'denied' }), /Cho phép/);
  assert.match(formatMicErrorMessage({ name: 'PermissionDeniedError' }), /Cho phép/);
  assert.match(formatMicErrorMessage({ name: 'NotFoundError' }), /Không thấy micro/);
  assert.match(formatMicErrorMessage({ name: 'DevicesNotFoundError' }), /Không thấy micro/);
  assert.match(formatMicErrorMessage({ name: 'NotReadableError' }), /ứng dụng khác/);
  assert.match(formatMicErrorMessage({ name: 'TrackStartError' }), /ứng dụng khác/);
  assert.match(formatMicErrorMessage(new Error('Unknown failure')), /Chưa mở được micro/);
  assert.match(formatMicErrorMessage(null), /Chưa mở được micro/);
});

test('deriveUiStatus adapts listening copy when cameraActive is true without changing other states', () => {
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: false,
      cameraActive: true,
    }),
    {
      state: 'listening',
      tone: 'listening',
      statusText: 'Đang nghe và xem qua camera...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: true,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: true,
      isBargeInActive: true,
      cameraActive: true,
    }),
    {
      state: 'listening',
      tone: 'listening',
      statusText: 'Đang nghe và xem qua camera...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: true,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: true,
      cameraActive: true,
    }),
    {
      state: 'speaking',
      tone: 'speaking',
      statusText: 'Trợ lý đang trả lời...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: false,
      cameraActive: true,
      serverActivity: {
        state: 'tool_running',
        tool: 'web_search',
        label: 'Đang tra cứu thông tin...',
      },
    }),
    {
      state: 'tool_running',
      tone: 'busy',
      statusText: 'Đang tra cứu thông tin...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      connection: 'idle',
      cameraActive: true,
    }),
    {
      state: 'idle',
      tone: 'idle',
      statusText: 'Sẵn sàng nói chuyện',
      buttonLabel: 'Bấm để nói',
      showStopIcon: false,
      showInputLevel: false,
    },
  );
});

test('shouldSendVideoFrame enforces active session, open socket, and backpressure limit', () => {
  assert.equal(
    shouldSendVideoFrame({
      sessionState: 'active',
      wsReadyState: 1,
      wsBufferedAmount: 0,
    }),
    true,
  );

  assert.equal(
    shouldSendVideoFrame({
      sessionState: 'active',
      wsReadyState: 1,
      wsBufferedAmount: MAX_WS_BUFFERED_BYTES_FOR_VIDEO,
    }),
    true,
  );

  for (const sessionState of ['idle', 'connecting', 'stopping']) {
    assert.equal(
      shouldSendVideoFrame({
        sessionState,
        wsReadyState: 1,
        wsBufferedAmount: 0,
      }),
      false,
    );
  }

  for (const wsReadyState of [0, 2, 3]) {
    assert.equal(
      shouldSendVideoFrame({
        sessionState: 'active',
        wsReadyState,
        wsBufferedAmount: 0,
      }),
      false,
    );
  }

  assert.equal(
    shouldSendVideoFrame({
      sessionState: 'active',
      wsReadyState: 1,
      wsBufferedAmount: MAX_WS_BUFFERED_BYTES_FOR_VIDEO + 1,
    }),
    false,
  );

  assert.equal(
    shouldSendVideoFrame({
      sessionState: 'active',
      wsReadyState: 1,
      wsBufferedAmount: Number.NaN,
    }),
    false,
  );
});

test('shouldSendCameraOffFrame returns true only on non-switching active->inactive transition during active session', () => {
  // Active -> inactive during active session without switching
  assert.equal(
    shouldSendCameraOffFrame({
      wasCameraActive: true,
      isCameraActive: false,
      isSwitchingCamera: false,
      sessionState: 'active',
    }),
    true,
  );
  assert.equal(
    shouldSendCameraOffFrame({
      wasCameraActive: true,
      isCameraActive: false,
      sessionState: 'active',
    }),
    true,
  );

  // Active -> inactive while switching camera
  assert.equal(
    shouldSendCameraOffFrame({
      wasCameraActive: true,
      isCameraActive: false,
      isSwitchingCamera: true,
      sessionState: 'active',
    }),
    false,
  );

  // Active -> inactive when session is stopping, idle, or connecting
  for (const sessionState of ['stopping', 'idle', 'connecting']) {
    assert.equal(
      shouldSendCameraOffFrame({
        wasCameraActive: true,
        isCameraActive: false,
        isSwitchingCamera: false,
        sessionState,
      }),
      false,
    );
  }

  // Inactive -> inactive or inactive -> active
  assert.equal(
    shouldSendCameraOffFrame({
      wasCameraActive: false,
      isCameraActive: false,
      isSwitchingCamera: false,
      sessionState: 'active',
    }),
    false,
  );
  assert.equal(
    shouldSendCameraOffFrame({
      wasCameraActive: false,
      isCameraActive: true,
      isSwitchingCamera: false,
      sessionState: 'active',
    }),
    false,
  );
  assert.equal(
    shouldSendCameraOffFrame({
      wasCameraActive: true,
      isCameraActive: true,
      isSwitchingCamera: false,
      sessionState: 'active',
    }),
    false,
  );
});

test('formatAudioLevel scales, clamps, and quantizes RMS values to 2 decimal places', () => {
  assert.equal(formatAudioLevel(0), '0');
  assert.equal(formatAudioLevel(-0.1), '0');
  assert.equal(formatAudioLevel(Number.NaN), '0');
  assert.equal(formatAudioLevel(0.0005), '0');
  assert.equal(formatAudioLevel(0.05), '0.30');
  assert.equal(formatAudioLevel(0.1234), '0.74');
  assert.equal(formatAudioLevel(0.5), '1.00');
});

test('deriveCameraUiState derives backdrop visibility, streaming badge, switch button, and mirroring', () => {
  assert.deepEqual(deriveCameraUiState(), {
    showCameraBackdrop: false,
    isStreaming: false,
    showSwitchButton: false,
    isMirrored: false,
  });

  assert.deepEqual(
    deriveCameraUiState({
      isCameraActive: false,
      canSwitchCamera: true,
    }),
    {
      showCameraBackdrop: false,
      isStreaming: false,
      showSwitchButton: false,
      isMirrored: false,
    },
  );

  assert.deepEqual(
    deriveCameraUiState({
      isCameraActive: true,
      sessionState: 'idle',
      canSwitchCamera: true,
      cameraFacingMode: 'environment',
    }),
    {
      showCameraBackdrop: true,
      isStreaming: false,
      showSwitchButton: true,
      isMirrored: false,
    },
  );

  assert.deepEqual(
    deriveCameraUiState({
      isCameraActive: true,
      sessionState: 'active',
      canSwitchCamera: false,
      cameraFacingMode: 'user',
    }),
    {
      showCameraBackdrop: true,
      isStreaming: true,
      showSwitchButton: false,
      isMirrored: true,
    },
  );

  assert.deepEqual(
    deriveCameraUiState({
      isCameraActive: false,
      isSwitchingCamera: true,
      canSwitchCamera: true,
      sessionState: 'active',
      cameraFacingMode: 'user',
    }),
    {
      showCameraBackdrop: true,
      isStreaming: false,
      showSwitchButton: true,
      isMirrored: true,
    },
  );
});

test('isMobileLandscapeBlocked blocks only touch phones in landscape up to MOBILE_LANDSCAPE_MAX_HEIGHT', () => {
  assert.equal(MOBILE_LANDSCAPE_MAX_HEIGHT, 540);

  // Phones in landscape
  assert.equal(
    isMobileLandscapeBlocked({ width: 844, height: 390, isCoarsePointer: true, canHover: false }),
    true,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: 932, height: 430, isCoarsePointer: true, canHover: false }),
    true,
  );
  assert.equal(
    isMobileLandscapeBlocked({
      width: 800,
      height: MOBILE_LANDSCAPE_MAX_HEIGHT,
      isCoarsePointer: true,
      canHover: false,
    }),
    true,
  );

  // Phone in portrait
  assert.equal(
    isMobileLandscapeBlocked({ width: 390, height: 844, isCoarsePointer: true, canHover: false }),
    false,
  );

  // Tablet / iPad in landscape (taller than 540px)
  assert.equal(
    isMobileLandscapeBlocked({ width: 1024, height: 768, isCoarsePointer: true, canHover: false }),
    false,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: 820, height: 600, isCoarsePointer: true, canHover: false }),
    false,
  );

  // Desktop, narrow desktop window, and touch laptops (canHover: true or fine pointer)
  assert.equal(
    isMobileLandscapeBlocked({ width: 1440, height: 900, isCoarsePointer: false, canHover: true }),
    false,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: 800, height: 480, isCoarsePointer: false, canHover: true }),
    false,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: 800, height: 480, isCoarsePointer: true, canHover: true }),
    false,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: 800, height: 480, isCoarsePointer: false, canHover: false }),
    false,
  );

  // Square and invalid dimensions
  assert.equal(
    isMobileLandscapeBlocked({ width: 500, height: 500, isCoarsePointer: true, canHover: false }),
    false,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: 0, height: 400, isCoarsePointer: true, canHover: false }),
    false,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: 800, height: 0, isCoarsePointer: true, canHover: false }),
    false,
  );
  assert.equal(
    isMobileLandscapeBlocked({ width: Number.NaN, height: 400, isCoarsePointer: true, canHover: false }),
    false,
  );
  assert.equal(isMobileLandscapeBlocked(), false);
});

test('tryLockPortraitOrientation locks portrait and fails silently on errors or missing API', async () => {
  let lockedOrientation = null;
  const ok = await tryLockPortraitOrientation({
    orientation: {
      async lock(orientation) {
        lockedOrientation = orientation;
      },
    },
  });
  assert.equal(ok, true);
  assert.equal(lockedOrientation, 'portrait');

  // Rejected promise (e.g., NotSupportedError / SecurityError)
  for (const errorName of ['NotSupportedError', 'SecurityError']) {
    const rejected = await tryLockPortraitOrientation({
      orientation: {
        async lock() {
          const err = new Error(errorName);
          err.name = errorName;
          throw err;
        },
      },
    });
    assert.equal(rejected, false);
  }

  // Synchronous throw
  const syncThrow = await tryLockPortraitOrientation({
    orientation: {
      lock() {
        throw new Error('sync failure');
      },
    },
  });
  assert.equal(syncThrow, false);

  // Missing screen / orientation / lock
  assert.equal(await tryLockPortraitOrientation(null), false);
  assert.equal(await tryLockPortraitOrientation(undefined), false);
  assert.equal(await tryLockPortraitOrientation({}), false);
  assert.equal(await tryLockPortraitOrientation({ orientation: {} }), false);
});

test('deriveUiStatus handles reconnecting with highest priority in active session', () => {
  const reconnectingExpected = {
    state: 'reconnecting',
    tone: 'connecting',
    statusText: 'Đang giữ kết nối...',
    buttonLabel: 'Bấm để dừng',
    showStopIcon: true,
    showInputLevel: false,
  };

  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      serverActivity: { state: 'reconnecting' },
    }),
    reconnectingExpected,
  );

  // Precedence over tool_running, speaking, thinking, barge-in, and camera-active listening
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: true,
      isBargeInActive: true,
      cameraActive: true,
      serverActivity: { state: 'reconnecting' },
    }),
    reconnectingExpected,
  );
});

test('deriveUiStatus handles thinking priority and barge-in/speaking/tool_running precedence', () => {
  const thinkingExpected = {
    state: 'thinking',
    tone: 'busy',
    statusText: 'Trợ lý đang suy nghĩ...',
    buttonLabel: 'Bấm để dừng',
    showStopIcon: true,
    showInputLevel: false,
  };

  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      serverActivity: { state: 'thinking' },
    }),
    thinkingExpected,
  );

  // Yields to speaking when isPlaying is true and not barge-in
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isPlaying: true,
      isBargeInActive: false,
      serverActivity: { state: 'thinking' },
    }),
    {
      state: 'speaking',
      tone: 'speaking',
      statusText: 'Trợ lý đang trả lời...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: false,
    },
  );

  // Yields to listening immediately when isBargeInActive is true (with and without camera)
  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isBargeInActive: true,
      cameraActive: false,
      serverActivity: { state: 'thinking' },
    }),
    {
      state: 'listening',
      tone: 'listening',
      statusText: 'Đang nghe bạn nói...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: true,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      connection: 'active',
      isBargeInActive: true,
      cameraActive: true,
      serverActivity: { state: 'thinking' },
    }),
    {
      state: 'listening',
      tone: 'listening',
      statusText: 'Đang nghe và xem qua camera...',
      buttonLabel: 'Bấm để dừng',
      showStopIcon: true,
      showInputLevel: true,
    },
  );
});

test('shouldSendVideoFrame returns false when isReconnecting is true', () => {
  assert.equal(
    shouldSendVideoFrame({
      sessionState: 'active',
      wsReadyState: 1,
      wsBufferedAmount: 0,
      isReconnecting: true,
    }),
    false,
  );
});

test('shouldSendCameraState detects non-switching camera transitions during active session', () => {
  // false -> true during active session
  assert.equal(
    shouldSendCameraState({
      wasCameraActive: false,
      isCameraActive: true,
      isSwitchingCamera: false,
      sessionState: 'active',
    }),
    true,
  );

  // true -> false during active session
  assert.equal(
    shouldSendCameraState({
      wasCameraActive: true,
      isCameraActive: false,
      isSwitchingCamera: false,
      sessionState: 'active',
    }),
    true,
  );

  // Same state (no transition)
  assert.equal(
    shouldSendCameraState({
      wasCameraActive: false,
      isCameraActive: false,
      sessionState: 'active',
    }),
    false,
  );
  assert.equal(
    shouldSendCameraState({
      wasCameraActive: true,
      isCameraActive: true,
      sessionState: 'active',
    }),
    false,
  );

  // Suppressed while switching camera
  assert.equal(
    shouldSendCameraState({
      wasCameraActive: true,
      isCameraActive: false,
      isSwitchingCamera: true,
      sessionState: 'active',
    }),
    false,
  );

  // Suppressed in non-active session states
  for (const sessionState of ['idle', 'connecting', 'stopping']) {
    assert.equal(
      shouldSendCameraState({
        wasCameraActive: false,
        isCameraActive: true,
        isSwitchingCamera: false,
        sessionState,
      }),
      false,
    );
  }
});
