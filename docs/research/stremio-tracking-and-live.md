# Stremio tracking add-ons and live TV (Native EPG)

Research into two recent additions to the Stremio add-on protocol, what they would
take to support in VIPTV, and drafts of the build issues.

Sources are the Stremio repositories, read at these revisions:
[stremio-addon-sdk `32fc0d6`](https://github.com/Stremio/stremio-addon-sdk/tree/32fc0d6612),
[stremio-core `feff147`](https://github.com/Stremio/stremio-core/tree/feff147bc1),
[stremio-web `2440441`](https://github.com/Stremio/stremio-web/tree/24404416c8) and
[stremio-community/stremio-addon-sdk `aa778e9`](https://github.com/stremio-community/stremio-addon-sdk/tree/aa778e9b82).
The [release post on Reddit](https://www.reddit.com/r/Stremio/comments/1xvaznx/new_addon_type_tracking_addons_release/)
blocks automated fetches, so it was not read. The
[Stremio blog announcement](https://blog.stremio.com/new-addon-type-tracking-addons/)
and the code above cover the same release.

## 1. Tracking add-ons

### What they are

A tracking add-on is an ordinary add-on that declares the `player` and/or
`library` resource. The client sends it the user's playback and library actions as
fire-and-forget resource requests. There is no new manifest type and no Stremio-run
OAuth: the add-on authenticates the user itself, usually through its configure page,
and the credentials end up in the add-on's transport URL (the normal
[user data](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/docs/api/responses/manifest.md#user-data) mechanism).
The blog says the type works on every Stremio platform.

### Manifest

```json
{
  "id": "org.example.tracker",
  "version": "1.0.0",
  "name": "Example tracker",
  "resources": [
    { "name": "player",  "types": ["movie", "series"], "idPrefixes": ["tt"] },
    { "name": "library", "types": ["movie", "series"], "idPrefixes": ["tt"] }
  ],
  "types": ["movie", "series"],
  "catalogs": [],
  "behaviorHints": { "configurable": true, "configurationRequired": true }
}
```

`player` and `library` are listed in
[manifest.md](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/docs/api/responses/manifest.md)
as resources. Per-resource `types` and `idPrefixes` decide which items an add-on
hears about: core plans these requests with `AggrRequest::AllOfResource`, so every
installed add-on whose manifest supports the path gets the event
([addon_events.rs](https://github.com/Stremio/stremio-core/blob/feff147bc1/src/models/common/addon_events.rs)).

### Player events

`GET {base}/player/{type}/{videoId}/action={a}&currentTime={ms}&duration={ms}.json`
([definePlayerHandler](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/docs/api/requests/definePlayerHandler.md))

| Field | Meaning |
|---|---|
| `type` | the stream request's type: `movie`, `series`, `channel`, `tv` |
| `id` | the video ID: the meta ID for movies, `tt0898266:9:17` for Cinemeta episodes |
| `action` | `start` (started or resumed), `pause`, `stop` (player closed, video changed or ended) |
| `currentTime`, `duration` | milliseconds, as strings |

When core sends them ([player.rs](https://github.com/Stremio/stremio-core/blob/feff147bc1/src/models/player.rs)):

- `start` on every unpause, including the first play.
- `pause` on pause, once playback has started.
- A seek re-sends the current state (`start` or `pause`) with the new position.
- `stop` when the player unloads or switches video, unless the video already ended.

There is no periodic heartbeat. An add-on that wants "watched at 80 %" works it out
from the `stop` (or last `pause`) position and duration.

### Library events

`GET {base}/library/{type}/{metaId}/action={a}[&videoId={ids}].json`
([defineLibraryHandler](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/docs/api/requests/defineLibraryHandler.md))

| `action` | Sent when |
|---|---|
| `libraryAdd`, `libraryRemove` | the user adds or removes a title from the library |
| `watched`, `unwatched` | the user marks a title, or specific videos, watched or unwatched |

`videoId` is a comma-separated list of video IDs when specific episodes were marked;
without it, the whole item was marked. Core sends only videos whose state changed,
in batches of at most 100 (`LIBRARY_EVENT_VIDEOS_COUNT`).

### Response, caching and delivery

The response is `{ "success": bool }`, and Stremio ignores it
([event response](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/docs/api/responses/event_response.md)).
Requests are plain `GET`s through the normal add-on transport, so a cached response
would swallow a repeat event: the community SDK answers these routes with
`Cache-Control: no-store`
([changelog](https://github.com/stremio-community/stremio-addon-sdk/blob/aa778e9b82/packages/sdk/CHANGELOG.md),
[README](https://github.com/stremio-community/stremio-addon-sdk/blob/aa778e9b82/packages/sdk/README.md#tracking-addons)).
Nothing is retried or queued: a failed request is lost.

### Consent

Installing or upgrading to an add-on that declares `player` or `library` shows an
"Allow watch activity" checkbox, and Install stays disabled until it is ticked
([receivesWatchActivity.js](https://github.com/Stremio/stremio-web/blob/24404416c8/src/components/AddonDetailsModal/receivesWatchActivity.js),
[AddonDetailsModal.js](https://github.com/Stremio/stremio-web/blob/24404416c8/src/components/AddonDetailsModal/AddonDetailsModal.js)).
The blog explains this as a privacy-policy requirement: each tracking add-on needs
its own approval. Consent lives only in the client UI. The protocol has no consent
field, and nothing stops a client from sending events without asking.

### Relation to Trakt and Simkl scrobbling

- The events are a coarse copy of the Trakt/Simkl scrobble model: `start`/`pause`/
  `stop` with a position maps to `/scrobble/start|pause|stop`, and `watched` with
  `videoId` maps to `/sync/history`. Identity is whatever the item's add-on used
  (`tt…`, `tt…:S:E`, `kitsu:…`), so the tracking add-on does the mapping to the
  service.
- Stremio's own Trakt integration installs a hosted add-on from
  `https://www.strem.io/trakt/addon/{uid}/manifest.json`
  ([update_trakt_addon.rs](https://github.com/Stremio/stremio-core/blob/feff147bc1/src/models/ctx/update_trakt_addon.rs)).
  It is bound to a Stremio account ID and is not a public integration.
- Older community trackers such as
  [SyncriBullet](https://github.com/aliyss/syncribullet) (Simkl, AniList, Kitsu,
  MDBList) guess at watching from `stream`/`subtitles` requests. Listings like
  [stremio-addons.net's tracking category](https://stremio-addons.net/addons?categories=tracking)
  and [Watchario](https://stremio-addons.net/addons/watchario) advertise support for
  the new events.

## 2. Live TV in the add-on protocol (Native EPG)

Specified in [docs/epg.md](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/docs/epg.md)
and implemented in core's
[live_tv_guide.rs](https://github.com/Stremio/stremio-core/blob/feff147bc1/src/models/live_tv_guide.rs),
[live_tv_continue_watching.rs](https://github.com/Stremio/stremio-core/blob/feff147bc1/src/models/live_tv_continue_watching.rs)
and `VideoEpgInfo` in
[meta_item.rs](https://github.com/Stremio/stremio-core/blob/feff147bc1/src/types/resource/meta_item.rs).

### Types

[Content types](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/docs/api/responses/content.types.md):
`tv` is a live channel whose streams have no duration. `channel` is a
YouTube-style channel of uploaded videos and is not live TV. Core treats an item as
live when `behaviorHints.isLive` is set or its type is `tv`.

### No new resource

The guide reuses `catalog`, `meta` and `stream`. An add-on opts in with:

1. `manifest.behaviorHints.epgProvider: true`, only when it has real start/end times.
2. A `tv` catalog that declares a `date` extra (keep it optional). That catalog is
   the guide catalog.
3. Channel metas of type `tv`, with programmes in `meta.videos`.
4. Streams addressed by channel ID.

### Requests

| Request | Response |
|---|---|
| `GET /catalog/tv/{catalog}.json` (optional `skip`) | `{metas}`: channel previews (`posterShape: "square"`, `behaviorHints.isLive`) |
| `GET /catalog/tv/{catalog}/date=YYYY-MM-DD.json` (UTC day, optional `skip`) | `{metasDetailed}`: full channel metas whose `videos` overlap that UTC day |
| `GET /meta/tv/{channelId}.json` | channel details and a schedule refresh |
| `GET /stream/tv/{channelId}.json` | live streams for the channel, never per programme |

- The client turns the local day into a UTC window and requests each UTC date that
  overlaps it.
- It keeps paging with `skip` until a page comes back empty: a short page does not
  end paging. Discover pages are 100 channels.

### Programme fields

A video is a programme when it has both `startTime` and `endTime` and the end is
later than the start.

| Field | Notes |
|---|---|
| `id`, `title`, `released` | required; ID such as `{channelId}:epg:{startTime}` |
| `startTime`, `endTime` | ISO 8601, required for the guide |
| `overview`, `thumbnail`, `background` | synopsis, small image, wide backdrop |
| `imdbId` | the series the programme belongs to; Stremio shows its banner |
| `runtime`, `releaseInfo`, `genres`, `cast`, `directors`, `links` | display metadata |
| `ratings` | `[{value, system?, icon?}]`, such as `{value:"PG", system:"TVPG"}` |

Also on programme channels:

- `meta.behaviorHints.hasScheduledVideos: true` marks the videos as a guide.
- `defaultVideoId` must not point at a programme.
- Gaps are allowed, and playback does not move on when a programme ends.

### Freshness

The suggested cache headers are `cacheMaxAge` 300, `staleRevalidate` 1800 and
`staleError` 604800. The client re-reads an open grid every 15 minutes, and channel
meta every 15 minutes, or every minute once the last programme has ended or after
a failed request. Core also keeps a live "continue watching" row of recently
watched channels. It reads the channel meta from the add-on that served it, falling
back to any `epgProvider` add-on.

A worked example is
[examples/epg-livetv.js](https://github.com/Stremio/stremio-addon-sdk/blob/32fc0d6612/examples/epg-livetv.js).
The community SDK supports all of these fields as well.

## 3. Fit with VIPTV

### What VIPTV has

- **Add-ons.** The server install path (`server/src/addon.rs`) accepts any
  manifest with a `resources` array.
  - Capabilities are derived in `server/src/addon/engine.rs` from `meta`, `stream`,
    `subtitles` and `catalogs` only, so a pure tracking add-on installs as an inert
    connection with no capabilities.
  - The Stremio importer's add-on review keeps only `catalog`, `meta`, `stream` and
    `subtitles` (`server/src/stremio_import/addon_review.rs`), so it lists such an
    add-on with no resources.
  - The engine's own projection, `parse_manifest` in
    `server/shared/engine/src/stremio/manifest.rs` (owned by `core`, used by local
    hosts), rejects a manifest that yields no capability.
- **Playback events.** `POST /api/profiles/:profile/playback-events`
  (`server/src/simkl/lifecycle.rs`) is a provider-neutral start/pause/stop boundary
  with attempt sequencing, positions in milliseconds and policy fences. Today it
  dispatches only to Simkl ([SIMKL_V3.md](../SIMKL_V3.md)).
- **Library and watched writes.** Library writes (`/profiles/:id/library`), watched
  corrections and completion writes (`/progress`, `/progress/correct`) have one
  server-side place each, and Simkl history already hooks into the completion path.
- **Add-on egress.** Add-on requests go through the shared protected JSON egress,
  which pins resolved addresses and rejects private destinations
  ([ADDONS_V2.md](../ADDONS_V2.md)).
- **Live TV.** Live TV is `engine_v3::live`, with M3U and Xtream connections, XMLTV
  and Xtream guides, and engine `LiveChannel`/`LiveProgram`/`LiveGuide`.
  - `LiveProgram` holds only `id`, `title`, `description` and start/end millis.
  - Add-on `tv` catalogs are not used: the metadata route accepts only `movie` and
    `series`.

### Supporting tracking add-ons

What it gives the owner: Trakt, AniList, MDBList, TV Time or any future service,
through add-ons the user already has, without VIPTV registering an OAuth
application per service. It complements Simkl rather than replacing it. It would
also give tracking add-ons brought in by a Stremio import a purpose.

Needed:

1. **Capability.** Project `player` and `library` as a `Tracking` capability,
   keeping per-resource `types` and `idPrefixes`. Do it in core's `parse_manifest`
   (then sync the engine snapshot) and in the server's projection in
   `addon/engine.rs`, and show it in the importer's add-on review.
2. **Consent.** Store consent per add-on and per profile. Never send events without
   it, and ask again when an upgrade adds a tracking resource, as Stremio does. The
   add-on list should say "Receives your watch activity". Kids profiles send
   nothing unless the owner decides otherwise.
3. **Player dispatch.** From admitted `playback-events`, send
   `GET …/player/{type}/{videoId}/action=…&currentTime=…&duration=….json` to each
   consented add-on whose resource matches.
   - The video ID is the Stremio identity: `tt…` for movies, `tt…:S:E` or the
     add-on's own episode ID for episodes.
   - `simkl:` identities are mapped to IMDb only through an existing verified
     mapping. Unmappable items send nothing.
   - VIPTV's seek, pause and resume transitions map onto start/pause/stop the way
     core does.
4. **Library dispatch.** Library add/remove and watched/unwatched corrections send
   `library` events, with `videoId` batches of at most 100. Imports must not fan out
   events (the Stremio import alone could produce thousands).
5. **Delivery.** Use a bounded, per-profile queue on the shared egress with a short
   deadline, and fire and forget. The `{success}` result is never shown as a
   confirmed write.

Risks:

- **Privacy.** Viewing activity leaves VIPTV for a third-party host chosen by the
  user. Consent and kids-profile policy are the guard.
- **Bad add-ons.** Add-on quality varies, and a hostile add-on sees everything a
  profile watches.
- **No delivery guarantee.** There is no confirmation, retry or ordering promise:
  this is best-effort, unlike the Simkl adapter's confirmed writes.
- **Double scrobbles.** A user who links Simkl and also installs a Simkl tracking
  add-on scrobbles twice. Warn, or skip add-ons whose ID matches a linked native
  provider.
- **Identity mismatch.** Episodes from non-Cinemeta add-ons use their own ID scheme.
  Only items whose ID matches the add-on's `idPrefixes` get events, so coverage
  depends on the add-ons installed.
- **Event volume.** Every seek sends an event. Coalesce rapid seeks per attempt
  before dispatch.

### Supporting live TV add-ons

What it gives the owner:

- More live channels and guides from any Stremio live add-on: FAST aggregators
  and IPTV wrappers that publish guides.
- Programme art, backdrops and IMDb links that XMLTV rarely carries.

Needed:

1. **Core.** A Stremio live connection kind beside M3U and Xtream. It reads the
   installed add-ons whose manifest has a `tv` catalog, preferring
   `epgProvider` ones with a `date` guide catalog.
2. **Channel directory.** Built from `{metas}` pages: `id`, `name`, `poster` as the
   logo, and `genres` as groups.
3. **Guide.** Built from `date=` pages or `/meta/tv/{id}`.
   - Programme mapping: `startTime` → `start_millis`, `endTime` → `end_millis`,
     `overview` → `description`.
   - Optional new `LiveProgram` fields: `image`, `background`, `imdb_id`,
     `genres`, `rating`. Each is an additive engine change.
   - Honour the paging rule (stop on an empty page) and cache for 5 minutes.
4. **Playback.** `/stream/tv/{channelId}` through the existing source and gateway
   path. Live streams with headers still fail closed until their mediators exist
   ([SIMKL_V3.md](../SIMKL_V3.md), "Header-bearing live … sources").

Risks:

- Guide add-ons are rare today. Most live add-ons are playlist-only, without
  `epgProvider`.
- Add-on channel IDs are local to each add-on (`exampletv:news`). Nothing in the
  protocol ties a channel to a call sign or `tvg-id`, so merging with Xtream
  channels needs the matching work in the live repo.
- Free-channel add-ons may relay streams whose rights are unclear. Keep them
  account-installed, like other add-ons.

### Fit with the live repository

The live repository's research and plan cover free channel sources, guide
aggregation and channel matching. The Stremio EPG shape gives that work a ready
output contract. A live service that normalises FAST feeds and XMLTV into channels
with timed programmes can also serve:

- `/manifest.json` with `epgProvider: true` and a `tv` catalog with a `date` extra;
- `/catalog/tv/{id}/date=….json` returning `metasDetailed`;
- `/stream/tv/{channelId}.json`.

The backend could then consume it through the same Stremio live connection as any
third-party guide add-on, and Stremio users could install it directly. These
findings were sent to the live repository's planning agent.

## 4. Issue drafts

### core + backend: Tracking capability for `player` and `library` add-on resources

> Core's `parse_manifest` rejects manifests whose only resources are
> `player`/`library`. The server's capability projection (`addon/engine.rs`) and
> the Stremio importer's add-on review ignore those resources. Add a `Tracking`
> capability carrying the per-resource `types` and `idPrefixes`, so hosts can tell
> which items an add-on wants events for. Tests: pure tracking, mixed, object-form
> resources with types and prefixes, and unknown resources ignored. Change core
> first, then sync the backend engine snapshot. Protocol:
> docs/research/stremio-tracking-and-live.md §1 in backend.

### design: Consent and status for add-ons that receive watch activity

> Spec the install/upgrade consent ("Allow this add-on to receive what this profile
> watches"), its per-profile scope, the "Receives your watch activity" label in the
> add-on list, how consent is revoked, kids-profile behaviour, and the warning
> when a linked native provider (Simkl) duplicates a tracking add-on. Update
> `copy.md` and `components.md`.

### backend: Send player events to consented tracking add-ons

> On each admitted `playback-events` transition, send Stremio `player` events
> (`start`/`pause`/`stop`, `currentTime`/`duration` in ms) to every consented
> add-on whose `player` resource matches the item's type and ID prefix. Use the
> Stremio video ID (`tt…`, `tt…:S:E` or the add-on's own episode ID), and map
> `simkl:` identities only through verified IMDb mappings. Coalesce rapid seeks per
> attempt. Use a bounded per-profile queue on the shared add-on egress, fire and
> forget, with no retries, and nothing from restricted profiles or without
> consent. Tests: event paths, ID formation, prefix filtering, consent and kids
> fences, queue bound, and a fake add-on that ignores `HEAD`. Depends on the core
> and design issues.

### backend: Send library events to consented tracking add-ons

> Send `libraryAdd`/`libraryRemove` from library save/remove, and
> `watched`/`unwatched` from watched corrections. Episode marks carry `videoId`
> lists in batches of at most 100, and whole-title marks omit it. Stremio imports
> and background repair must not emit events. Same consent, kids and queue rules as
> player events.

### core + backend: Stremio live TV add-ons as a live connection

> Add a Stremio add-on live connection to `engine_v3::live`. It builds the channel
> directory from `tv` catalogs (`metas`, `skip` paging until an empty page) and the
> guide from `date=` catalog pages (`metasDetailed`, UTC days overlapping the
> requested window) or `/meta/tv/{id}`. Programmes need `startTime < endTime`.
> Playback uses `/stream/tv/{channelId}`. Extend `LiveProgram` with optional
> `image`, `background`, `imdb_id`, `genres` and `rating`. Cache guide pages for 5
> minutes. Tests against a fixture add-on shaped like the SDK's `epg-livetv.js`.
> Coordinate channel matching with the live repository.
