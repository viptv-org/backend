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
const fetchOverrides = new Map();
let scheduledHeartbeat = null;
let customListener = null;
let loadInterceptor = null;
const appliedStyles = [];
function TextTrackStyle() {
  this.fontScale = undefined;
  this.foregroundColor = undefined;
  this.backgroundColor = undefined;
  this.edgeType = undefined;
  this.edgeColor = undefined;
}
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
  messages: {
    TextTrackStyle: TextTrackStyle,
    TextTrackEdgeType: { NONE: "NONE", OUTLINE: "OUTLINE", DROP_SHADOW: "DROP_SHADOW" },
    MessageType: { LOAD: "LOAD" }, HlsSegmentFormat: { FMP4: "fmp4", TS: "ts" }, HlsVideoSegmentFormat: { FMP4: "fmp4", TS: "ts" },
    StreamType: { LIVE: "live" }, ErrorType: {}, ErrorReason: {}, ErrorData: function () {},
  },
};
const player = {
  setMessageInterceptor: (_, interceptor) => { loadInterceptor = interceptor; },
  addEventListener: (type, listener) => { listeners[type] = listener; },
  stop() {},
  getTextTracksManager: () => ({ setTextTrackStyle(style) { appliedStyles.push(style); } }),
  getCurrentTimeSec: () => 600,
  getDurationSec: () => 600,
};
const context = {
  cast: { framework },
  document: { getElementById: (id) => { if (!elements.has(id)) elements.set(id, element()); return elements.get(id); } },
  fetch: (path, options) => {
    fetches.push({ path, options });
    const payload = fetchOverrides.get(path) || { status: "ready" };
    return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve(payload) });
  },
  setTimeout: (fn) => { scheduledHeartbeat = fn; return 0; },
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

const answered = (data) => {
  loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_2/pgm_fixture/index.m3u8", customData: {
    playback_id: "lease-app", cast_token: "token-app", card: { title: "Harbour Lights" }, ...data,
  } } });
  listeners.playing();
  return JSON.parse(JSON.stringify(hello()[0]));
};
const fromApp = { type: "state", playback_id: "lease-app", state: "playing", profile_id: "1", profile_name: "Emma", title: "Harbour Lights" };
const emma = { profile: { id: "1", name: "Emma" }, progress: { profile_id: "1", record: {} } };
assert.deepEqual(answered(emma), fromApp);
assert.deepEqual(answered({ ...emma, profile: { name: "Emma" } }), fromApp);
assert.deepEqual(answered({ profile: { name: "Emma" } }), { ...fromApp, profile_id: null });
for (const server of [{ address: "watch.example", id: "home-1" }, { address: "watch.example" }]) {
  assert.deepEqual(answered({ ...emma, server }), { ...fromApp, server });
}
for (const server of [null, "watch.example", {}, { id: "home-1" }, { address: 7 }]) {
  assert.deepEqual(answered({ ...emma, server }), fromApp, JSON.stringify(server));
}
assert.deepEqual(answered({ ...emma, server: { address: "watch.example", id: 7, token: "secret" } }), { ...fromApp, server: { address: "watch.example" } });

listeners.finished({ endedReason: "end" });
assert.deepEqual({ ...hello()[0] }, { type: "state", state: "idle" });

const plain = loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_3/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-3", cast_token: "token-3", card: { title: "Default fMP4 stream" }, profile: { name: "Sam" }, progress: { profile_id: 3, record: {} },
} } });
assert.equal(plain.media.hlsSegmentFormat, "fmp4");
assert.equal(plain.media.hlsVideoSegmentFormat, "fmp4");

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

const explicitTs = loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_5b/pgm_fixture/index.m3u8", customData: {
  playback_id: "lease-5b", cast_token: "token-5b", live: true, channel: { number: "102", name: "News" }, profile: { name: "Sam" },
  hls_segment_format: "ts",
} } });
assert.equal(explicitTs.media.hlsSegmentFormat, "ts");
assert.equal(explicitTs.media.hlsVideoSegmentFormat, "ts");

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

let styleLease = 0;
function styledAppearance(appearance) {
  appliedStyles.length = 0;
  styleLease++;
  loadInterceptor({ media: { contentUrl: `https://gateway.example/base/media/viewer_style_${styleLease}/pgm_fixture/index.m3u8`, customData: {
    playback_id: `lease-style-${styleLease}`, cast_token: `token-style-${styleLease}`, card: { title: "Styled" }, profile: { name: "Sam" },
    ...(appearance === undefined ? {} : { subtitle_appearance: appearance }),
  } } });
  listeners.playing();
  return appliedStyles.at(-1);
}

const modern = styledAppearance({ font_scale: 1.25, text_color: "#FFE16B", background_color: "#BF000000", edge_style: "shadow", lift: 20 });
assert.equal(modern.fontScale, 1.25);
assert.equal(modern.foregroundColor, "#FFE16BFF");
assert.equal(modern.backgroundColor, "#000000BF");
assert.equal(modern.edgeType, "DROP_SHADOW");
assert.equal(modern.edgeColor, "#000000FF");
assert.ok(!("lift" in modern), "the receiver does not claim a position the Cast style cannot draw");

const modernOutline = styledAppearance({ text_color: "#7AE0EC", background_color: "#00000000", edge_style: "outline" });
assert.equal(modernOutline.foregroundColor, "#7AE0ECFF");
assert.equal(modernOutline.backgroundColor, "#00000000");
assert.equal(modernOutline.edgeType, "OUTLINE");
assert.equal(modernOutline.edgeColor, "#000000FF");

const modernNone = styledAppearance({ background_color: "#80000000", edge_style: "none" });
assert.equal(modernNone.backgroundColor, "#00000080");
assert.equal(modernNone.edgeType, "NONE");
assert.equal(modernNone.edgeColor, undefined);

const autoBox = styledAppearance({ background_color: "#80000000", edge_style: "auto" });
assert.equal(autoBox.backgroundColor, "#00000080");
assert.equal(autoBox.edgeType, "NONE");

const oldSenderOutline = styledAppearance({ font_scale: 1, text_color: "#FFFFFF", background_color: "#00000000" });
assert.equal(oldSenderOutline.fontScale, 1);
assert.equal(oldSenderOutline.foregroundColor, "#FFFFFFFF");
assert.equal(oldSenderOutline.backgroundColor, "#00000000");
assert.equal(oldSenderOutline.edgeType, "OUTLINE");
assert.equal(oldSenderOutline.edgeColor, "#000000FF");

const oldSenderBox = styledAppearance({ font_scale: 1, text_color: "#FFFFFF", background_color: "#000000" });
assert.equal(oldSenderBox.backgroundColor, "#000000FF");
assert.equal(oldSenderBox.edgeType, "NONE");
assert.equal(oldSenderBox.edgeColor, undefined);

const oldSenderDark = styledAppearance({ font_scale: 1, text_color: "#FFFFFF", background_color: "#BF000000" });
assert.equal(oldSenderDark.backgroundColor, "#000000BF");
assert.equal(oldSenderDark.edgeType, "NONE");

const oldSenderInvalid = styledAppearance({ font_scale: 1, text_color: "not-a-colour", background_color: "#12345", edge_style: "glow" });
assert.equal(oldSenderInvalid.foregroundColor, undefined);
assert.equal(oldSenderInvalid.backgroundColor, undefined);
assert.equal(oldSenderInvalid.edgeType, "OUTLINE");

const noAppearance = styledAppearance(undefined);
assert.equal(noAppearance, undefined);

(async () => {
  fetchOverrides.set("/api/playback/lease-7/first-frame", { ok: true, timeline_offset_seconds: 180 });
  fetchOverrides.set("/api/playback/lease-7/heartbeat", {
    status: "ready",
    renew_after_seconds: 20,
    delivery: { timeline_offset_seconds: 240 },
  });
  loadInterceptor({ media: { contentUrl: "https://gateway.example/base/media/viewer_7/pgm_fixture/index.m3u8", customData: {
    playback_id: "lease-7", cast_token: "token-7", card: { title: "Server offset movie" }, profile: { name: "Sam" },
    progress: { profile_id: 3, record: {} },
  } } });
  const runHeartbeat = scheduledHeartbeat;
  listeners.playing();
  await new Promise((resolve) => setImmediate(resolve));
  listeners.pause();
  const fromFirstFrame = fetches
    .filter((entry) => entry.options && entry.options.method === "PUT" && entry.path === "/api/profiles/3/progress")
    .map((entry) => JSON.parse(entry.options.body))
    .pop();
  assert.equal(fromFirstFrame.record.position_millis, (600 + 180) * 1000);

  await runHeartbeat();
  listeners.pause();
  const fromHeartbeat = fetches
    .filter((entry) => entry.options && entry.options.method === "PUT" && entry.path === "/api/profiles/3/progress")
    .map((entry) => JSON.parse(entry.options.body))
    .pop();
  assert.equal(fromHeartbeat.record.position_millis, (600 + 240) * 1000);

  console.log("PASS cast receiver hello state");
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
