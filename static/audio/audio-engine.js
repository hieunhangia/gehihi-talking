import { EchoGuard } from './echo-guard.js';

const CAPTURE_SAMPLE_RATE = 16000;
const PLAYBACK_SAMPLE_RATE = 24000;
const PLAYBACK_JITTER_LEAD_SECONDS = 0.03;
const ECHO_GUARD_CHUNK_DURATION_MS = 40;
const PLAYBACK_ANALYSER_FFT_SIZE = 512;
const PLAYBACK_DUCK_GAIN = 0.12;
const PLAYBACK_DUCK_TIME_CONSTANT = 0.015;
const PLAYBACK_UNDUCK_TIME_CONSTANT = 0.06;
const WEBRTC_LOOPBACK_TIMEOUT_MS = 1500;
const IS_LITTLE_ENDIAN = new Uint16Array(new Uint8Array([1, 0]).buffer)[0] === 1;

function getPcm16LeByteRange(pcmBytes) {
  let buffer;
  let byteOffset;
  let byteLength;

  if (pcmBytes instanceof ArrayBuffer) {
    buffer = pcmBytes;
    byteOffset = 0;
    byteLength = pcmBytes.byteLength;
  } else if (ArrayBuffer.isView(pcmBytes)) {
    buffer = pcmBytes.buffer;
    byteOffset = pcmBytes.byteOffset;
    byteLength = pcmBytes.byteLength;
  } else {
    throw new TypeError('pcmBytes must be an ArrayBuffer or ArrayBufferView');
  }

  return {
    buffer,
    byteOffset,
    sampleCount: Math.floor(byteLength / 2),
  };
}

function decodePcm16LeRangeInto(buffer, byteOffset, sampleCount, output) {
  if (IS_LITTLE_ENDIAN && (byteOffset & 1) === 0) {
    const int16 = new Int16Array(buffer, byteOffset, sampleCount);
    for (let i = 0; i < sampleCount; i++) {
      const sample = int16[i];
      output[i] = sample < 0 ? sample / 0x8000 : sample / 0x7fff;
    }
  } else {
    const view = new DataView(buffer, byteOffset, sampleCount * 2);
    for (let i = 0; i < sampleCount; i++) {
      const sample = view.getInt16(i * 2, true);
      output[i] = sample < 0 ? sample / 0x8000 : sample / 0x7fff;
    }
  }
}

function decodePcm16LeInto(pcmBytes, output) {
  const { buffer, byteOffset, sampleCount } = getPcm16LeByteRange(pcmBytes);
  decodePcm16LeRangeInto(buffer, byteOffset, sampleCount, output);
  return sampleCount;
}

/**
 * Convert raw 16-bit signed little-endian PCM bytes into normalized [-1, 1] Float32 samples.
 * Safely handles arbitrary byte offsets and ignores a trailing odd byte if present.
 *
 * @param {ArrayBuffer | ArrayBufferView} pcmBytes
 * @returns {Float32Array}
 */
export function pcm16LeToFloat32(pcmBytes) {
  const { buffer, byteOffset, sampleCount } = getPcm16LeByteRange(pcmBytes);
  const output = new Float32Array(sampleCount);
  decodePcm16LeRangeInto(buffer, byteOffset, sampleCount, output);
  return output;
}

/**
 * Convert Float32 samples in [-1, 1] into 16-bit signed PCM (Int16Array).
 * Out-of-range values are clamped to [-1, 1] and non-finite values become 0.
 *
 * @param {Float32Array | ArrayLike<number>} floatSamples
 * @returns {Int16Array}
 */
export function float32ToPcm16Le(floatSamples) {
  const output = new Int16Array(floatSamples.length);

  for (let i = 0; i < floatSamples.length; i++) {
    const raw = floatSamples[i];
    const clamped = Number.isFinite(raw) ? Math.max(-1, Math.min(1, raw)) : 0;
    output[i] = clamped < 0 ? Math.round(clamped * 0x8000) : Math.round(clamped * 0x7fff);
  }

  return output;
}

/**
 * Determine whether speaker playback should be routed through a local WebRTC
 * loopback into an `<audio>` element so browser AEC can reference it.
 *
 * Safari/WebKit handles Web Audio AEC natively via OS VoiceProcessingIO and
 * does not need (and can glitch with) local WebRTC loopback.
 *
 * @param {object} [env]
 * @param {string} [env.userAgent]
 * @param {boolean} [env.hasRtcPeerConnection]
 * @param {boolean} [env.hasMediaStreamDestination]
 * @param {boolean} [env.hasDocument]
 * @returns {boolean}
 */
export function shouldUseWebRtcAecLoopback({
  userAgent = '',
  hasRtcPeerConnection = false,
  hasMediaStreamDestination = false,
  hasDocument = false,
} = {}) {
  if (!hasRtcPeerConnection || !hasMediaStreamDestination || !hasDocument) {
    return false;
  }

  const ua = typeof userAgent === 'string' ? userAgent : '';
  const isSafariWebKit =
    /AppleWebKit/i.test(ua) &&
    !/Chrome|Chromium|CriOS|Edg|OPR|Firefox|FxiOS/i.test(ua);

  return !isSafariWebKit;
}

/**
 * Compute whether EchoGuard should treat browser/OS AEC as active based on
 * the capture track's reported setting and current playback sink routing.
 *
 * @param {object} [state]
 * @param {boolean | undefined} [state.trackEchoCancellation]
 * @param {boolean} [state.expectsLoopback]
 * @param {'none' | 'direct' | 'loopback'} [state.sinkMode]
 * @returns {boolean}
 */
export function computeEffectiveAecActive({
  trackEchoCancellation,
  expectsLoopback = false,
  sinkMode = 'none',
} = {}) {
  if (trackEchoCancellation === false) {
    return false;
  }
  if (expectsLoopback && sinkMode !== 'loopback') {
    return false;
  }
  return true;
}

function createAudioContext(preferredSampleRate) {
  const AudioCtx = globalThis.AudioContext || globalThis.webkitAudioContext;
  if (!AudioCtx) {
    throw new Error('Web Audio API (AudioContext) is not supported in this browser');
  }

  try {
    return new AudioCtx({ sampleRate: preferredSampleRate });
  } catch {
    return new AudioCtx();
  }
}

function cleanupLoopbackResources({ pc1, pc2, audioEl, loopbackDest }) {
  if (pc1) {
    pc1.onicecandidate = null;
    try {
      pc1.close();
    } catch {
      // Ignore peer close errors
    }
  }
  if (pc2) {
    pc2.onicecandidate = null;
    pc2.ontrack = null;
    try {
      pc2.close();
    } catch {
      // Ignore peer close errors
    }
  }
  if (audioEl) {
    try {
      audioEl.pause();
    } catch {
      // Ignore pause errors
    }
    try {
      audioEl.srcObject = null;
    } catch {
      // Ignore srcObject cleanup errors
    }
  }
  if (loopbackDest) {
    try {
      loopbackDest.disconnect();
    } catch {
      // Ignore disconnect errors
    }
  }
}

/**
 * Manages real-time 16 kHz microphone capture via AudioWorklet, echo-aware
 * barge-in gating, and gapless 24 kHz PCM playback with AEC-compatible routing.
 */
export class VoiceAudioEngine {
  /**
   * @param {object} [callbacks]
   * @param {(chunk: ArrayBuffer) => void} [callbacks.onPcmChunk]
   * @param {(rms: number) => void} [callbacks.onInputLevel]
   * @param {(isPlaying: boolean) => void} [callbacks.onPlaybackStateChange]
   * @param {(isBargeInActive: boolean) => void} [callbacks.onBargeInStateChange]
   * @param {(error: Error) => void} [callbacks.onError]
   * @param {object} [callbacks.echoGuardConfig]
   */
  constructor({
    onPcmChunk = () => {},
    onInputLevel = () => {},
    onPlaybackStateChange = () => {},
    onBargeInStateChange = () => {},
    onError = () => {},
    echoGuardConfig = undefined,
  } = {}) {
    this._onPcmChunk = onPcmChunk;
    this._onInputLevel = onInputLevel;
    this._onPlaybackStateChange = onPlaybackStateChange;
    this._onBargeInStateChange = onBargeInStateChange;
    this._onError = onError;

    this._echoGuard = new EchoGuard({
      chunkDurationMs: ECHO_GUARD_CHUNK_DURATION_MS,
      ...echoGuardConfig,
    });

    this._captureStream = null;
    this._captureCtx = null;
    this._sourceNode = null;
    this._workletNode = null;
    this._silentGainNode = null;
    this._trackAecReported = undefined;

    this._playbackCtx = null;
    this._playbackGraphCtx = null;
    this._masterGainNode = null;
    this._playbackAnalyser = null;
    this._playbackAnalyserData = new Float32Array(PLAYBACK_ANALYSER_FFT_SIZE);
    this._sinkMode = 'none'; // 'none' | 'direct' | 'loopback'
    this._playbackDucked = false;
    this._bargeInActive = false;

    this._playbackGeneration = 0;
    this._loopbackSetupPromise = null;
    this._loopbackFailed = false;
    this._loopbackDest = null;
    this._loopbackPc1 = null;
    this._loopbackPc2 = null;
    this._loopbackAudioEl = null;

    this._activeSources = new Set();
    this._nextPlaybackTime = 0;
    this._isPlaying = false;
    this._muted = false;
  }

  _setPlaying(playing) {
    const next = Boolean(playing);
    if (this._isPlaying !== next) {
      this._isPlaying = next;
      this._echoGuard.setPlaybackActive(next, performance.now());
      if (!next) {
        this._setPlaybackDucked(false);
      }
      this._onPlaybackStateChange(next);
    }
  }

  _setBargeInActive(active) {
    const next = Boolean(active);
    if (this._bargeInActive !== next) {
      this._bargeInActive = next;
      this._onBargeInStateChange(next);
    }
  }

  _reportError(err) {
    const error = err instanceof Error ? err : new Error(String(err));
    this._onError(error);
    return error;
  }

  _getLoopbackEnv(ctx = this._playbackCtx) {
    const AudioCtx = globalThis.AudioContext || globalThis.webkitAudioContext;
    const hasMediaStreamDestination = ctx
      ? typeof ctx.createMediaStreamDestination === 'function'
      : Boolean(AudioCtx && typeof AudioCtx.prototype?.createMediaStreamDestination === 'function');

    return {
      userAgent:
        typeof globalThis.navigator?.userAgent === 'string'
          ? globalThis.navigator.userAgent
          : '',
      hasRtcPeerConnection: typeof globalThis.RTCPeerConnection === 'function',
      hasMediaStreamDestination,
      hasDocument: typeof globalThis.document?.createElement === 'function',
    };
  }

  _updateEchoGuardAecMode() {
    const expectsLoopback = shouldUseWebRtcAecLoopback(this._getLoopbackEnv());
    const aecActive = computeEffectiveAecActive({
      trackEchoCancellation: this._trackAecReported,
      expectsLoopback,
      sinkMode: this._sinkMode,
    });
    this._echoGuard.setAecActive(aecActive);
  }

  _ensurePlaybackGraph(ctx) {
    if (
      this._playbackGraphCtx === ctx &&
      this._masterGainNode &&
      this._playbackAnalyser
    ) {
      return;
    }

    this._teardownPlaybackGraph();

    const masterGain = ctx.createGain();
    masterGain.gain.value = 1.0;

    const analyser = ctx.createAnalyser();
    analyser.fftSize = PLAYBACK_ANALYSER_FFT_SIZE;
    analyser.smoothingTimeConstant = 0;

    masterGain.connect(analyser);
    analyser.connect(ctx.destination);

    this._masterGainNode = masterGain;
    this._playbackAnalyser = analyser;
    this._playbackGraphCtx = ctx;
    this._sinkMode = 'direct';
    this._playbackDucked = false;
    this._updateEchoGuardAecMode();
  }

  _teardownPlaybackGraph() {
    if (this._masterGainNode) {
      try {
        this._masterGainNode.disconnect();
      } catch {
        // Ignore disconnect errors
      }
      this._masterGainNode = null;
    }

    if (this._playbackAnalyser) {
      try {
        this._playbackAnalyser.disconnect();
      } catch {
        // Ignore disconnect errors
      }
      this._playbackAnalyser = null;
    }

    this._playbackGraphCtx = null;
    this._sinkMode = 'none';
    this._playbackDucked = false;
  }

  _teardownLoopback() {
    cleanupLoopbackResources({
      pc1: this._loopbackPc1,
      pc2: this._loopbackPc2,
      audioEl: this._loopbackAudioEl,
      loopbackDest: this._loopbackDest,
    });
    this._loopbackPc1 = null;
    this._loopbackPc2 = null;
    this._loopbackAudioEl = null;
    this._loopbackDest = null;
    this._loopbackSetupPromise = null;
  }

  async _setupWebRtcLoopback(ctx) {
    if (!shouldUseWebRtcAecLoopback(this._getLoopbackEnv(ctx))) {
      return;
    }
    if (this._loopbackFailed) {
      return;
    }
    if (this._sinkMode === 'loopback' && this._playbackGraphCtx === ctx) {
      return;
    }
    if (this._loopbackSetupPromise) {
      return this._loopbackSetupPromise;
    }

    const generation = this._playbackGeneration;

    this._loopbackSetupPromise = (async () => {
      let loopbackDest = null;
      let pc1 = null;
      let pc2 = null;
      let audioEl = null;
      let timeoutId = null;

      try {
        loopbackDest = ctx.createMediaStreamDestination();
        pc1 = new RTCPeerConnection();
        pc2 = new RTCPeerConnection();

        pc1.onicecandidate = (event) => {
          if (event.candidate && pc2 && pc2.signalingState !== 'closed') {
            pc2.addIceCandidate(event.candidate).catch(() => {});
          }
        };
        pc2.onicecandidate = (event) => {
          if (event.candidate && pc1 && pc1.signalingState !== 'closed') {
            pc1.addIceCandidate(event.candidate).catch(() => {});
          }
        };

        const remoteStreamPromise = new Promise((resolve, reject) => {
          pc2.ontrack = (event) => {
            if (event.streams && event.streams[0]) {
              resolve(event.streams[0]);
            } else if (event.track) {
              resolve(new MediaStream([event.track]));
            } else {
              reject(new Error('WebRTC loopback received track event without stream'));
            }
          };
        });

        for (const track of loopbackDest.stream.getAudioTracks()) {
          pc1.addTrack(track, loopbackDest.stream);
        }

        const timeoutPromise = new Promise((_, reject) => {
          timeoutId = setTimeout(() => {
            reject(new Error('WebRTC AEC loopback setup timed out'));
          }, WEBRTC_LOOPBACK_TIMEOUT_MS);
        });

        const connectAndPlay = async () => {
          const offer = await pc1.createOffer();
          if (generation !== this._playbackGeneration) {
            return null;
          }
          await pc1.setLocalDescription(offer);
          if (generation !== this._playbackGeneration) {
            return null;
          }
          await pc2.setRemoteDescription(pc1.localDescription);
          if (generation !== this._playbackGeneration) {
            return null;
          }

          const answer = await pc2.createAnswer();
          if (generation !== this._playbackGeneration) {
            return null;
          }
          await pc2.setLocalDescription(answer);
          if (generation !== this._playbackGeneration) {
            return null;
          }
          await pc1.setRemoteDescription(pc2.localDescription);
          if (generation !== this._playbackGeneration) {
            return null;
          }

          const remoteStream = await remoteStreamPromise;
          if (generation !== this._playbackGeneration) {
            return null;
          }

          audioEl = document.createElement('audio');
          audioEl.autoplay = true;
          audioEl.playsInline = true;
          audioEl.muted = false;
          audioEl.srcObject = remoteStream;

          await audioEl.play();
          return audioEl;
        };

        const playedEl = await Promise.race([connectAndPlay(), timeoutPromise]);
        if (
          !playedEl ||
          generation !== this._playbackGeneration ||
          this._playbackCtx !== ctx ||
          !this._playbackAnalyser
        ) {
          cleanupLoopbackResources({ pc1, pc2, audioEl, loopbackDest });
          return;
        }

        // Atomically switch sink routing from direct destination to loopback
        this._playbackAnalyser.disconnect();
        this._playbackAnalyser.connect(loopbackDest);

        this._loopbackDest = loopbackDest;
        this._loopbackPc1 = pc1;
        this._loopbackPc2 = pc2;
        this._loopbackAudioEl = audioEl;
        this._sinkMode = 'loopback';
        this._updateEchoGuardAecMode();
      } catch {
        cleanupLoopbackResources({ pc1, pc2, audioEl, loopbackDest });
        if (generation === this._playbackGeneration) {
          this._loopbackFailed = true;
          if (this._playbackAnalyser && this._playbackCtx === ctx && this._sinkMode !== 'direct') {
            try {
              this._playbackAnalyser.disconnect();
              this._playbackAnalyser.connect(ctx.destination);
              this._sinkMode = 'direct';
            } catch {
              // Ignore fallback reconnect errors
            }
          }
          this._updateEchoGuardAecMode();
        }
      } finally {
        if (timeoutId !== null) {
          clearTimeout(timeoutId);
        }
        if (generation === this._playbackGeneration) {
          this._loopbackSetupPromise = null;
        }
      }
    })();

    return this._loopbackSetupPromise;
  }

  _measurePlaybackRms() {
    if (!this._isPlaying || !this._playbackAnalyser) {
      return 0;
    }

    this._playbackAnalyser.getFloatTimeDomainData(this._playbackAnalyserData);
    const data = this._playbackAnalyserData;
    let sumSquares = 0;
    for (let i = 0; i < data.length; i++) {
      const sample = data[i];
      sumSquares += sample * sample;
    }
    return data.length > 0 ? Math.min(1, Math.sqrt(sumSquares / data.length)) : 0;
  }

  _setPlaybackDucked(ducked) {
    const nextDucked = Boolean(ducked);
    if (this._playbackDucked === nextDucked) {
      return;
    }
    this._playbackDucked = nextDucked;

    if (!this._masterGainNode || !this._playbackCtx || this._playbackCtx.state === 'closed') {
      return;
    }

    const now = this._playbackCtx.currentTime;
    const gainParam = this._masterGainNode.gain;
    gainParam.cancelScheduledValues(now);
    const target = nextDucked ? PLAYBACK_DUCK_GAIN : 1.0;
    const timeConstant = nextDucked ? PLAYBACK_DUCK_TIME_CONSTANT : PLAYBACK_UNDUCK_TIME_CONSTANT;
    gainParam.setTargetAtTime(target, now, timeConstant);
  }

  async _teardownCapture() {
    if (this._workletNode) {
      this._workletNode.port.onmessage = null;
      try {
        this._workletNode.disconnect();
      } catch {
        // Ignore disconnect errors during cleanup
      }
      this._workletNode = null;
    }

    if (this._sourceNode) {
      try {
        this._sourceNode.disconnect();
      } catch {
        // Ignore disconnect errors during cleanup
      }
      this._sourceNode = null;
    }

    if (this._silentGainNode) {
      try {
        this._silentGainNode.disconnect();
      } catch {
        // Ignore disconnect errors during cleanup
      }
      this._silentGainNode = null;
    }

    if (this._captureStream) {
      for (const track of this._captureStream.getTracks()) {
        try {
          track.stop();
        } catch {
          // Ignore track stop errors
        }
      }
      this._captureStream = null;
    }

    if (this._captureCtx) {
      const ctx = this._captureCtx;
      this._captureCtx = null;
      if (ctx.state !== 'closed') {
        try {
          await ctx.close();
        } catch {
          // Ignore close errors
        }
      }
    }
  }

  /**
   * Request microphone access and start streaming 16 kHz PCM16 chunks.
   */
  async startCapture() {
    if (this._captureStream) {
      await this._teardownCapture();
    }

    if (!navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') {
      throw this._reportError(
        new Error('Microphone capture requires navigator.mediaDevices.getUserMedia'),
      );
    }

    let stream;
    let ctx;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
        video: false,
      });

      const audioTrack = stream.getAudioTracks()[0];
      const trackSettings =
        audioTrack && typeof audioTrack.getSettings === 'function'
          ? audioTrack.getSettings()
          : undefined;
      const reportedAec = trackSettings?.echoCancellation;
      this._trackAecReported = typeof reportedAec === 'boolean' ? reportedAec : undefined;
      this._updateEchoGuardAecMode();

      ctx = createAudioContext(CAPTURE_SAMPLE_RATE);
      if (ctx.state === 'suspended') {
        await ctx.resume();
      }

      const workletUrl = new URL('./pcm-processor.js', import.meta.url);
      await ctx.audioWorklet.addModule(workletUrl.href);

      const sourceNode = ctx.createMediaStreamSource(stream);
      const workletNode = new AudioWorkletNode(ctx, 'pcm-capture-processor', {
        numberOfInputs: 1,
        numberOfOutputs: 1,
        channelCount: 1,
      });
      const silentGainNode = ctx.createGain();
      silentGainNode.gain.value = 0;

      workletNode.port.onmessage = (event) => {
        const data = event.data;
        if (!data) {
          return;
        }
        if (data.type === 'pcm') {
          if (this._muted) {
            this._onInputLevel(0);
            return;
          }

          const playbackRms = this._measurePlaybackRms();
          const decision = this._echoGuard.processChunk({
            buffer: data.buffer,
            rms: data.rms ?? 0,
            playbackRms,
            nowMs: performance.now(),
          });

          this._setPlaybackDucked(decision.shouldDuckPlayback);
          this._setBargeInActive(decision.bargeInActive);

          if (decision.chunksToSend) {
            for (const chunk of decision.chunksToSend) {
              if (chunk) {
                this._onPcmChunk(chunk);
              }
            }
          }
          this._onInputLevel(decision.effectiveLevel);
        } else if (data.type === 'level') {
          this._onInputLevel(this._muted ? 0 : (data.rms ?? 0));
        }
      };

      sourceNode.connect(workletNode);
      workletNode.connect(silentGainNode);
      silentGainNode.connect(ctx.destination);

      this._captureStream = stream;
      this._captureCtx = ctx;
      this._sourceNode = sourceNode;
      this._workletNode = workletNode;
      this._silentGainNode = silentGainNode;

      if (this._muted) {
        workletNode.port.postMessage({ type: 'setMuted', muted: true });
      }
    } catch (err) {
      if (stream) {
        for (const track of stream.getTracks()) {
          try {
            track.stop();
          } catch {
            // Ignore cleanup errors
          }
        }
      }
      if (ctx && ctx.state !== 'closed') {
        try {
          await ctx.close();
        } catch {
          // Ignore cleanup errors
        }
      }
      throw this._reportError(err);
    }
  }

  /**
   * Create and/or resume the playback AudioContext, initialize the playback
   * graph, and attempt AEC-compatible WebRTC loopback routing when supported.
   * Safe to invoke inside a user gesture handler to satisfy browser autoplay policies.
   */
  async ensurePlaybackReady() {
    try {
      if (!this._playbackCtx || this._playbackCtx.state === 'closed') {
        this._playbackCtx = createAudioContext(PLAYBACK_SAMPLE_RATE);
        this._loopbackFailed = false;
      }
      if (this._playbackCtx.state === 'suspended') {
        await this._playbackCtx.resume();
      }
      this._ensurePlaybackGraph(this._playbackCtx);
      await this._setupWebRtcLoopback(this._playbackCtx);
      return this._playbackCtx;
    } catch (err) {
      throw this._reportError(err);
    }
  }

  /**
   * Decode and schedule a 24 kHz 16-bit signed little-endian PCM chunk for gapless playback.
   *
   * @param {ArrayBuffer | ArrayBufferView} pcmBytes
   */
  enqueuePcm24k(pcmBytes) {
    let sampleCount;
    try {
      ({ sampleCount } = getPcm16LeByteRange(pcmBytes));
    } catch (err) {
      this._reportError(err);
      return;
    }

    if (sampleCount === 0) {
      return;
    }

    try {
      if (!this._playbackCtx || this._playbackCtx.state === 'closed') {
        this._playbackCtx = createAudioContext(PLAYBACK_SAMPLE_RATE);
        this._loopbackFailed = false;
      }
      const ctx = this._playbackCtx;
      if (ctx.state === 'suspended') {
        ctx.resume().catch((err) => this._reportError(err));
      }

      this._ensurePlaybackGraph(ctx);

      const audioBuffer = ctx.createBuffer(1, sampleCount, PLAYBACK_SAMPLE_RATE);
      if (typeof audioBuffer.getChannelData === 'function') {
        decodePcm16LeInto(pcmBytes, audioBuffer.getChannelData(0));
      } else {
        const samples = pcm16LeToFloat32(pcmBytes);
        audioBuffer.copyToChannel(samples, 0);
      }

      const source = ctx.createBufferSource();
      source.buffer = audioBuffer;
      source.connect(this._masterGainNode);

      const now = ctx.currentTime;
      if (this._nextPlaybackTime < now) {
        this._nextPlaybackTime = now + PLAYBACK_JITTER_LEAD_SECONDS;
      }

      const startTime = this._nextPlaybackTime;
      this._nextPlaybackTime = startTime + audioBuffer.duration;

      this._activeSources.add(source);
      source.onended = () => {
        if (!this._activeSources.delete(source)) {
          return;
        }
        try {
          source.disconnect();
        } catch {
          // Ignore disconnect errors
        }
        if (this._activeSources.size === 0) {
          this._nextPlaybackTime = 0;
          this._setPlaying(false);
        }
      };

      source.start(startTime);
      this._setPlaying(true);
    } catch (err) {
      this._reportError(err);
    }
  }

  /**
   * Immediately stop all scheduled and active AI audio playback (barge-in).
   */
  interruptPlayback() {
    this._nextPlaybackTime = 0;

    for (const source of this._activeSources) {
      source.onended = null;
      try {
        source.stop();
      } catch {
        // Ignore if already stopped
      }
      try {
        source.disconnect();
      } catch {
        // Ignore disconnect errors
      }
    }
    this._activeSources.clear();

    this._echoGuard.onServerInterrupted(performance.now());
    if (this._masterGainNode && this._playbackCtx && this._playbackCtx.state !== 'closed') {
      const now = this._playbackCtx.currentTime;
      this._masterGainNode.gain.cancelScheduledValues(now);
      this._masterGainNode.gain.setValueAtTime(1.0, now);
      this._playbackDucked = false;
    }
    this._setPlaybackDucked(false);
    this._setBargeInActive(false);
    this._setPlaying(false);
  }

  /**
   * Mute or unmute microphone streaming while keeping the stream warm.
   *
   * @param {boolean} muted
   * @returns {boolean}
   */
  setMuted(muted) {
    this._muted = Boolean(muted);
    if (this._workletNode) {
      this._workletNode.port.postMessage({ type: 'setMuted', muted: this._muted });
    }
    if (this._muted) {
      this._echoGuard.reset();
      this._setPlaybackDucked(false);
      this._setBargeInActive(false);
      this._onInputLevel(0);
    }
    return this._muted;
  }

  /**
   * Stop playback, tear down AEC loopback and EchoGuard, release microphone
   * tracks, and close both AudioContexts.
   */
  async stop() {
    this._playbackGeneration += 1;
    this.interruptPlayback();
    this._echoGuard.reset();
    this._teardownLoopback();
    this._teardownPlaybackGraph();
    await this._teardownCapture();

    if (this._playbackCtx) {
      const ctx = this._playbackCtx;
      this._playbackCtx = null;
      if (ctx.state !== 'closed') {
        try {
          await ctx.close();
        } catch {
          // Ignore close errors
        }
      }
    }

    this._nextPlaybackTime = 0;
    this._trackAecReported = undefined;
    this._loopbackFailed = false;
    this._sinkMode = 'none';
    this._playbackDucked = false;
    this._setBargeInActive(false);
    this._onInputLevel(0);
    this._setPlaying(false);
  }
}
