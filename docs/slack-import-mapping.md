# Slack import mapping

Reference for how the Slack importer maps Slack Pro objects into Smartfire records, tracks coverage, paces API requests, and undoes runs. For step-by-step setup and UI instructions, see [Slack import](slack-import.md).

## Object mapping

| Slack object | Smartfire record |
|---|---|
| Active human member (channel import) | Active user matched by an email address known to be theirs or by their Slack connection, or created as a claimable placeholder |
| Active human member (personal DM import) | Explicitly mapped Smartfire user, who joins the room; messages carry their name only when their Slack identity is proven, and otherwise a deactivated historical author labeled "(Slack)". Unmatched 1:1 peers are skipped and unmatched group DM participants become the same kind of historical author |
| Deleted member, guest, bot, Slackbot | Deactivated placeholder (name kept, no email, cannot sign in) |
| Public channel | Open room |
| Private channel | Closed room (workspace admin imports only) |
| Archived channel | Excluded by catalog scans (`exclude_archived=true`) |
| 1:1 DM (`im`) | One-to-one Direct room via `find_or_create_for` (merges with an existing DM) |
| Self-DM (`im` to yourself) | Your canonical note-to-self Direct room, reused or created for the person running the import |
| Group DM (`mpim`, 10 or fewer mapped members) | Direct room containing only the mapped Smartfire users |
| Group DM (`mpim`, more than 10 mapped members) | Closed room named after the members |
| Message | Message with converted Markdown, Slack `ts` as `created_at` (microseconds), `edited.ts` as `edited_at` |
| Thread in a channel | `ChannelThread` on the parent message; replies carry `thread_id` |
| Thread in a DM | Flattened replies with `reply_to_message_id` pointing to the parent |
| Reaction | Boost (one per user per reaction) |
| Pin (`pinned_to`) | `message_pins` row, up to 50 per room |
| File | Stripped from message text; file-only messages are skipped unless they anchor importable thread replies (`[File omitted]`) |

## Fast catalog scan

Catalog scans run asynchronously without holding the workspace write lock. State is stored in `slack_catalog_scans`, and the workspace user directory is cached in `slack_workspace_users` for 15 minutes (bypassed when `refresh` is true).

1. Load workspace users via `users.list` (`limit=1000`) or the fresh `slack_workspace_users` cache. Workspace admin scans replace the directory cache; personal scans upsert without deleting entries unseen by restricted tokens.
2. List conversations via `conversations.list` with `exclude_archived=true` and `limit=1000`, refreshing the scan heartbeat between pages.
   - Workspace scans request `public_channel` (plus `private_channel` when `include_private` is true).
   - Personal scans request `im,mpim`.
3. Drop candidates with `num_members == 0`, Slackbot (`USLACKBOT`), and bot or app DMs. Record dropped counts in `skipped_empty`.
4. Probe each remaining candidate concurrently (up to 6 probes in flight) starting with `conversations.history(oldest=<6 months ago>, limit=10)` and following pagination cursors until finding an importable message or reply (including replies under file-only parents) or exhausting the 6-month window. Conversation-scoped access errors skip only that conversation; conversations with no importable message or reply in the last 6 months are excluded and counted in `skipped_stale`.
5. Sort active items newest-first by the newest importable timestamp found by the probe and persist them in `slack_catalog_scans`.

## Time windows and filtering

- **Workspace channel imports.** Always bounded to at most the last 6 months (`6m`). Before writing a channel, the runner rechecks `conversations.info` and skips the channel with a warning if it was archived or changed visibility since the scan.
- **Personal DM imports.** Bounded to the selected preset: `1w` (7 days), `1m`, `2m`, `3m` (default), or `6m`.
- **Files and file-only messages.** `markdown.rs` omits file attachments and strips Slack file permalinks outside inline and fenced code spans (`files_linked` is `0`). Standalone messages containing only files or file links are skipped during both catalog probing and import writing. If an in-window file-only parent has importable text replies, Smartfire creates a minimal `[File omitted]` anchor message (preserving the parent's reactions and pin) so the thread replies survive.

## Users and claiming

Fresh mappings match primary and confirmed secondary email addresses and include deactivated Smartfire users. The address must be proven (`EmailAddress::ownership_proven`): a confirmed secondary, the address of the member's Google identity, a primary with `google_email_link_allowed` set and `email_self_changed_at` empty, a primary that Slack's directory gave an account the import created, or a confirmed secondary later made primary. When a member holds the address unproven and hasn't connected that Slack account, the import creates an active placeholder without an email address and records a warning for `user:<slack id>`. Mappings from earlier runs are kept; undoing the run that made one and importing again applies this rule. A verified Slack connection maps a fresh Slack identity to the connection owner. If the mapping belongs to an unclaimed placeholder, Smartfire transfers it to the owner when no other Slack import or undo is active. Mappings to established accounts stay with those accounts.

Placeholders created by workspace channel imports for active humans carry the Slack name (`real_name`, then `display_name`, then `name`), email, valid time zone, and title as bio, with no password or avatar. `google_email_link_allowed` is set only when the email's domain is allowlisted for Google sign-in. Guests, deleted members, and bots are always deactivated placeholders with no email, created with `skip_open_room_grant`, so they never join Open rooms automatically.

Personal DM imports never create claimable placeholders and never suggest bots, webhook authors, deleted Slack users, or unclaimed placeholders. Peer matching in the personal catalog suggests Smartfire users in priority order: verified Slack connection or proven earlier mapping, proven email match, and unique full-name match. Verified Slack connections are locked to their linked Smartfire user, duplicate Smartfire targets within the same conversation are rejected, and name-only matches start unchecked for user confirmation. Unmatched 1:1 DMs cannot be imported until mapped. In group DMs, unmatched participants are omitted from room membership and authored as workspace-scoped deactivated historical users named "<Slack name> (Slack)" so their messages remain readable in context. A mapped participant's messages, reactions and mentions use the same kind of author unless `users::identity_proven` holds: a Slack connection for that identity, an account an import created for it, or a proven match with the address in Slack's directory. Historical authors from earlier imports keep their unlabeled names. Non-admin viewers do not receive coworker Smartfire email addresses in the personal catalog response.

Bot authors on messages without a `user` field are keyed by `bot_id` (or username) so each bot maps once. `USLACKBOT` maps to a deactivated "Slackbot" author.

## Rooms and memberships

- **Public channels.** Default to **Merge** into an alive Open room with the same case-insensitive name, or **Create new** when no Open room matches. Administrators can switch any unmapped channel between **Merge** (picking any alive Open or Closed room) and **Create new** (with an editable custom room name). Channels with an alive existing mapping stay locked to that room.
- **Private channels.** Never auto-merge by name. Default to **Create new** with an editable custom room name; administrators can explicitly select an alive Open or Closed room to merge into (merging into an Open room shows a public-visibility warning).
- **Direct messages.** 1:1 DMs and full group DMs (3 to 10 mapped members) resolve through `find_or_create_for` using the mapped Smartfire users (including the person running the import). A partial group DM with only 2 mapped Smartfire members creates a separate named group Direct room with a durable `direct_member_key = "group:<room_id>"` so it never mixes into the two members' 1:1 DM and remains group-capable even if renamed or cleared. Group DMs require at least two total Smartfire members (the runner plus at least one matched peer). Ignore/block contact rules are enforced on resolution and on every page commit for both new and existing Direct rooms.
- **Notes to self.** Import into the runner's canonical notes room. The notes room and its membership never belong to the import run, even when the import creates them. Reconnecting the same Slack identity under another Smartfire account targets that account's own notes room.

Memberships are written only for rooms the import creates; merged rooms keep their existing memberships untouched, except for the people described next. A room that isn't Open gets only members for whom `users::identity_proven` holds, or else the member whose Slack connection has that identity. Anyone left out is recorded as a `left_out_member` mapping row and in one warning per person and run. A later import into the mapped room rereads `conversations.members` and adds those who are still in the channel and can now be confirmed. It treats a deactivated author's membership from an earlier import the same way once an active member's Slack connection has that identity: the author's membership is destroyed, its `membership` mapping row becomes a `left_out_member` row, and the connected member is added. The row goes away when someone has already added them by hand, or when they leave the room or are removed from it (`Membership::destroy`). In a created Open room, Slack channel members receive default involvement and all other active Smartfire users receive invisible memberships (`memberships.visible = 0`), keeping the room searchable and reachable by URL without crowding the sidebar.

Imported memberships carry no unread state and set `last_read_message_id` to the last imported message. Room `updated_at` is set to the last imported message timestamp for created rooms, or the later of its existing timestamp and the last imported message for merged rooms. `conversations.members` is skipped for 1:1 DMs and for merged channels with nobody left out.

## Messages, threads, reactions, and pins

Mentions (`<@U123>`) convert to `@[Full Name]` tokens and resolve at save time to active room members with a unique name. Duplicate or non-member names remain literal text, as do `@here`, `@channel`, and `@everyone`.

Skipped subtypes: joins and leaves, topic, purpose, renames, archive and unarchive (plus `group_*` equivalents), `pinned_item`, `bot_add`, `bot_remove`, `tombstone`, `message_deleted`, and `huddle_thread`. `thread_broadcast` is skipped in channel history and kept once as the thread reply.

Threads are read per parent (`reply_count > 0`) via `conversations.replies` concurrently (up to 4 replies requests in flight per page). A thread keeps Smartfire's default title (the parent's first line), sets `last_activity_at` to the last reply timestamp, and adds reply authors who belong to the room as followers. Any thread whose parent falls outside the run's date bounds is skipped.

Reactions strip `::skin-tone-N`; standard emoji resolve to their Unicode character, known icons to canonical `:name:`, and valid custom emoji shortcodes stay `:name:`. Pins past 50 per room are recorded as issues. Messages longer than 50,000 characters are truncated with a warning issue.

Imported messages render Markdown, resolve mentions, index for search, and write DB-only reference rows. They skip unread marks, web push, inbox items, network reference fetches, agent deliveries, thread-indicator broadcasts, stale-thread sweeps, and room touches.

## Coverage, deduplication, and catch-up

Slack objects map once per workspace in `slack_import_records`, so re-imports and shared DM imports skip already-imported items without duplicates. Self-DMs use a per-owner key namespace (`notes:<user_id>:<conversation_id>`) so each person's notes remain isolated.

Each completed conversation in an import run also writes a row to `slack_import_coverages` recording the room, action (`create` or `merge`), window preset, covered timestamp span (`oldest_ts` to `newest_ts`), runner, and `run_id`:

- **Remainder hiding.** Both modals hide conversations with existing coverage by default and display a **Show N already imported** toggle. For 1:1 and group DMs, coverage is shared across Smartfire members of the target room, so a DM already imported by a coworker is marked as imported for you too.
- **Smart re-import bounds.** Catch-up merges contiguous completed coverage intervals in `slack_import_coverages` (ignoring incomplete or cancelled runs). When completed coverage spans contiguously from the requested window start, the runner fetches from 30 days before the covered end to pick up recent activity and late replies on recent threads without re-reading earlier history. If any gap exists or the user requests an earlier window, the runner reads from the requested start and deduplicates through `slack_import_records`. Already-mapped alive channels stay locked to their mapped room on catch-up.
- **Undo clears coverage.** Undoing a run deletes its `slack_import_coverages` rows so undone channels and DMs return to the unimported remainder list. When a placeholder claim merges a Direct room into an existing Direct room, coverage rows transfer to the surviving room.

## Undo

Undo deletes in batches in reverse dependency order and removes records created by that run: reactions, pins, thread follows, messages (including rich text and search rows), threads, memberships, rooms, unused placeholder users, mapping rows, and `slack_import_coverages` rows. When undoing a later run drops the last remaining reference to an unclaimed placeholder created by an already-undone earlier run, Undo also removes that orphaned placeholder and its Slack mapping. Matched users, notes rooms, and pre-existing rooms or messages are never deleted.

A thread is deleted only if every message in it was created by the run and none is preserved. A room that gained newer foreign activity, pins, polls, saved items, pending scheduled messages, repository subscriptions, board rows, or agent slash commands stays intact with all its memberships and mappings, and records an issue.

Undo is last-in, first-out per conversation. A run cannot be undone while a later non-undone import (workspace or personal) touched any of the same conversations. Self-DM undo ordering is scoped per notes owner. Only one write import or undo runs at a time across the workspace.

## Network transport, rate limits, and throughput

- **Persistent HTTPS pooling.** `HttpPool` (`crates/app/src/net/http.rs`) reuses TLS keep-alive connections to `slack.com` across all catalog probes, history pages, and reply fetches, automatically reconnecting on closed connections and replaying stale idle GETs.
- **Per-workspace per-method rate limiter.** `SlackRateLimiter` (`crates/app/src/integrations/slack/rate_limit.rs`) enforces independent token buckets per `(workspace_id, MethodBucket)`:
  - `users.list`, `conversations.list`: 20 req/min (burst 3)
  - `conversations.history`, `conversations.replies`, auth methods: 50 req/min (burst 5 / 4)
  - `conversations.members`: 90 req/min (burst 6)
  - On HTTP 429, all concurrent callers for that workspace and method back off until `Retry-After`, widen the pacing interval by 25% (capped at half the base rate), and recover smoothly on subsequent successes.
- **Batched execution.** Page reads request `limit=1000` items per call. The runner fetches the next history page concurrently while writing the current page, fetches thread replies with bounded concurrency, and batches SQLite deduplication, mention, and icon lookups per page inside single transactions. Long loops refresh the run heartbeat continuously so the stale-run sweeper never double-schedules an active run.

## Known limitations

Files, custom emoji images, user avatars, canvases, huddles, channel topics, and scheduled or draft messages are not imported. Bot attachment payloads survive only as quoted text. Forward catch-up re-reads the last 30 days of top-level history (and replies on parents inside that lookback window); new replies on threads whose parent is older than 30 days are not refetched during a forward catch-up. Undo preserves rooms, threads, and placeholder users that gained newer activity after the import.

Imported `@channel`, `@here`, and `@everyone` remain literal text, including after edits.
They do not create group mention snapshots or notify current members of the destination.
New messages typed by people can use these words under Smartfire's group mention rules.
