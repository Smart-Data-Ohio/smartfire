# iPhone downloads and bounded work — December 24, 2026

Two releases went to https://chat.smartdata.net later the same day. The first makes downloads work in the app on the iPhone Home Screen. The second puts a limit on work that could grow or wait without end, and removes the old form endpoints that `/api/v1` replaced. The huddle gateway was updated as well, between these and [the two earlier releases](2026-12-24-limits-and-consistent-access.md).

## What shipped

| | iPhone downloads | Bounded work |
| --- | --- | --- |
| Changes | PR #591, and #589 (package updates) and #590 (huddle gateway), which were already on `main`. | PR #592. |
| Source | `d53becd95e52b4536ba024fd82cb48b6cd8a56a6` | `be06574ded50a04feafd378e5ed3f67116194989` |
| Image digest | `sha256:b868ad2d9509dc3a9048b403ab6613f6c15a351aae7d6a38f6c035feeda894d5` | `sha256:02be14fe32e4d8ed97b411dde95b497d66d4a4cf31a551f1d8fb772663f11877` |
| Previous image digest | `sha256:cbc97adf90f1e33e7ecbb4b5c46a94025e774d22480f64f86c8817b37ed883b5` | the first release's |
| Release label | `20261224-d53becd-51644787057` | `20261224-be06574-51662281237` |
| Migrations | none | `20261224150000`, `20261224160000`, `20261224170000` |

Both ran from the [Deploy to GCP](../../.github/workflows/deploy-gcp.yml) workflow against `production`, with `--env` omitted so ONCE kept its settings and keys.

## What people will notice

- In the app on the iPhone or iPad Home Screen, a download opens the share sheet, where **Save to Files** keeps the file. The name of a PDF or a picture opens it. [The installed app](../installed-app.md) describes both.
- Tabs that were open during the second release show only the first page of a long list until they are reloaded.
- Profile, bot and webhook pictures and profile banners need a signed-in session. A script or another site that loaded one without gets refused.
- Signing out turns off the notifications that were turned on in that session, even if the browser can't say which they are.
- Long lists of threads, work and events load a page at a time. The forward picker searches all the threads you can forward to, not only recent ones.
- After 100 wrong passwords in 15 minutes, an account waits. A browser the member has used before is counted apart.
- After 1,000 wrong join codes in 15 minutes, a join link with a custom code stops working until the 15 minutes are up. The generated one keeps working.
- Thumbnails come from images of up to 268 megapixels. A larger one shows as a file. Each person can upload 100 sounds an hour, soundboard and notification sounds together. [Uploads](../uploads.md) has the details.
- A running Slack import stops if the person who started it is deactivated, or, for a channel import, is no longer an administrator.

## Before upgrading another installation

- This release changes the database. Back up, stop the server, and run `campfire db-migrate` with the new image before starting it: see [Upgrading](../self-hosting.md#upgrading). The previous version won't start on the upgraded database, so going back means restoring that backup and losing what was written since.
- If any proxy in front of Smartfire has a public address, set `TRUSTED_PROXIES` before upgrading and name every proxy in the chain, private ones included. Otherwise everyone behind it counts as one visitor. If all your proxies have private addresses, as ONCE's does, you need nothing. [Self-hosting](../self-hosting.md#behind-a-proxy) explains the setting, and when people on your own network make it worth setting.
- If `SMTP_USER_NAME` is set without `SMTP_PASSWORD`, or `SMTP_AUTHENTICATION` names a method Smartfire doesn't support, mail now counts as not configured, and the server says so when it starts.
- Someone signed in over HTTPS can no longer also sign in over plain HTTP on the same host name in that browser.
- A new installation asks for a setup code. The server prints it when it starts, or takes it from `SMARTFIRE_SETUP_CODE`.

## Huddle gateway

The gateway on the media server was replaced at 15:51 UTC, with no calls under way. It now passes on only the connection parameters the call client uses (#590), and `ws` went from 8.21.3 to 8.23.1. LiveKit stayed at 1.13.7. The gateway refuses connections without a valid token.

## Validation

| | iPhone downloads | Bounded work |
| --- | --- | --- |
| `Rust` push run | [51640744870](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51640744870) | [51657712928](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51657712928) |
| Dry run | [51644450677](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51644450677) | [51660986277](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51660986277) |
| Release run | [51644787057](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51644787057) | [51662281237](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51662281237) |
| Migration rehearsal | passed, 140 existing tables preserved | passed, 3 migrations, 140 existing tables preserved |
| Application stopped (UTC) | 18:35:18 | 20:34:20 |
| Health check returned 200 (UTC) | 18:36:56 | 20:35:41 |
| Downtime | 98 seconds | 81 seconds |

In the first minutes after the second release the server logged no warnings, errors or 5xx responses. The numbers of messages, sessions, notification subscriptions and agent connections were the same as before, and recorded client addresses were still the visitors' own, not the proxy's. An agent called `/agents/mcp`. All twelve removed endpoints answered 404, and a profile picture requested without a session was redirected to sign-in.

Both released images were also tested in a browser that acts like an app on the iPhone Home Screen: documents, a 12 MB archive, a PDF and the backup codes all reached the share sheet with the right bytes. A download on a real iPhone worked after the first release.

An adjusted copy of `ops/tests/simulate_release.sh` ran before both releases. Before the first it covered the release and going back to the previous image. Before the second it covered every scenario, with an image built from the same source tree as the released one: three migrations, a start that fails, a refused downgrade, and restoring a backup. This record's pull request brings the script itself up to date with the current server and lets it take an image with more than one migration. That version passes every scenario with the released images.

## Recovery checkpoints

| | iPhone downloads | Bounded work |
| --- | --- | --- |
| Checkpoint on the app VM | `/var/backups/campfire-20261224-d53becd-51644787057` | `/var/backups/campfire-20261224-be06574-51662281237` |
| Boot-disk snapshot | `campfire-before-20261224-d53becd-51644787057-r51644787057` | `campfire-before-20261224-be06574-51662281237-r51662281237` |
| Rollback image tag | `campfire-rollback:before-20261224-d53becd-51644787057` | `campfire-rollback:before-20261224-be06574-51662281237` |

The checkpoints hold user data and application keys. Treat them as secret.
