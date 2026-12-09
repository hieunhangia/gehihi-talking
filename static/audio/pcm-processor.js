const TARGET_SAMPLE_RATE = 16000;
const CHUNK_SAMPLES = 640; // 40 ms at 16 kHz = 1280 bytes
const HP_ALPHA = 0.954; // ~120 Hz 1st-order high-pass filter at 16 kHz

/**
 * AudioWorkletProcessor that captures mono microphone input at the native
 * AudioContext sample rate, downsamples to 16 kHz via linear interpolation
 * with fractional phase carry-over, and posts 40 ms (640-sample) 16-bit
 * signed little-endian PCM chunks to the main thread.
 */
class PcmCaptureProcessor extends AudioWorkletProcessor {
  static TARGET_SAMPLE_RATE = TARGET_SAMPLE_RATE;
  static CHUNK_SAMPLES = CHUNK_SAMPLES;
  static HP_ALPHA = HP_ALPHA;

  constructor() {
    super();
    this._buffer = new Int16Array(CHUNK_SAMPLES);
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

  _emitChunk(length, sumSquares = this._sumSquares) {
    const rms = length > 0 ? Math.min(1, Math.sqrt(sumSquares / length)) : 0;
    let buffer;
    if (length === CHUNK_SAMPLES) {
      buffer = this._buffer.buffer;
      this._buffer = new Int16Array(CHUNK_SAMPLES);
    } else {
      buffer = this._buffer.slice(0, length).buffer;
    }
    this.port.postMessage({ type: 'pcm', buffer, rms }, [buffer]);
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

    let buffer = this._buffer;
    let bufferIndex = this._bufferIndex;
    let sumSquares = this._sumSquares;
    let hpPrevX = this._hpPrevX;
    let hpPrevY = this._hpPrevY;

    const nativeRate = sampleRate;

    if (nativeRate === TARGET_SAMPLE_RATE) {
      for (let i = 0; i < input.length; i++) {
        const sample = input[i];
        const clamped = sample < -1 ? -1 : sample > 1 ? 1 : sample;
        const hp = HP_ALPHA * (hpPrevY + clamped - hpPrevX);
        hpPrevX = clamped;
        hpPrevY = hp;
        sumSquares += hp * hp;
        buffer[bufferIndex++] =
          clamped < 0 ? Math.round(clamped * 0x8000) : Math.round(clamped * 0x7fff);

        if (bufferIndex >= CHUNK_SAMPLES) {
          this._emitChunk(CHUNK_SAMPLES, sumSquares);
          buffer = this._buffer;
          bufferIndex = 0;
          sumSquares = 0;
        }
      }

      this._bufferIndex = bufferIndex;
      this._sumSquares = sumSquares;
      this._hpPrevX = hpPrevX;
      this._hpPrevY = hpPrevY;
      return true;
    }

    const ratio = nativeRate / TARGET_SAMPLE_RATE;
    const lastIndex = input.length - 1;
    let phase = this._phase;
    const prevSample = this._prevSample;

    // Interpolate while the next sample (idx0 + 1) is still within this quantum.
    // Any fractional phase in [lastIndex, input.length) carries over as a
    // negative offset into the next quantum, using _prevSample as index -1.
    while (phase < lastIndex) {
      const idx0 = Math.floor(phase);
      const frac = phase - idx0;
      const s0 = idx0 < 0 ? prevSample : input[idx0];
      const s1 = input[idx0 + 1];
      const sample = s0 + frac * (s1 - s0);

      const clamped = sample < -1 ? -1 : sample > 1 ? 1 : sample;
      const hp = HP_ALPHA * (hpPrevY + clamped - hpPrevX);
      hpPrevX = clamped;
      hpPrevY = hp;
      sumSquares += hp * hp;
      buffer[bufferIndex++] =
        clamped < 0 ? Math.round(clamped * 0x8000) : Math.round(clamped * 0x7fff);

      if (bufferIndex >= CHUNK_SAMPLES) {
        this._emitChunk(CHUNK_SAMPLES, sumSquares);
        buffer = this._buffer;
        bufferIndex = 0;
        sumSquares = 0;
      }

      phase += ratio;
    }

    this._bufferIndex = bufferIndex;
    this._sumSquares = sumSquares;
    this._hpPrevX = hpPrevX;
    this._hpPrevY = hpPrevY;
    this._prevSample = input[lastIndex];
    this._phase = phase - input.length;

    return true;
  }
}

registerProcessor('pcm-capture-processor', PcmCaptureProcessor);
