# Security posture

What Smartfire enforces for workspace administrators, and which knobs
exist. For the audit log's action vocabulary see
[the audit log](audit-log.md).

## Content Security Policy

The policy built by `content_security_policy` in
`crates/app/src/security.rs` is **enforced** (not report-only). Browsers block anything outside it and
report violations to `/csp_reports`, which logs one line per violation,
rate-limited, without query strings. The main pages (room, huddle,
stage, board, search, account settings, profile, event form, and the
profile card) are covered by a system test asserting zero violations;
only the importmap tags carry the session nonce (pages have no other
inline scripts), and there are no inline event handlers or
`javascript:` URLs.

Uploaded SVG icons are served with their own script-blocking policy
(`default-src 'none'`), so even a missed upload-validation vector
cannot run.

## Security headers

Every response carries `X-Content-Type-Options: nosniff`,
`Referrer-Policy: strict-origin-when-cross-origin`, and a
`Permissions-Policy` of `camera=(self), display-capture=(self),
microphone=(self), notifications=(self)`, pinned in
`crates/app/src/security.rs` (`PERMISSIONS_POLICY`). `notifications` is not a
real Permissions-Policy directive (the Notifications API is gated by
its own user prompt), so browsers log a console note and ignore that
entry; it is listed for completeness.

Production serves HSTS (`max-age=31556952; includeSubDomains`) with its
HTTPS redirect, unless `DISABLE_SSL` is set (`KitConfig::production` in
`crates/kit/src/app.rs`).

Cookies carry the `Secure` flag whenever the request came over HTTPS, told by
the server's own TLS or by a trusted proxy's headers, with or without
`DISABLE_SSL`. A browser neither sends such a cookie over plain HTTP nor lets a
plain HTTP page replace it, so someone signed in over HTTPS can't also sign in
over HTTP on the same host name in that browser. Give the plain HTTP address a
name of its own if you use both. See
[behind a proxy](self-hosting.md#behind-a-proxy) for whose headers count.

## Pictures

Profile pictures, initials, bot and agent pictures, profile banners and webhook
pictures need a signed-in session, at their addresses and at the storage
addresses those lead to. The storage addresses also take a bot's or agent's own
key. Browsers keep them for themselves; the shared response cache doesn't hold
them. The workspace logo, the invite picture and the app's own icons stay
public, because the signed-out pages, email and push notifications show them.

## Sudo mode

Sensitive actions require the member to have confirmed their identity
in the last 15 minutes (`SudoMode::SUDO_TIMEOUT`). The UX is one
prompt, then the action continues: the intercepted request is stashed,
the member confirms once at `/sudo/new`, and then GETs (such as the
audit CSV export) redirect straight back while small non-GETs replay
automatically through an auto-submitting form. Requests carrying
secrets, uploads, or large bodies are never stashed; those return to
the originating page after confirmation and the member resubmits once.

Gated actions:

- member role changes, bans, deactivation, and two-step resets;
- making a sign-in link for another member, and allowing or removing a member's
  Google sign-in, including linking your own Google account;
- a new password without the current one, and an email change by a member who
  has no password (someone with nothing to confirm with may still do both, and link Google);
- bot and agent credentials (issue, reset, revoke), grants, webhook URL
  changes (only when the URL actually changes), and webhook secret
  resets, including the agent's own GitHub connection;
- GitHub (personal token and GitHub App), Google, and Fizzy account
  connections and disconnections;
- join-code resets;
- custom styles updates;
- audit log CSV export (browsing stays open).

Confirmation is by password, authenticator code, or Google step-up for members
with a linked Google identity (Google-only members have no password). Google
step-up sends `prompt=select_account` and `max_age=0` and verifies a freshly
issued signed ID token (`iat` within the last five minutes) bound to the
single-use nonce, PKCE verifier, and linked, non-blank Google subject. Google's
OIDC discovery document does not advertise `auth_time` or
`claims_parameter_supported`, so a token without `auth_time` is accepted on
that fresh `iat`: Google step-up then proves live possession of the linked
Google session in this browser rather than fresh password entry at Google.
When the token does carry `auth_time`, it must fall inside the same five-minute
window; an older one is rejected as stale and a malformed or future one as a
bad token. Confirmations are rate-limited per address, and password and code
checks per account too: 10 in 15 minutes, shared by the prompt and the profile
form's current password. Only a signed-in session can use that limit up, and
signing in doesn't count toward it. Confirmations are bound to the authenticated
database session, and audit-logged (`sudo.confirm.success`, `sudo.confirm.failure`).
Password and Google sign-ins start with a 15-minute sudo window once any
required two-step challenge or mandatory two-step enrollment completes; an
unenrolled member gets no sudo until that enrollment finishes, and none from
the sign-in if enrollment finishes more than 15 minutes after it. Sign-in
transfer links never grant post-login sudo, before or after enrollment.
A Google step-up for two-step management carries a single-use token that the
protected write spends in its own database transaction, so two requests
carrying the same confirmation cannot both succeed. The server tracks the
confirmations it issued in memory, so they fail closed across a restart: a
step-up confirmed before the restart is refused, and the member confirms again.

### TOTP confirmation

Members with two-step sign-in enrolled can confirm sudo with a
current authenticator code instead of their password (password OR
code; the password alone still works). The check reuses the sign-in
challenge's replay-protected verification and shared failure/lockout
counters, under the prompt's own rate limit, and is audit-logged like
every other verifier (`sudo.confirm.success`,
`sudo.confirm.failure` with verifier `totp`). Backup codes are not
accepted at the sudo prompt: they are single-use sign-in recovery.
See `crates/people/src/controllers/sudos.rs` and
[two-step sign-in](two-factor.md).

## Sessions

Members review their active sessions on the profile ("Your sessions"):
device and browser parsed from the user agent, last-active time, sign-in
time, and last IP address. There is no IP geolocation. Each row signs
that session out, and "Sign out of all other sessions" revokes the
rest. Revocation destroys the session row and drops every Action Cable
connection with reconnect on, so a revoked browser's sockets reconnect
and are rejected at connect while surviving sessions resubscribe.
Revocations are audit-logged (`session.revoke`, `session.revoke_others`).

Signing out all other sessions, changing or resetting the password, enabling
two-step sign-in, an administrator's two-step reset, a ban, and a deactivation
all end the member's other sessions, push subscriptions, and open sign-in links
in the same change. The browser making the change names its own push endpoint
(`push_subscription_endpoint`) and keeps its session and notifications; other
devices sign in again and turn notifications on again. A push subscription
records the session that last enrolled it, so signing out one session removes
exactly its own. One saved before sessions were recorded, or whose session has
already ended, goes when it was made while the session being signed out was in
use. Notifications and account mail go only to active
members.

Administrator sessions expire after 7 days idle (members never
expire). Override with `ADMIN_SESSION_IDLE_TIMEOUT_DAYS` (whole days;
unparseable values fall back to 7). Expired sessions are hidden from
the sessions page, destroyed on their next request or cable connect,
and rejected on the next presence heartbeat, so already-open cables
close within seconds of the timeout.

## Password sign-in limits

An address gets 10 password tries in 3 minutes. An account also takes 100 wrong
passwords in 15 minutes from all addresses together; after that a password
sign-in answers 429 until the window ends, even with the right password. One
address gets about 50 tries in that time, so it can't use the account's limit up
alone, and 100 guesses don't find a password of any quality. A correct password
isn't counted. A browser the member has signed in from before (the device cookie
below) has its own count of 100, so strangers' tries don't keep it out. A new
password starts a new count, and Google sign-in and sign-in links stay open. An
address without an account is refused the same way. Counts are kept in memory and end with a
restart.

## First run

While no account exists, creating the first one takes the setup code from the
server's log or from `SMARTFIRE_SETUP_CODE`, compared in constant time. An
address gets 10 tries in 3 minutes. See
[self-hosting](self-hosting.md#first-run).

## Sign-in links

"Sign in on another device" shows a link and QR code that last four hours. A
link is signed and names its member, its issuer, and the last time each was
signed out by one of the changes above, so the next such change ends it. Nothing
is stored. An administrator makes one for another member from their profile
("Create sign-in link"), after a fresh confirmation, and it is audit-logged
(`user.sign_in_link.create`).

## Join codes

An address gets 400 tries at join codes in 15 minutes, and a wrong code counts
as 10, so 40 wrong codes use them up. A form over 2 MiB, such as one with a large
avatar, has its code checked before the rest is read, and that counts as a try
too. After that the join page answers 429 until the window ends, and larger forms
answer 413.

All addresses together get 1,000 wrong codes in 15 minutes. When those run out, the
custom join link answers 429 until the window ends, because a short code can be
guessed. The generated join link keeps working. The audit log gets one
`account.join_code.limit` row each time. Workspace invites carry long random tokens and have no limit.

## New-device sign-in alerts

A sign-in from a browser the account never used creates an inbox item
("Security" filter): "New sign-in to your account from &lt;browser&gt;
on &lt;OS&gt;, &lt;time&gt;. Wasn't you? Review your sessions", linking
to the sessions page. Devices are keyed on a long-lived signed cookie
recorded in `user_devices`, not the IP, so travel and carrier NAT do
not alert; browser upgrades do not alert either (the stored user agent
is refreshed on sign-in). The first-ever sign-in never alerts. Device
rows outlive sessions, so signing out everywhere does not reset
first-ever.

When outbound mail is configured, the same alert is also emailed. Mail
needs all three of `SMTP_ADDRESS`, `MAILER_FROM`, and `APP_URL` (for
absolute links); optional `SMTP_PORT` (default 25), `SMTP_DOMAIN`,
`SMTP_USER_NAME`, `SMTP_PASSWORD`, `SMTP_AUTHENTICATION`, and
`SMTP_ENABLE_STARTTLS` (`"false"` disables; on by default). Without
them the inbox item is the whole alert and nothing is sent.

`SMTP_USER_NAME` needs `SMTP_PASSWORD`, and `SMTP_AUTHENTICATION` must
then be `plain` (the default), `login`, or `cram_md5`. With any other
combination no mail can be delivered, so outbound mail counts as not
configured and the server logs a warning when it starts.

## Password reset

"Forgot password?" on the sign-in page emails a one-time link to choose a
new password. It appears only when outbound mail can send a working link:
`SMTP_ADDRESS`, `MAILER_FROM`, and a valid `APP_URL` (the same settings as
the alert mail above, including its rules for the SMTP credentials). Without them the link is hidden and the reset
endpoints answer 404; an administrator resets passwords instead.

The link is a signed token that expires after 15 minutes. It names the
user and a fingerprint of their current password digest and email
address, so it stops working once it is used or the address changes;
nothing is stored. Requesting a link answers the same for every address,
and the delivery job decides whether to send. Requests are limited to 5
per IP (per /64 network for IPv6, as in every per-IP limit) and 3 per
address in 15 minutes. Setting the password signs the
user out of every session, revokes remembered two-step devices, and is
audit-logged (`user.password.reset`); as with a password change, push
subscriptions and open sign-in links go too. The user then signs in again,
second step included.

## Dependency updates

`.github/dependabot.yml` runs weekly updates, with minor and patch
updates grouped, for GitHub Actions, the Rust workspace (the repository root,
cargo), every live Node lockfile (the huddle gateway, the LiveKit
client and code highlighter bundle builders, and the pinned Playwright
the browser suites run in),
and the production image's `Dockerfile`. The Rust and Debian base
images take their tags from build args the updater cannot read, so
those bumps stay a manual, reviewed step (see the file's comments).

The required `Dependency audit` check (`.github/workflows/repo.yml`)
runs on every pull request, every push to `main` and nightly. It fails
on any RustSec advisory against `Cargo.lock` that
`.cargo/audit.toml` doesn't ignore with a stated reason, and on
any npm advisory against the huddle gateway's runtime dependencies.
