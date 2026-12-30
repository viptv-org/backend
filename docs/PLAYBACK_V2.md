# Playback v2 control contract

Status: implemented with reviewed client migration candidates; not deployed.
The isolated cleanup candidate removes embedded execution; the retired routes'
`client_update_required` stubs were removed after the 2026-10-09 cutover. Its production binary does not link the
old engine or relay media. Runtime cutover/offline retirement still require
separate review.

## Start and lifecycle

POST /api/playback takes a backend-issued stream_id and a stable request_id:

```json
{
  "request_id": "client-generated-request-id",
  "stream_id": "backend-issued-source-id",
  "client": {
    "platform": "roku",
    "can_play_direct": false,
    "max_width": 3840,
    "max_height": 2160,
    "video_codecs": ["h264", "hevc"],
    "audio_codecs": ["aac"]
  },
  "position": 0,
  "force_gateway": false,
  "audio_track": null,
  "subtitle_track": null
}
```

Platforms: android, android_tv, desktop, web, tizen, webos, roku, vizio. Capability
dimensions describe real decoder limits, not screen layout or a user quality cap.
Codec lists use canonical families, not MIME codec strings. Track indices are
absolute input indices. Live playback starts at zero.

Optional `conversion` is `auto` (default), `audio`, `video`, or `audio_video`.
Non-`auto` conversion and absolute track indices select managed playback on
supported clients. Desktop playback returns `invalid_playback_request` for
non-`auto` conversion, non-null track indices or `force_gateway: true`. The
desktop decoder discovers and selects its own tracks. `audio_language`,
`preferred_audio_language`, `preferred_subtitle_language` and `subtitles_off`
travel to gateway planning or direct-delivery preferences. Language tags allow
up to 35 ASCII alphanumeric or hyphen characters. A subtitle index or preference
conflicts with `subtitles_off`. Changes to these choices require a new request ID.

New admissions snapshot the authenticated selected profile's stored audio and
enabled subtitle languages, unless explicitly overridden. Subtitle-off and an
explicit subtitle track suppress default subtitle-language injection. Preference
reads revalidate the resource lease and execute off the async runtime thread.
The caller's original body determines idempotency: changing saved preferences
does not alter an admitted session or make its retry conflict. A new request ID
uses the new defaults. Historical quality values remain archived in private
storage/export/backup but are absent from active preferences. A quality-only
write refuses the retired control; no cap replaces actual decoder dimensions.
Router fixtures verify direct
metadata, gateway forwarding, overrides, subtitle-off and stable retries. This
does not establish actual device track qualification.

The initial 202 response includes the backend playback id, status, expires_at
and renewal interval. Poll GET /api/playback/:id until ready or terminal.
When ready, `delivery.kind` is `direct`, `gateway` or `native_torrent`. Direct
delivery includes the authorized source URL and required headers. A ready,
source-bound desktop direct lease exposes `actions.tracks` for local discovery
before the decoder has reported track lists. Gateway delivery uses a viewer URL
under the registered gateway origin and path prefix. The backend keeps the
integration credentials. Native torrent delivery carries a negotiated grant.

An eligible ready on-demand delivery can include `timing_release`, a 64-character
lowercase hex identifier scoped to the account, profile, supplier and authorized
input. Media that changes at the same input address can retain this identifier.

POST /api/playback/:id/heartbeat renews the viewer. Direct/gateway clients may
send no body, `{}` or `{"buffering":{...}}`; native torrent heartbeat sends no
body or `{"buffering":{...}}`. Any other top-level field is refused and bodies
are capped at 2 KiB. `buffering` holds optional stats for the window since the
previous heartbeat. Ordinary direct/gateway stats go to the "Playback lease state" log line:
`rebuffer_count` (integer, ≤ 10000), `rebuffer_ms` (integer, ≤ 3600000),
`buffered_ahead_seconds` (number, 0–86400), `throughput_kbps` (integer,
≤ 10000000), `source_bitrate_kbps` (integer, ≤ 1000000), `video_decoder` and
`audio_decoder` (≤ 64 chars of letters, digits, `.`, `_`, `-`, space) and
`dropped_frames` (integer, ≤ 10000000). Unknown, mistyped or out-of-range stats
are dropped without failing the heartbeat. Native heartbeats before readiness
retain bounded buffering counters without decoder or exception text. Ready native
heartbeats report known platform and bundled FFmpeg decoders as fixed codec
categories, once per category per playback. Unknown or absent decoders are
unreported. The audio observation has no playback or request trace identifiers
in stdout or OpenTelemetry. Decoder reports do not confirm audible output.
Never send URLs or file names. DELETE releases only that viewer. Status reads do
not renew. Use a 20-second heartbeat and respect the
returned expiry. Resuming after backgrounding should renew/validate before
trusting a cached URL. Terminal responses include an actionable error and stable
error_code; no provider diagnostics, credentials or gateway error text are echoed.

POST /api/playback-failures records one client-declared playback failure and
answers 204. It needs a profile session (403 `profile_required` otherwise). The
body is a closed JSON object of at most 1 KiB: `cause` (`renderer`,
`undecodable`, `stall`, `start_timeout` or `open_failed`), `first_frame`
(boolean), and optional `operation` (≤ 64 letters, digits, `_`, `.`, `-`),
`status` (HTTP status 100–599), `position_ms` (integer, ≤ 31 days) and
`playback_id` (≤ 128 letters, digits, `_`, `.`, `-`, `:`). Anything else is 400
`invalid_playback_failure`. Each accepted report writes one WARN "Playback
failure reported" line with account and profile tags, the fields above and the
`session_tag` of `playback_id` when that playback belongs to the calling
session; the raw id is never logged. Each session may log 30 reports a minute;
further reports still answer 204 and are dropped.

Gateway answers keep their own classification instead of a gateway-connectivity
failure: `playback_starting` while a viewer is not ready yet (retryable, never
terminal), `caption_invalid` and `caption_capacity` for a subtitle the gateway
rejected or has no room for, `gateway_worker_unavailable` for a lost torrent
worker, `gateway_not_ready` while the gateway is not admitting, and
`playback_expired` when the media behind a ready viewer is gone. Codes the
backend does not know are classified by HTTP status, never echoed.

The same request ID/body within the same account/profile/session reuses its
playback ID. A changed body conflicts. Released/failed/expired requests do not
restart implicitly; an intentional retry needs a new request ID. Startup is
bounded to 45 seconds including gateway selection, and gateway create calls are
separated from lifecycle-control concurrency so starts do not monopolize renewal.

## Prepared delivery

POST /api/playback with `"prepare": true` resolves a stream without starting
it, so a client can line up the next episode while the current one still plays.
The body is a normal start body and the answer is `201` with status `prepared`,
`delivery: null`, `expires_at`, `renew_after_seconds` and a plan:

```json
{"id": "backend-playback-id", "status": "prepared", "delivery": null,
 "live": false, "plan": {"kind": "gateway", "position": 0.0, "live": false},
 "expires_at": 1762000000, "renew_after_seconds": 20}
```

`plan.kind` is `direct`, `gateway` or `native_torrent`; `plan.position` is the
position the start would use, so a resume is already applied. A preparation does
no upstream work: it opens no gateway session, takes no provider connection,
probes no direct URL and registers no viewer. The plan is therefore advisory and
`delivery` after promotion is the authoritative answer.

A prepared playback lives on the ordinary 60-second lease, renewed by the same
heartbeat, and is released by the same DELETE. Keep it alive with a 20-second
heartbeat while the current episode plays. A session may hold four preparations
at once; more answers `playback_capacity`.

POST /api/playback/:id/promote adopts it. The optional body
`{"replaces": "<playing playback id>"}` releases that playback first, including
its gateway viewer and its provider connection, and only then runs the start, so
the two deliveries never hold one upstream input at once. Without `replaces` the
promotion behaves like an ordinary start and can fail with
`provider_connection_limit` while the outgoing stream is still playing. The
answer is the usual `202` starting; poll the same id until ready. Promotion
reuses the source resolved at preparation, so no discovery, ranking or
stream_id rotation happens at handoff. Promoting a released, expired or failed
preparation answers its terminal response and touches nothing else; promoting a
started one is idempotent and returns its current state.

## Download admission

POST /api/playback with `"purpose": "download"` gives a device a delivery it can
save to storage. `purpose` defaults to `"playback"`; any other value is
`invalid_playback_request`. The body is otherwise a normal start body; `prepare`,
`resume`, `replace_source`, a non-zero `position` and the decoder-start route are
`invalid_playback_request`. Profile preferences are not applied.

The answer is `200` and final; there is no id, lease, heartbeat or DELETE:

```json
{"purpose": "download", "status": "ready",
 "delivery": {"kind": "direct", "url": "https://...", "headers": {},
  "format": "original", "size": 7340032000, "expires_at": null}}
```

`size` is the full byte length when the source reports it, else null.
`expires_at` is the URL's expiry in Unix seconds when known, else null; on
expiry, discover the source again and resume with a Range request.
`required_audio_index` is present when the source has one. A torrent source on a
session that negotiated the version 2 runtime answers
`{"kind": "native_torrent", "format": "original", "size", "expires_at": null,
"grant"}`, where `grant` is the playback `native_torrent` grant: start the
runtime with it before `grant.expires_at`; it is never renewed.

Only direct delivery is admitted. A live channel, a source or device that needs
the gateway (Roku, Vizio, `can_play_direct: false`, `force_gateway`, a
conversion or track choice, a torrent without the negotiated runtime) or a URL
the direct probe can't reach answers `406 download_unsupported`. Source grants,
profile and session fences and provider connection limits are checked as for
playback. Each profile may make 60 download requests per hour, refused ones
included; more answer `429 download_rate_limited`. Download admission writes no Continue Watching,
viewing, progress or scrobble state and logs one `Download admission accepted`
line with session and profile tags and the delivery kind.

## Authorization and routing

Sources must have been issued by backend discovery for the exact caller scope.
Provider ownership, addon ownership, enabled scopes and configuration fingerprints
are rechecked at use and during the lease. Unassigned legacy providers are not
playable via v2. Arbitrary source URLs are not accepted in playback requests.
Retired WARP/embedded-egress headers fail explicitly instead of being forwarded
or silently bypassed; migrate the source's routing configuration first.

Ordinary desktop playback uses authorized direct delivery or a negotiated
native torrent grant. Source grants, egress checks, required audio index
support, profile policy and provider connection limits still apply. Desktop
codec and display adaptation happen in the local decoder. A missing local
route returns `delivery_unsupported` or `source_format_unsupported`.

Roku and Vizio playback require an authorized gateway. On Roku, release hints
and container probes lack the selected-track and decoder evidence needed for
automatic direct playback. A gateway advertising `stereo_aac` receives
`output.audio_policy = "stereo_aac"` along with the client's decoder and
receiver facts. It can serve an inspected original MP4 for headerless VOD when
the client and gateway advertise support. Playlist URLs and sources with custom
headers use HLS. The gateway copies compatible video and encodes stereo AAC
as needed. An older gateway receives HLS with AAC as its
only audio codec and `conversion` set to `audio`, or `audio_video` if the
request also requires video conversion. Explicit track indices, language and
position continue to apply to both gateway variants.

Android TV plays the original first. This covers `android_tv` and the older
`android` platform sent with an `android-tv/` client header. The server knows a
source only by its labels: the release name and what the add-on declares, not
the file's tracks.

- The labels name the video codec, the resolution and the audio, and the client
  lists and decodes all of it: delivery is `direct` and no gateway is contacted.
- A label is missing: a gateway inspects the source first. Without a gateway that
  is reachable, usable and has room, delivery is `direct`. Any other failure
  after a session was requested is final, because the gateway may hold the
  provider connection or have judged the source.
- The labels name any audio codec, or a video codec, resolution or dynamic range,
  that the client cannot decode: a gateway is required. So it is for an explicit
  conversion or track, `force_gateway` and torrents without a native grant.

Labels don't prove that the TV can play the file. Only the player sees the real
tracks of a `direct` source, and a wrong label can still give a picture without
sound. Whenever a gateway serves Android TV, it gets the same audio policy and
receiver facts as above.

Other direct-capable clients use direct delivery when the source and request
qualify. Browser and webOS HTML direct delivery requires HTTPS and empty
upstream headers. HTTP IPTV remains supported for native delivery and gateway
input. A device or source that requires a gateway receives `gateway_required`
when none is configured. Casting uses a separate cast receiver request.

For managed playback, a currently authorized active session for the same account
and source establishes gateway affinity. That precedes priority/capacity ranking.
Otherwise healthy permitted gateways are checked in priority order with bounded
parallelism and an eight-second selection deadline. Capacity hints are advisory;
the gateway remains authoritative at admission. No unauthorized/family fallback
or cross-gateway session migration is performed.

Account/profile/session, source changes and gateway grants/revisions are checked
again after startup and on renewal. A background reaper expires inactive leases
and releases revoked managed viewers. Cancellation during startup suppresses late
publication and releases the gateway viewer once its ID is known. If a network
failure prevents release, the independent gateway lease remains the final bound.
Direct URLs already disclosed to a device cannot be remotely erased; clients
must stop native playback when their control authorization is lost.

## Skip segments

GET /api/playback/:id/segments answers the playing episode's opening, recap
and credits intervals in milliseconds on the original media timeline:

```json
{
  "segments": [
    {"kind": "recap", "start_ms": 0, "end_ms": 30000},
    {"kind": "intro", "start_ms": 310571, "end_ms": 400571},
    {"kind": "credits", "start_ms": 1290000, "end_ms": 1380000}
  ]
}
```

`kind` is `intro`, `recap` or `credits`; at most one of each is returned. Credits
that a source gives no end run to the end of the episode and carry
`"open_ended": true`, which is left out otherwise. Their `end_ms` is the playing
file's length when the delivery names one after `start_ms`, else ten minutes
after `start_ms`, which can lie past the end of the file. An intro or recap
without an end is dropped.

The array is empty when every source that was asked doesn't know the episode, when
no source is on or has an id to ask with, or when the item is not a series episode.
An empty answer is final. An answer takes at most 7 seconds and leaves out a source
that failed or is still busy by then. When nothing was found and something was left
out, the answer is `503 segments_unfinished`: ask again after a pause. Left out also
means an id or episode number that a source needs and that the id mapping or the
release layout could not give in time. None of these answers blocks playback. The
route reads the playback's own item and follows the existing playback authorization,
lease and error contract; live playback answers with no segments.

POST /api/segments answers the same shape for a title played without a playback
session, such as a downloaded file. The body is `{"card": <Card>}`, the card the
client plays, capped at 64 KiB with no other fields; external ids must be short
tokens of letters, digits and `_ - . :`. It needs a profile session (401
without a session, 403 without a profile), allows 600 lookups per profile per
hour (`429 segments_rate_limited`), and answers `400 invalid_segments_request`
for a malformed body. Lookups, caches and the rules for empty and unfinished
answers are the playback route's, so a client keeps the times it has stored when
the answer is not a 200.

POST /api/resume answers the session profile's saved position for one card
without starting playback, for a downloaded file that plays before the next
history sync. The body is `{"card": <Card>}`. It returns
`{"position_seconds": <number>, "reason": <string>, "saved_at_millis": <number|null>}`
with the same lookup, completion rule and reason codes as playback start:
`found`, `not_resumable`, `key_mismatch` or `no_record`. `saved_at_millis` is when
the found record was last played, finished or corrected, so a client can keep a
newer place of its own when the answer is `not_resumable`. It needs a profile
session (401 without a session, 403 without a profile), allows 120 lookups per
profile per hour (`429 resume_rate_limited`), and never logs ids or titles.

The server always returns the segments it knows: the profile's "Skip intros and
recaps" preference is applied by the client, which also uses `credits.start_ms`
to time the next-episode panel. Segments come from four upstream sources,
queried most-specific first and merged so the first confident answer per kind
wins: AniSkip (MAL release number), Anime Skip (AniList id and release number),
TheIntroDB (TVDB/TMDB/IMDb + season and episode) and SkipDB (IMDb + season and
episode). Open-ended credits give way to a later source that knows their end.
A row that can't be right gives way to the next one: a start below 0, credits
that start in the first 60 % of the episode, and an intro or recap that starts in
its last third. The length is the playing file's when the delivery names one, else
the longest that AniSkip states or any row reaches; an intro or recap is judged
only when a file or AniSkip states it. SkipDB's data is ODbL 1.0: an app that shows
it credits SkipDB, and the server keeps it only in the answer cache.
Cached answers live 24 hours on a hit and one hour on no data; TheIntroDB's 500
for an episode outside its own numbering counts as no data. A failure is
remembered for 40 seconds and stays a failure, not an empty answer; the pause is
shorter than the 45 seconds an app waits before its last try. Each source spaces
its upstream requests to a deployment-bound rate cap. Each source is off unless
the operator sets
`VIPTV_ANISKIP=1`, `VIPTV_ANIMESKIP=1`, `VIPTV_THEINTRODB=1` or
`VIPTV_SKIPDB=1`; the `_BASE` spelling of each (`VIPTV_ANISKIP_BASE`,
`VIPTV_ANIMESKIP_BASE`, `VIPTV_THEINTRODB_BASE`, `VIPTV_SKIPDB_BASE`)
overrides that source's upstream origin for testing. Anime Skip is a GraphQL
endpoint that only answers with an `X-Client-ID`; `VIPTV_ANIMESKIP_CLIENT_ID`
sets it and defaults to the shared public client id the project publishes, which
is limited to 60 requests per minute, so a deployment should register its own.
It finds shows by the start of an id, so only a show whose AniList link names the
exact id is used; up to three such shows are asked in the service's order until
one has the episode, and a miss is cached like any other answer. An episode that
it files under another season counts only when its absolute number is the
release's episode number.
Its timestamps mark only where a section starts, so an interval ends at the next
timestamp, spans longer than ten minutes are dropped rather than guessed, credits
with no later timestamp are open-ended, and its mixed and preview markers
contribute nothing. A
release that carries only a MAL, AniDB, AniList or Kitsu id is resolved to its
TVDB, TMDB and IMDb ids through a pinned, daily-refreshed Fribb anime-lists
mapping (`VIPTV_FRIBB_BASE` overrides the origin), so the TVDB- and IMDb-keyed
sources can answer it. The mapping downloads in the background: a request waits
at most 3 seconds for the first copy, an old copy answers until the next one has
arrived, and a failed download is tried again after 15 seconds. Episode numbering
comes from the resolved release layout. For a show opened without an anime id
whose release has no episode list, it comes from the season and episode offset in
that mapping. An episode whose mapping is missing or ambiguous has no release
number, so AniSkip isn't asked.

## Evidence and limitations

Native torrent admission is enabled by default for every authenticated supported
Android and Android TV client. There is no operator enable setting or account or
paired-family allowlist. Clients must still negotiate v1, advertise the closed
native capability, and provide an authorized exact VOD source with explicit file
selection. Account/profile/session, source ownership and current configuration
proofs are revalidated on admission, poll and renewal. At most two active native
grants are admitted per authenticated session: outgoing playback and one prepared
candidate. Releasing or expiring a grant frees that session's capacity. Explicit
server-side conversion and unsupported clients retain authorized gateway delivery.

Default admission does not establish hardware, public-peer or distribution
qualification. Unconditional two-second settlement under stalled OS IO remains
unproven; failed settlement retains work/cache reservations and sticky quarantine.
Owned-private media evidence does not qualify sustained public-peer egress or
human audio/remote acceptance. Preserve data, sign-in and origin during development
activation. A service restart loses in-memory grants but preserves request
idempotency and cancellation tombstones; client rollback must stop/join owned
native work without discarding failed-settlement accounting.

Router fixtures verify direct playback without an embedded worker; mandatory
gateway policy; no private-gateway fallback; capacity selection and affinity;
independent release/renewal; source mutation; safe remote failures; same-origin
media URL projection; and cancellation while the gateway is still starting.

The opt-in isolated_backend_gateway_real_media_lifecycle test runs only inside
a disposable Docker container with network none. It asserts no interface other
than loopback exists, then adds a public-classified fixture address solely inside
that namespace. No public/production network or production egress exception is
used. With the real gateway executable and FFmpeg, it verifies HLS/segment bytes
come from the gateway, heartbeat succeeds, and stop denies media. NET_ADMIN is needed only for that isolated fixture,
not production operation. Public HTTPS ingress and browser/device rendering are
not covered by this fixture.

Account-owned discovery, bounded live catalogs and explicit ownership/provider/
addon encryption tools are implemented and fixture-tested. The KMP app is the
only supported client; its unit/browser fixtures do not establish provider or
physical-decoder integration.

Remaining: coordinated merges/builds and downtime approval; production backup/
ownership/encryption/retirement/recovery; operator private-network exceptions;
bulk key rotation; public TLS/redirect checks; physical background/foreground,
4K/audio/subtitles and failure/restart/stress cases; full multi-output/input
accounting. Root's isolated media evidence applies to its recorded source
revision, not automatically this cleanup candidate. No production approval.
