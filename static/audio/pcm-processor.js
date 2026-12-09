/**
 * AudioWorkletProcessor that captures mono microphone input at the native
 * AudioContext sample rate, downsamples to 16 kHz via linear interpolation
 * with fractional phase carry-over, and posts 40 ms (640-sample) 16-bit
 * signed little-endian PCM chunks to the main thread.
 */
class PcmCaptureProcessor extends AudioWorkletProcessor {
  static TARGET_SAMPLE_RATE = 16000;
  static CHUNK_SAMPLES = 640; // 40 ms at 16 kHz = 1280 bytes
  static HP_ALPHA = 0.954; // ~120 Hz 1st-order high-pass filter at 16 kHz

  constructor() {
    super();
    this._buffer = new Int16Array(PcmCaptureProcessor.CHUNK_SAMPLES);
    this._bufferIndex = 0;
    this._sumSquares = 0;
    this._phase = 0;
    this._prevSample = 0;
    this._hpPrevX = 0;
    this._hpPrevY = 0;
    this._muted = false;

    this.port.onmessage = (event) => {
      const data = event.data;
      if (!data || typeof data.type !== 'string') {
        return;
      }

      if (data.type === 'setMuted') {
        this._muted = Boolean(data.muted);
        if (this._muted) {
          this._resetBuffer();
          this._phase = 0;
          this._prevSample = 0;
          this._hpPrevX = 0;
          this._hpPrevY = 0;
          this.port.postMessage({ type: 'level', rms: 0 });
        }
      } else if (data.type === 'flush') {
        if (!this._muted && this._bufferIndex > 0) {
          this._emitChunk(this._bufferIndex);
          this._resetBuffer();
        }
      }
    };
  }

  _resetBuffer() {
    this._bufferIndex = 0;
    this._sumSquares = 0;
  }

  _pushSample(sample) {
    const clamped = sample < -1 ? -1 : sample > 1 ? 1 : sample;
    const hp = PcmCaptureProcessor.HP_ALPHA * (this._hpPrevY + clamped - this._hpPrevX);
    this._hpPrevX = clamped;
    this._hpPrevY = hp;
    this._sumSquares += hp * hp;
    this._buffer[this._bufferIndex++] =
      clamped < 0 ? Math.round(clamped * 0x8000) : Math.round(clamped * 0x7fff);

    if (this._bufferIndex >= PcmCaptureProcessor.CHUNK_SAMPLES) {
      this._emitChunk(PcmCaptureProcessor.CHUNK_SAMPLES);
      this._resetBuffer();
    }
  }

  _emitChunk(length) {
    const chunk = this._buffer.slice(0, length);
    const rms = length > 0 ? Math.min(1, Math.sqrt(this._sumSquares / length)) : 0;
    this.port.postMessage({ type: 'pcm', buffer: chunk.buffer, rms }, [chunk.buffer]);
  }

  process(inputs) {
    if (this._muted) {
      return true;
    }

    const inputGroup = inputs[0];
    if (!inputGroup || inputGroup.length === 0) {
      return true;
    }

    const input = inputGroup[0];
    if (!input || input.length === 0) {
      return true;
    }

    const nativeRate = sampleRate;
    const targetRate = PcmCaptureProcessor.TARGET_SAMPLE_RATE;

    if (nativeRate === targetRate) {
      for (let i = 0; i < input.length; i++) {
        this._pushSample(input[i]);
      }
      return true;
    }

    const ratio = nativeRate / targetRate;
    const lastIndex = input.length - 1;

    // Interpolate while the next sample (idx0 + 1) is still within this quantum.
    // Any fractional phase in [lastIndex, input.length) carries over as a
    // negative offset into the next quantum, using _prevSample as index -1.
    while (this._phase < lastIndex) {
      const idx0 = Math.floor(this._phase);
      const frac = this._phase - idx0;
      const s0 = idx0 < 0 ? this._prevSample : input[idx0];
      const s1 = input[idx0 + 1];
      this._pushSample(s0 + frac * (s1 - s0));
      this._phase += ratio;
    }

    this._prevSample = input[lastIndex];
    this._phase -= input.length;

    return true;
  }
}

registerProcessor('pcm-capture-processor', PcmCaptureProcessor);
