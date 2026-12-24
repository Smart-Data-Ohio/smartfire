# Clear limits and consistent access — December 24, 2026

Two releases went to https://chat.smartdata.net on the same night. The first limits what a request, a name, a text and a list can hold, and makes sign-out, agent permissions and Slack matching follow the same rules everywhere. The second fixes a side effect of the first: some oversized requests came back as a 502.

## What shipped

| | First release | Second release |
| --- | --- | --- |
| Changes | PR #586, limits and access checks. | PR #587, a client can read an answer that comes before its whole body. |
| Source | `5d4c78e09a4bcfd26e6d83e3234ca618cff5a55b` | `8306a407b82fa633dfdc191938a423a5146fa0fd` |
| Image digest | `sha256:173af726618ffa10012d5ebd6290459c71d8c60b35f69b0d8722a64812ad85fd` | `sha256:cbc97adf90f1e33e7ecbb4b5c46a94025e774d22480f64f86c8817b37ed883b5` |
| Previous image digest | `sha256:cb84f8264e991546a6670bf2b1364472d747a45894a34fd29e2833b7d5994ec9` | the first release's |
| Release label | `20261224-5d4c78e-51539382624` | `20261224-8306a40-51551921630` |
| Migrations | none | none |

Both ran from the [Deploy to GCP](../../.github/workflows/deploy-gcp.yml) workflow against `production`, with `--env` omitted so ONCE kept its settings and keys.

## What people will notice

- Tabs that were open during the release need a reload.
- Sign-in links that nobody had used stopped working. An administrator creates a new one from the member's profile.
- Signing out another device also turns off its notifications. So do changing or resetting a password and turning on two-step sign-in, which sign out every other device. Turn notifications on again there after signing in.
- Setting a new password without the current one asks for a recent confirmation. So does changing the email address of an account that has no password.
- Names of the workspace, members, rooms, threads and agent credentials can have 100 characters, event descriptions 10,000, and messages sent as HTML, as agents and bots can, 200,000. Typed messages keep their limit of 50,000. [Uploads and request limits](../uploads.md#request-body-limits) lists the limits on requests.
- Mentions in text from GitHub, email or an incoming webhook, such as `@[Name]` and `@here`, stay words and notify nobody.
- A [Slack import](../slack-import.md) credits an existing member only when Smartfire can confirm the match. In a workspace channel import, other active people get a placeholder to claim, including those whose Smartfire account was deactivated.
- Requests over IPv6 are counted per /64 network.

## The 502s

The first release refuses a body over its limit before all of it has arrived. The server then closed the connection while ONCE's proxy was still sending, and the proxy answered 502 instead of 413 or 401. Nothing got past a limit, and ordinary use wasn't affected, but a script may retry a 502. A check on production after the release found it; the checks before the release had talked to the server without the proxy.

Behind the same proxy image, with 12 clients at once, the first release answered 502 to 58 of 960 refused 8 MiB uploads, and the second to none.

## Validation

| | First release | Second release |
| --- | --- | --- |
| `Rust` push run | [51534899453](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51534899453) | [51549056259](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51549056259) |
| Dry run | [51539055202](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51539055202) | [51551547215](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51551547215) |
| Release run | [51539382624](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51539382624) | [51551921630](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51551921630) |
| Migration rehearsal | passed, 140 existing tables preserved | passed, 140 existing tables preserved |
| Application stopped (UTC) | 07:50:35 | 09:07:50 |
| Health check returned 200 (UTC) | 07:52:22 | 09:09:18 |
| Downtime | 107 seconds | 88 seconds |

After each cutover the running digest, storage volume and environment keys matched, all 1,816 uploaded files were unchanged, and `/up` returned 200. The counts of messages, sessions and agent connections were the same as before.

An agent renewed its token and called `/agents/mcp` after the first release. After the second, 120 oversized requests to `/agents/mcp` over HTTP/1.1, HTTP/1.1 with `Expect: 100-continue`, and HTTP/2 all got a 413.

## Recovery checkpoints

| | First release | Second release |
| --- | --- | --- |
| Checkpoint on the app VM | `/var/backups/campfire-20261224-5d4c78e-51539382624` | `/var/backups/campfire-20261224-8306a40-51551921630` |
| Boot-disk snapshot | `campfire-before-20261224-5d4c78e-51539382624-r51539382624` | `campfire-before-20261224-8306a40-51551921630-r51551921630` |
| Rollback image tag | `campfire-rollback:before-20261224-5d4c78e-51539382624` | `campfire-rollback:before-20261224-8306a40-51551921630` |

The checkpoints hold user data and application keys. Treat them as secret.
