"use strict";

const NAMESPACE = "urn:x-cast:org.viptv.cast";
const IDLE_CLOSE_MS = 5 * 60 * 1000;
const NOTICE_MS = 4000;
const PROGRESS_MS = 10000;
const HEIGHTS = [2160, 1440, 1080, 720];

const receiver = {
  context: null,
  player: null,
  facts: null,
  device: null,
  lease: null,
  idle: null,
  noticeTimer: null,
  channelTimer: null,
  fill: 0,
};

function byId(id) {
  return document.getElementById(id);
}

function text(value, limit) {
  return typeof value === "string" ? value.trim().slice(0, limit || 160) : "";
}

function profileId(value) {
  return Number.isSafeInteger(value) ? value : text(value, 64) || null;
}

function serverIdentity(value) {
  const address = text(value && value.address, 255);
  const id = text(value && value.id, 64);
  if (!address) return null;
  return id ? { address, id } : { address };
}

function readyLine(device) {
  return device ? `Ready to cast from ${device}` : "Ready to cast";
}

function castLine(profile, device) {
  const from = device ? `Cast from ${device}` : "Cast";
  return profile ? `${profile} · ${from}` : from;
}

function channelTitle(channel) {
  const number = text(channel.number, 12);
  const name = text(channel.name);
  return number ? `${number} · ${name}` : name;
}

function showReady(device) {
  hideNotices();
  byId("opening").hidden = true;
  byId("ready-line").textContent = readyLine(device);
  byId("ready").hidden = false;
  armIdle();
}

function setArt(root, logo, title) {
  for (const layer of root.querySelectorAll(".art-layer")) {
    const image = layer.querySelector(".art-logo");
    const label = layer.querySelector(".art-title");
    label.textContent = title;
    label.hidden = Boolean(logo);
    image.hidden = !logo;
    image.onerror = () => {
      image.hidden = true;
      label.hidden = false;
    };
    if (logo) image.src = logo;
    else image.removeAttribute("src");
  }
}

function showOpening(title, logo, line) {
  disarmIdle();
  hideNotices();
  receiver.fill = 0;
  setFill(0);
  setArt(byId("opening"), logo, title);
  byId("opening-line").textContent = line;
  byId("ready").hidden = true;
  byId("opening").hidden = false;
}

function setFill(fraction) {
  receiver.fill = Math.max(receiver.fill, Math.min(1, fraction));
  byId("opening-fill").style.setProperty("--fill", `${Math.round(receiver.fill * 100)}%`);
}

function showPlaying() {
  byId("ready").hidden = true;
  byId("opening").hidden = true;
}

function avatar(element, profile) {
  const url = text(profile.avatar_url, 2048);
  element.textContent = url ? "" : text(profile.name, 1).toUpperCase();
  element.style.backgroundImage = url.startsWith("/") ? `url("${url.replace(/["\\]/g, "")}")` : "";
}

function showNotice(profile, device, detail, live) {
  clearTimeout(receiver.noticeTimer);
  byId("live-badge").hidden = true;
  avatar(byId("toast-avatar"), profile);
  byId("toast-title").textContent = castLine(text(profile.name, 40), device);
  byId("toast-detail").textContent = detail;
  byId("toast").hidden = false;
  receiver.noticeTimer = setTimeout(() => {
    byId("toast").hidden = true;
    byId("live-badge").hidden = !live;
  }, NOTICE_MS);
}

function showChannelLine(channel, logo) {
  clearTimeout(receiver.channelTimer);
  const image = byId("channel-logo");
  image.hidden = !logo;
  image.onerror = () => {
    image.hidden = true;
  };
  if (logo) image.src = logo;
  byId("channel-name").textContent = channelTitle(channel);
  byId("channel-programme").textContent = text(channel.programme);
  byId("channel-line").hidden = false;
  receiver.channelTimer = setTimeout(() => {
    byId("channel-line").hidden = true;
  }, NOTICE_MS);
}

function hideNotices() {
  clearTimeout(receiver.noticeTimer);
  clearTimeout(receiver.channelTimer);
  byId("toast").hidden = true;
  byId("channel-line").hidden = true;
  byId("live-badge").hidden = true;
}

function armIdle() {
  disarmIdle();
  receiver.idle = setTimeout(() => {
    if (!receiver.lease && receiver.context) receiver.context.stop();
  }, IDLE_CLOSE_MS);
}

function disarmIdle() {
  clearTimeout(receiver.idle);
  receiver.idle = null;
}

function gatewayUrl(value) {
  try {
    const url = new URL(value);
    return (
      url.protocol === "https:" &&
      !url.username &&
      !url.password &&
      !url.search &&
      !url.hash &&
      /\/media\/[A-Za-z0-9_-]+\/[A-Za-z0-9_-]+\/[A-Za-z0-9._-]+$/.test(url.pathname)
    );
  } catch (_) {
    return false;
  }
}

function probe(context) {
  const can = (mime, codecs, height) => {
    try {
      if (!height) return context.canDisplayType(mime, codecs);
      return context.canDisplayType(mime, codecs, Math.ceil(height / 9) * 16, height, 30);
    } catch (_) {
      return false;
    }
  };
  const tallest = (mime, codecs) => HEIGHTS.find((height) => can(mime, codecs, height));
  const video = [];
  const add = (codec, mime, codecs, extra) => {
    const height = tallest(mime, codecs);
    if (height) video.push(Object.assign({ codec, max_height: height }, extra || {}));
  };
  add("h264", "video/mp4", "avc1.640033");
  if (!video.length) add("h264", "video/mp4", "avc1.42E01E");
  const hevc10 = "hvc1.2.4.L150.B0";
  const main10 = tallest("video/mp4", hevc10);
  if (main10) {
    const hdr = [];
    if (can('video/mp4; codecs="hvc1.2.4.L150.B0"; eotf=smpte2084')) hdr.push("hdr10");
    if (can('video/mp4; codecs="hvc1.2.4.L150.B0"; eotf=arib-std-b67')) hdr.push("hlg");
    if (can('video/mp4; codecs="dvhe.05.07"')) hdr.push("dolby_vision");
    video.push({ codec: "hevc", max_height: main10, ten_bit: true, hdr });
  } else {
    add("hevc", "video/mp4", "hev1.1.6.L150.B0");
  }
  add("vp9", "video/mp4", "vp09.00.41.08");
  add("av1", "video/mp4", "av01.0.12M.08");
  const audio = [
    ["aac", "audio/mp4", "mp4a.40.2"],
    ["mp3", "audio/mpeg", ""],
    ["opus", "audio/webm", "opus"],
    ["flac", "audio/flac", ""],
    ["ac3", "audio/mp4", "ac-3"],
    ["eac3", "audio/mp4", "ec-3"],
  ]
    .filter(([codec, mime, codecs]) => codec === "aac" || can(mime, codecs || undefined))
    .map(([codec]) => codec);
  return {
    kind: "cast_receiver",
    containers: ["hls_fmp4", "hls_ts", "mp4", "dash"],
    video,
    audio_codecs: audio,
    text_formats: ["webvtt", "ttml", "cea608", "cea708"],
  };
}

function facts() {
  if (!receiver.facts) receiver.facts = probe(receiver.context);
  return receiver.facts;
}

function send(message, senderId) {
  try {
    receiver.context.sendCustomMessage(NAMESPACE, senderId, message);
  } catch (_) {}
}

function api(lease, method, path, body, keepalive) {
  const headers = { Authorization: `Cast ${lease.token}` };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  return fetch(path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: "omit",
    cache: "no-store",
    keepalive: Boolean(keepalive),
  });
}

function scheduleHeartbeat(lease, seconds) {
  clearTimeout(lease.heartbeat);
  if (lease.closed) return;
  const delay = Math.min(Math.max(Number(seconds) || 20, 1), 300) * 1000;
  lease.heartbeat = setTimeout(() => heartbeat(lease), delay);
}

async function heartbeat(lease) {
  if (lease.closed) return;
  try {
    const response = await api(lease, "POST", `/api/playback/${lease.id}/heartbeat`);
    const value = response.ok ? await response.json() : null;
    if (!value || !["ready", "starting"].includes(value.status)) {
      return lost(lease, (value && value.error_code) || `http_${response.status}`);
    }
    if (value.delivery && typeof value.delivery.timeline_offset_seconds === "number" && Number.isFinite(value.delivery.timeline_offset_seconds)) {
      lease.timelineOffsetSeconds = value.delivery.timeline_offset_seconds;
    }
    scheduleHeartbeat(lease, value.renew_after_seconds);
  } catch (_) {
    scheduleHeartbeat(lease, 5);
  }
}

function lost(lease, code) {
  close(lease);
  if (receiver.lease !== lease) return;
  receiver.lease = null;
  send({ type: "lease_lost", playback_id: lease.id, error_code: code });
  receiver.player.stop();
  showReady(receiver.device);
}

function close(lease) {
  lease.closed = true;
  clearTimeout(lease.heartbeat);
  clearInterval(lease.progressTimer);
}

function release(lease, keepalive) {
  if (!lease || lease.released) return;
  lease.released = true;
  close(lease);
  api(lease, "DELETE", `/api/playback/${lease.id}`, undefined, keepalive).catch(() => {});
}

function reportProgress(lease, ended) {
  const progress = lease.progress;
  if (!progress || lease.live || lease.released) return;
  const position = receiver.player.getCurrentTimeSec();
  const duration = receiver.player.getDurationSec();
  if (!Number.isFinite(position) || !Number.isFinite(duration) || duration <= 0) return;
  const offset = Number(lease.timelineOffsetSeconds) || 0;
  const record = Object.assign({}, progress.record, {
    position_millis: Math.round((position + offset) * 1000),
    duration_millis: Math.round(duration * 1000),
    updated_at_millis: Date.now(),
  });
  api(lease, "PUT", `/api/profiles/${progress.profile_id}/progress`, {
    record,
    parent_identity: progress.parent_identity || null,
    ended: Boolean(ended),
  }).catch(() => {});
}

function castColor(value) {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  if (!/^#[0-9a-fA-F]+$/.test(trimmed)) return undefined;
  if (trimmed.length === 7) return `${trimmed}FF`.toUpperCase();
  if (trimmed.length === 9) {
    const hex = trimmed.slice(1).toUpperCase();
    return `#${hex.slice(2)}${hex.slice(0, 2)}`;
  }
  return undefined;
}

function textStyle(appearance) {
  if (!appearance || !cast.framework.messages.TextTrackStyle) return null;
  const style = new cast.framework.messages.TextTrackStyle();
  if (Number.isFinite(appearance.font_scale)) style.fontScale = Math.min(Math.max(appearance.font_scale, 0.5), 2);
  style.foregroundColor = castColor(appearance.text_color);
  const background = castColor(appearance.background_color);
  style.backgroundColor = background;
  const hasBox = background !== undefined && background.slice(7, 9) !== "00";
  const rawEdge = typeof appearance.edge_style === "string" ? appearance.edge_style.trim().toLowerCase() : "";
  const edge = rawEdge === "outline" || rawEdge === "shadow" || rawEdge === "none"
    ? rawEdge
    : hasBox ? "none" : "outline";
  const edges = cast.framework.messages.TextTrackEdgeType || {};
  style.edgeType = edge === "outline" ? edges.OUTLINE : edge === "shadow" ? edges.DROP_SHADOW : edges.NONE;
  if (edge !== "none") style.edgeColor = "#000000FF";
  // Cast TextTrackStyle has no vertical position field, so subtitle_lift is not drawn on the receiver.
  return style;
}

function beginLease(media, data) {
  const live = Boolean(data.live);
  const lease = {
    id: text(data.playback_id, 64),
    token: text(data.cast_token, 128),
    live,
    progress: live ? null : data.progress || null,
    artwork: data.artwork || {},
    card: data.card || {},
    channel: data.channel || {},
    profile: data.profile || {},
    server: serverIdentity(data.server),
    device: text(data.sender_name, 60) || receiver.device,
    subtitleAppearance: data.subtitle_appearance || null,
    timelineOffsetSeconds: Number(data.timeline_offset_seconds) || 0,
    heartbeat: null,
    progressTimer: null,
    started: false,
    closed: false,
    released: false,
  };
  const previous = receiver.lease;
  lease.previous = previous && previous.id !== lease.id ? previous : null;
  if (lease.device) receiver.device = lease.device;
  receiver.lease = lease;
  const title = live ? text(lease.channel.name) : text(lease.card.title);
  showOpening(title, lease.artwork.logo || "", text(data.opening_line));
  setFill(1 / 3);
  scheduleHeartbeat(lease, data.renew_after_seconds);
  return lease;
}

function started(lease) {
  if (lease.started) return;
  lease.started = true;
  setFill(1);
  showPlaying();
  api(lease, "POST", `/api/playback/${lease.id}/first-frame`, {})
    .then((response) => (response && response.ok ? response.json() : null))
    .then((value) => {
      if (value && typeof value.timeline_offset_seconds === "number" && Number.isFinite(value.timeline_offset_seconds)) {
        lease.timelineOffsetSeconds = value.timeline_offset_seconds;
      }
    })
    .catch(() => {});
  const switched = lease.previous;
  if (switched) {
    release(switched);
    lease.previous = null;
  }
  const style = textStyle(lease.subtitleAppearance);
  if (style) {
    try {
      receiver.player.getTextTracksManager().setTextTrackStyle(style);
    } catch (_) {}
  }
  const detail = lease.live ? channelTitle(lease.channel) : [text(lease.card.title), text(lease.card.subtitle)].filter(Boolean).join(" · ");
  showNotice(lease.profile, lease.device, detail, lease.live);
  if (lease.live && switched && switched.live) showChannelLine(lease.channel, lease.artwork.logo || "");
  if (lease.progress) lease.progressTimer = setInterval(() => reportProgress(lease, false), PROGRESS_MS);
  send({ type: "state", playback_id: lease.id, state: "playing" });
}

function leaseTitle(lease) {
  return lease.live ? channelTitle(lease.channel) : text(lease.card.title);
}

function playbackState(lease) {
  if (!lease) return { type: "state", state: "idle" };
  const state = {
    type: "state",
    playback_id: lease.id,
    state: lease.started ? "playing" : "opening",
    profile_id: profileId(lease.profile.id) || profileId(lease.progress && lease.progress.profile_id),
    profile_name: text(lease.profile.name, 40),
    title: leaseTitle(lease),
  };
  if (lease.server) state.server = lease.server;
  return state;
}

function finish(lease, ended) {
  if (!lease) return;
  if (ended) reportProgress(lease, true);
  release(lease);
  if (lease.previous) release(lease.previous);
  if (receiver.lease === lease) {
    receiver.lease = null;
    showReady(receiver.device);
  }
}

function start() {
  const framework = cast.framework;
  const context = framework.CastReceiverContext.getInstance();
  const player = context.getPlayerManager();
  receiver.context = context;
  receiver.player = player;
  const messages = framework.messages;
  const events = framework.events.EventType;

  context.addCustomMessageListener(NAMESPACE, (event) => {
    const message = event.data || {};
    if (message.type === "hello") {
      receiver.device = text(message.device, 60) || receiver.device;
      if (!receiver.lease) showReady(receiver.device);
    }
    if (message.type === "hello" || message.type === "get_facts") {
      send({ type: "facts", facts: facts() }, event.senderId);
    }
    if (message.type === "hello") send(playbackState(receiver.lease), event.senderId);
    if (message.type === "release" && receiver.lease && message.playback_id === receiver.lease.id) {
      player.stop();
    }
  });
  context.addEventListener(framework.system.EventType.SENDER_CONNECTED, (event) => {
    send({ type: "facts", facts: facts() }, event.senderId);
  });
  context.addEventListener(framework.system.EventType.SHUTDOWN, () => {
    const lease = receiver.lease;
    if (lease) {
      reportProgress(lease, false);
      release(lease, true);
      if (lease.previous) release(lease.previous, true);
    }
  });

  player.setMessageInterceptor(messages.MessageType.LOAD, (request) => {
    const media = request.media || {};
    const data = media.customData || request.customData || {};
    const url = media.contentUrl || media.contentId;
    if (!gatewayUrl(url) || !text(data.playback_id, 64) || !text(data.cast_token, 128)) {
      const error = new messages.ErrorData(messages.ErrorType.LOAD_FAILED);
      error.reason = messages.ErrorReason.INVALID_REQUEST;
      return error;
    }
    media.contentId = url;
    media.contentUrl = url;
    const hls = /\.m3u8$/i.test(new URL(url).pathname);
    media.contentType = hls ? "application/x-mpegurl" : "video/mp4";
    if (hls) {
      const hint = text(data.hls_segment_format || data.segment_format).toLowerCase();
      const deliveryFormat = text(data.format || data.delivery_format || data.container).toLowerCase();
      const mpegts =
        hint === "mpegts" ||
        hint === "ts" ||
        data.mpegts === true ||
        (!hint && (deliveryFormat.includes("mpegts") || deliveryFormat.includes("hls_ts")));
      if (mpegts) {
        if (messages.HlsSegmentFormat.TS) {
          media.hlsSegmentFormat = messages.HlsSegmentFormat.TS;
          if (messages.HlsVideoSegmentFormat.TS) media.hlsVideoSegmentFormat = messages.HlsVideoSegmentFormat.TS;
        }
      } else {
        media.hlsSegmentFormat = messages.HlsSegmentFormat.FMP4;
        media.hlsVideoSegmentFormat = messages.HlsVideoSegmentFormat.FMP4;
      }
    }
    if (data.live) media.streamType = messages.StreamType.LIVE;
    request.media = media;
    beginLease(media, data);
    return request;
  });

  player.addEventListener(events.PLAYER_LOAD_COMPLETE, () => {
    if (receiver.lease) setFill(2 / 3);
  });
  player.addEventListener(events.PLAYING, () => {
    if (receiver.lease) started(receiver.lease);
  });
  player.addEventListener(events.PAUSE, () => {
    if (receiver.lease) reportProgress(receiver.lease, false);
  });
  player.addEventListener(events.MEDIA_FINISHED, (event) => {
    const reasons = framework.events.EndedReason;
    if (event.endedReason === reasons.INTERRUPTED) return;
    finish(receiver.lease, event.endedReason === reasons.END_OF_STREAM);
  });
  player.addEventListener(events.ERROR, () => {
    const lease = receiver.lease;
    if (!lease) return;
    send({ type: "state", playback_id: lease.id, state: "failed" });
    finish(lease, false);
  });

  const options = new framework.CastReceiverOptions();
  options.customNamespaces = { [NAMESPACE]: framework.system.MessageType.JSON };
  options.disableIdleTimeout = true;
  options.skipPlayersLoad = false;
  context.start(options);
  showReady(null);
}

if (window.cast && window.cast.framework) start();
