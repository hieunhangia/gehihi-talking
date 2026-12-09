/**
 * Default configuration for {@link EchoGuard}.
 */
export const DEFAULT_ECHO_GUARD_CONFIG = Object.freeze({
  chunkDurationMs: 40,
  tailHoldMs: 350,
  preRollMs: 200,
  bargeInOnsetMs: 120,
  bargeInHangoverMs: 450,
  aecActive: true,

  // Threshold tuning when browser/OS AEC is active
  minBargeInRmsAec: 0.035,
  playbackRatioAec: 0.35,
  noiseMultiplierAec: 3.2,

  // Stricter threshold tuning when AEC is unavailable/disabled
  minBargeInRmsNoAec: 0.075,
  playbackRatioNoAec: 0.85,
  noiseMultiplierNoAec: 4.5,

  // Hysteresis for sustaining an active barge-in
  continueSpeechRatio: 0.65,

  // Adaptive ambient noise floor bounds and rates
  initialNoiseFloor: 0.008,
  minNoiseFloor: 0.003,
  maxNoiseFloor: 0.06,
  noiseFloorDownAlpha: 0.08,
  noiseFloorUpAlpha: 0.015,
  noiseFloorUpMaxMultiplier: 2.5,
  noiseFloorUpFloorCap: 0.02,
});

function defaultNowMs() {
  if (typeof globalThis.performance?.now === 'function') {
    return globalThis.performance.now();
  }
  return Date.now();
}

function sanitizeRms(value) {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}

function resolveNowMs(nowMs) {
  return typeof nowMs === 'number' && Number.isFinite(nowMs) ? nowMs : defaultNowMs();
}

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

/**
 * Pure-JS echo-aware microphone gate with adaptive noise-floor tracking,
 * post-playback tail hold, pre-roll buffering, and barge-in detection.
 *
 * Designed with zero DOM or Web Audio API dependencies so it runs identically
 * in browser main threads, AudioWorklet contexts, and Node.js tests.
 */
export class EchoGuard {
  /**
   * @param {Partial<typeof DEFAULT_ECHO_GUARD_CONFIG>} [config]
   */
  constructor(config = {}) {
    this._config = { ...DEFAULT_ECHO_GUARD_CONFIG, ...config };
    this._aecActive = Boolean(this._config.aecActive);
    this._maxPreRollChunks =
      this._config.chunkDurationMs > 0
        ? Math.max(0, Math.ceil(this._config.preRollMs / this._config.chunkDurationMs))
        : 0;

    this._playbackActive = false;
    this._tailUntilMs = null;
    this._preRoll = [];
    this._onsetMs = 0;
    this._bargeInActive = false;
    this._hangoverDeadlineMs = 0;
    this._noiseFloor = clamp(
      this._config.initialNoiseFloor,
      this._config.minNoiseFloor,
      this._config.maxNoiseFloor,
    );
  }

  /** @returns {boolean} */
  get aecActive() {
    return this._aecActive;
  }

  /** @returns {boolean} */
  get isPlaybackActive() {
    return this._playbackActive;
  }

  /** @returns {boolean} */
  get isBargeInActive() {
    return this._bargeInActive;
  }

  /** @returns {number} */
  get noiseFloor() {
    return this._noiseFloor;
  }

  /**
   * Update whether hardware/browser AEC is believed to be active.
   *
   * @param {boolean} active
   */
  setAecActive(active) {
    this._aecActive = Boolean(active);
  }

  /**
   * Notify the guard when speaker playback starts or stops.
   *
   * @param {boolean} active
   * @param {number} [nowMs]
   */
  setPlaybackActive(active, nowMs) {
    const nextActive = Boolean(active);
    if (nextActive === this._playbackActive) {
      return;
    }

    const timestamp = resolveNowMs(nowMs);
    if (nextActive) {
      this._playbackActive = true;
      this._tailUntilMs = null;
      if (!this._bargeInActive) {
        this._onsetMs = 0;
        this._preRoll = [];
      }
    } else {
      this._playbackActive = false;
      this._tailUntilMs = timestamp + Math.max(0, this._config.tailHoldMs);
    }
  }

  /**
   * Handle server-confirmed interruption (`interrupted`) when playback stops.
   * Clears playback and tail hold and exits barge-in ducking cleanly so
   * normal listening resumes without dropping ongoing user speech.
   *
   * @param {number} [nowMs]
   */
  onServerInterrupted(nowMs) {
    void nowMs;
    this._playbackActive = false;
    this._tailUntilMs = null;
    this._bargeInActive = false;
    this._hangoverDeadlineMs = 0;
    this._onsetMs = 0;
    this._preRoll = [];
  }

  /**
   * Reset all transient buffers, timers, and adaptive state while keeping
   * configuration intact.
   */
  reset() {
    this._playbackActive = false;
    this._tailUntilMs = null;
    this._preRoll = [];
    this._onsetMs = 0;
    this._bargeInActive = false;
    this._hangoverDeadlineMs = 0;
    this._noiseFloor = clamp(
      this._config.initialNoiseFloor,
      this._config.minNoiseFloor,
      this._config.maxNoiseFloor,
    );
  }

  /**
   * Compute the dynamic barge-in onset threshold for the current AEC mode.
   *
   * @param {number} playbackRms
   * @returns {number}
   */
  _computeOnsetThreshold(playbackRms) {
    const cfg = this._config;
    if (this._aecActive) {
      return Math.max(
        cfg.minBargeInRmsAec,
        this._noiseFloor * cfg.noiseMultiplierAec,
        playbackRms * cfg.playbackRatioAec,
      );
    }
    return Math.max(
      cfg.minBargeInRmsNoAec,
      this._noiseFloor * cfg.noiseMultiplierNoAec,
      playbackRms * cfg.playbackRatioNoAec,
    );
  }

  /**
   * Determine whether echo protection is active at `nowMs`, clearing expired
   * tail-hold and idle-transition state when the tail window finishes.
   *
   * @param {number} nowMs
   * @returns {boolean}
   */
  _isEchoProtectionActive(nowMs) {
    if (this._playbackActive) {
      return true;
    }
    if (this._tailUntilMs !== null) {
      if (nowMs < this._tailUntilMs) {
        return true;
      }
      this._tailUntilMs = null;
      this._bargeInActive = false;
      this._hangoverDeadlineMs = 0;
      this._onsetMs = 0;
      this._preRoll = [];
    }
    return false;
  }

  /**
   * Adapt ambient noise floor during idle listening without letting speech
   * pull the estimate upward.
   *
   * @param {number} rms
   */
  _updateNoiseFloor(rms) {
    const cfg = this._config;
    if (rms < this._noiseFloor) {
      this._noiseFloor += (rms - this._noiseFloor) * cfg.noiseFloorDownAlpha;
    } else {
      const upwardLimit = Math.min(
        cfg.maxNoiseFloor,
        Math.max(this._noiseFloor * cfg.noiseFloorUpMaxMultiplier, cfg.noiseFloorUpFloorCap),
      );
      if (rms <= upwardLimit) {
        this._noiseFloor += (rms - this._noiseFloor) * cfg.noiseFloorUpAlpha;
      }
    }
    this._noiseFloor = clamp(this._noiseFloor, cfg.minNoiseFloor, cfg.maxNoiseFloor);
  }

  /**
   * Push a gated chunk into the bounded pre-roll ring buffer.
   *
   * @param {ArrayBuffer} buffer
   */
  _pushPreRoll(buffer) {
    if (this._maxPreRollChunks <= 0) {
      return;
    }
    this._preRoll.push(buffer);
    while (this._preRoll.length > this._maxPreRollChunks) {
      this._preRoll.shift();
    }
  }

  /**
   * Process one captured microphone PCM chunk and decide whether to forward,
   * gate, or trigger/sustain barge-in.
   *
   * @param {object} input
   * @param {ArrayBuffer} input.buffer
   * @param {number} input.rms
   * @param {number} [input.playbackRms=0]
   * @param {number} [input.nowMs]
   * @returns {{
   *   chunksToSend: ArrayBuffer[],
   *   gated: boolean,
   *   bargeInActive: boolean,
   *   shouldDuckPlayback: boolean,
   *   effectiveLevel: number,
   * }}
   */
  processChunk({ buffer, rms, playbackRms = 0, nowMs } = {}) {
    const safeRms = sanitizeRms(rms);
    const safePlaybackRms = sanitizeRms(playbackRms);
    const timestamp = resolveNowMs(nowMs);

    // 1. Idle / Normal Listening
    if (!this._isEchoProtectionActive(timestamp)) {
      this._updateNoiseFloor(safeRms);
      if (this._preRoll.length > 0) {
        this._preRoll = [];
      }
      return {
        chunksToSend: [buffer],
        gated: false,
        bargeInActive: false,
        shouldDuckPlayback: false,
        effectiveLevel: safeRms,
      };
    }

    // 2. Echo Protection Active
    const threshold = this._computeOnsetThreshold(safePlaybackRms);

    if (this._bargeInActive) {
      const sustainThreshold = threshold * this._config.continueSpeechRatio;
      if (safeRms >= sustainThreshold) {
        this._hangoverDeadlineMs = timestamp + this._config.bargeInHangoverMs;
      } else if (timestamp >= this._hangoverDeadlineMs) {
        this._bargeInActive = false;
        this._hangoverDeadlineMs = 0;
        this._onsetMs = 0;
      }

      return {
        chunksToSend: [buffer],
        gated: false,
        bargeInActive: this._bargeInActive,
        shouldDuckPlayback: this._bargeInActive && this._playbackActive,
        effectiveLevel: safeRms,
      };
    }

    if (safeRms >= threshold) {
      this._onsetMs += this._config.chunkDurationMs;
    } else {
      this._onsetMs = 0;
    }

    if (this._onsetMs >= this._config.bargeInOnsetMs) {
      const chunksToSend = [...this._preRoll, buffer];
      this._preRoll = [];
      this._onsetMs = 0;
      this._bargeInActive = true;
      this._hangoverDeadlineMs = timestamp + this._config.bargeInHangoverMs;

      return {
        chunksToSend,
        gated: false,
        bargeInActive: true,
        shouldDuckPlayback: this._playbackActive,
        effectiveLevel: safeRms,
      };
    }

    this._pushPreRoll(buffer);
    return {
      chunksToSend: [],
      gated: true,
      bargeInActive: false,
      shouldDuckPlayback: false,
      effectiveLevel: 0,
    };
  }
}
