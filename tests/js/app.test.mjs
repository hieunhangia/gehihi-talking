import test from 'node:test';
import assert from 'node:assert/strict';

import {
  MAX_WS_BUFFERED_BYTES_FOR_VIDEO,
  MOBILE_LANDSCAPE_MAX_HEIGHT,
  appendTranscriptChunk,
  deriveCameraUiState,
  deriveUiStatus,
  shouldSendVideoFrame,
  shouldSendCameraOffFrame,
  updateSubtitleState,
  formatMicErrorMessage,
  formatAudioLevel,
  mapViewportPointToNormalizedVideoPoint,
  isTapFocusBlockedTarget,
  isMobileLandscapeBlocked,
  tryLockPortraitOrientation,
} from '../../static/app.js';

test('deriveUiStatus handles idle, connecting, stopping, and active states including barge-in', () => {
  assert.deepEqual(deriveUiStatus({ sessionState: 'idle' }), {
    state: 'idle',
    statusText: 'Sẵn sàng nói chuyện',
    buttonLabel: 'Bấm để nói',
    buttonHint: 'Chạm 1 lần để bắt đầu',
    showStopIcon: false,
  });

  assert.deepEqual(deriveUiStatus({ sessionState: 'connecting' }), {
    state: 'connecting',
    statusText: 'Đang kết nối...',
    buttonLabel: 'Hủy kết nối',
    buttonHint: 'Vui lòng chờ một chút',
    showStopIcon: true,
  });

  assert.deepEqual(deriveUiStatus({ sessionState: 'stopping' }), {
    state: 'stopping',
    statusText: 'Đang tắt...',
    buttonLabel: 'Đang tắt...',
    buttonHint: 'Vui lòng chờ...',
    showStopIcon: true,
  });

  const listeningExpected = {
    state: 'listening',
    statusText: 'Đang nghe bạn nói...',
    buttonLabel: 'Bấm để dừng',
    buttonHint: 'Nói tự nhiên, chạm để dừng',
    showStopIcon: true,
  };

  assert.deepEqual(
    deriveUiStatus({ sessionState: 'active', isPlaying: false, isSearching: false }),
    listeningExpected,
  );

  assert.deepEqual(
    deriveUiStatus({ sessionState: 'active', isPlaying: true, isSearching: true, isBargeInActive: true }),
    {
      state: 'searching',
      statusText: 'Đang tra cứu thông tin...',
      buttonLabel: 'Bấm để dừng',
      buttonHint: 'Chạm 1 lần để kết thúc',
      showStopIcon: true,
    },
  );

  const speakingExpected = {
    state: 'speaking',
    statusText: 'Trợ lý đang trả lời...',
    buttonLabel: 'Bấm để dừng',
    buttonHint: 'Bạn có thể nói chen bất cứ lúc nào',
    showStopIcon: true,
  };

  // Backward-compatible 3-field call
  assert.deepEqual(
    deriveUiStatus({ sessionState: 'active', isPlaying: true, isSearching: false }),
    speakingExpected,
  );

  // Explicit isBargeInActive: false
  assert.deepEqual(
    deriveUiStatus({
      sessionState: 'active',
      isPlaying: true,
      isSearching: false,
      isBargeInActive: false,
    }),
    speakingExpected,
  );

  // Active barge-in during playback switches UI immediately to listening
  assert.deepEqual(
    deriveUiStatus({
      sessionState: 'active',
      isPlaying: true,
      isSearching: false,
      isBargeInActive: true,
    }),
    listeningExpected,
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

test('deriveUiStatus adapts listening copy when isCameraActive is true without changing other states', () => {
  assert.deepEqual(
    deriveUiStatus({
      sessionState: 'active',
      isPlaying: false,
      isSearching: false,
      isCameraActive: true,
    }),
    {
      state: 'listening',
      statusText: 'Đang nghe và xem qua camera...',
      buttonLabel: 'Bấm để dừng',
      buttonHint: 'Nói tự nhiên, chạm để dừng',
      showStopIcon: true,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      sessionState: 'active',
      isPlaying: true,
      isSearching: false,
      isBargeInActive: true,
      isCameraActive: true,
    }),
    {
      state: 'listening',
      statusText: 'Đang nghe và xem qua camera...',
      buttonLabel: 'Bấm để dừng',
      buttonHint: 'Nói tự nhiên, chạm để dừng',
      showStopIcon: true,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      sessionState: 'active',
      isPlaying: true,
      isSearching: false,
      isCameraActive: true,
    }),
    {
      state: 'speaking',
      statusText: 'Trợ lý đang trả lời...',
      buttonLabel: 'Bấm để dừng',
      buttonHint: 'Bạn có thể nói chen bất cứ lúc nào',
      showStopIcon: true,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      sessionState: 'active',
      isPlaying: false,
      isSearching: true,
      isCameraActive: true,
    }),
    {
      state: 'searching',
      statusText: 'Đang tra cứu thông tin...',
      buttonLabel: 'Bấm để dừng',
      buttonHint: 'Chạm 1 lần để kết thúc',
      showStopIcon: true,
    },
  );

  assert.deepEqual(
    deriveUiStatus({
      sessionState: 'idle',
      isCameraActive: true,
    }),
    {
      state: 'idle',
      statusText: 'Sẵn sàng nói chuyện',
      buttonLabel: 'Bấm để nói',
      buttonHint: 'Chạm 1 lần để bắt đầu',
      showStopIcon: false,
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
    badgeText: 'Xem trước camera',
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
      badgeText: 'Xem trước camera',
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
      badgeText: 'Xem trước camera',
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
      badgeText: 'Đang chia sẻ camera',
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
      badgeText: 'Xem trước camera',
      showSwitchButton: true,
      isMirrored: true,
    },
  );
});

test('mapViewportPointToNormalizedVideoPoint handles landscape video in portrait container with letterbox bars', () => {
  // 400x800 portrait container, 1280x720 (16:9) video -> rendered 400x225 centered at y=[287.5, 512.5]
  const containerRect = { left: 0, top: 0, width: 400, height: 800 };

  // Top & bottom letterbox bars
  assert.equal(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 200,
      clientY: 200,
      containerRect,
      videoWidth: 1280,
      videoHeight: 720,
    }),
    null,
  );
  assert.equal(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 200,
      clientY: 600,
      containerRect,
      videoWidth: 1280,
      videoHeight: 720,
    }),
    null,
  );

  // Center and corners of rendered video rect
  assert.deepEqual(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 200,
      clientY: 400,
      containerRect,
      videoWidth: 1280,
      videoHeight: 720,
    }),
    { x: 0.5, y: 0.5 },
  );
  assert.deepEqual(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 0,
      clientY: 287.5,
      containerRect,
      videoWidth: 1280,
      videoHeight: 720,
    }),
    { x: 0, y: 0 },
  );
  assert.deepEqual(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 400,
      clientY: 512.5,
      containerRect,
      videoWidth: 1280,
      videoHeight: 720,
    }),
    { x: 1, y: 1 },
  );
});

test('mapViewportPointToNormalizedVideoPoint handles portrait video in landscape container with pillarbox bars', () => {
  // 800x400 landscape container, 720x1280 (9:16) video -> rendered 225x400 centered at x=[287.5, 512.5]
  const containerRect = { left: 0, top: 0, width: 800, height: 400 };

  assert.equal(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 100,
      clientY: 200,
      containerRect,
      videoWidth: 720,
      videoHeight: 1280,
    }),
    null,
  );
  assert.equal(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 700,
      clientY: 200,
      containerRect,
      videoWidth: 720,
      videoHeight: 1280,
    }),
    null,
  );

  assert.deepEqual(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 400,
      clientY: 200,
      containerRect,
      videoWidth: 720,
      videoHeight: 1280,
    }),
    { x: 0.5, y: 0.5 },
  );
  assert.deepEqual(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 343.75,
      clientY: 100,
      containerRect,
      videoWidth: 720,
      videoHeight: 1280,
    }),
    { x: 0.25, y: 0.25 },
  );
});

test('mapViewportPointToNormalizedVideoPoint mirrors X for front camera, handles offsets, and rejects invalid inputs', () => {
  const offsetRect = { left: 50, top: 100, width: 400, height: 400 };
  assert.deepEqual(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 150,
      clientY: 200,
      containerRect: offsetRect,
      videoWidth: 640,
      videoHeight: 640,
      isMirrored: true,
    }),
    { x: 0.75, y: 0.25 },
  );

  assert.equal(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 100,
      clientY: 100,
      containerRect: null,
      videoWidth: 1280,
      videoHeight: 720,
    }),
    null,
  );
  assert.equal(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 100,
      clientY: 100,
      containerRect: { left: 0, top: 0, width: 0, height: 400 },
      videoWidth: 1280,
      videoHeight: 720,
    }),
    null,
  );
  assert.equal(
    mapViewportPointToNormalizedVideoPoint({
      clientX: 100,
      clientY: 100,
      containerRect: offsetRect,
      videoWidth: 0,
      videoHeight: 720,
    }),
    null,
  );
});

test('isTapFocusBlockedTarget blocks interactive chrome/subtitles and allows open camera background', () => {
  const blockedSelectors = [
    '.subtitle-card',
    '.action-stage',
    'button',
    '.status-banner',
    '.notice-banner',
    '.camera-switch-btn',
    '.orientation-guard',
  ];

  for (const selector of blockedSelectors) {
    const target = {
      closest(query) {
        return query.includes(selector) ? {} : null;
      },
    };
    assert.equal(isTapFocusBlockedTarget(target), true);
  }

  assert.equal(isTapFocusBlockedTarget(null), true);
  assert.equal(isTapFocusBlockedTarget({}), true);

  const openTarget = {
    closest() {
      return null;
    },
  };
  assert.equal(isTapFocusBlockedTarget(openTarget), false);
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
