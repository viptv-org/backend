# Account and device authentication

All routes are relative to `/api`. VIPTV has no shared administrator bearer, bootstrap HTTP claim, or anonymous application API. Browser requests use revocable account cookies; the TV client uses a revocable paired-device bearer. Public health, registration/login/recovery, pairing initiation/polling, web app assets, and capability-scoped media URLs are the only unauthenticated entry points.

## First owner and public registration

A fresh installation has no account and no profile. Create its sole administrator offline while the service is stopped:

```sh
# Password is read from standard input, never a process argument.
read -rsp 'New owner password: ' OWNER_PASSWORD; printf '\n'
printf '%s\n' "$OWNER_PASSWORD" | viptv-server create-admin OWNER_USERNAME "Owner name"
unset OWNER_PASSWORD
```

Use a private prompt or secret-file descriptor in production rather than exporting a long-lived password. The command refuses to create a second owner and returns one one-time recovery code; store it privately. Existing deployments retain their owner and profile ownership through the additive migration.

`POST /auth/register {username,name,password}` is public and always creates an ordinary member with zero profiles. `POST /auth/device/register {username,display_name,password,device_name,client_device_id?}` is its native twin: the same rules and rate limits, answered like `/auth/device/login` plus the recovery code. A taken username is `409 username_taken`. The owner turns registration off with `PATCH /auth/admin/settings {registration_enabled:false}` (read with `GET /auth/admin/settings`); it defaults to on, `GET /auth/status` reports it, and while it is off both register routes answer `403 registration_disabled`. It can never create or become the administrator. Registration and other authentication work are bounded by persisted global and subject rate limits. `POST /auth/login {username,password}` starts a browser session. `POST /auth/recover {username,recovery_code,password}` revokes prior sessions and rotates recovery material.

## Browser sessions and profiles

Browser authentication sets Secure, HttpOnly, SameSite=Strict access and refresh cookies. Serve the application through HTTPS. Cookie-authenticated writes require both an allowed `Origin` and the current `X-CSRF-Token`; no permissive CORS or forwarded-origin override is enabled. Keep passwords, recovery material, refresh secrets, and CSRF values out of URLs and browser storage.

- `GET /auth/status` reports public registration and current-session status without exposing account names.
- `GET /auth/me` returns the authenticated account, active profile ID, capabilities, security summary (`password_login`, `passkeys`, `recovery_code_set`, `recovery_generated_at` when recorded, `step_up_until` for this session) and current CSRF value.
- `POST /auth/refresh {}` rotates browser cookies; replay revokes that credential family. A browser that never got the answer renews with its old cookie again: as long as no cookie from that answer was sent (to any route, also without its CSRF token), the server revokes that answer and issues a new one. Tabs share their cookies and answers can arrive in the other order, so a cookie from an answer replaced this way renews by the same rule. After the first use, or once the first old cookie expired, the account changed its password or was disabled, both are used ones and end the sign-in. `GET /auth/status` answers such a cookie as signed in, with a CSRF token. Its limits are those of device renewal, with counts of its own.
- `POST /auth/password {current_password,new_password}` verifies the current password and replaces the hash after the register length rule (at least 12 characters). The current session stays signed in, other sessions are not revoked, and the response carries a fresh CSRF value; a wrong current password returns `400 password_incorrect` and a short new password `400 password_too_short`. Like login and recovery it is rate limited with `429 rate_limited` and `Retry-After`. Neither the password nor its hash appears in a response, request log or telemetry field.
- `POST /auth/recovery-codes {}` requires a current step-up (`403 step_up_required`), regenerates the account's one-time recovery code and returns it once in `{"recovery_codes":[...]}`, invalidating the previous code and recording `recovery_generated_at`. Any account session (owner or member) can call both credential routes for its own account; a paired TV gets `403 account_session_required`.
- `PATCH /auth/account {name?,username?}` edits the signed-in account's own display name or username and returns the updated `{account,user}`. The name is trimmed to 1–80 UTF-8 bytes with no step-up; the username is trimmed, lowercased and must match `[a-z0-9._-@]` within 80 bytes. Changing the username needs a step-up, is limited to 3 changes per account in 24 hours (`429 username_change_limited`) and answers `409 username_taken` on a case-insensitive collision; other sessions stay signed in and the old username is free at once. Validation errors answer `400` with `name_required`, `name_too_long`, `username_required`, `username_invalid` or `username_too_long`. A locked kids profile answers `403 parent_required`.
- `POST /auth/logout {}` revokes the current browser session.
- `GET /profiles` lists only profiles owned by the current account, with `avatar_catalog: {version, worlds:[{id,name,count}]}` so a client can check its bundled catalog matches.
- `POST /profiles {name,avatar_style,avatar_choice?}` creates an owned, `setup_complete` profile atomically, so `profile_setup_required` clears without a `PATCH`. Styles are the worlds of `server/assets/avatars/catalog.json` (imported from design with `scripts/sync-avatars.py ../design`); `avatar_choice` is the 1-based position within the world. The server owns the seed (`viptv-{style}-{choice}`, random without a choice) and emits a same-origin `avatar_url` (`/api/avatars/{version}/{style}-{choice}.png`, served from the binary with immutable caching). A profile without a choice resolves to the catalog default, the first avatar of the first generated world; profiles project `avatar_choice: null` when no catalog choice was made, and when a stored seed names a position its world does not have (data written before the per-world sizes, or by an import).
- `PATCH /profiles/:id {name,avatar_style,avatar_choice?,setup_complete:true}` completes or updates presentation without changing the stable profile ID or its history.
- `POST /auth/profile {profile_id}` selects a completed profile owned by the authenticated account.

Fresh accounts remain at zero profiles until an authenticated household browser or paired device creates one. Imported historical profiles retain their ID, favorites, and progress but require one presentation setup step. Catalog, discovery, favorites, progress, source, and playback access derive profile scope from the session; client profile headers cannot grant access.

## Passkeys

The relying party is the canonical origin's host unless `VIPTV_WEBAUTHN_RP_ID` names a parent domain. A passkey response is accepted from the `VIPTV_AUTH_ORIGIN` origins, the extra `VIPTV_WEBAUTHN_ORIGINS`, and the Android app signed with a configured certificate; every other origin, `android:` ones included, is refused.

`VIPTV_ANDROID_PACKAGE` and `VIPTV_ANDROID_CERT_SHA256` (colon-separated hex fingerprints, comma-separated when the app has several signing certificates; never a key) configure that app. The server derives its `android:apk-key-hash:` origins from them and serves `/.well-known/assetlinks.json`, which lets the app open links and use the credentials saved for this host. Without both values the file answers 404 and no Android origin is accepted.

A native sign-in sends `session_kind: "device"` to `POST /auth/passkeys/login/start` and `/finish`, and gets the same tokens as `/auth/device/login`.

## Device pairing

Pairing keeps the origin check, widened by the origin that served the request:
`device/code`, `device/login`, `device/register`, `device/token`, `device/refresh`, `device/revoke`,
`device/revoke-own`, `profile` and `logout` accept any HTTPS origin this server
answers on as well as the configured `VIPTV_AUTH_ORIGIN`, and refuse cross-site
requests. A TV loaded from a viewing hostname therefore pairs and claims its own
code without that hostname being configured, while the `verification_uri`,
`verification_uri_complete` and `qr_uri` it receives always name the canonical
(first configured) origin. Every other auth call stays pinned: a browser sign-in
or approval from the viewing hostname is still forbidden.

1. `POST /device/code {device_name, device_code?}` returns `device_code`, `user_code`, `verification_uri`, `verification_uri_complete`, `qr_uri`, `expires_in`, and `interval`. A TV asking for a fresh code may send the `device_code` it currently holds; the server then expires that device's earlier pending code so it can no longer be approved or redeemed (its token poll reads `expired_token`).
2. The QR contains only the complete web app activation URL. The server-generated PNG is bound to an unexpired user code and sent with `Cache-Control: no-store`.
3. A signed-in browser uses `POST /device/lookup {user_code}`, then confirms `POST /device/approve {user_code}` or denies with `POST /device/deny {user_code}`. Approval always binds to the current account; no target account or profile subset is accepted.
4. The TV polls `POST /device/token {device_code}`. Pending returns `authorization_pending`; approved one-time exchange returns a device access token and rotating refresh token. Exchange succeeds when the account has zero profiles.
5. The device can list, select, create, edit and delete profiles owned by its account, and change playback preferences for its selected profile. The primary profile cannot be deleted. Deleting a selected secondary profile clears that selection while retaining the device pairing; other viewers remain unaffected. A restricted kids session needs a current parent PIN grant before every profile mutation, including creation. PIN setup and other household configuration need the owner; kids policy management stays with the household's account sessions. Leaving a selected kids profile requires parent PIN authority; signing out and revoking the device's own grant do not, because they end only the caller's session. It cannot manage accounts, providers, addons, matches, or other server settings—even when paired by the owner.
6. `POST /device/refresh {refresh_token}` rotates the device credential family. A device that never got the answer sends the same refresh token again: as long as nothing from that answer was used (its refresh token, its access token or a home screen question), the server revokes that answer and issues a new one. After the first use, or once the old token expired, the account changed its password or was disabled, the old token is a used one and ends the sign-in. `POST /api/v4/boot` renews by the same rule and with the same origin check; a boot that renews nothing has neither that check nor a limit. Renewal, boot and the home screen question have one rule for limits, each with counts of its own: a token that may renew counts for its sign-in only, 30 in 5 minutes however often the token changes; every other token (unknown, expired or used) counts towards one limit for the whole server, 1,200 in 5 minutes. Above a limit the answer is `429` with `Retry-After` and no sign-in ends, not even for a used token. Browser cookies have a rule of their own for a lost answer and the same limits, described at `POST /auth/refresh`. `GET /devices` and `DELETE /devices/:id` let the current account list and revoke its TVs. Any session revokes the grant it is presenting with `POST /device/revoke-own {session_id?}` (its own grant when no ID is named; the legacy `POST /auth/device/revoke` accepts the same body); revoking another session on the same account follows the own-account rules below.

## Device sessions

`POST /auth/device/login {username,password,device_name}` and the pairing flow (`POST /device/token`) both issue a bearer device credential that acts as the account's own session: the owner and member rules below apply exactly as they do to a browser session. A device session's role is the account's role. A native sign-in's refresh token lives 30 days and rotation renews it, the same window as a browser session's; a paired grant is permanent and ends at revocation. `GET /auth/me` reports `capabilities.manage_account`, true for any owner session and false for a member, and `capabilities.manage_own_account`.

## Session caps

An account holds at most 32 sessions, browser and paired-device together, so a client that pairs repeatedly cannot fill the table. The account cap, the member-session cap and the server-wide cap share one eviction order: browser sessions first, then least recently used, with a session that has no recorded use counting from its creation and creation order as the tie-break. A session in daily use therefore outlives an idle newer one, and a new pairing frees a browser slot before it kicks a paired TV. Expired sessions are deleted before the count, so they never hold a slot: an account whose stored grants have all aged out can always sign in again, and an account at the cap always has room for the sign-in that lets its owner revoke a device. The server-wide bound only prunes member sessions and never the owner's; its `429` names server capacity, not an account state. A viewer signed out everywhere therefore always recovers through `POST /auth/login`, `GET /devices`, and `DELETE /devices/:id`.

Store device access/refresh values only in private device storage and send access tokens in the Authorization header, never a query parameter. Pairing codes are short-lived, one-time, and not credentials by themselves. Revocation clears access immediately; there is no fallback credential.

## Deleting an account

`DELETE /auth/account {username,password,pin?}` deletes the signed-in account and
everything it owns in one transaction: profiles and their owners, progress and
history, favorites and library, approvals, per-profile and account preferences,
add-ons, IPTV connections and their sealed secrets, device pairings, sessions and
onboarding state. The typed `username` must equal the account's username and
`password` must verify; anything else is `400 account_delete_rejected` with no
row changed. When the account has a household PIN, `pin` must verify too:
`400 parent_pin_incorrect`. The route shares the auth rate limit
(`429 rate_limited` with `Retry-After`). Success returns `204` and expires both
browser cookies.

An owner deletes its own account and its household like anyone else, including
when it is the server's only account. The one refusal is an owner whose server
still holds other accounts: they would be left without an owner, so it answers
`409 last_owner` until those accounts are deleted.

## Own-account settings and the server owner

Every account session, `owner` or `member`, browser, native or paired, writes these for its own `account_id`:

- `PUT /parent/pin` — set, rotate or remove the household PIN.
- `POST/PATCH/DELETE /addons` — the account's add-on inventory.
- `POST/PATCH/DELETE /iptv/connections`, `PUT /iptv/connections/:id/credentials`, `POST/DELETE /iptv/connections/:id/refresh`, `PUT /iptv/matches`, `PUT /iptv/live-default` — IPTV connections and match overrides.
- `POST /gateways`, `PUT/PATCH/DELETE /gateways/:id`, `GET/PUT /gateways/:id/grants` — the gateways the account registered and their grants.
- `PUT/DELETE /profiles/:id/source-integrations` — the profile's source wiring.
- `PATCH /auth/account` — the account's display name and username.
- `DELETE /account/devices`, `DELETE /account/devices/:id`, `DELETE /auth/sessions`, `DELETE /devices/:id`, `POST /device/revoke-own {session_id}` — signing the account's other devices out.

On a kids profile the household PIN has not unlocked, each of these answers `403 parent_required`; signing out the presenting session never does. Reads stay open there: `GET /account/devices` and `GET /gateways` answer with every `can_*` false. An identifier that belongs to another account answers `404` with the resource's not-found code (`device_not_found`, `gateway_not_found`, …), exactly as one that does not exist. `GET /auth/me` and `/bootstrap` report `capabilities.manage_own_account` and `capabilities.manage_integrations`, true when these writes are allowed.

The server owner (`role == "owner"`, `capabilities.manage_account`) adds only server administration — the account directory, any account's devices, the audit log — and sharing its own gateways with all accounts. A member calling one answers `403 owner_required`.

A gateway is usable by the account that registered it, an account it granted, and, while `share_with_all_accounts` is true and the registering account is the server owner, every account on the server. `GET /gateways` returns `share_with_all_accounts` and `can_manage` on each row and never the key or grants. `POST /gateways` and `PUT/PATCH /gateways/:id` accept `share_with_all_accounts`; `true` from a non-owner answers `403 owner_required`, and a `PUT` that omits it keeps the stored value. Writes and grant reads on a gateway the caller did not register answer `404 gateway_not_found`, shared or not; any account that can use it may `POST /gateways/:id/check`.

The credential routes stay self-service: `POST /auth/password`, `POST /auth/recovery-codes` and `DELETE /auth/account` act on the signed-in account for an owner or a member, from a browser, native sign-in or paired session. A member leaves the server by deleting its own account, and `409 last_owner` only refuses an owner while other accounts remain.

## Authorization and operations

Discovery jobs, registered source handles, playback controls, SSE, and bearerless media capabilities carry a server-authored account/profile/session lease. Every use revalidates the exact credential family, enabled account, selected completed profile, and ownership grant. Revoking any link invalidates the resource. Foreign handles cannot be replayed across sessions.

Status administration (`GET /auth/accounts`, `GET /auth/admin/devices`, `DELETE /admin/devices/:id`, `GET /auth/events`) requires the server owner and answers `403 owner_required` to any other session. Account inventory the account can read stays available to its own member sessions; a paired device reads only the add-on inventory.

Clients send `X-VIPTV-Client: <platform>/<version>`, platform one of `android-phone`, `android-tv`, `desktop-linux`, `desktop-macos`, `desktop-windows`, `ios`, `web` and version up to 40 characters of `[0-9A-Za-z.+-]`; any other value is dropped. API request log lines carry `device_tag` (a hash of the auth session id), `device` (the session's device name) and `client`. `viptv-server devices` lists each live session's device, account, client, last request and last progress write; it opens `VIPTV_DATABASE` read-only without migrations, so it runs against the live database while the server is up; request times are stored at most once a minute per session unless the client changes.

Back up SQLite before upgrading. Migration tests must preserve existing profile IDs, favorites, progress values/timestamps, provider rows, and addon rows. Ambiguous historical multi-account profile grants must never be silently assigned to one account. Keep the prior image and a private pre-upgrade database backup for rollback; do not publish backups, session cookies, recovery codes, device storage, or deployment logs containing secrets.

Validate from `server/` with `cargo fmt --check`, `cargo test --locked`, and `cargo clippy --locked --all-targets -- -D warnings`. Real-media and physical-device validation remain separate gates.
