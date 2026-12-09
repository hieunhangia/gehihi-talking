import test from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_VIDEO_MAX_DIMENSION,
  DEFAULT_VIDEO_FPS,
  DEFAULT_JPEG_QUALITY,
  computeScaledDimensions,
  extractBase64FromDataUrl,
  formatCameraErrorMessage,
  createCameraOffFrame,
  supportsTapToFocus,
  buildTapToFocusConstraintSets,
  CameraEngine,
} from '../../static/video/camera-engine.js';

function createMockTrack({
  facingMode = 'environment',
  onStop = () => {},
  capabilities = null,
  applyConstraints = null,
} = {}) {
  const listeners = new Map();
  const appliedConstraints = [];
  const track = {
    stopCalled: 0,
    appliedConstraints,
    stop() {
      this.stopCalled += 1;
      onStop();
    },
    getSettings() {
      return facingMode ? { facingMode } : {};
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) {
        listeners.set(type, new Set());
      }
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      listeners.get(type)?.delete(fn);
    },
    emit(type) {
      for (const fn of listeners.get(type) ?? []) {
        fn();
      }
    },
  };
  if (capabilities !== undefined) {
    track.getCapabilities = () => capabilities;
  }
  if (typeof applyConstraints === 'function') {
    track.applyConstraints = async (constraints) => {
      appliedConstraints.push(constraints);
      return applyConstraints(constraints);
    };
  } else if (capabilities) {
    track.applyConstraints = async (constraints) => {
      appliedConstraints.push(constraints);
    };
  }
  return track;
}

function createMockStream(tracks) {
  return {
    getTracks() {
      return tracks;
    },
    getVideoTracks() {
      return tracks;
    },
  };
}

function createMockVideoElement({
  readyState = 4,
  videoWidth = 1280,
  videoHeight = 720,
} = {}) {
  const listeners = new Map();
  return {
    readyState,
    videoWidth,
    videoHeight,
    muted: false,
    playsInline: false,
    autoplay: false,
    srcObject: null,
    playCalled: 0,
    async play() {
      this.playCalled += 1;
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) {
        listeners.set(type, new Set());
      }
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      listeners.get(type)?.delete(fn);
    },
    emit(type) {
      for (const fn of listeners.get(type) ?? []) {
        fn();
      }
    },
    listenerCount(type) {
      return listeners.get(type)?.size ?? 0;
    },
  };
}

function createMockCanvas({ dataUrl = 'data:image/jpeg;base64,ZmFrZQ==' } = {}) {
  const drawCalls = [];
  const toDataUrlCalls = [];
  const ctx = {
    drawImage(video, x, y, width, height) {
      drawCalls.push({ video, x, y, width, height });
    },
  };
  return {
    width: 0,
    height: 0,
    drawCalls,
    toDataUrlCalls,
    getContext(kind) {
      return kind === '2d' ? ctx : null;
    },
    toDataURL(mimeType, quality) {
      toDataUrlCalls.push({ mimeType, quality });
      return dataUrl;
    },
  };
}

function createMockTimers() {
  let nextId = 1;
  const active = new Map();
  return {
    active,
    setIntervalFn(fn, ms) {
      const id = nextId++;
      active.set(id, { fn, ms });
      return id;
    },
    clearIntervalFn(id) {
      active.delete(id);
    },
    tickAll() {
      for (const entry of active.values()) {
        entry.fn();
      }
    },
  };
}

test('computeScaledDimensions scales landscape, portrait, square, avoids upscaling, and rejects invalid inputs', () => {
  assert.equal(DEFAULT_VIDEO_MAX_DIMENSION, 768);
  assert.equal(DEFAULT_VIDEO_FPS, 1);
  assert.equal(DEFAULT_JPEG_QUALITY, 0.72);

  // Landscape
  assert.deepEqual(computeScaledDimensions(1280, 720), { width: 768, height: 432 });
  // Portrait
  assert.deepEqual(computeScaledDimensions(720, 1280), { width: 432, height: 768 });
  // Square
  assert.deepEqual(computeScaledDimensions(1024, 1024), { width: 768, height: 768 });
  // No upscale when smaller than maxDimension
  assert.deepEqual(computeScaledDimensions(640, 480), { width: 640, height: 480 });
  assert.deepEqual(computeScaledDimensions(320.4, 240.6), { width: 320, height: 241 });

  // Invalid / zero / non-finite dimensions
  assert.equal(computeScaledDimensions(0, 480), null);
  assert.equal(computeScaledDimensions(640, 0), null);
  assert.equal(computeScaledDimensions(-10, 480), null);
  assert.equal(computeScaledDimensions(Number.NaN, 480), null);
  assert.equal(computeScaledDimensions(640, Number.POSITIVE_INFINITY), null);
  assert.equal(computeScaledDimensions(640, 480, 0), null);
  assert.equal(computeScaledDimensions('640', 480), null);
});

test('extractBase64FromDataUrl parses valid JPEG/PNG/WebP data URLs and rejects invalid inputs', () => {
  assert.deepEqual(extractBase64FromDataUrl('data:image/jpeg;base64,/9j/4AAQ='), {
    mimeType: 'image/jpeg',
    data: '/9j/4AAQ=',
  });
  assert.deepEqual(extractBase64FromDataUrl('  data:image/png;base64, iVBORw0KGgo=  '), {
    mimeType: 'image/png',
    data: 'iVBORw0KGgo=',
  });
  assert.deepEqual(extractBase64FromDataUrl('data:image/webp;base64,UklGRg=='), {
    mimeType: 'image/webp',
    data: 'UklGRg==',
  });
  assert.deepEqual(extractBase64FromDataUrl('  DATA: image/jpeg ;BASE64,  /9j/4AAQ= \n '), {
    mimeType: 'image/jpeg',
    data: '/9j/4AAQ=',
  });

  assert.equal(extractBase64FromDataUrl(''), null);
  assert.equal(extractBase64FromDataUrl(null), null);
  assert.equal(extractBase64FromDataUrl(undefined), null);
  assert.equal(extractBase64FromDataUrl(12345), null);
  assert.equal(extractBase64FromDataUrl('https://example.com/photo.jpg'), null);
  assert.equal(extractBase64FromDataUrl('data:image/jpeg;base64,'), null);
  assert.equal(extractBase64FromDataUrl('data:image/jpeg;base64,   '), null);
  assert.equal(extractBase64FromDataUrl('data:image/jpeg;base64'), null);
  assert.equal(extractBase64FromDataUrl('data:;base64,abc'), null);
  assert.equal(extractBase64FromDataUrl('data:   ;base64,abc'), null);
  assert.equal(extractBase64FromDataUrl('data:image/jpeg,rawdata'), null);
  assert.equal(extractBase64FromDataUrl('data:image/jpeg;charset=utf-8;base64,abc'), null);
  assert.equal(extractBase64FromDataUrl('data:'), null);
});

test('formatCameraErrorMessage maps browser camera errors to calm Vietnamese guidance', () => {
  const insecureMsg = formatCameraErrorMessage(
    new Error('getUserMedia is not available in this browser context'),
  );
  assert.match(insecureMsg, /HTTPS/i);
  assert.match(insecureMsg, /localhost/i);

  const deniedMsg = formatCameraErrorMessage({ name: 'NotAllowedError', message: 'Denied' });
  assert.match(deniedMsg, /Cho phép/i);
  assert.match(deniedMsg, /camera/i);

  const notFoundMsg = formatCameraErrorMessage({ name: 'NotFoundError', message: 'Missing' });
  assert.match(notFoundMsg, /Không tìm thấy camera/i);

  const busyMsg = formatCameraErrorMessage({ name: 'NotReadableError', message: 'In use' });
  assert.match(busyMsg, /ứng dụng khác/i);

  const fallbackMsg = formatCameraErrorMessage({ name: 'UnknownError', message: 'Oops' });
  assert.match(fallbackMsg, /thử lại/i);
});

test('CameraEngine start() requests video-only media, binds videoElement, detects switchable camera, and emits initial + periodic frames', async () => {
  const gUmCalls = [];
  const frames = [];
  const states = [];
  const track = createMockTrack({ facingMode: 'environment' });
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement({
    readyState: 4,
    videoWidth: 1280,
    videoHeight: 720,
  });
  const canvas = createMockCanvas({ dataUrl: 'data:image/jpeg;base64,QUJD' });
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onFrame: (frame) => frames.push(frame),
    onStateChange: (state) => states.push(state),
    mediaDevices: {
      async getUserMedia(constraints) {
        gUmCalls.push(constraints);
        return stream;
      },
      async enumerateDevices() {
        return [
          { kind: 'audioinput', deviceId: 'mic-1' },
          { kind: 'videoinput', deviceId: 'cam-back' },
          { kind: 'videoinput', deviceId: 'cam-front' },
        ];
      },
    },
    createCanvas: () => canvas,
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });

  assert.equal(engine.isActive, true);
  assert.equal(engine.facingMode, 'environment');
  assert.equal(engine.canSwitchCamera, true);

  assert.equal(gUmCalls.length, 1);
  assert.equal(gUmCalls[0].audio, false);
  assert.deepEqual(gUmCalls[0].video.facingMode, { ideal: 'environment' });

  assert.equal(videoElement.srcObject, stream);
  assert.equal(videoElement.muted, true);
  assert.equal(videoElement.playsInline, true);
  assert.equal(videoElement.autoplay, true);
  assert.equal(videoElement.playCalled, 1);

  // Initial frame emitted immediately
  assert.equal(frames.length, 1);
  assert.deepEqual(frames[0], {
    mimeType: 'image/jpeg',
    data: 'QUJD',
    width: 768,
    height: 432,
  });
  assert.deepEqual(canvas.toDataUrlCalls[0], {
    mimeType: 'image/jpeg',
    quality: DEFAULT_JPEG_QUALITY,
  });

  // Periodic 1 FPS interval scheduled at 1000 ms
  assert.equal(timers.active.size, 1);
  const [timerEntry] = Array.from(timers.active.values());
  assert.equal(timerEntry.ms, 1000);

  timers.tickAll();
  assert.equal(frames.length, 2);

  assert.deepEqual(states, [
    { active: true, facingMode: 'environment', canSwitchCamera: true, canFocus: false },
  ]);

  // Calling start() again while active is a no-op
  await engine.start({ videoElement });
  assert.equal(gUmCalls.length, 1);

  engine.stop();
});

test('CameraEngine skips capture when video is not ready and emits on loadeddata once ready', async () => {
  const frames = [];
  const track = createMockTrack({ facingMode: 'user' });
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement({
    readyState: 0,
    videoWidth: 0,
    videoHeight: 0,
  });
  const canvas = createMockCanvas({ dataUrl: 'data:image/jpeg;base64,UkVBRFk=' });
  const timers = createMockTimers();

  const engine = new CameraEngine({
    initialFacingMode: 'user',
    onFrame: (frame) => frames.push(frame),
    mediaDevices: {
      async getUserMedia() {
        return stream;
      },
      async enumerateDevices() {
        return [{ kind: 'videoinput', deviceId: 'cam-1' }];
      },
    },
    createCanvas: () => canvas,
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });

  assert.equal(engine.canSwitchCamera, false);
  assert.equal(frames.length, 0);
  assert.equal(engine.captureNow(), false);
  assert.equal(videoElement.listenerCount('loadeddata'), 1);

  // Interval tick while still not ready should safely skip
  timers.tickAll();
  assert.equal(frames.length, 0);

  // Video becomes ready and fires loadeddata
  videoElement.readyState = 2;
  videoElement.videoWidth = 640;
  videoElement.videoHeight = 480;
  videoElement.emit('loadeddata');

  assert.equal(frames.length, 1);
  assert.deepEqual(frames[0], {
    mimeType: 'image/jpeg',
    data: 'UkVBRFk=',
    width: 640,
    height: 480,
  });
  assert.equal(videoElement.listenerCount('loadeddata'), 0);

  engine.stop();
});

test('CameraEngine stops resolved tracks immediately if stop() is called while getUserMedia() is pending', async () => {
  let resolveGum;
  const track = createMockTrack();
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement();
  const states = [];
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onStateChange: (state) => states.push(state),
    mediaDevices: {
      getUserMedia() {
        return new Promise((resolve) => {
          resolveGum = resolve;
        });
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  const startPromise = engine.start({ videoElement });
  engine.stop();
  resolveGum(stream);
  await startPromise;

  assert.equal(track.stopCalled, 1);
  assert.equal(engine.isActive, false);
  assert.equal(videoElement.srcObject, null);
  assert.equal(timers.active.size, 0);
  assert.deepEqual(states, []);
});

test('CameraEngine falls back to { video: true, audio: false } on OverconstrainedError but does not retry NotAllowedError', async () => {
  const overconstrainedCalls = [];
  const track = createMockTrack({ facingMode: 'environment' });
  const stream = createMockStream([track]);
  const timers = createMockTimers();

  const fallbackEngine = new CameraEngine({
    mediaDevices: {
      async getUserMedia(constraints) {
        overconstrainedCalls.push(constraints);
        if (overconstrainedCalls.length === 1) {
          const err = new Error('Constraints cannot be satisfied');
          err.name = 'OverconstrainedError';
          throw err;
        }
        return stream;
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await fallbackEngine.start({ videoElement: createMockVideoElement() });
  assert.equal(overconstrainedCalls.length, 2);
  assert.deepEqual(overconstrainedCalls[1], { video: true, audio: false });
  assert.equal(fallbackEngine.isActive, true);
  fallbackEngine.stop();

  const deniedCalls = [];
  const deniedEngine = new CameraEngine({
    mediaDevices: {
      async getUserMedia(constraints) {
        deniedCalls.push(constraints);
        const err = new Error('Permission denied');
        err.name = 'NotAllowedError';
        throw err;
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await assert.rejects(
    () => deniedEngine.start({ videoElement: createMockVideoElement() }),
    (err) => err.name === 'NotAllowedError',
  );
  assert.equal(deniedCalls.length, 1);
  assert.equal(deniedEngine.isActive, false);
});

test('CameraEngine switchCamera() stops old tracks before requesting toggled facingMode and continues capturing', async () => {
  const events = [];
  const tracks = [];
  const frames = [];
  const videoElement = createMockVideoElement({
    readyState: 4,
    videoWidth: 1280,
    videoHeight: 720,
  });
  const canvas = createMockCanvas({ dataUrl: 'data:image/jpeg;base64,U1dJVENI' });
  const timers = createMockTimers();

  const engine = new CameraEngine({
    initialFacingMode: 'environment',
    onFrame: (frame) => frames.push(frame),
    mediaDevices: {
      async getUserMedia(constraints) {
        const requestedFacing = constraints.video.facingMode.ideal;
        events.push(`getUserMedia:${requestedFacing}`);
        const track = createMockTrack({
          facingMode: requestedFacing,
          onStop: () => events.push(`stop:${requestedFacing}`),
        });
        tracks.push(track);
        return createMockStream([track]);
      },
      async enumerateDevices() {
        return [
          { kind: 'videoinput', deviceId: 'cam-1' },
          { kind: 'videoinput', deviceId: 'cam-2' },
        ];
      },
    },
    createCanvas: () => canvas,
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });
  assert.equal(engine.facingMode, 'environment');
  assert.equal(frames.length, 1);

  const switched = await engine.switchCamera();
  assert.equal(switched, true);
  assert.equal(engine.isActive, true);
  assert.equal(engine.facingMode, 'user');
  assert.equal(tracks[0].stopCalled, 1);
  assert.deepEqual(events, [
    'getUserMedia:environment',
    'stop:environment',
    'getUserMedia:user',
  ]);
  assert.equal(frames.length, 2);

  timers.tickAll();
  assert.equal(frames.length, 3);

  engine.stop();
});

test('CameraEngine stop() clears interval, stops tracks, clears srcObject, notifies onStateChange, and is idempotent', async () => {
  const states = [];
  const errors = [];
  const track = createMockTrack({ facingMode: 'environment' });
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement();
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onStateChange: (state) => states.push(state),
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return stream;
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });
  assert.equal(timers.active.size, 1);

  engine.stop();
  assert.equal(engine.isActive, false);
  assert.equal(timers.active.size, 0);
  assert.equal(track.stopCalled, 1);
  assert.equal(videoElement.srcObject, null);
  assert.equal(errors.length, 0);
  assert.deepEqual(states, [
    { active: true, facingMode: 'environment', canSwitchCamera: false, canFocus: false },
    { active: false, facingMode: 'environment', canSwitchCamera: false, canFocus: false },
  ]);

  // Idempotent second stop()
  engine.stop();
  assert.equal(track.stopCalled, 1);
  assert.equal(states.length, 2);
});

test('CameraEngine handles unexpected track ended event by stopping cleanly and notifying onError', async () => {
  const states = [];
  const errors = [];
  const track = createMockTrack({ facingMode: 'environment' });
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement();
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onStateChange: (state) => states.push(state),
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return stream;
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });
  track.emit('ended');

  assert.equal(engine.isActive, false);
  assert.equal(timers.active.size, 0);
  assert.equal(videoElement.srcObject, null);
  assert.equal(errors.length, 1);
  assert.match(errors[0].message, /ended unexpectedly/i);
  assert.deepEqual(states, [
    { active: true, facingMode: 'environment', canSwitchCamera: false, canFocus: false },
    { active: false, facingMode: 'environment', canSwitchCamera: false, canFocus: false },
  ]);
});

test('createCameraOffFrame draws CAMERA OFF on a 320x180 canvas and returns JPEG payload', () => {
  const fillRectCalls = [];
  const fillTextCalls = [];
  const fillStyles = [];
  const fonts = [];
  const toDataUrlCalls = [];

  const ctx = {
    set fillStyle(val) {
      fillStyles.push(val);
    },
    set font(val) {
      fonts.push(val);
    },
    textAlign: '',
    textBaseline: '',
    fillRect(x, y, width, height) {
      fillRectCalls.push({ x, y, width, height });
    },
    fillText(text, x, y) {
      fillTextCalls.push({ text, x, y });
    },
  };

  const mockCanvas = {
    width: 0,
    height: 0,
    getContext(kind) {
      return kind === '2d' ? ctx : null;
    },
    toDataURL(mimeType, quality) {
      toDataUrlCalls.push({ mimeType, quality });
      return 'data:image/jpeg;base64,Q0FNRVJBX09GRg==';
    },
  };

  const frame = createCameraOffFrame(() => mockCanvas);

  assert.equal(mockCanvas.width, 320);
  assert.equal(mockCanvas.height, 180);
  assert.deepEqual(fillRectCalls, [{ x: 0, y: 0, width: 320, height: 180 }]);
  assert.equal(fillStyles[0], '#000000');
  assert.equal(fillStyles[1], '#ffffff');
  assert.equal(ctx.textAlign, 'center');
  assert.equal(ctx.textBaseline, 'middle');
  assert.ok(fonts.some((f) => f.includes('bold')));
  assert.equal(fillTextCalls[0]?.text, 'CAMERA OFF');
  assert.equal(fillTextCalls[1]?.text, 'NO LIVE VIDEO');
  assert.deepEqual(toDataUrlCalls, [{ mimeType: 'image/jpeg', quality: 0.7 }]);
  assert.deepEqual(frame, {
    mimeType: 'image/jpeg',
    data: 'Q0FNRVJBX09GRg==',
    width: 320,
    height: 180,
  });
});

test('createCameraOffFrame returns null safely when canvas or 2d context is unavailable', () => {
  // Default createCanvas in Node (no global document)
  assert.equal(createCameraOffFrame(), null);
  assert.equal(createCameraOffFrame(null), null);
  assert.equal(createCameraOffFrame(() => null), null);
  assert.equal(
    createCameraOffFrame(() => {
      throw new Error('canvas creation failed');
    }),
    null,
  );
  assert.equal(
    createCameraOffFrame(() => ({
      width: 0,
      height: 0,
      getContext: () => null,
      toDataURL: () => 'data:image/jpeg;base64,abc',
    })),
    null,
  );
  assert.equal(
    createCameraOffFrame(() => ({
      width: 0,
      height: 0,
      getContext: () => ({
        fillRect() {},
        fillText() {},
      }),
      toDataURL: () => 'invalid-data-url',
    })),
    null,
  );
});

test('CameraEngine offloads JPEG encoding via canvas.toBlob + FileReader and cancels cleanly on stop()', async () => {
  const originalFileReader = globalThis.FileReader;
  const frames = [];
  const errors = [];
  const toBlobCallbacks = [];
  const toBlobCalls = [];
  const readerInstances = [];

  class MockFileReader {
    constructor() {
      this.result = null;
      this.error = null;
      this.onloadend = null;
      this.onerror = null;
      readerInstances.push(this);
    }
    readAsDataURL(blob) {
      this.blob = blob;
    }
    resolveWith(dataUrl) {
      this.result = dataUrl;
      this.onloadend?.();
    }
  }

  globalThis.FileReader = MockFileReader;
  try {
    const track = createMockTrack({ facingMode: 'environment' });
    const stream = createMockStream([track]);
    const videoElement = createMockVideoElement({
      readyState: 4,
      videoWidth: 1280,
      videoHeight: 720,
    });
    const ctx = { drawImage() {} };
    const asyncCanvas = {
      width: 0,
      height: 0,
      getContext(kind) {
        return kind === '2d' ? ctx : null;
      },
      toBlob(cb, mimeType, quality) {
        toBlobCalls.push({ mimeType, quality });
        toBlobCallbacks.push(cb);
      },
      toDataURL() {
        throw new Error('toDataURL should not be called when toBlob + FileReader are available');
      },
    };
    const timers = createMockTimers();

    const engine = new CameraEngine({
      onFrame: (frame) => frames.push(frame),
      onError: (err) => errors.push(err),
      mediaDevices: {
        async getUserMedia() {
          return stream;
        },
      },
      createCanvas: () => asyncCanvas,
      setIntervalFn: timers.setIntervalFn,
      clearIntervalFn: timers.clearIntervalFn,
    });

    await engine.start({ videoElement });

    // Initial capture started asynchronously via toBlob
    assert.equal(toBlobCalls.length, 1);
    assert.deepEqual(toBlobCalls[0], {
      mimeType: 'image/jpeg',
      quality: DEFAULT_JPEG_QUALITY,
    });
    assert.equal(frames.length, 0);

    // Concurrent captureNow() while encoding is in flight should skip and return false
    assert.equal(engine.captureNow(), false);
    assert.equal(toBlobCalls.length, 1);

    // Complete first encode -> emits frame and clears _isCapturing
    toBlobCallbacks[0]({ size: 4 });
    assert.equal(readerInstances.length, 1);
    readerInstances[0].resolveWith('data:image/jpeg;base64,QVNZTkM=');
    assert.deepEqual(frames, [
      { mimeType: 'image/jpeg', data: 'QVNZTkM=', width: 768, height: 432 },
    ]);

    // Null blob clears _isCapturing so subsequent captureNow() still works
    assert.equal(engine.captureNow(), true);
    assert.equal(toBlobCalls.length, 2);
    toBlobCallbacks[1](null);
    assert.equal(frames.length, 1);

    // Start a 3rd capture, then call stop() mid-encode before FileReader finishes
    assert.equal(engine.captureNow(), true);
    assert.equal(toBlobCalls.length, 3);
    toBlobCallbacks[2]({ size: 4 });
    assert.equal(readerInstances.length, 2);

    engine.stop();
    readerInstances[1].resolveWith('data:image/jpeg;base64,U1RBTEU=');
    assert.equal(frames.length, 1);
    assert.equal(errors.length, 0);
  } finally {
    globalThis.FileReader = originalFileReader;
  }
});

test('supportsTapToFocus detects pointsOfInterest from capabilities or supportedConstraints and requires autofocus mode', () => {
  // Real Android Chromium shape: pointsOfInterest on getSupportedConstraints(), focusMode on track capabilities
  assert.equal(
    supportsTapToFocus(
      { focusMode: ['continuous', 'single-shot', 'manual'] },
      { pointsOfInterest: true },
    ),
    true,
  );
  assert.equal(
    supportsTapToFocus(
      { focusMode: ['continuous'] },
      { pointsOfInterest: true },
    ),
    true,
  );

  // Backward-compatible capability-only shape (no 2nd arg)
  assert.equal(supportsTapToFocus({ pointsOfInterest: true, focusMode: ['single-shot'] }), true);
  assert.equal(supportsTapToFocus({ pointsOfInterest: true, focusMode: ['continuous'] }), true);
  assert.equal(
    supportsTapToFocus({ pointsOfInterest: { min: 0, max: 1 }, focusMode: ['continuous', 'single-shot'] }),
    true,
  );

  // Manual-only or fixed-focus cameras must return false even when pointsOfInterest is supported
  assert.equal(
    supportsTapToFocus({ focusMode: ['manual'] }, { pointsOfInterest: true }),
    false,
  );
  assert.equal(
    supportsTapToFocus({ pointsOfInterest: true, focusMode: ['manual'] }),
    false,
  );
  assert.equal(
    supportsTapToFocus({ focusMode: ['none'] }, { pointsOfInterest: true }),
    false,
  );
  assert.equal(
    supportsTapToFocus({}, { pointsOfInterest: true }),
    false,
  );
  assert.equal(supportsTapToFocus({ pointsOfInterest: true, focusMode: [] }), false);
  assert.equal(supportsTapToFocus({ pointsOfInterest: true, focusMode: ['none'] }), false);

  // Browser without pointsOfInterest support
  assert.equal(
    supportsTapToFocus(
      { focusMode: ['continuous', 'single-shot'] },
      { focusMode: true },
    ),
    false,
  );
  assert.equal(supportsTapToFocus({ focusMode: ['continuous', 'single-shot'] }, null), false);
  assert.equal(supportsTapToFocus({ focusMode: ['single-shot'] }), false);
  assert.equal(supportsTapToFocus({ pointsOfInterest: false, focusMode: ['single-shot'] }), false);

  // Invalid capabilities
  assert.equal(supportsTapToFocus(null, { pointsOfInterest: true }), false);
  assert.equal(supportsTapToFocus(undefined, { pointsOfInterest: true }), false);
});

test('buildTapToFocusConstraintSets builds ordered AF fallback candidates without manual and validates coordinates', () => {
  assert.deepEqual(
    buildTapToFocusConstraintSets(
      { x: 0.123456, y: 0.876543 },
      { pointsOfInterest: true, focusMode: ['manual', 'continuous', 'single-shot'] },
    ),
    [
      { advanced: [{ focusMode: 'single-shot', pointsOfInterest: [{ x: 0.1235, y: 0.8765 }] }] },
      { advanced: [{ focusMode: 'continuous', pointsOfInterest: [{ x: 0.1235, y: 0.8765 }] }] },
      { advanced: [{ pointsOfInterest: [{ x: 0.1235, y: 0.8765 }] }] },
    ],
  );

  assert.deepEqual(
    buildTapToFocusConstraintSets(
      { x: 0.5, y: 0.5 },
      { pointsOfInterest: true, focusMode: ['continuous'] },
    ),
    [
      { advanced: [{ focusMode: 'continuous', pointsOfInterest: [{ x: 0.5, y: 0.5 }] }] },
      { advanced: [{ pointsOfInterest: [{ x: 0.5, y: 0.5 }] }] },
    ],
  );

  assert.deepEqual(buildTapToFocusConstraintSets(null, { pointsOfInterest: true }), []);
  assert.deepEqual(buildTapToFocusConstraintSets({ x: -0.01, y: 0.5 }, {}), []);
  assert.deepEqual(buildTapToFocusConstraintSets({ x: 1.01, y: 0.5 }, {}), []);
  assert.deepEqual(buildTapToFocusConstraintSets({ x: 0.5, y: Number.NaN }, {}), []);
});

test('CameraEngine.focusAtPoint applies constraints without emitting extra frames', async () => {
  const frames = [];
  const states = [];
  const errors = [];
  const track = createMockTrack({
    facingMode: 'environment',
    capabilities: { pointsOfInterest: true, focusMode: ['continuous', 'single-shot'] },
  });
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement({
    readyState: 4,
    videoWidth: 1280,
    videoHeight: 720,
  });
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onFrame: (frame) => frames.push(frame),
    onStateChange: (state) => states.push(state),
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return stream;
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });
  assert.equal(engine.canFocus, true);
  assert.equal(frames.length, 1);
  assert.deepEqual(states, [
    { active: true, facingMode: 'environment', canSwitchCamera: false, canFocus: true },
  ]);

  const focused = await engine.focusAtPoint({ x: 0.25, y: 0.75 });
  assert.equal(focused, true);
  assert.deepEqual(track.appliedConstraints, [
    { advanced: [{ focusMode: 'single-shot', pointsOfInterest: [{ x: 0.25, y: 0.75 }] }] },
  ]);
  assert.equal(frames.length, 1);
  assert.equal(errors.length, 0);

  engine.stop();
  assert.equal(engine.canFocus, false);
});

test('CameraEngine.focusAtPoint falls back silently on rejection and returns false when unsupported or all rejected', async () => {
  const errors = [];
  let attempt = 0;
  const fallbackTrack = createMockTrack({
    capabilities: { pointsOfInterest: true, focusMode: ['single-shot', 'continuous'] },
    applyConstraints: async () => {
      attempt += 1;
      if (attempt === 1) {
        throw new Error('single-shot unsupported');
      }
    },
  });
  const timers = createMockTimers();
  const engine = new CameraEngine({
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return createMockStream([fallbackTrack]);
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement: createMockVideoElement() });
  assert.equal(await engine.focusAtPoint({ x: 0.5, y: 0.5 }), true);
  assert.equal(fallbackTrack.appliedConstraints.length, 2);
  assert.deepEqual(fallbackTrack.appliedConstraints[1], {
    advanced: [{ focusMode: 'continuous', pointsOfInterest: [{ x: 0.5, y: 0.5 }] }],
  });
  assert.equal(errors.length, 0);
  engine.stop();

  const rejectAllTrack = createMockTrack({
    capabilities: { pointsOfInterest: true, focusMode: ['single-shot'] },
    applyConstraints: async () => {
      throw new Error('hardware rejected');
    },
  });
  const rejectEngine = new CameraEngine({
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return createMockStream([rejectAllTrack]);
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });
  await rejectEngine.start({ videoElement: createMockVideoElement() });
  assert.equal(await rejectEngine.focusAtPoint({ x: 0.5, y: 0.5 }), false);
  assert.equal(errors.length, 0);
  rejectEngine.stop();

  const unsupportedTrack = createMockTrack({ capabilities: undefined });
  const unsupportedEngine = new CameraEngine({
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return createMockStream([unsupportedTrack]);
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });
  await unsupportedEngine.start({ videoElement: createMockVideoElement() });
  assert.equal(unsupportedEngine.canFocus, false);
  assert.equal(await unsupportedEngine.focusAtPoint({ x: 0.5, y: 0.5 }), false);
  assert.equal(errors.length, 0);
  unsupportedEngine.stop();
});

test('CameraEngine.focusAtPoint returns false if stop() interrupts pending applyConstraints and updates canFocus on switchCamera()', async () => {
  let resolveFocus;
  const rearTrack = createMockTrack({
    facingMode: 'environment',
    capabilities: { pointsOfInterest: true, focusMode: ['single-shot'] },
    applyConstraints: () =>
      new Promise((resolve) => {
        resolveFocus = resolve;
      }),
  });
  const frontTrack = createMockTrack({
    facingMode: 'user',
    capabilities: null,
  });
  const timers = createMockTimers();
  const states = [];

  const engine = new CameraEngine({
    initialFacingMode: 'environment',
    onStateChange: (state) => states.push(state),
    mediaDevices: {
      async getUserMedia(constraints) {
        const facing = constraints.video.facingMode.ideal;
        return createMockStream([facing === 'user' ? frontTrack : rearTrack]);
      },
      async enumerateDevices() {
        return [
          { kind: 'videoinput', deviceId: 'cam-rear' },
          { kind: 'videoinput', deviceId: 'cam-front' },
        ];
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement: createMockVideoElement() });
  assert.equal(engine.canFocus, true);

  const focusPromise = engine.focusAtPoint({ x: 0.4, y: 0.6 });
  engine.stop();
  resolveFocus();
  assert.equal(await focusPromise, false);
  assert.equal(engine.canFocus, false);

  await engine.start({ videoElement: createMockVideoElement() });
  assert.equal(engine.canFocus, true);

  await engine.switchCamera();
  assert.equal(engine.facingMode, 'user');
  assert.equal(engine.canFocus, false);
  assert.equal(await engine.focusAtPoint({ x: 0.5, y: 0.5 }), false);

  engine.stop();
  assert.equal(engine.canFocus, false);
  assert.equal(states[states.length - 1].canFocus, false);
});

test('CameraEngine.focusAtPoint supports Android Chromium getSupportedConstraints() without track pointsOfInterest', async () => {
  const frames = [];
  const states = [];
  const errors = [];
  const track = createMockTrack({
    facingMode: 'environment',
    capabilities: { focusMode: ['continuous', 'single-shot', 'manual'] },
  });
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement({
    readyState: 4,
    videoWidth: 1280,
    videoHeight: 720,
  });
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onFrame: (frame) => frames.push(frame),
    onStateChange: (state) => states.push(state),
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return stream;
      },
      getSupportedConstraints() {
        return { pointsOfInterest: true, focusMode: true };
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });
  assert.equal(engine.canFocus, true);
  assert.deepEqual(states, [
    { active: true, facingMode: 'environment', canSwitchCamera: false, canFocus: true },
  ]);
  assert.equal(frames.length, 1);

  const focused = await engine.focusAtPoint({ x: 0.25, y: 0.75 });
  assert.equal(focused, true);
  assert.deepEqual(track.appliedConstraints, [
    { advanced: [{ focusMode: 'single-shot', pointsOfInterest: [{ x: 0.25, y: 0.75 }] }] },
  ]);
  assert.equal(frames.length, 1);
  assert.equal(errors.length, 0);

  engine.stop();
});

test('CameraEngine refreshes canFocus on loadeddata when Android HAL exposes focusMode after start()', async () => {
  const states = [];
  let currentCapabilities = {};
  const track = createMockTrack({
    facingMode: 'environment',
  });
  track.getCapabilities = () => currentCapabilities;
  track.applyConstraints = async (constraints) => {
    track.appliedConstraints.push(constraints);
  };
  const stream = createMockStream([track]);
  const videoElement = createMockVideoElement({
    readyState: 0,
    videoWidth: 0,
    videoHeight: 0,
  });
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onStateChange: (state) => states.push(state),
    mediaDevices: {
      async getUserMedia() {
        return stream;
      },
      getSupportedConstraints() {
        return { pointsOfInterest: true };
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement });
  assert.equal(engine.canFocus, false);
  assert.deepEqual(states, [
    { active: true, facingMode: 'environment', canSwitchCamera: false, canFocus: false },
  ]);

  currentCapabilities = { focusMode: ['continuous', 'single-shot'] };
  videoElement.readyState = 2;
  videoElement.videoWidth = 1280;
  videoElement.videoHeight = 720;
  videoElement.emit('loadeddata');

  assert.equal(engine.canFocus, true);
  assert.deepEqual(states, [
    { active: true, facingMode: 'environment', canSwitchCamera: false, canFocus: false },
    { active: true, facingMode: 'environment', canSwitchCamera: false, canFocus: true },
  ]);

  assert.equal(await engine.focusAtPoint({ x: 0.5, y: 0.5 }), true);
  engine.stop();
});

test('CameraEngine handles throwing mediaDevices.getSupportedConstraints() safely without breaking start()', async () => {
  const errors = [];
  const track = createMockTrack({
    facingMode: 'environment',
    capabilities: { focusMode: ['continuous', 'single-shot'] },
  });
  const timers = createMockTimers();

  const engine = new CameraEngine({
    onError: (err) => errors.push(err),
    mediaDevices: {
      async getUserMedia() {
        return createMockStream([track]);
      },
      getSupportedConstraints() {
        throw new Error('getSupportedConstraints failed');
      },
    },
    createCanvas: () => createMockCanvas(),
    setIntervalFn: timers.setIntervalFn,
    clearIntervalFn: timers.clearIntervalFn,
  });

  await engine.start({ videoElement: createMockVideoElement() });
  assert.equal(engine.isActive, true);
  assert.equal(engine.canFocus, false);
  assert.equal(await engine.focusAtPoint({ x: 0.5, y: 0.5 }), false);
  assert.equal(errors.length, 0);

  engine.stop();
});
