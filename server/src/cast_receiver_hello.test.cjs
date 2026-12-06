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
let customListener = null;
let loadInterceptor = null;
const framework = {
  CastReceiverContext: {
    getInstance: () => ({
      getPlayerManager: () => player,
      addCustomMessageListener: (_, listener) => { customListener = listener; },
      addEventListener() {},
      sendCustomMessage: (_, senderId, message) => sent.push({ senderId, message }),
      canDisplayType: (mime, codecs) => mime === "video/mp4" && codecs === "avc1.640033",
      start() {},
      stop() {},
    }),
  },
  CastReceiverOptions: function () {},
  system: { EventType: { SENDER_CONNECTED: "connected", SHUTDOWN: "shutdown" }, MessageType: { JSON: "json" } },
  events: { EventType: { PLAYER_LOAD_COMPLETE: "loaded", PLAYING: "playing", PAUSE: "pause", MEDIA_FINISHED: "finished", ERROR: "error" }, EndedReason: { INTERRUPTED: "interrupted", END_OF_STREAM: "end" } },
  messages: { MessageType: { LOAD: "LOAD" }, HlsSegmentFormat: { FMP4: "fmp4" }, HlsVideoSegmentFormat: { FMP4: "fmp4" }, StreamType: { LIVE: "live" }, ErrorType: {}, ErrorReason: {}, ErrorData: function () {} },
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
  fetch: () => Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ status: "ready" }) }),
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
console.log("PASS cast receiver hello state");
