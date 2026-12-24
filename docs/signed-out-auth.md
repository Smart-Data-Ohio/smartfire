# Signed-out authentication contracts

Slice 44 adds JSON contracts and a public SPA boot mode. Slice 45 renders the sign-in,
second-factor challenge and transfer pages at the reserved SPA routes
(`frontend/src/features/auth/`). The retained auth pages and production sign-in navigation
keep their current URLs and handlers; a later slice moves the canonical routes to the SPA
pages and deletes the retained ones.

## Reserved SPA routes

The shell permits visitors without a session only at these auth paths:

| SPA path | Retained page |
| --- | --- |
| `/app/session/new` | `/session/new` |
| `/app/session/transfers/:id` | `/session/transfers/:id` |
| `/app/two_factor/challenge` | `/two_factor_challenge` |
| `/app/passwords/new` | None (new with the SPA) |
| `/app/passwords/:token` | None (new with the SPA) |
| `/app/email_addresses/confirm/:token` | None (new with the SPA) |

Transfer IDs, password reset tokens, and email confirmation tokens each occupy one nonempty
path segment. Other paths under `/app/` still require authentication. See
[Linked email addresses](email-addresses.md) for the confirmation API.

A signed-in visitor to the challenge gets the retained page's redirect to `/`. The retained
sign-in and transfer GETs accept signed-in visitors without a redirect, so their SPA
counterparts serve authenticated boot data. A visitor without a session gets public boot
data at all three reserved routes, including a challenge with no pending sign-in.
The challenge JSON endpoint decides whether the pending state is valid.

## Public boot

`GET /api/v1/session/boot` returns the same public DTO the signed-out shell inlines.
The shell also puts its `csrfToken` in the CSRF meta tag. Both responses use `Cache-Control:
no-store`.

```json
{
  "kind": "signedOut",
  "workspace": { "name": "Smart Data", "logoUrl": null, "description": "" },
  "signInMethods": {
    "password": true,
    "google": false,
    "googleDomains": [],
    "passwordReset": false
  },
  "firstRunPending": false,
  "helpContact": { "name": "Ada", "emailAddress": "ada@example.com" },
  "version": "2.0.0",
  "csrfToken": "masked token"
}
```

The workspace name is null before an account exists. The description is plain text from
account settings. Password sign-in is always available. Google is available when its
provider configuration is complete, and `googleDomains` lists the domains it accepts, as the
retained note under the Google button names them. `passwordReset` is true when outbound mail
can send a reset link (SMTP, `MAILER_FROM` and a valid `APP_URL`); the sign-in page shows
"Forgot password?" only then. `firstRunPending` uses the retained sign-in
page's check for no users. Unlike `/session/new`, the reserved SPA sign-in shell remains
available before first run; the SPA page sends the visitor on to `/first_run`, as the retained
page does. `helpContact` is the first administrator's name and email address and `version` the
app version, the help line the retained sign-in page prints under its card.

Apart from that help contact, the DTO contains no users, rooms, messages, session identity, pending identity, second-factor
secret, recovery codes, custom workspace CSS, cable endpoint or service-worker URL.
Authenticated `GET /api/v1/boot` keeps its existing contract and access requirement.

## Session endpoints

All writes require the existing session's authenticity token in `X-CSRF-Token`. Typed JSON
request fields use camelCase. The retained handlers and JSON endpoints share session
creation, verification, cookie handling, rate limits, push-subscription removal and audits.

| Method and path | Request | Operation |
| --- | --- | --- |
| `POST /api/v1/session` | `PasswordSignIn`: `emailAddress`, `password` | Password sign-in |
| `POST /api/v1/session/google` | `GoogleSignInStart`: `{}` | Google authorization URL |
| `GET /api/v1/two_factor/challenge` | No body | Current challenge or a navigation action |
| `POST /api/v1/two_factor/challenge` | `ChallengeSubmission`: `code`, `rememberDevice` | TOTP or recovery code |
| `PUT /api/v1/session/transfers/:id` | `TransferSignIn`: `{}` | Verify transfer ID and begin sign-in |
| `POST /api/v1/password_resets` | `PasswordResetRequest`: `emailAddress` | Email a reset link if the address can have one |
| `GET /api/v1/password_resets/:token` | No body | Whether the reset link works |
| `PUT /api/v1/password_resets/:token` | `PasswordResetSubmission`: `password` | Set the new password |
| `DELETE /api/v1/session` | `SignOut`: `pushSubscriptionEndpoint`, nullable | Remove the browser's subscription and session |

Google start uses the retained `/session/google/callback`. Its signed state, nonce, PKCE,
provider restriction and cookie session are unchanged. The callback still completes the
retained flow, including second-factor enforcement.

Transfer IDs are signed and expire after four hours. Each names its user and issuer and the last
change that signed either one's devices out, so the next password change, session revocation,
two-step reset or ban ends it (`crates/runtime/src/transfer_links.rs`). They are reusable until
then and require an active user. A link is checked again when the second factor completes. Recovery codes are single use.

Password reset tokens are signed for the purpose `user/password_reset` and expire after 15
minutes. Each carries a fingerprint of the user's password digest and email address, so a used
link, or one sent before the address changed, no longer verifies. `POST` always answers
`{"kind":"requested"}` and enqueues one delivery job, which finds an active human account with
a password at delivery time and mints the link then; other addresses get nothing. `GET` answers
`{"kind":"ready"}` for a working link. A successful `PUT` signs the user out everywhere and
answers `navigate` to `/app/session/new` with a notice; it does not sign in. When reset is
unavailable all three answer 404. Rate limits: 5 requests per IP and 3 per address per 15
minutes, and 10 new passwords per IP per 15 minutes, each a 429 `base` error.

## Next actions and errors

Successful responses use HTTP 200 and the discriminated `AuthResponse` union:

- `signedIn` carries the same validated `location` as the retained success redirect.
- `secondFactorRequired` carries `challenge`, with methods `totp` and `recoveryCode` and
  support for `rememberDevice`. The pending identity remains in the encrypted cookie.
- `navigate` carries the next URL, including Google authorization or a retained auth page.
- `error` carries `fieldErrors`, keyed by `base` or `code`, with the retained user-facing
  rejection text. Invalid transfer IDs add a `base` error because the retained handler
  returns an empty 400. Empty access-gate refusals have an empty field-error map.

Password refusals keep HTTP 401, rate limits keep 429 (10 tries per address in 3 minutes, and 100
wrong passwords per account in 15), invalid codes keep 422, and invalid
transfer IDs keep 400 (with a `base` error). An invalid or expired password reset link is a 400
`token` error, so the page can tell it from a retryable `base` error. A blank or over-72-byte
new password is a 422 `password` error. Invalid JSON bodies use 422. CSRF rejection keeps the kit's 422.

Return destinations come from `return_to_after_authenticating` in the cookie session and
use the same SPA mapping and redirect checks as the retained flow. A `return_to` query on
the sign-in page does not override that state. Neither endpoint introduces a body field
for an arbitrary redirect destination.

## First run

`GET /api/v1/first_run` returns `pending` with the CSRF token while no account exists, and `navigate`
home afterwards. `POST` takes `FirstRunSubmission` (`name`, `emailAddress`, `password`, `setupCode`)
as JSON, or as multipart with an `avatar` file part. A missing or wrong `setupCode` is a 422
`setupCode` error and nothing is created. After 10 tries from an address in 3 minutes the
answer is a 429 `base` error. See [first run](self-hosting.md#first-run) for where the code comes from.

## Joining the workspace

Slice 46 adds the join code's page and a workspace invite's page to the SPA
(`frontend/src/features/auth/join.tsx`). The retained pages keep their canonical routes.

| SPA path | JSON contract | Retained page |
| --- | --- | --- |
| `/app/join/:join_code` | `GET`/`POST /api/v1/join/:join_code` | `/join/:join_code` |
| `/app/invite/:token` | `GET`/`POST /api/v1/invite/:token` | `/invite/:token` |

The invite path stays singular so the log scrubber's `/invite/` rule filters the token from
every one of the three paths. The shell answers with the retained page's status: 404 for a
wrong join code or an unknown invite, 410 for an expired, used-up or revoked invite, and a
redirect to `/` for a signed-in visitor.

`GET` returns a `JoinPage`. `join` carries the workspace (name, logo, description) and the help
contact. `inviteInvalid` carries the same, plus `refusal` (`expired`, `exhausted`, `revoked`,
`unknown`) and the retained page's `reason` text, under the retained status. A wrong join code
is an `error` with an empty field-error map and 404. An address that has tried too many wrong
codes gets a 429 `base` error, from the shell, `GET` and `POST` alike.

`POST` takes `WorkspaceJoin` (`name`, `emailAddress`, `password`) as JSON or as multipart with
an optional `avatar` file part. The SPA sends multipart, because direct uploads require a
session. Both paths share the retained `users#create` code: validation, user creation, the
atomic invite use count, open-room memberships, the avatar, the session and its cookies. CSRF
uses the body-token check in `auth.rs`. Success is `signedIn` to `/`. An address that already has
an account is `navigate` to `/session/new?email_address=...`, which the SPA maps to its sign-in
page with the address filled in. An invite that dies while the form is open answers
`inviteInvalid`. An `avatar` over the workspace's upload limit is refused with 413.

`frontend/src/api/auth-endpoints.ts` decodes these next actions. Its auth requests interpret
credential 401 responses as field errors and refresh CSRF through `/api/v1/session/boot`.
The existing application client keeps its sign-in redirect for ordinary API 401 responses.

## TOTP enrollment contracts

`GET /api/v1/two_factor/setup` starts or resumes the signed-in human's session-bound setup.
`POST /api/v1/two_factor/setup` confirms `TwoFactorSetupSubmission`, which contains `code`.
The write requires the same CSRF proof as the retained form. Both endpoints use
`TwoFactorSetupResponse`:

- `ready` carries `setup` with `secret`, `manualKey`, `otpauthUri`, and the retained page's exact `qrSvg`.
- `error` carries `message` and `setup`. Wrong or expired codes keep HTTP 422. Attempt limits keep HTTP 429.
- `recoveryCodes` carries `codes`, `signedOut`, and `continueUrl` after successful confirmation.
- `navigate` carries the retained redirect destination when setup is already complete or the caller must sign in.

All provisioning and recovery-code responses have `Cache-Control: no-store` and `Pragma: no-cache`.
Visits extend a live secret's 30-minute expiry. Expired or abandoned setups reject confirmation
and issue new provisioning material. Confirmation consumes the setup, stores ten recovery-code
digests, verifies the current session, revokes other sessions, and records the retained audit.
Codes appear only in the successful POST response. Subsequent GETs or POSTs navigate to the profile.

An unenrolled session's protected JSON requests receive HTTP 403 with `ApiError::TwoFactorRequired`.
Its `requirement` is `{kind: "setup", location: ".../two_factor_setup"}` and contains no secret.
HTML requests still redirect and save their return destination. Requests that require the
sign-in challenge use the `challenge` requirement instead. An enabled account's unverified
session is still terminated and must sign in again.

Initial enrollment does not require sudo confirmation in the retained flow. Existing
backup-code, disable, and remembered-device actions retain their request-local password,
authenticator, or Google confirmation. Other sensitive writes continue using the existing
sudo contracts. These endpoints and client functions add no setup UI.
