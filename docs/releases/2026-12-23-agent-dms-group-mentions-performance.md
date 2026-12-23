# Agent DMs, group mentions and performance — December 23, 2026

Two releases went to https://chat.smartdata.net on the same night: first the two features, then the performance work. The second changes nothing people see, so it shipped apart to keep its rollback separate.

## What shipped

| | First release | Second release |
| --- | --- | --- |
| Changes | PR #582, personal agents use their owner's DMs without approval. PR #583, `@channel`, `@here` and `@everyone`, with a prompt before six or more people are notified. | PR #584, less server work for search, live messages and most pages. |
| Source | `ab82b48e9c123dbe586e57e29890c20300e4b16f` | `922576e272bd299dcc704c52b384ce20d665a26e` |
| Image digest | `sha256:58575bf4bb26effe509c5150d73395b8c65bddd3f58adafb5e486d0affacf9fe` | `sha256:cb84f8264e991546a6670bf2b1364472d747a45894a34fd29e2833b7d5994ec9` |
| Previous image digest | `sha256:e76cd84b3e60a658aedcc7310d538492f839a07ab195f7ab8934ba922ca0fe4c` | the first release's |
| Release label | `20261223-ab82b48-51257005834` | `20261223-922576e-51267816643` |
| Migrations | `20261222120000`, `20261222140000`: 1 new table, 2 new columns | none |

Both ran from the [Deploy to GCP](../../.github/workflows/deploy-gcp.yml) workflow against `production`, with `--env` omitted so ONCE kept its settings and keys.

## Validation

| | First release | Second release |
| --- | --- | --- |
| `Rust` push run | [51251473000](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51251473000) | [51263940361](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51263940361) |
| Dry run | [51256617275](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51256617275) | [51267457542](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51267457542) |
| Release run | [51257005834](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51257005834) | [51267816643](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51267816643) |
| Migration rehearsal | passed, 139 existing tables preserved | passed, 140 existing tables preserved |
| Application stopped (UTC) | 05:33:01 | 06:40:03 |
| Health check returned 200 (UTC) | 05:34:37 | 06:41:28 |
| Downtime | 96 seconds | 85 seconds |

After each cutover the running digest, storage volume and environment keys matched, all 1,758 uploaded files were unchanged, and `/up` returned 200. Neither feature was tried by hand in production.

The first dry run for `ab82b48e9` ([51253860530](https://github.com/Smart-Data-Ohio/smartfire/actions/runs/51253860530)) stopped because a dry run doesn't publish a missing image. Run **Publish image** first when a revision has none.

## Recovery checkpoints

| | First release | Second release |
| --- | --- | --- |
| Checkpoint on the app VM | `/var/backups/campfire-20261223-ab82b48-51257005834` | `/var/backups/campfire-20261223-922576e-51267816643` |
| Boot-disk snapshot | `campfire-before-20261223-ab82b48-51257005834-r51257005834` | `campfire-before-20261223-922576e-51267816643-r51267816643` |
| Rollback image tag | `campfire-rollback:before-20261223-ab82b48-51257005834` | `campfire-rollback:before-20261223-922576e-51267816643` |

The checkpoints hold user data and application keys. Treat them as secret.
