const CAPTURE_SAMPLE_RATE = 16000;
const PLAYBACK_SAMPLE_RATE = 24000;
const PLAYBACK_JITTER_LEAD_SECONDS = 0.03;

/**
 * Convert raw 16-bit signed little-endian PCM bytes into normalized [-1, 1] Float32 samples.
 * Safely handles arbitrary byte offsets and ignores a trailing odd byte if present.
 *
 * @param {ArrayBuffer | ArrayBufferView} pcmBytes
 * @returns {Float32Array}
 */
export function pcm16LeToFloat32(pcmBytes) {
  let view;
  if (pcmBytes instanceof ArrayBuffer) {
    view = new DataView(pcmBytes);
  } else if (ArrayBuffer.isView(pcmBytes)) {
    view = new DataView(pcmBytes.buffer, pcmBytes.byteOffset, pcmBytes.byteLength);
  } else {
    throw new TypeError('pcmBytes must be an ArrayBuffer or ArrayBufferView');
  }

  const sampleCount = Math.floor(view.byteLength / 2);
  const output = new Float32Array(sampleCount);

  for (let i = 0; i < sampleCount; i++) {
    const sample = view.getInt16(i * 2, true);
    output[i] = sample < 0 ? sample / 0x8000 : sample / 0x7fff;
  }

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

/**
 * Manages real-time 16 kHz microphone capture via AudioWorklet and gapless
 * 24 kHz PCM playback with instant barge-in interruption.
 */
export class VoiceAudioEngine {
  /**
   * @param {object} [callbacks]
   * @param {(chunk: ArrayBuffer) => void} [callbacks.onPcmChunk]
   * @param {(rms: number) => void} [callbacks.onInputLevel]
   * @param {(isPlaying: boolean) => void} [callbacks.onPlaybackStateChange]
   * @param {(error: Error) => void} [callbacks.onError]
   */
  constructor({
    onPcmChunk = () => {},
    onInputLevel = () => {},
    onPlaybackStateChange = () => {},
    onError = () => {},
  } = {}) {
    this._onPcmChunk = onPcmChunk;
    this._onInputLevel = onInputLevel;
    this._onPlaybackStateChange = onPlaybackStateChange;
    this._onError = onError;

    this._captureStream = null;
    this._captureCtx = null;
    this._sourceNode = null;
    this._workletNode = null;
    this._silentGainNode = null;

    this._playbackCtx = null;
    this._activeSources = new Set();
    this._nextPlaybackTime = 0;
    this._isPlaying = false;
    this._muted = false;
  }

  _setPlaying(playing) {
    if (this._isPlaying !== playing) {
      this._isPlaying = playing;
      this._onPlaybackStateChange(playing);
    }
  }

  _reportError(err) {
    const error = err instanceof Error ? err : new Error(String(err));
    this._onError(error);
    return error;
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
          if (!this._muted && data.buffer) {
            this._onPcmChunk(data.buffer);
          }
          this._onInputLevel(this._muted ? 0 : (data.rms ?? 0));
        } else if (data.type === 'level') {
          this._onInputLevel(data.rms ?? 0);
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
   * Create and/or resume the playback AudioContext. Safe to invoke inside
   * a user gesture handler to satisfy browser autoplay policies.
   */
  async ensurePlaybackReady() {
    try {
      if (!this._playbackCtx || this._playbackCtx.state === 'closed') {
        this._playbackCtx = createAudioContext(PLAYBACK_SAMPLE_RATE);
      }
      if (this._playbackCtx.state === 'suspended') {
        await this._playbackCtx.resume();
      }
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
    let samples;
    try {
      samples = pcm16LeToFloat32(pcmBytes);
    } catch (err) {
      this._reportError(err);
      return;
    }

    if (samples.length === 0) {
      return;
    }

    try {
      if (!this._playbackCtx || this._playbackCtx.state === 'closed') {
        this._playbackCtx = createAudioContext(PLAYBACK_SAMPLE_RATE);
      }
      const ctx = this._playbackCtx;
      if (ctx.state === 'suspended') {
        ctx.resume().catch((err) => this._reportError(err));
      }

      const audioBuffer = ctx.createBuffer(1, samples.length, PLAYBACK_SAMPLE_RATE);
      audioBuffer.copyToChannel(samples, 0);

      const source = ctx.createBufferSource();
      source.buffer = audioBuffer;
      source.connect(ctx.destination);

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
    const sources = Array.from(this._activeSources);
    this._activeSources.clear();
    this._nextPlaybackTime = 0;

    for (const source of sources) {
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
      this._onInputLevel(0);
    }
    return this._muted;
  }

  /**
   * Stop playback, release microphone tracks, and close both AudioContexts.
   */
  async stop() {
    this.interruptPlayback();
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
    this._onInputLevel(0);
    this._setPlaying(false);
  }
}
