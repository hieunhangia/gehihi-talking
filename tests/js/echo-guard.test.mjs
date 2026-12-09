import test from 'node:test';
import assert from 'node:assert/strict';

import { EchoGuard, DEFAULT_ECHO_GUARD_CONFIG } from '../../static/audio/echo-guard.js';

function makeChunk(id) {
  const buf = new ArrayBuffer(4);
  new DataView(buf).setUint32(0, id, true);
  return buf;
}

function readChunkId(buf) {
  return new DataView(buf).getUint32(0, true);
}

test('normal listening forwards every chunk and adapts noise floor without speech corruption', () => {
  const guard = new EchoGuard();
  const initialFloor = guard.noiseFloor;
  assert.equal(initialFloor, DEFAULT_ECHO_GUARD_CONFIG.initialNoiseFloor);

  // Quiet ambient chunks should lower the noise floor faster than moderate noise raises it
  for (let i = 0; i < 10; i++) {
    const chunk = makeChunk(i);
    const res = guard.processChunk({ buffer: chunk, rms: 0.003, nowMs: i * 40 });
    assert.deepEqual(res.chunksToSend, [chunk]);
    assert.equal(res.gated, false);
    assert.equal(res.bargeInActive, false);
    assert.equal(res.shouldDuckPlayback, false);
    assert.equal(res.effectiveLevel, 0.003);
  }
  const loweredFloor = guard.noiseFloor;
  assert.ok(loweredFloor < initialFloor, 'noise floor should decrease in quiet room');
  assert.ok(loweredFloor >= DEFAULT_ECHO_GUARD_CONFIG.minNoiseFloor);

  // Loud human speech must not pull the noise floor upward
  for (let i = 10; i < 30; i++) {
    const chunk = makeChunk(i);
    const res = guard.processChunk({ buffer: chunk, rms: 0.25, nowMs: i * 40 });
    assert.deepEqual(res.chunksToSend, [chunk]);
    assert.equal(res.effectiveLevel, 0.25);
  }
  assert.equal(guard.noiseFloor, loweredFloor, 'loud speech must not corrupt noise floor');

  // Moderate ambient rise gently nudges noise floor upward, slower than downward rate
  for (let i = 30; i < 40; i++) {
    guard.processChunk({ buffer: makeChunk(i), rms: 0.015, nowMs: i * 40 });
  }
  assert.ok(guard.noiseFloor > loweredFloor, 'moderate ambient noise should gently raise floor');
  assert.ok(guard.noiseFloor < 0.015);
});

test('AI playback with residual echo below threshold suppresses all chunks', () => {
  const guard = new EchoGuard();
  guard.setPlaybackActive(true, 100);

  for (let i = 0; i < 8; i++) {
    const res = guard.processChunk({
      buffer: makeChunk(i),
      rms: 0.02,
      playbackRms: 0.05,
      nowMs: 100 + i * 40,
    });
    assert.deepEqual(res.chunksToSend, []);
    assert.equal(res.gated, true);
    assert.equal(res.bargeInActive, false);
    assert.equal(res.shouldDuckPlayback, false);
    assert.equal(res.effectiveLevel, 0);
  }
});

test('post-playback tail hold suppresses residual reverb then resumes normal forwarding', () => {
  const guard = new EchoGuard({ tailHoldMs: 350, chunkDurationMs: 40 });
  guard.setPlaybackActive(true, 1000);
  guard.processChunk({ buffer: makeChunk(1), rms: 0.01, playbackRms: 0.1, nowMs: 1040 });

  // Playback stops at t = 1100; tail hold active until t = 1450
  guard.setPlaybackActive(false, 1100);

  const duringTail = guard.processChunk({
    buffer: makeChunk(2),
    rms: 0.015,
    playbackRms: 0,
    nowMs: 1449,
  });
  assert.deepEqual(duringTail.chunksToSend, []);
  assert.equal(duringTail.gated, true);
  assert.equal(duringTail.effectiveLevel, 0);

  // At t = 1450, tail hold has expired -> normal listening resumes
  const chunkAfter = makeChunk(3);
  const afterTail = guard.processChunk({
    buffer: chunkAfter,
    rms: 0.015,
    playbackRms: 0,
    nowMs: 1450,
  });
  assert.deepEqual(afterTail.chunksToSend, [chunkAfter]);
  assert.equal(afterTail.gated, false);
  assert.equal(afterTail.bargeInActive, false);
  assert.equal(afterTail.shouldDuckPlayback, false);
  assert.equal(afterTail.effectiveLevel, 0.015);
});

test('brief transient spike shorter than bargeInOnsetMs is rejected and resets on silence', () => {
  const guard = new EchoGuard({ chunkDurationMs: 40, bargeInOnsetMs: 120 });
  guard.setPlaybackActive(true, 0);

  // Two loud frames (80 ms < 120 ms)
  for (let i = 0; i < 2; i++) {
    const res = guard.processChunk({
      buffer: makeChunk(i),
      rms: 0.2,
      playbackRms: 0.1,
      nowMs: i * 40,
    });
    assert.equal(res.gated, true);
    assert.equal(res.bargeInActive, false);
    assert.equal(res.shouldDuckPlayback, false);
  }

  // Quiet frame resets onset timer
  const quiet = guard.processChunk({
    buffer: makeChunk(2),
    rms: 0.01,
    playbackRms: 0.1,
    nowMs: 80,
  });
  assert.equal(quiet.gated, true);
  assert.equal(quiet.bargeInActive, false);

  // Another two loud frames (80 ms < 120 ms) should still NOT trigger
  for (let i = 3; i < 5; i++) {
    const res = guard.processChunk({
      buffer: makeChunk(i),
      rms: 0.2,
      playbackRms: 0.1,
      nowMs: i * 40,
    });
    assert.equal(res.gated, true);
    assert.equal(res.bargeInActive, false);
    assert.equal(res.shouldDuckPlayback, false);
  }
});

test('sustained human barge-in flushes bounded pre-roll + current chunk in order without duplicates', () => {
  // preRollMs=200, chunkDurationMs=40 => max 5 pre-roll chunks
  const guard = new EchoGuard({
    chunkDurationMs: 40,
    preRollMs: 200,
    bargeInOnsetMs: 120,
  });
  guard.setPlaybackActive(true, 0);

  // Feed 8 quiet gated chunks (ids 1..8) -> ring buffer retains [4, 5, 6, 7, 8]
  for (let id = 1; id <= 8; id++) {
    const res = guard.processChunk({
      buffer: makeChunk(id),
      rms: 0.01,
      playbackRms: 0.1,
      nowMs: id * 40,
    });
    assert.equal(res.gated, true);
  }

  // Feed 2 speech chunks (ids 9, 10) -> onset=80ms (<120ms), ring buffer retains [6, 7, 8, 9, 10]
  for (let id = 9; id <= 10; id++) {
    const res = guard.processChunk({
      buffer: makeChunk(id),
      rms: 0.18,
      playbackRms: 0.1,
      nowMs: id * 40,
    });
    assert.equal(res.gated, true);
    assert.equal(res.bargeInActive, false);
  }

  // 3rd consecutive speech chunk (id 11) reaches 120ms -> triggers barge-in!
  const triggerRes = guard.processChunk({
    buffer: makeChunk(11),
    rms: 0.18,
    playbackRms: 0.1,
    nowMs: 11 * 40,
  });
  assert.equal(triggerRes.gated, false);
  assert.equal(triggerRes.bargeInActive, true);
  assert.equal(triggerRes.shouldDuckPlayback, true);
  assert.equal(triggerRes.effectiveLevel, 0.18);
  assert.deepEqual(
    triggerRes.chunksToSend.map(readChunkId),
    [6, 7, 8, 9, 10, 11],
  );
});

test('hangover keeps inter-word pauses un-gated and recovers after prolonged silence', () => {
  const guard = new EchoGuard({
    chunkDurationMs: 40,
    bargeInOnsetMs: 80,
    bargeInHangoverMs: 200,
  });
  guard.setPlaybackActive(true, 0);

  // Trigger barge-in at t = 40
  guard.processChunk({ buffer: makeChunk(1), rms: 0.2, playbackRms: 0.1, nowMs: 0 });
  const triggered = guard.processChunk({ buffer: makeChunk(2), rms: 0.2, playbackRms: 0.1, nowMs: 40 });
  assert.equal(triggered.bargeInActive, true);
  // Hangover deadline is 40 + 200 = 240

  // Brief inter-word pause (120 ms) stays un-gated
  for (let t = 80; t <= 160; t += 40) {
    const pauseRes = guard.processChunk({
      buffer: makeChunk(t),
      rms: 0.005,
      playbackRms: 0.1,
      nowMs: t,
    });
    assert.equal(pauseRes.gated, false);
    assert.equal(pauseRes.bargeInActive, true);
    assert.equal(pauseRes.shouldDuckPlayback, true);
  }

  // Resume speech at t = 200 (< 240) extends hangover to 200 + 200 = 400
  const resumeRes = guard.processChunk({
    buffer: makeChunk(200),
    rms: 0.15,
    playbackRms: 0.1,
    nowMs: 200,
  });
  assert.equal(resumeRes.gated, false);
  assert.equal(resumeRes.bargeInActive, true);

  // Prolonged silence until t = 400 exits barge-in
  for (let t = 240; t < 400; t += 40) {
    const res = guard.processChunk({
      buffer: makeChunk(t),
      rms: 0.005,
      playbackRms: 0.1,
      nowMs: t,
    });
    assert.equal(res.bargeInActive, true);
  }

  const exitRes = guard.processChunk({
    buffer: makeChunk(400),
    rms: 0.005,
    playbackRms: 0.1,
    nowMs: 400,
  });
  assert.equal(exitRes.bargeInActive, false);
  assert.equal(exitRes.shouldDuckPlayback, false);

  // Subsequent quiet chunk while playback is still active is gated again
  const gatedAgain = guard.processChunk({
    buffer: makeChunk(440),
    rms: 0.005,
    playbackRms: 0.1,
    nowMs: 440,
  });
  assert.deepEqual(gatedAgain.chunksToSend, []);
  assert.equal(gatedAgain.gated, true);
});

test('onServerInterrupted clears playback, tail hold, and ducking while forwarding ongoing speech', () => {
  const guard = new EchoGuard({ chunkDurationMs: 40, bargeInOnsetMs: 80, tailHoldMs: 350 });
  guard.setPlaybackActive(true, 0);

  guard.processChunk({ buffer: makeChunk(1), rms: 0.2, playbackRms: 0.1, nowMs: 0 });
  const bargeIn = guard.processChunk({ buffer: makeChunk(2), rms: 0.2, playbackRms: 0.1, nowMs: 40 });
  assert.equal(bargeIn.bargeInActive, true);
  assert.equal(bargeIn.shouldDuckPlayback, true);

  guard.onServerInterrupted(60);

  const nextChunk = makeChunk(3);
  const res = guard.processChunk({ buffer: nextChunk, rms: 0.02, playbackRms: 0, nowMs: 80 });
  assert.deepEqual(res.chunksToSend, [nextChunk]);
  assert.equal(res.gated, false);
  assert.equal(res.bargeInActive, false);
  assert.equal(res.shouldDuckPlayback, false);
  assert.equal(res.effectiveLevel, 0.02);
});

test('aecActive false applies stricter thresholds against playbackRms', () => {
  const aecGuard = new EchoGuard({ aecActive: true, chunkDurationMs: 40, bargeInOnsetMs: 40 });
  const noAecGuard = new EchoGuard({ aecActive: false, chunkDurationMs: 40, bargeInOnsetMs: 40 });

  aecGuard.setPlaybackActive(true, 0);
  noAecGuard.setPlaybackActive(true, 0);

  // playbackRms = 0.15:
  // AEC threshold = max(0.035, 0.008*3.2=0.0256, 0.15*0.35=0.0525) = 0.0525
  // No-AEC threshold = max(0.075, 0.008*4.5=0.036, 0.15*0.85=0.1275) = 0.1275
  // At rms = 0.08, AEC triggers barge-in, while No-AEC stays gated.
  const aecRes = aecGuard.processChunk({
    buffer: makeChunk(1),
    rms: 0.08,
    playbackRms: 0.15,
    nowMs: 0,
  });
  const noAecRes = noAecGuard.processChunk({
    buffer: makeChunk(1),
    rms: 0.08,
    playbackRms: 0.15,
    nowMs: 0,
  });

  assert.equal(aecRes.gated, false);
  assert.equal(aecRes.bargeInActive, true);
  assert.equal(noAecRes.gated, true);
  assert.equal(noAecRes.bargeInActive, false);

  // Dynamic setAecActive(true) lowers threshold on the same instance
  noAecGuard.setAecActive(true);
  const afterToggle = noAecGuard.processChunk({
    buffer: makeChunk(2),
    rms: 0.08,
    playbackRms: 0.15,
    nowMs: 40,
  });
  assert.equal(afterToggle.gated, false);
  assert.equal(afterToggle.bargeInActive, true);
});

test('reset clears pre-roll, onset accumulation, playback/tail, and barge-in state', () => {
  const guard = new EchoGuard({ chunkDurationMs: 40, bargeInOnsetMs: 120, preRollMs: 200 });
  guard.setPlaybackActive(true, 0);

  // Accumulate pre-roll and partial onset
  guard.processChunk({ buffer: makeChunk(1), rms: 0.2, playbackRms: 0.1, nowMs: 0 });
  guard.processChunk({ buffer: makeChunk(2), rms: 0.2, playbackRms: 0.1, nowMs: 40 });

  guard.reset();

  // After reset, guard is idle and forwards single chunk without stale pre-roll
  const c3 = makeChunk(3);
  const idleRes = guard.processChunk({ buffer: c3, rms: 0.02, playbackRms: 0, nowMs: 80 });
  assert.deepEqual(idleRes.chunksToSend, [c3]);
  assert.equal(idleRes.gated, false);
  assert.equal(idleRes.bargeInActive, false);

  // New playback session requires full 120ms onset again (no leftover 80ms from before reset)
  guard.setPlaybackActive(true, 120);
  const p1 = guard.processChunk({ buffer: makeChunk(4), rms: 0.2, playbackRms: 0.1, nowMs: 120 });
  assert.equal(p1.gated, true);
  assert.equal(p1.bargeInActive, false);
});

test('redundant setPlaybackActive(false) does not start tail hold when already idle', () => {
  const guard = new EchoGuard({ tailHoldMs: 350 });
  guard.setPlaybackActive(false, 100);

  const chunk = makeChunk(1);
  const res = guard.processChunk({ buffer: chunk, rms: 0.01, nowMs: 120 });
  assert.deepEqual(res.chunksToSend, [chunk]);
  assert.equal(res.gated, false);
});

test('setPlaybackActive(true) during active barge-in preserves barge-in and enables ducking', () => {
  const guard = new EchoGuard({ chunkDurationMs: 40, bargeInOnsetMs: 40, tailHoldMs: 350 });
  guard.setPlaybackActive(true, 0);
  guard.processChunk({ buffer: makeChunk(1), rms: 0.2, playbackRms: 0.1, nowMs: 0 });
  assert.equal(guard.isBargeInActive, true);

  // Playback briefly stops (enters tail hold) while barge-in is still active
  guard.setPlaybackActive(false, 40);
  const duringTail = guard.processChunk({ buffer: makeChunk(2), rms: 0.2, playbackRms: 0, nowMs: 80 });
  assert.equal(duringTail.bargeInActive, true);
  assert.equal(duringTail.shouldDuckPlayback, false);

  // Playback resumes during active barge-in -> shouldDuckPlayback becomes true immediately
  guard.setPlaybackActive(true, 100);
  const resumed = guard.processChunk({ buffer: makeChunk(3), rms: 0.2, playbackRms: 0.1, nowMs: 120 });
  assert.equal(resumed.bargeInActive, true);
  assert.equal(resumed.shouldDuckPlayback, true);
});
