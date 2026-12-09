import test from 'node:test';
import assert from 'node:assert/strict';

import {
  pcm16LeToFloat32,
  float32ToPcm16Le,
  shouldUseWebRtcAecLoopback,
  computeEffectiveAecActive,
  VoiceAudioEngine,
} from '../../static/audio/audio-engine.js';

test('pcm16LeToFloat32 converts signed little-endian PCM and handles odd bytes/offsets', () => {
  const buf = new ArrayBuffer(7);
  const view = new DataView(buf);
  view.setInt16(1, -32768, true);
  view.setInt16(3, 0, true);
  view.setInt16(5, 32767, true);

  // Subarray with byteOffset=1 and byteLength=5 (trailing odd byte ignored -> 2 samples)
  const slice = new Uint8Array(buf, 1, 5);
  const floats = pcm16LeToFloat32(slice);
  assert.equal(floats.length, 2);
  assert.equal(floats[0], -1);
  assert.equal(floats[1], 0);

  // Full 6-byte aligned slice from offset 1 -> 3 samples
  const full = pcm16LeToFloat32(new Uint8Array(buf, 1, 6));
  assert.equal(full.length, 3);
  assert.equal(full[0], -1);
  assert.equal(full[1], 0);
  assert.ok(Math.abs(full[2] - 1) < 1e-6);

  assert.throws(() => pcm16LeToFloat32('not-a-buffer'), TypeError);
});

test('float32ToPcm16Le clamps out-of-range values and zeroes non-finite samples', () => {
  const pcm = float32ToPcm16Le([-2.5, -1, 0, 1, 3.2, Number.NaN, Number.POSITIVE_INFINITY]);
  assert.deepEqual(Array.from(pcm), [-32768, -32768, 0, 32767, 32767, 0, 0]);
});

test('shouldUseWebRtcAecLoopback enables loopback on Chromium/Firefox and disables on Safari or missing APIs', () => {
  const fullApis = {
    hasRtcPeerConnection: true,
    hasMediaStreamDestination: true,
    hasDocument: true,
  };

  // Chromium & Firefox desktop/mobile -> true
  const chromeMac =
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36';
  const chromeWin =
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36';
  const chromeLinux =
    'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36';
  const chromeAndroid =
    'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.6367.82 Mobile Safari/537.36';
  const edgeWin =
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36 Edg/124.0.0.0';
  const opera =
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36 OPR/109.0.0.0';
  const firefox =
    'Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:125.0) Gecko/20100101 Firefox/125.0';

  for (const ua of [chromeMac, chromeWin, chromeLinux, chromeAndroid, edgeWin, opera, firefox]) {
    assert.equal(shouldUseWebRtcAecLoopback({ ...fullApis, userAgent: ua }), true, ua);
  }

  // Safari macOS & iOS WebKit -> false
  const safariMac =
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15';
  const safariIos =
    'Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1';

  assert.equal(shouldUseWebRtcAecLoopback({ ...fullApis, userAgent: safariMac }), false);
  assert.equal(shouldUseWebRtcAecLoopback({ ...fullApis, userAgent: safariIos }), false);

  // Missing required browser APIs -> false
  assert.equal(
    shouldUseWebRtcAecLoopback({
      userAgent: chromeMac,
      hasRtcPeerConnection: false,
      hasMediaStreamDestination: true,
      hasDocument: true,
    }),
    false,
  );
  assert.equal(
    shouldUseWebRtcAecLoopback({
      userAgent: chromeMac,
      hasRtcPeerConnection: true,
      hasMediaStreamDestination: false,
      hasDocument: true,
    }),
    false,
  );
  assert.equal(
    shouldUseWebRtcAecLoopback({
      userAgent: chromeMac,
      hasRtcPeerConnection: true,
      hasMediaStreamDestination: true,
      hasDocument: false,
    }),
    false,
  );
});

test('computeEffectiveAecActive combines track echoCancellation and loopback sink state', () => {
  // Explicit track echoCancellation=false always disables AEC confidence
  assert.equal(
    computeEffectiveAecActive({
      trackEchoCancellation: false,
      expectsLoopback: false,
      sinkMode: 'direct',
    }),
    false,
  );
  assert.equal(
    computeEffectiveAecActive({
      trackEchoCancellation: false,
      expectsLoopback: true,
      sinkMode: 'loopback',
    }),
    false,
  );

  // Browser expecting loopback is not AEC-active until loopback sink is established
  assert.equal(
    computeEffectiveAecActive({
      trackEchoCancellation: true,
      expectsLoopback: true,
      sinkMode: 'direct',
    }),
    false,
  );
  assert.equal(
    computeEffectiveAecActive({
      trackEchoCancellation: undefined,
      expectsLoopback: true,
      sinkMode: 'none',
    }),
    false,
  );
  assert.equal(
    computeEffectiveAecActive({
      trackEchoCancellation: true,
      expectsLoopback: true,
      sinkMode: 'loopback',
    }),
    true,
  );

  // Safari/native-AEC browser (expectsLoopback=false) with direct output is AEC-active
  assert.equal(
    computeEffectiveAecActive({
      trackEchoCancellation: true,
      expectsLoopback: false,
      sinkMode: 'direct',
    }),
    true,
  );
});

test('VoiceAudioEngine routes playback through masterGain -> analyser and handles ducking/interrupt/stop', async () => {
  const originalAudioContext = globalThis.AudioContext;

  class MockAudioNode {
    constructor() {
      this.connections = new Set();
    }
    connect(dest) {
      this.connections.add(dest);
      return dest;
    }
    disconnect() {
      this.connections.clear();
    }
  }

  class MockGainNode extends MockAudioNode {
    constructor() {
      super();
      this.gain = {
        value: 1,
        cancelScheduledValuesCalled: 0,
        lastTarget: null,
        cancelScheduledValues() {
          this.cancelScheduledValuesCalled += 1;
        },
        setTargetAtTime(target) {
          this.lastTarget = target;
          this.value = target;
        },
        setValueAtTime(val) {
          this.value = val;
        },
      };
    }
  }

  class MockAnalyserNode extends MockAudioNode {
    constructor() {
      super();
      this.fftSize = 2048;
      this.smoothingTimeConstant = 0.8;
      this.mockAmplitude = 0.1;
    }
    getFloatTimeDomainData(arr) {
      arr.fill(this.mockAmplitude);
    }
  }

  class MockBufferSource extends MockAudioNode {
    constructor() {
      super();
      this.buffer = null;
      this.onended = null;
      this.started = false;
      this.stopped = false;
    }
    start() {
      this.started = true;
    }
    stop() {
      this.stopped = true;
    }
  }

  class MockAudioContext {
    constructor() {
      this.state = 'running';
      this.currentTime = 1.0;
      this.destination = { kind: 'destination' };
      this.closed = false;
    }
    async resume() {
      this.state = 'running';
    }
    async close() {
      this.state = 'closed';
      this.closed = true;
    }
    createGain() {
      return new MockGainNode();
    }
    createAnalyser() {
      return new MockAnalyserNode();
    }
    createBuffer(channels, length, sampleRate) {
      return {
        numberOfChannels: channels,
        length,
        sampleRate,
        duration: length / sampleRate,
        copyToChannel() {},
      };
    }
    createBufferSource() {
      return new MockBufferSource();
    }
  }

  globalThis.AudioContext = MockAudioContext;
  try {
    const playbackStates = [];
    const bargeInStates = [];
    const engine = new VoiceAudioEngine({
      onPlaybackStateChange: (playing) => playbackStates.push(playing),
      onBargeInStateChange: (active) => bargeInStates.push(active),
      echoGuardConfig: { chunkDurationMs: 40, bargeInOnsetMs: 80 },
    });

    await engine.ensurePlaybackReady();
    assert.equal(engine._sinkMode, 'direct');
    assert.ok(engine._masterGainNode.connections.has(engine._playbackAnalyser));
    assert.ok(engine._playbackAnalyser.connections.has(engine._playbackCtx.destination));
    assert.equal(engine._playbackAnalyser.connections.size, 1);

    // Enqueue 24 kHz PCM chunk -> source connects to masterGainNode (not destination)
    const pcm = new Int16Array(480).fill(1000);
    engine.enqueuePcm24k(pcm.buffer);
    assert.deepEqual(playbackStates, [true]);
    assert.equal(engine._activeSources.size, 1);
    const [source] = Array.from(engine._activeSources);
    assert.ok(source.connections.has(engine._masterGainNode));
    assert.ok(!source.connections.has(engine._playbackCtx.destination));

    // Measure playback RMS while playing
    const measured = engine._measurePlaybackRms();
    assert.ok(Math.abs(measured - 0.1) < 1e-6);

    // Ducking smoothly ramps masterGainNode
    engine._setPlaybackDucked(true);
    assert.equal(engine._playbackDucked, true);
    assert.equal(engine._masterGainNode.gain.lastTarget, 0.12);

    // Interrupt resets gain to 1.0 and clears playback/barge-in
    engine._setBargeInActive(true);
    engine.interruptPlayback();
    assert.equal(engine._masterGainNode.gain.value, 1.0);
    assert.equal(engine._playbackDucked, false);
    assert.deepEqual(bargeInStates, [true, false]);
    assert.deepEqual(playbackStates, [true, false]);

    await engine.stop();
    assert.equal(engine._sinkMode, 'none');
    assert.equal(engine._playbackCtx, null);
  } finally {
    globalThis.AudioContext = originalAudioContext;
  }
});

test('pcm16LeToFloat32 matches across aligned and odd-byte-offset views and enqueuePcm24k decodes directly into getChannelData', async () => {
  const buf = new ArrayBuffer(10);
  const view = new DataView(buf);
  const samples = [-32768, -16384, 0, 16384, 32767];
  // Write at even offset 0
  for (let i = 0; i < samples.length; i++) {
    view.setInt16(i * 2, samples[i], true);
  }
  const aligned = pcm16LeToFloat32(new Uint8Array(buf, 0, 10));

  // Write same samples at odd offset 1 in an 11-byte buffer
  const oddBuf = new ArrayBuffer(11);
  const oddView = new DataView(oddBuf);
  for (let i = 0; i < samples.length; i++) {
    oddView.setInt16(1 + i * 2, samples[i], true);
  }
  const unaligned = pcm16LeToFloat32(new Uint8Array(oddBuf, 1, 10));
  assert.deepEqual(Array.from(aligned), Array.from(unaligned));

  // Verify enqueuePcm24k uses getChannelData(0) directly when available
  const originalAudioContext = globalThis.AudioContext;
  let copyToChannelCalls = 0;
  let getChannelDataCalls = 0;
  let capturedChannelData = null;

  class DirectMockAudioContext {
    constructor() {
      this.state = 'running';
      this.currentTime = 0;
      this.destination = { kind: 'destination' };
    }
    async resume() {}
    async close() {
      this.state = 'closed';
    }
    createGain() {
      return {
        gain: { value: 1, cancelScheduledValues() {}, setTargetAtTime() {}, setValueAtTime() {} },
        connect() {},
        disconnect() {},
      };
    }
    createAnalyser() {
      return {
        fftSize: 512,
        smoothingTimeConstant: 0,
        getFloatTimeDomainData() {},
        connect() {},
        disconnect() {},
      };
    }
    createBuffer(channels, length, sampleRate) {
      const data = new Float32Array(length);
      return {
        numberOfChannels: channels,
        length,
        sampleRate,
        duration: length / sampleRate,
        getChannelData(ch) {
          assert.equal(ch, 0);
          getChannelDataCalls += 1;
          capturedChannelData = data;
          return data;
        },
        copyToChannel() {
          copyToChannelCalls += 1;
        },
      };
    }
    createBufferSource() {
      return {
        buffer: null,
        onended: null,
        connect() {},
        disconnect() {},
        start() {},
        stop() {},
      };
    }
  }

  globalThis.AudioContext = DirectMockAudioContext;
  try {
    const errors = [];
    const engine = new VoiceAudioEngine({
      onError: (err) => errors.push(err),
    });

    engine.enqueuePcm24k(new Uint8Array(buf, 0, 10));
    assert.equal(getChannelDataCalls, 1);
    assert.equal(copyToChannelCalls, 0);
    assert.deepEqual(Array.from(capturedChannelData), Array.from(aligned));

    // Invalid input reports TypeError without throwing
    engine.enqueuePcm24k('bad-input');
    assert.equal(errors.length, 1);
    assert.ok(errors[0] instanceof TypeError);

    // 1-byte input has 0 samples -> early return without creating buffer
    engine.enqueuePcm24k(new Uint8Array([1]));
    assert.equal(getChannelDataCalls, 1);

    await engine.stop();
  } finally {
    globalThis.AudioContext = originalAudioContext;
  }
});
