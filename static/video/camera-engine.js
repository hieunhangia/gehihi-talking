export const DEFAULT_VIDEO_MAX_DIMENSION = 768;
export const DEFAULT_VIDEO_FPS = 1;
export const DEFAULT_JPEG_QUALITY = 0.72;
export const CAMERA_OFF_WIDTH = 320;
export const CAMERA_OFF_HEIGHT = 180;
export const CAMERA_OFF_JPEG_QUALITY = 0.7;

/**
 * Compute aspect-ratio-preserving dimensions capped at `maxDimension` without upscaling.
 *
 * @param {number} srcWidth
 * @param {number} srcHeight
 * @param {number} [maxDimension]
 * @returns {{ width: number, height: number } | null}
 */
export function computeScaledDimensions(
  srcWidth,
  srcHeight,
  maxDimension = DEFAULT_VIDEO_MAX_DIMENSION,
) {
  if (
    !Number.isFinite(srcWidth) ||
    !Number.isFinite(srcHeight) ||
    !Number.isFinite(maxDimension) ||
    srcWidth <= 0 ||
    srcHeight <= 0 ||
    maxDimension <= 0
  ) {
    return null;
  }

  const longest = Math.max(srcWidth, srcHeight);
  if (longest <= maxDimension) {
    return {
      width: Math.max(1, Math.round(srcWidth)),
      height: Math.max(1, Math.round(srcHeight)),
    };
  }

  const scale = maxDimension / longest;
  return {
    width: Math.max(1, Math.round(srcWidth * scale)),
    height: Math.max(1, Math.round(srcHeight * scale)),
  };
}

/**
 * Parse a `data:<mimeType>;base64,<data>` URL into its MIME type and base64 payload.
 *
 * @param {unknown} dataUrl
 * @returns {{ mimeType: string, data: string } | null}
 */
export function extractBase64FromDataUrl(dataUrl) {
  if (typeof dataUrl !== 'string') {
    return null;
  }

  const trimmed = dataUrl.trim();
  if (trimmed.length < 14 || trimmed.slice(0, 5).toLowerCase() !== 'data:') {
    return null;
  }

  const semiIdx = trimmed.indexOf(';', 5);
  if (semiIdx === -1 || trimmed.slice(semiIdx, semiIdx + 8).toLowerCase() !== ';base64,') {
    return null;
  }

  const mimeType = trimmed.slice(5, semiIdx).trim();
  const data = trimmed.slice(semiIdx + 8).trim();
  if (!mimeType || !data) {
    return null;
  }

  return { mimeType, data };
}

/**
 * Generate a compact static JPEG sentinel frame indicating that the camera is turned off.
 *
 * @param {() => HTMLCanvasElement | null} [createCanvas]
 * @returns {{ mimeType: string, data: string, width: number, height: number } | null}
 */
export function createCameraOffFrame(
  createCanvas = () => globalThis.document?.createElement?.('canvas') ?? null,
) {
  if (typeof createCanvas !== 'function') {
    return null;
  }

  let canvas;
  try {
    canvas = createCanvas();
  } catch {
    return null;
  }

  if (!canvas || typeof canvas.getContext !== 'function' || typeof canvas.toDataURL !== 'function') {
    return null;
  }

  let ctx;
  try {
    ctx = canvas.getContext('2d');
  } catch {
    return null;
  }

  if (!ctx) {
    return null;
  }

  try {
    canvas.width = CAMERA_OFF_WIDTH;
    canvas.height = CAMERA_OFF_HEIGHT;

    ctx.fillStyle = '#000000';
    ctx.fillRect(0, 0, CAMERA_OFF_WIDTH, CAMERA_OFF_HEIGHT);

    ctx.fillStyle = '#ffffff';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = 'bold 28px sans-serif';
    ctx.fillText('CAMERA OFF', CAMERA_OFF_WIDTH / 2, CAMERA_OFF_HEIGHT / 2 - 14);
    ctx.font = 'bold 14px sans-serif';
    ctx.fillText('NO LIVE VIDEO', CAMERA_OFF_WIDTH / 2, CAMERA_OFF_HEIGHT / 2 + 18);

    const dataUrl = canvas.toDataURL('image/jpeg', CAMERA_OFF_JPEG_QUALITY);
    const parsed = extractBase64FromDataUrl(dataUrl);
    if (!parsed) {
      return null;
    }

    return {
      mimeType: parsed.mimeType,
      data: parsed.data,
      width: CAMERA_OFF_WIDTH,
      height: CAMERA_OFF_HEIGHT,
    };
  } catch {
    return null;
  }
}

/**
 * Map browser camera errors into calm, plain Vietnamese guidance.
 *
 * @param {unknown} err
 * @returns {string}
 */
export function formatCameraErrorMessage(err) {
  const name = err && typeof err === 'object' ? err.name : '';
  const message =
    err && typeof err === 'object' && typeof err.message === 'string'
      ? err.message
      : String(err || '');

  if (message.includes('getUserMedia')) {
    return 'Chưa bật được camera vì trang web chưa mở ở địa chỉ an toàn (HTTPS hoặc localhost). Nhờ người thân mở lại đúng địa chỉ rồi thử lại.';
  }
  if (name === 'NotAllowedError' || name === 'PermissionDeniedError') {
    return 'Máy chưa cho phép dùng camera. Bạn hoặc người thân hãy bấm nút "Cho phép" camera trên màn hình rồi chạm lại nút bật camera.';
  }
  if (
    name === 'NotFoundError' ||
    name === 'DevicesNotFoundError' ||
    name === 'OverconstrainedError'
  ) {
    return 'Không tìm thấy camera phù hợp trên máy. Nhờ kiểm tra xem camera đã bật chưa rồi thử lại.';
  }
  if (name === 'NotReadableError' || name === 'TrackStartError') {
    return 'Camera đang được ứng dụng khác sử dụng. Nhờ đóng các ứng dụng gọi video hoặc chụp ảnh khác rồi thử lại.';
  }
  return 'Chưa mở được camera lúc này. Nhờ kiểm tra lại camera rồi bấm thử lại một lần nữa.';
}

function stopStreamTracks(stream) {
  if (!stream || typeof stream.getTracks !== 'function') {
    return;
  }
  for (const track of stream.getTracks()) {
    try {
      if (track && typeof track.stop === 'function') {
        track.stop();
      }
    } catch {
      // Ignore track stop errors
    }
  }
}

function readTrackCapabilities(track) {
  if (!track || typeof track.getCapabilities !== 'function') {
    return null;
  }
  try {
    return track.getCapabilities() ?? null;
  } catch {
    return null;
  }
}

function readSupportedConstraints(mediaDevices) {
  if (!mediaDevices || typeof mediaDevices.getSupportedConstraints !== 'function') {
    return null;
  }
  try {
    return mediaDevices.getSupportedConstraints() ?? null;
  } catch {
    return null;
  }
}

/**
 * Determine whether a track's capabilities and browser-supported constraints
 * allow hardware tap-to-focus.
 *
 * @param {unknown} capabilities
 * @param {unknown} [supportedConstraints=null]
 * @returns {boolean}
 */
export function supportsTapToFocus(capabilities, supportedConstraints = null) {
  if (!capabilities || typeof capabilities !== 'object') {
    return false;
  }
  const modes = Array.isArray(capabilities.focusMode) ? capabilities.focusMode : [];
  const hasAutoFocusMode = modes.includes('single-shot') || modes.includes('continuous');
  if (!hasAutoFocusMode) {
    return false;
  }
  const hasPointsOfInterest =
    Boolean(capabilities.pointsOfInterest) ||
    Boolean(
      supportedConstraints &&
        typeof supportedConstraints === 'object' &&
        supportedConstraints.pointsOfInterest,
    );
  return hasPointsOfInterest;
}

/**
 * Build ordered fallback constraint sets for tap-to-focus at a normalized `{ x, y }` point in `[0, 1]`.
 *
 * @param {{ x: number, y: number }} point
 * @param {unknown} capabilities
 * @returns {Array<{ advanced: Array<Record<string, unknown>> }>}
 */
export function buildTapToFocusConstraintSets(point, capabilities) {
  if (
    !point ||
    typeof point !== 'object' ||
    !Number.isFinite(point.x) ||
    !Number.isFinite(point.y) ||
    point.x < 0 ||
    point.x > 1 ||
    point.y < 0 ||
    point.y > 1
  ) {
    return [];
  }
  const normalized = {
    x: Number(point.x.toFixed(4)),
    y: Number(point.y.toFixed(4)),
  };
  const modes = capabilities && Array.isArray(capabilities.focusMode) ? capabilities.focusMode : [];
  const candidates = [];
  if (modes.includes('single-shot')) {
    candidates.push({ advanced: [{ focusMode: 'single-shot', pointsOfInterest: [normalized] }] });
  }
  if (modes.includes('continuous')) {
    candidates.push({ advanced: [{ focusMode: 'continuous', pointsOfInterest: [normalized] }] });
  }
  candidates.push({ advanced: [{ pointsOfInterest: [normalized] }] });
  return candidates;
}

/**
 * Manages browser camera capture, JPEG downscaling, and periodic frame emission.
 */
export class CameraEngine {
  /**
   * @param {object} [options]
   * @param {number} [options.fps]
   * @param {number} [options.maxDimension]
   * @param {number} [options.jpegQuality]
   * @param {'environment' | 'user'} [options.initialFacingMode]
   * @param {(frame: { mimeType: string, data: string, width: number, height: number }) => void} [options.onFrame]
   * @param {(state: { active: boolean, facingMode: 'environment' | 'user', canSwitchCamera: boolean, canFocus: boolean }) => void} [options.onStateChange]
   * @param {(error: Error) => void} [options.onError]
   * @param {{ getUserMedia?: Function, enumerateDevices?: Function, getSupportedConstraints?: Function } | null} [options.mediaDevices]
   * @param {() => HTMLCanvasElement | null} [options.createCanvas]
   * @param {(fn: Function, ms: number) => unknown} [options.setIntervalFn]
   * @param {(id: unknown) => void} [options.clearIntervalFn]
   */
  constructor({
    fps = DEFAULT_VIDEO_FPS,
    maxDimension = DEFAULT_VIDEO_MAX_DIMENSION,
    jpegQuality = DEFAULT_JPEG_QUALITY,
    initialFacingMode = 'environment',
    onFrame = () => {},
    onStateChange = () => {},
    onError = () => {},
    mediaDevices = globalThis.navigator?.mediaDevices ?? null,
    createCanvas = () => globalThis.document?.createElement?.('canvas') ?? null,
    setIntervalFn = (fn, ms) => globalThis.setInterval(fn, ms),
    clearIntervalFn = (id) => globalThis.clearInterval(id),
  } = {}) {
    this._fps = Number.isFinite(fps) && fps > 0 ? fps : DEFAULT_VIDEO_FPS;
    this._maxDimension =
      Number.isFinite(maxDimension) && maxDimension > 0
        ? maxDimension
        : DEFAULT_VIDEO_MAX_DIMENSION;
    this._jpegQuality =
      Number.isFinite(jpegQuality) && jpegQuality > 0 && jpegQuality <= 1
        ? jpegQuality
        : DEFAULT_JPEG_QUALITY;
    this._facingMode = initialFacingMode === 'user' ? 'user' : 'environment';

    this._onFrame = onFrame;
    this._onStateChange = onStateChange;
    this._onError = onError;

    this._mediaDevices = mediaDevices;
    this._createCanvas = createCanvas;
    this._setIntervalFn = setIntervalFn;
    this._clearIntervalFn = clearIntervalFn;

    this._active = false;
    this._canSwitchCamera = false;
    this._canFocus = false;
    this._videoTrack = null;
    this._opSeq = 0;
    this._stream = null;
    this._videoElement = null;
    this._intervalId = null;
    this._canvas = null;
    this._canvasCtx = null;
    this._isCapturing = false;
    this._loadedDataHandler = null;
    this._trackEndedListeners = [];
  }

  /** @returns {boolean} */
  get isActive() {
    return this._active;
  }

  /** @returns {'environment' | 'user'} */
  get facingMode() {
    return this._facingMode;
  }

  /** @returns {boolean} */
  get canSwitchCamera() {
    return this._canSwitchCamera;
  }

  /** @returns {boolean} */
  get canFocus() {
    return this._canFocus;
  }

  /**
   * Open the camera stream, bind it to an optional `<video>` element, and start periodic capture.
   *
   * @param {object} [options]
   * @param {HTMLVideoElement | null} [options.videoElement]
   * @param {'environment' | 'user'} [options.facingMode]
   * @returns {Promise<void>}
   */
  async start({ videoElement = null, facingMode } = {}) {
    if (this._active) {
      return;
    }

    if (!this._mediaDevices || typeof this._mediaDevices.getUserMedia !== 'function') {
      throw new Error('getUserMedia is not available in this browser context');
    }

    const targetFacingMode =
      facingMode === 'user' || facingMode === 'environment' ? facingMode : this._facingMode;

    const opSeq = ++this._opSeq;
    const stream = await this._acquireStream(targetFacingMode, opSeq);

    if (!stream || opSeq !== this._opSeq) {
      stopStreamTracks(stream);
      return;
    }

    const canSwitchCamera = await this._detectSwitchableCamera();
    if (opSeq !== this._opSeq) {
      stopStreamTracks(stream);
      return;
    }

    if (videoElement) {
      videoElement.muted = true;
      videoElement.playsInline = true;
      videoElement.autoplay = true;
      videoElement.srcObject = stream;
      if (typeof videoElement.play === 'function') {
        try {
          await videoElement.play();
        } catch {
          // Ignore benign autoplay rejections while the stream remains live
        }
      }
      if (opSeq !== this._opSeq) {
        stopStreamTracks(stream);
        try {
          videoElement.srcObject = null;
        } catch {
          // Ignore srcObject cleanup errors
        }
        return;
      }
    }

    const videoTracks =
      typeof stream.getVideoTracks === 'function' ? stream.getVideoTracks() : [];
    const primaryTrack = videoTracks[0] ?? null;
    const canFocus = this._computeCanFocus(primaryTrack);
    const reportedFacingMode = primaryTrack?.getSettings?.()?.facingMode;
    const resolvedFacingMode =
      reportedFacingMode === 'user' || reportedFacingMode === 'environment'
        ? reportedFacingMode
        : targetFacingMode;

    this._stream = stream;
    this._videoElement = videoElement;
    this._facingMode = resolvedFacingMode;
    this._canSwitchCamera = canSwitchCamera;
    this._videoTrack = primaryTrack;
    this._canFocus = canFocus;
    this._active = true;

    const tracks = typeof stream.getTracks === 'function' ? stream.getTracks() : videoTracks;
    for (const track of tracks) {
      if (track && typeof track.addEventListener === 'function') {
        const onEnded = () => {
          if (!this._active || this._stream !== stream) {
            return;
          }
          this.stop();
          this._onError(new Error('Camera track ended unexpectedly'));
        };
        track.addEventListener('ended', onEnded);
        this._trackEndedListeners.push({ track, handler: onEnded });
      }
    }

    if (videoElement) {
      if (
        videoElement.readyState >= 2 &&
        videoElement.videoWidth > 0 &&
        videoElement.videoHeight > 0
      ) {
        this.captureNow();
      } else if (typeof videoElement.addEventListener === 'function') {
        const onLoadedData = () => {
          if (
            this._loadedDataHandler === onLoadedData &&
            typeof videoElement.removeEventListener === 'function'
          ) {
            videoElement.removeEventListener('loadeddata', onLoadedData);
            this._loadedDataHandler = null;
          }
          if (this._active && this._videoElement === videoElement) {
            const refreshedCanFocus = this._computeCanFocus(this._videoTrack);
            if (refreshedCanFocus !== this._canFocus) {
              this._canFocus = refreshedCanFocus;
              this._onStateChange({
                active: true,
                facingMode: this._facingMode,
                canSwitchCamera: this._canSwitchCamera,
                canFocus: this._canFocus,
              });
            }
            this.captureNow();
          }
        };
        this._loadedDataHandler = onLoadedData;
        videoElement.addEventListener('loadeddata', onLoadedData);
      }
    }

    const intervalMs = Math.max(250, Math.round(1000 / this._fps));
    this._intervalId = this._setIntervalFn(() => {
      this.captureNow();
    }, intervalMs);

    this._onStateChange({
      active: true,
      facingMode: this._facingMode,
      canSwitchCamera: this._canSwitchCamera,
      canFocus: this._canFocus,
    });
  }

  _computeCanFocus(track) {
    return supportsTapToFocus(
      readTrackCapabilities(track),
      readSupportedConstraints(this._mediaDevices),
    );
  }

  async _acquireStream(targetFacingMode, opSeq) {
    const primaryConstraints = {
      video: {
        facingMode: { ideal: targetFacingMode },
        width: { ideal: 1280 },
        height: { ideal: 720 },
      },
      audio: false,
    };

    try {
      return await this._mediaDevices.getUserMedia(primaryConstraints);
    } catch (err) {
      if (opSeq !== this._opSeq) {
        return null;
      }
      const errName = err && typeof err === 'object' ? err.name : '';
      if (errName === 'OverconstrainedError' || errName === 'NotFoundError') {
        return await this._mediaDevices.getUserMedia({ video: true, audio: false });
      }
      throw err;
    }
  }

  async _detectSwitchableCamera() {
    if (typeof this._mediaDevices.enumerateDevices !== 'function') {
      return false;
    }
    try {
      const devices = await this._mediaDevices.enumerateDevices();
      if (!Array.isArray(devices)) {
        return false;
      }
      return devices.filter((device) => device && device.kind === 'videoinput').length > 1;
    } catch {
      return false;
    }
  }

  /**
   * Synchronously capture and emit one downscaled JPEG frame if the video is ready.
   *
   * @returns {boolean}
   */
  captureNow() {
    if (!this._active || this._isCapturing || !this._videoElement) {
      return false;
    }

    const video = this._videoElement;
    if (video.readyState < 2 || !(video.videoWidth > 0) || !(video.videoHeight > 0)) {
      return false;
    }

    const dims = computeScaledDimensions(
      video.videoWidth,
      video.videoHeight,
      this._maxDimension,
    );
    if (!dims) {
      return false;
    }

    const opSeq = this._opSeq;
    this._isCapturing = true;
    let asyncPending = false;
    try {
      if (!this._canvas) {
        this._canvas = this._createCanvas();
        if (!this._canvas) {
          return false;
        }
      }

      if (this._canvas.width !== dims.width) {
        this._canvas.width = dims.width;
      }
      if (this._canvas.height !== dims.height) {
        this._canvas.height = dims.height;
      }

      if (!this._canvasCtx && typeof this._canvas.getContext === 'function') {
        this._canvasCtx = this._canvas.getContext('2d', { alpha: false });
      }
      if (!this._canvasCtx) {
        return false;
      }

      this._canvasCtx.drawImage(video, 0, 0, dims.width, dims.height);

      if (
        typeof this._canvas.toBlob === 'function' &&
        typeof globalThis.FileReader === 'function'
      ) {
        asyncPending = true;
        this._canvas.toBlob(
          (blob) => {
            if (!blob || !this._active || this._opSeq !== opSeq) {
              if (this._opSeq === opSeq) {
                this._isCapturing = false;
              }
              return;
            }

            let reader;
            try {
              reader = new globalThis.FileReader();
            } catch (err) {
              if (this._opSeq === opSeq) {
                this._isCapturing = false;
                if (this._active) {
                  this._onError(err instanceof Error ? err : new Error(String(err)));
                }
              }
              return;
            }

            reader.onloadend = () => {
              if (this._opSeq !== opSeq) {
                return;
              }
              this._isCapturing = false;
              if (!this._active) {
                return;
              }
              if (reader.error) {
                this._onError(
                  reader.error instanceof Error
                    ? reader.error
                    : new Error(String(reader.error)),
                );
                return;
              }
              const parsed = extractBase64FromDataUrl(reader.result);
              if (!parsed) {
                return;
              }
              this._onFrame({
                mimeType: parsed.mimeType,
                data: parsed.data,
                width: dims.width,
                height: dims.height,
              });
            };

            reader.onerror = () => {
              if (this._opSeq !== opSeq || !this._isCapturing) {
                return;
              }
              this._isCapturing = false;
              if (this._active) {
                this._onError(
                  reader.error instanceof Error
                    ? reader.error
                    : new Error(String(reader.error || 'Failed to read JPEG blob')),
                );
              }
            };

            try {
              reader.readAsDataURL(blob);
            } catch (err) {
              if (this._opSeq === opSeq) {
                this._isCapturing = false;
                if (this._active) {
                  this._onError(err instanceof Error ? err : new Error(String(err)));
                }
              }
            }
          },
          'image/jpeg',
          this._jpegQuality,
        );
        return true;
      }

      const dataUrl = this._canvas.toDataURL('image/jpeg', this._jpegQuality);
      const parsed = extractBase64FromDataUrl(dataUrl);
      if (!parsed) {
        return false;
      }

      this._onFrame({
        mimeType: parsed.mimeType,
        data: parsed.data,
        width: dims.width,
        height: dims.height,
      });
      return true;
    } catch (err) {
      asyncPending = false;
      this._onError(err instanceof Error ? err : new Error(String(err)));
      return false;
    } finally {
      if (!asyncPending) {
        this._isCapturing = false;
      }
    }
  }

  /**
   * Request hardware tap-to-focus at a normalized video coordinate `{ x, y }` in `[0, 1]`.
   * Resolves `true` if a constraint set was applied while the same camera session remained active,
   * or `false` silently if unsupported, rejected, or superseded by stop/switchCamera.
   *
   * @param {{ x: number, y: number }} point
   * @returns {Promise<boolean>}
   */
  async focusAtPoint(point) {
    if (!this._active || !this._canFocus || !this._videoTrack) {
      return false;
    }
    const track = this._videoTrack;
    if (typeof track.applyConstraints !== 'function') {
      return false;
    }
    const capabilities = readTrackCapabilities(track);
    const supportedConstraints = readSupportedConstraints(this._mediaDevices);
    if (!supportsTapToFocus(capabilities, supportedConstraints)) {
      return false;
    }
    const candidates = buildTapToFocusConstraintSets(point, capabilities);
    if (candidates.length === 0) {
      return false;
    }
    const opSeq = this._opSeq;
    for (const candidate of candidates) {
      if (!this._active || this._opSeq !== opSeq || this._videoTrack !== track) {
        return false;
      }
      try {
        await track.applyConstraints(candidate);
        return this._active && this._opSeq === opSeq && this._videoTrack === track;
      } catch {
        // Try next compatible constraint fallback silently
      }
    }
    return false;
  }

  /**
   * Switch between front (`user`) and rear (`environment`) cameras, stopping
   * the current stream before acquiring the next one.
   *
   * @returns {Promise<boolean>}
   */
  async switchCamera() {
    if (!this._active) {
      return false;
    }

    const nextFacingMode = this._facingMode === 'environment' ? 'user' : 'environment';
    const videoElement = this._videoElement;

    this.stop();

    try {
      await this.start({ videoElement, facingMode: nextFacingMode });
      return true;
    } catch (err) {
      this.stop();
      throw err;
    }
  }

  /**
   * Stop camera capture, clear timers/listeners, release media tracks, and reset state.
   */
  stop() {
    const wasActive = this._active;
    this._opSeq += 1;
    this._active = false;
    this._canFocus = false;
    this._videoTrack = null;
    this._isCapturing = false;

    if (this._intervalId !== null) {
      this._clearIntervalFn(this._intervalId);
      this._intervalId = null;
    }

    if (
      this._videoElement &&
      this._loadedDataHandler &&
      typeof this._videoElement.removeEventListener === 'function'
    ) {
      this._videoElement.removeEventListener('loadeddata', this._loadedDataHandler);
    }
    this._loadedDataHandler = null;

    for (const { track, handler } of this._trackEndedListeners) {
      if (track && typeof track.removeEventListener === 'function') {
        track.removeEventListener('ended', handler);
      }
    }
    this._trackEndedListeners = [];

    stopStreamTracks(this._stream);
    this._stream = null;

    if (this._videoElement) {
      try {
        this._videoElement.srcObject = null;
      } catch {
        // Ignore srcObject cleanup errors
      }
      this._videoElement = null;
    }

    if (wasActive) {
      this._onStateChange({
        active: false,
        facingMode: this._facingMode,
        canSwitchCamera: this._canSwitchCamera,
        canFocus: false,
      });
    }
  }
}
