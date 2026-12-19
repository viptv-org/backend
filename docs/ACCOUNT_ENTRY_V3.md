# Browser account entry contracts

These are the existing local account/password and recovery-code contracts. They do not verify an email address or send email/OTP messages. A username may contain `@`, but remains a username. Public registration creates a member; initial owner creation is an existing offline operator operation.

## Browser transport

Use the browser's Secure/HttpOnly/SameSite session cookies. Public register/login/recover calls require the pinned HTTPS Origin. `GET /api/auth/status` returns `registration_enabled`, `authenticated` and `csrf_token`; authenticated cookie mutations use that CSRF token. Status can report authenticated when the refresh cookie remains valid after access expiry. In that case refresh before relying on `/api/auth/me`.

`GET /api/auth/me` returns the account `{id,username,name,role}`, selected `profile_id`, owned profiles, profile-management flags, `capabilities.manage_account`, `security` and CSRF token. `manage_account` is true for any owner session, including a paired device, and false for a member, so a client does not infer that from the platform. Account-only entry and TV approval do not require Home/catalog/profile metadata requests.

## Registration and recovery

| Operation | Request | Result |
| --- | --- | --- |
| `POST /api/auth/register` | `{username,name?,password}` | New member browser session, `profile_id:null`, `profiles:[]`, one-time `recovery_code` and single-element `recovery_codes` |
| `POST /api/auth/device/register` | `{username,display_name?,password,device_name,client_device_id?}` | New member native session, answered like `/api/auth/device/login` (`access_token`, `refresh_token`), plus `profile_id:null`, `profiles:[]`, `recovery_code` and `recovery_codes` |
| `POST /api/auth/login` | `{username,password}` | Browser session; no recovery code is disclosed |
| `POST /api/auth/recover` | `{username,recovery_code,password}` | Replaces the password and recovery code, revokes old account sessions and approved pairings, creates a new browser session |
| `POST /api/auth/password` | `{current_password,new_password}` | Verifies the current password, replaces the hash after the register length rule, keeps this session and the other sessions signed in, and returns a fresh `csrf_token`; a wrong current password is 400 `password_incorrect`, a short new password 400 `password_too_short` |
| `POST /api/auth/recovery-codes` | `{}` | Needs a step-up (`403 step_up_required`); replaces the account's one-time recovery code and returns it once in `recovery_codes`; the previous code stops working and `recovery_generated_at` is recorded |
| `PATCH /api/auth/account` | `{name?,username?}` | Edits the account's own display name or username and returns `{account,user}`; a username change needs a step-up and is limited to 3 per 24 hours |

A normalized response example uses synthetic values only:

```json
{
  "account_id": "42",
  "profile_id": null,
  "profiles": [],
  "csrf_token": "synthetic-csrf-example",
  "recovery_code": "synthetic-example-not-a-valid-recovery-code",
  "recovery_codes": ["synthetic-example-not-a-valid-recovery-code"]
}
```

The exact response also includes session metadata. Access/refresh cookies belong to the browser; do not persist them in JavaScript storage.

Usernames are trimmed/lowercased ASCII alphanumeric strings with `.`, `_`, `-`, or `@`, bounded to 80 bytes. Display names are nonblank and bounded to 80 bytes. Current password validation bounds the UTF-8 value to 12–256 bytes; the existing short-password response says “12 characters.” Do not silently introduce a different client policy. Unknown usernames, incorrect passwords and invalid/used recovery codes are refused. A taken username answers both register routes with 409 `username_taken`. While `registration_enabled` is false both answer 403 `registration_disabled`. Auth errors carry the code in both `code` and `error_code`.

Capture and present the replacement recovery kit immediately after a successful register/recover response, before optional bootstrap requests. If bootstrap fails, retain the one-time kit in memory and retry bootstrap, rather than replaying the account mutation. Passwords and recovery codes must not enter preference/session storage, logs, analytics or diagnostic `toString()` output. Acknowledge the recovery kit before moving on.

Recovery retains profiles, saved titles and watch progress. The old password, used recovery code and old session families must fail afterward. Any session, paired or signed in, acts for its own account and can change its password or regenerate its recovery code. A native sign-in session's refresh token expires after 30 days and rotation renews it, like a browser session's, so sign in again when `POST /api/auth/device/refresh` answers `401`; a paired TV's grant does not expire.

## First profile and parent administration

A new member has no profile. `GET /api/profiles` and `POST /api/profiles {name,avatar_style?,avatar_choice?}` (legacy `avatar_id?` still accepted) work with an account-only session. Create/select a real profile before media requests. Profile selection is `POST /api/auth/profile {profile_id}`. Existing onboarding state is available through `/api/auth/setup`; its accepted fields are household_name, timezone, language, completed, step and profile_id.

Every account session, owner or member, manages its own household PIN (`PUT /api/parent/pin`), add-ons, IPTV connections and matches, gateways, source integrations and other devices; a locked kids profile gets `403 parent_required` (`capabilities.manage_own_account` false). Only server administration and sharing a gateway with all accounts answer `403 owner_required` to a member ([server/AUTH.md](../server/AUTH.md)). Profile and parental-policy routes stay with any account session. Parent operations are:

- `GET /api/parent/status` → `{pin_configured,unlocked,restricted,leave_pin_configured}`.
- `POST /api/parent/unlock {pin}` → a session-bound, one-shot grant lasting 120 seconds. Wrong PIN is 403; five failures trigger a five-minute lockout (429).
- `PUT /api/parent/pin {pin,current_pin?}` sets/rotates the PIN; an empty new PIN removes it only when no kids profiles remain. PINs contain 4–8 ASCII digits. Rotation/removal requires the current PIN and clears grants.
- `GET/PUT /api/profiles/:id/kids` reads/changes `{enabled,max_age,movie_rating,series_rating,allow_unrated}`. Age ceilings are integers 0–17; the per-kind rating labels and the `allow_unrated` toggle are defined in [parental controls](PARENTAL_CONTROLS_V3.md), together with the `ratings` mapping the response carries. Enabling requires a configured account PIN. Ownership and parent restrictions apply, policy revision changes invalidate old media leases, and the client must refresh selected-profile content.
- `GET/POST /api/profiles/:id/blocked` and `GET/PUT /api/profiles/:id/pin` are the per-profile deny list and leave PIN; see [parental controls](PARENTAL_CONTROLS_V3.md).

Selecting another profile consumes an unlock grant and, when the selected profile has a leave PIN, needs that PIN in `POST /api/auth/profile {profile_id,pin?}`. An authenticated account session can edit its own display name and username (`PATCH /api/auth/account`), change its password and regenerate its recovery code, but there is no email-delivery API or forgotten-parent-PIN reset contract in this slice; do not present those operations as completed.

The v3 profile-management projection preserves `kids` as a JSON boolean and returns the actual integer `max_age` alongside it. This is not a nested policy object. Older servers may omit `max_age`; clients should represent an unknown ceiling instead of fabricating one. A regression checks ordinary-profile `false/12` and an actual configured kids policy `true/7`.

The browser TV-approval page uses **GET** `/api/auth/me` after status; the router
returns 405 for POST.
