const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

function element() {
  return {
    hidden: false,
    textContent: "",
    style: { setProperty() {}, backgroundImage: "" },
    querySelectorAll: () => [],
    querySelector: () => element(),
    setAttribute() {},
    removeAttribute() {},
  };
}
const elements = new Map();
const sent = [];
const listeners = {};
const canCalls = [];
const fetches = [];
let customListener = null;
let loadInterceptor = null;
const framework = {
  CastReceiverContext: {
    getInstance: () => ({
      getPlayerManager: () => player,
      addCustomMessageListener: (_, listener) => { customListener = listener; },
      addEventListener() {},
      sendCustomMessage: (_, senderId, message) => sent.push({ senderId, message }),
      canDisplayType: (...args) => {
        canCalls.push(args);
        return args[0] === "video/mp4" && args[1] === "avc1.640033";
      },
      start() {},
      stop() {},
    }),
  },
  CastReceiverOptions: function () {},
  system: { EventType: { SENDER_CONNECTED: "connected", SHUTDOWN: "shutdown" }, MessageType: { JSON: "json" } },
  events: { EventType: { PLAYER_LOAD_COMPLETE: "loaded", PLAYING: "playing", PAUSE: "pause", MEDIA_FINISHED: "finished", ERROR: "error" }, EndedReason: { INTERRUPTED: "interrupted", END_OF_STREAM: "end" } },
  messages: { MessageType: { LOAD: "LOAD" }, HlsSegmentFormat: { FMP4: "fmp4", TS: "ts" }, HlsVideoSegmentFormat: { FMP4: "fmp4", TS: "ts" }, StreamType: { LIVE: "live" }, ErrorType: {}, ErrorReason: {}, ErrorData: function () {} },
};
const player = {
  setMessageInterceptor: (_, interceptor) => { loadInterceptor = interceptor; },
  addEventListener: (type, listener) => { listeners[type] = listener; },
  stop() {},
  getTextTracksManager: () => ({ setTextTrackStyle() {} }),
  getCurrentTimeSec: () => 600,
  getDurationSec: () => 600,
};
const context = {
  cast: { framework },
  document: { getElementById: (id) => { if (!elements.has(id)) elements.set(id, element()); return elements.get(id); } },
  fetch: (path, options) => {
    fetches.push({ path, options });
    return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ status: "ready" }) });
  },
  setTimeout: () => 0,
  clearTimeout() {},
  setInterval: () => 0,
  clearInterval() {},
  URL,
};
context.window = context;
vm.createContext(context);
vm.runInContext(fs.readFileSync(path.join(__dirname, "../assets/cast-receiver/receiver.js"), "utf8"), context);

const hello = () => {
  sent.length = 0;
  customListener({ senderId: "phone", data: { type: "hello", device: "Pixel 9" } });
  return sent.filter((entry) => entry.message.type === "state").map((entry) => entry.message);
};

const idle = hello();
assert.equal(idle.length, 1);
assert.deepEqual({ ...idle[0] }, { type: "state", state: "idle" });
assert.equal(sent[0].senderId, "phone");

// Capability probes: audio checks must not carry a video framerate, 10-bit HEVC
// uses RFC 6381 hvc1, and 4K AV1 is probed at Level 5.0.
const audioProbes = canCalls.filter((call) => String(call[0]).startsWith("audio/"));
assert.ok(audioProbes.length > 0);
for (const call of audioProbes) assert.equal(call.length, 2, `audio probe carried video args: ${call}`);
const videoProbeCodecs = canCalls.map((call) => call[1]).filter(Boolean);
assert.ok(videoProbeCodecs.includes("hvc1.2.4.L150.B0"));
assert.ok(!videoProbeCodecs.includes("hev1.2.6.L150.B0"));
assert.ok(videoProbeCodecs.includes("av01.0.12M.08"));
assert.ok(canCalls.some((call) => call[0] === "video/mp4" && call[1] === "vp09.00.41.08"));

loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_1/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-1", cast_token: "token-1", live: true,
  channel: { number: "101", name: "BBC One HD" }, profile: { id: 7, name: "Emma" },
} } });
const opening = hello();
assert.equal(opening[0].state, "opening");
assert.equal(opening[0].profile_id, 7);

listeners.playing();
const [playing] = hello();
assert.deepEqual({ ...playing }, { type: "state", playback_id: "lease-1", state: "playing", profile_id: 7, profile_name: "Emma", title: "101 · BBC One HD" });

loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_2/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-2", cast_token: "token-2", card: { title: "The Last of Us" }, profile: { name: "Sam" },
  progress: { profile_id: 3, record: {} },
} } });
listeners.playing();
const [vod] = hello();
assert.deepEqual({ ...vod }, { type: "state", playback_id: "lease-2", state: "playing", profile_id: 3, profile_name: "Sam", title: "The Last of Us" });

listeners.finished({ endedReason: "end" });
assert.deepEqual({ ...hello()[0] }, { type: "state", state: "idle" });

// Segment format is never forced: no hint leaves Cast to auto-detect, an
// explicit hint is respected in both directions.
const plain = loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_3/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-3", cast_token: "token-3", card: { title: "TS stream" }, profile: { name: "Sam" }, progress: { profile_id: 3, record: {} },
} } });
assert.equal(plain.media.hlsSegmentFormat, undefined);
assert.equal(plain.media.hlsVideoSegmentFormat, undefined);

const fmp4 = loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_4/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-4", cast_token: "token-4", card: { title: "fMP4 stream" }, profile: { name: "Sam" }, progress: { profile_id: 3, record: {} },
  hls_segment_format: "fmp4",
} } });
assert.equal(fmp4.media.hlsSegmentFormat, "fmp4");
assert.equal(fmp4.media.hlsVideoSegmentFormat, "fmp4");

const mpegts = loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_5/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-5", cast_token: "token-5", card: { title: "TS stream" }, profile: { name: "Sam" }, progress: { profile_id: 3, record: {} },
  hls_segment_format: "mpegts",
} } });
assert.equal(mpegts.media.hlsSegmentFormat, "ts");
assert.equal(mpegts.media.hlsVideoSegmentFormat, "ts");

// Reported progress is in movie time, not raw media time: the gateway seek
// offset must be added before posting so resume is not reset to ~0s.
loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_6/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-6", cast_token: "token-6", card: { title: "Resumed movie" }, profile: { name: "Sam" },
  progress: { profile_id: 3, record: {} }, timeline_offset_seconds: 120,
} } });
listeners.playing();
listeners.pause();
const progress = fetches
  .filter((entry) => entry.options && entry.options.method === "PUT" && entry.path === "/api/profiles/3/progress")
  .map((entry) => JSON.parse(entry.options.body))
  .pop();
assert.ok(progress, "progress PUT was not sent");
assert.equal(progress.record.position_millis, (600 + 120) * 1000);

console.log("PASS cast receiver hello state");
