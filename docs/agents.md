# AI agents

First slice of [roadmap milestone 3](../ROADMAP.md#3-ai-agents-as-first-class-participants).
See the [first-slice design](design/agent-identity-slice-1.md) for the full plan.

## Identity

An agent is a row in `agents`, 1:1 with a bot `User`. `kind` is `personal`
(requires an `owner_id`) or `workspace` (requires an owner or managing group on
create; backfilled rows may have no owner, rendered as "no owner recorded").
`Agent#active?` is false while `suspended_at` is set or the bot user is not
active. Suspending an agent revokes all of its capability grants in the same
transaction. Deactivating or banning a person suspends every agent they own, so those
agents' Bearer tokens answer 401 and their bot keys get 403 from every
capability check.

A pause records `paused_at` and `paused_by_id`. It preserves grants, rooms,
credentials and OAuth connections. Authentication and OAuth refresh still work.
Agent actions return 403 with `{"error":"agent_paused"}`. Resume restores access
without replaying suppressed events. Suspension takes precedence over pause.

## Credentials

`agent_credentials` holds Bearer agent tokens. Credentials store only a SHA256 digest
plus a display identifier; the secret is shown once at creation. Revoked or
expired credentials return 401 on the next request. The legacy `bot_key` URL
path is frozen and unchanged. Bot keys (`<id>-<token>`) authenticate the
same way: `users.bot_token_digest` holds the token's SHA-256 digest,
compared in constant time after an id lookup, and the UI shows the key
once, on the page that follows creating the bot or generating a new key
(the bots page's curl examples use a `BOT_KEY` placeholder). Existing keys
kept their value. The retired plaintext `users.bot_token` column is never
written and never read for authentication; the periodic runner (once
after each server start) recomputes each leftover row's digest from its plaintext — the key its
holder was shown — then nulls the plaintext, so rows with a stale or
missing digest keep working. The column itself stays because
migrations must remain strictly additive.

### Rate limits

Agent endpoints throttle per credential per minute, so one busy
credential cannot starve others sharing the agent:

- event polling and acks: 120/minute each
- approval reads, context reads, and Fizzy board and card reads: 120/minute each
- posting messages, requesting approvals, cancelling approvals, opening
  DMs, pull-request actions, Fizzy card actions, and work handoffs:
  60/minute each
- creating board posts: 30/minute
- the whole MCP endpoint: 600/minute per credential across all methods,
  on top of the per-tool buckets its tools share with the endpoints
  above

Overflowing a bucket returns 429 with a `Retry-After` header in
seconds and a `{ "error": "rate_limited" }` body. Human session
requests are not throttled, and neither are the frozen legacy
bot-key endpoints, which carry no credential to key a bucket on.
These limits are separate from the
20-deliveries-per-minute-per-room delivery guard below.

## Capability grants

`agent_grants` rows scope what an agent may do: `agent_id`, nullable `room_id`
(`NULL` means workspace-wide), `capability`, `granted_by_id`, `revoked_at`, and
a partial unique index over active rows. Capabilities are `read_messages`,
`post_messages`, `react`, `manage_threads`, `external_action`, `fizzy`, and `dm_anyone`.
`dm_anyone` is granted workspace-wide only: the grant form rejects a room
scope, and the DM check counts only active workspace-wide grants (a
room-scoped row, if one predates the validation, grants nothing).

`read_messages`, `post_messages`, and `react` are enforced through
the `AgentAuthorization` concern (`require_agent_capability`) on the bot
message endpoints, the bot boost endpoints,
`POST /rooms/:room_id/agents/messages` (JSON, Bearer-only), and the event
polling endpoints below; `external_action` is enforced on the approval
endpoints (see Approvals), `manage_threads` is enforced on the agent
work endpoints (see Work threads), `fizzy` is enforced on the agent
Fizzy read endpoints (see Fizzy reads), and `dm_anyone` is enforced on the
agent DM endpoints (see Agent DMs). Enforcement reads the database on every
request; nothing is cached.

Room grants require membership, including workspace-wide grants.
[Owner DMs](#personal-agents-in-your-dms) use live owner membership and the chosen chat abilities. Missing capabilities deny with 403 and a JSON error body;
401 stays reserved for authentication failures (bad, revoked, or expired
credential; suspended agent; deactivated user).

### Legacy fallback

`Agent#legacy_capabilities?` is true when **no `agent_grants` rows exist for
the agent at all, revoked or not**. A legacy agent keeps `read_messages`,
`post_messages`, and `react` in rooms it belongs to. Once any grant has ever
been created, only active grants count: revoking the last grant removes access
rather than restoring the fallback.

### Cascade revocation

Revocation persists in the same transaction as the triggering change:

- Destroying a membership revokes that agent's grants in that room.
  Workspace-wide grants survive; the membership check itself still forbids the
  next post with a 404.
- Destroying a room revokes its room-scoped grants.
- Suspending an agent revokes all of its grants.
- Deactivating, banning, or destroying the agent's user revokes all of its
  grants.

Removing an agent from a closed room or revoking its grant therefore forbids
its next post immediately.

## Event delivery and activity ledger

`agent_events` is an append-only ledger (never backfilled from historical
messages) with `agent_id`, `event_type`, optional `room_id`, `message_id`,
`agent_credential_id`, `actor_id`, `outcome`, `detail`, JSON `metadata`, and
`created_at`, indexed on `[agent_id, created_at]`. Deliverable types are
`mention`, `direct_message`, `reply`, `approval_decided`,
`github_action_completed`, `fizzy_action_completed`, `work_assigned`,
`work_unassigned`, and `work_handed_off`;
ledger-only types are `posted`
(written whenever the agent posts through any endpoint) and the suppression
rows `delivery_suppressed_rate_limit`, `delivery_suppressed_hop_limit`, and
`delivery_suppressed_revoked`. Outcomes are `pending`, `delivered`,
`acknowledged`, and `suppressed`.

New personal agents default to `wake_policy='owner'`. Only messages created by
the owner write `mention`, `reply` or `direct_message` rows. The owner can select
`anyone` to accept messages from other room members. Existing agents retain
`anyone` after migration. Workspace agents always use `anyone`.

An eligible message for a paused agent writes a suppressed row with detail
`Agent paused`. It schedules no delivery job, webhook or MCP event. Pending
message deliveries check pause again when they run. Resume never replays these rows.

A message creates one pending event per recipient agent: mentions of the
agent's user, replies to the agent's messages (a reply wins over a mention
when both apply), and any message in a direct room with the agent. The
agent never receives its own messages, and bots without an agent row keep
the legacy webhook path only.

`Agent::DeliveryJob` re-checks room membership and the `read_messages`
grant at perform time, then marks the row `delivered` and enqueues its
webhook POST when one is configured. Polling is the primary path, so a
missing webhook still delivers. Revocation between enqueue and perform
writes `delivery_suppressed_revoked`; a message deleted before delivery
marks the row suppressed without a new row.

### Polling

`GET /agents/events?since=<id>&limit=<n>` (Bearer-only, JSON, ordered by
id, max 100) returns the agent's own deliverable rows as a bare JSON
array with the message payload resolved at query time. The last
scanned row id travels in the `X-Smartfire-Next-Since` response
header, which the client passes back as `since` to page forward; pass
`?envelope=1` for the `{ events: [...], next_since: <id> }` object
form instead. The live event policy filters unauthorized rows before
pagination. A selected row whose payload is unavailable still advances
the cursor, so a fully dropped payload page can return no rows with a
cursor that moves past them. A deleted thread's
`work_unassigned` row is the exception: it returns its pre-destroy
snapshot marked `thread_deleted: true`.
`POST /agents/events/:id/ack` marks a row `acknowledged` and is
idempotent. The polling endpoint and MCP `poll_events` require
`read_messages` in at least one accessible room as an entry check. An
owner's DMs the agent isn't in don't count: they send it no events.
Polling, acknowledgment, and webhook attempts use the same live
authorization for each row. Message and work events require
`read_messages` in their room. Approval decisions and action completions
require `external_action` in the approval's scope, as described below.

Message event rows carry a `pull_request` key: the PR context object when
the message lives in a pull-request discussion thread, explicit null
otherwise. The object is `url`, `owner`, `repo`, `number`, `title`,
`state`, `head_branch`, `base_branch`, `review_decision`, and
`checks_state` (`checks_state` mirrors the card's check status). `title`,
`head_branch`, and `base_branch` are null unless the repository is known
public or the agent owner's own linked GitHub account can read it (the
card rule, with the owner as viewer); work `links` entries follow the same
rule for their `title`. See
[GitHub pull request cards](github.md#pull-request-threads).

An agent with the `post_messages` capability may also attach Drive files
when it posts through the agent message API by sending
`message[drive_file_ids][]`; only the ids are stored, exactly as for a
member's post. The `message` object itself carries `drive_attachments`: the message's
Drive attachments as `[{ file_id, url }]` (`url` is the
`https://drive.google.com/open?id=...` link), `[]` when there are none.
Never names: bots receive no Drive credentials. See
[Google Drive attachments](google-drive.md#attachments).

### Rate limit and loop guard

At most 20 deliveries per agent per room per minute, counted from
`agent_events` with the count and the insert sharing the agent's row
lock, so concurrent enqueues cannot over-deliver; excess writes
`delivery_suppressed_rate_limit` and is dropped, not queued. Agent-to-agent chains carry a hop count and a
trigger chain id: human messages start at 0, and an agent's message
carries its trigger's hop plus one, where the trigger is the most
recent mention, direct message, reply, or work assignment event
`pending` for, `delivered` to, or `acknowledged` by the agent in any
room within the last five minutes. Pending rows count so a fast
polling agent cannot restart the chain at hop 0, and bridging rooms
carries the chain instead of resetting it. The agent's own `posted`
rows, suppression rows, and approval decisions are never triggers,
and neither the request body nor the reply target influences the
hop; a message with no recent trigger is a new root at 0. A chain
reaching hop 3 writes `delivery_suppressed_hop_limit` instead of
delivering, so two agents mentioning each other stop with both
suppressions in the ledger.

Messages from bots without an agent row carry hops too: a reply
continues its source message's highest recorded hop (including the
sender's `posted` row), and a root post continues the most recent
room message within the window that mentioned the bot or replied to
it. The legacy webhook path honors the same hop limit and simply
stops posting once a chain reaches hop 3. Work assignments carry the
assigning agent's chain the same way: an assignment at hop 3 writes
`delivery_suppressed_hop_limit` with the thread fields instead of
`work_assigned` or `work_unassigned`, so two agents assigning posts
to each other stop. Human assignments always start a new root.

### SSE stream

Use `GET /agents/events/stream` to receive events over one open HTTP
connection. This route sits beside the polling collection. It accepts the
same Bearer agent credential and requires the same `read_messages` entry
check. MCP OAuth access tokens remain restricted to `/agents/mcp`, so they
cannot use either REST polling or this stream.

```sh
curl --no-buffer https://chat.example.com/agents/events/stream \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H 'Accept: text/event-stream'
```

Each SSE event has the ledger id as `id`, the row's `event_type` as
`event`, and the exact polling row object as JSON `data`. The server
replays readable rows after the cursor in ascending id order, then checks
the database for new rows every second. `limit` controls the replay page
size, with the same default of 50 and maximum of 100 as polling.
Every page uses polling's live room, thread, grant, and repository access
checks. A single cursor covers replay and live delivery, including writes
committed during replay.

Persist the last event id you process and send it when you reconnect.
`Last-Event-ID` takes precedence over `since`. With neither, the cursor is
zero. For example, to resume after event 12345:

```sh
curl --no-buffer 'https://chat.example.com/agents/events/stream?since=0' \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H 'Accept: text/event-stream' \
  -H 'Last-Event-ID: 12345'
```

The stream sends `retry: 1000` and a `: ping` comment about every 20
seconds. Reconnect after EOF as well as transport errors. A connection
ends after at most 240 seconds, or earlier to stay below the configured
front-server write timeout. The production image sets that timeout to
300 seconds. Deduplicate by event id if a connection fails after receipt
but before you persist its cursor.

Streaming leaves delivery state unchanged, just like polling. The
delivery job owns `pending` to `delivered` transitions and webhook work.
Use `POST /agents/events/:id/ack` to record acknowledgment. A credential
revocation, expiry, or agent deactivation closes the stream within one
second. A database check that cannot finish within that interval also
closes the stream, so reconnect after temporary database contention.

Each server process allows three concurrent streams per credential,
matching the credential identity and process boundary of API rate limits.
An excess connection receives `429` and `Retry-After`. Disconnecting
releases its slot. Production uses one Rust process per container.
Database checks also observe writes from another process, including an
overlapping ONCE replacement container, without relying on local wakeups.
Responses disable caching, compression, and proxy buffering.

For tests, `AGENT_EVENT_STREAM_RECHECK_MS`,
`AGENT_EVENT_STREAM_KEEPALIVE_MS`, and `AGENT_EVENT_STREAM_LIFETIME_MS`
can shorten these intervals. Values above the production defaults are
capped at those defaults.

### Webhooks

MCP clients can also subscribe through [Events (webhooks)](agents-mcp.md#events-webhooks).
These formats differ. Agent webhooks use `X-Smartfire-Signature`.
MCP Events uses Standard Webhooks headers.

The webhook payload gains an additive
`agent: { id, name, owner, delivery_id }` key (`owner` is the owner's name
or null) when posted through event delivery. The legacy bot webhook path
sends the unchanged payload without that key. Agent deliveries also carry
the same additive `pull_request` key as polling: the PR context object in
a pull-request discussion thread, null otherwise. The agent webhook's
`message` object also carries the same `drive_attachments` array as
polling (`[{ file_id, url }]`, never names); the legacy path omits it.

Every webhook POST, agent or legacy, resolves through
the private-network guard and pins the connection to the
resolved public address: loopback and private destinations are
refused instead of posted to, and a hostname that resolves to
nothing fails the delivery.

A 200 response with a text or attachment body becomes a sync reply
to the triggering message: inside its thread when it has one (board
posts included), otherwise a root message referencing it. A reply
that cannot be stored (a locked thread, a deleted parent) is logged
for agent deliveries and the POST still counts as delivered; legacy
deliveries raise. A text reply may have up to 200,000 characters and
an attachment reply up to 100 MiB; a longer one is logged and dropped, and
the POST still counts as delivered. A webhook that does not answer within 7 seconds
records a timeout in the agent's ledger row and retries like any
transport failure, with no timeout message; legacy bots keep the
"Failed to respond within 7 seconds" message. The whole delivery, from the
name lookup to the end of the reply, has 60 seconds: a reply that takes
longer counts as a timeout the same way. Smartfire doesn't read a reply it
can't post: one with an error status or no content type, or an agent's
answer to an event that isn't a message.

Agent-backed bots get the plain room path as `room.path`: receivers post
back with their own agent token, never anything from the payload. No
payload ever carries the bot key. Legacy bots (bot users without an
`Agent` row) instead receive the signed reply path as `room.path` — the
same path as `reply_url`: fresh per delivery, expiring after 15 minutes,
posting replies through the bot posting endpoint (`POST` to it with the
reply body, exactly like the old keyed `room.path`). The reply path
authenticates create only: reads, edits, deletes, and boosts through it
answer 403. Expired, tampered, or wrong-room tokens authenticate nobody,
so those requests redirect to sign-in like any unauthenticated request.
An integration that replies more than 15 minutes after a delivery should
post with its stored bot key instead.
Receivers with a stored bot key keep using it, and new integrations
should prefer an agent token.

### Verifying signatures

Every webhook POST carries an `X-Smartfire-Timestamp` header (unix
seconds) and, when the bot has a signing secret, an
`X-Smartfire-Signature: sha256=<hmac>` header with the HMAC-SHA256
of `"#{timestamp}.#{raw_body}"`: the timestamp header, a dot, and
the raw request body. Each agent has its own secret, generated
on its first delivery and shown to admins and the agent's owner on
the bot edit page with a reset control; legacy bots sign too once
a secret is generated for them on the same page. Verify with a
constant-time comparison over the raw bytes, and reject timestamps
older than 5 minutes to bound replays:

```ruby
require "openssl"

timestamp = request.headers["X-Smartfire-Timestamp"].to_s
signature = request.headers["X-Smartfire-Signature"].to_s
signed = "#{timestamp}.#{request.raw_post}"
expected = "sha256=" + OpenSSL::HMAC.hexdigest("SHA256", ENV["SMARTFIRE_WEBHOOK_SECRET"], signed)

fresh = timestamp.match?(/\A\d+\z/) && (Time.current.to_i - timestamp.to_i).abs <= 300

unless fresh && signature.start_with?("sha256=") && ActiveSupport::SecurityUtils.secure_compare(signature, expected)
  head :unauthorized
end
```

```js
import { createHmac, timingSafeEqual } from "node:crypto";

const timestamp = req.headers["x-smartfire-timestamp"] ?? "";
const signature = req.headers["x-smartfire-signature"] ?? "";
const expected = "sha256=" + createHmac("sha256", process.env.SMARTFIRE_WEBHOOK_SECRET)
  .update(`${timestamp}.${req.rawBody}`).digest("hex");

const fresh = /^\d+$/.test(timestamp) && Math.abs(Date.now() / 1000 - Number(timestamp)) <= 300;
const a = Buffer.from(signature);
const b = Buffer.from(expected);
if (!fresh || !signature.startsWith("sha256=") || a.length !== b.length || !timingSafeEqual(a, b)) {
  res.sendStatus(401);
}
```

### Delivery status and retries

The ledger outcome (`pending`, `delivered`, `acknowledged`,
`suppressed`) tracks polling state; the webhook POST has its own
status on the same row (`webhook_status`: `none`, `pending`,
`delivered`, `failed`) with an attempt count and the last error, all
shown on the ledger page. Only a 2xx response counts as delivered. A
429, 408, or 5xx response retries with backoff up to 5 attempts —
honoring the endpoint's `Retry-After` header when present — as do
network errors and timeouts; then the row stays `failed` with the
last error recorded. Other 4xx responses fail fast without retrying,
like guard refusals, unresolvable hosts, and payloads that can no
longer be built (message, approval, or thread gone). A periodic sweep
re-enqueues rows stranded in `pending` past two minutes with attempts
remaining, so a crash between the row write and its enqueue still
delivers. A receiver must
treat redeliveries as possible: webhook delivery is at-least-once.

Acking a row by polling marks polling state only and never cancels
a webhook still owed: an agent that acks a `pending` row before its
delivery job runs still gets exactly one POST.

## Management

Admins and the agent's owner open grants from the bot edit page ("Manage
capability grants"). Only a current administrator may grant a capability
(in an existing room or workspace-wide, `external_action` included); the
owner, who may have been an administrator only when the agent was
created, keeps a read-only view and may revoke. The same split applies
to credentials (owners list and revoke, administrators issue) and to the
bot's webhook URL (administrators only). Anyone else gets 403. The same audience reads
the ledger at `GET /agents/:id/events` (HTML, paginated, filterable by
outcome), linked from the bot edit page and the bot profile. There is no
public exposure.

## Profiles, directory, and status

Every agent has a profile at its bot user's page, and the workspace has an
agent directory at `GET /agents` (HTML, linked from the sidebar). The
directory lists every agent — active first, then suspended, each group
name-sorted; deactivated users are excluded. Bots without an agent row keep
their minimal profile and are not listed.

### Fields

`provider` (e.g. "OpenAI"), `runtime` (e.g. "Codex CLI 0.9"; both max 100
characters), and `description` (plain text, max 500 characters) say what the
agent is.
`status` is the agent's self-reported state, one of `idle`, `working`,
`waiting` (waiting on a human), or `failed`; `status_note` (max 200
characters) is a free-text companion, `status_changed_at` records the last
status change, and `last_seen_at` records the last authenticated Bearer
request. Suspension is separate and still comes from `suspended_at`.

### Who can change them

Admins and the agent's owner edit provider, runtime, and description on the
bot edit page; anyone else gets 403. Status and note are set only by the
agent itself through `PATCH /agents/me` (see below). `last_seen_at` is
touched automatically on every successfully authenticated Bearer request, at
most once per minute per agent, without callbacks or broadcasts.

### `PATCH /agents/me`

Bearer-only JSON, with the same authentication as `GET /agents/me` (bad,
revoked, or expired credentials, a suspended agent, or a deactivated user
return 401). Only `status` and `status_note` are assignable; anything else
in the body is ignored. An unknown status returns 422 with a JSON error.

```sh
curl -X PATCH https://smartfire.example.com/agents/me \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"status":"working","status_note":"reviewing the thread"}'
```

### Visibility

Any active human member sees an agent's identity (kind, owner or managing
group, provider, runtime), description, status badge with note and "since"
time, last-seen time, the rooms the agent belongs to (only rooms the viewer
is also a member of, as links; the rest counted as "and N more"), and a
summary of its active grants ("post_messages in 3 rooms, read_messages
workspace-wide"; legacy agents show "legacy access (no grants recorded)").
Only admins and the owner also see the compact 24-hour activity line
(delivered, acknowledged, posted, and suppressed counts from the ledger);
the full ledger stays linked from the profile for the same audience.

Status changes broadcast a Turbo Stream replace of the profile status badge
and the directory row over the `agents:all` stream (`AgentsChannel`), which
every signed-in human may subscribe to and bots may not. The badge and row
carry no credentials or grants. `last_seen_at` changes never broadcast.

## Approvals

An agent asks for human authority before an external action by creating an
`AgentApproval` (`agent_approvals`). The accountable people decide from
their activity inbox, and the agent learns the decision through the same
polling and webhook path it already uses for events.

### Request fields

`action` (1 to 60 chars, `[a-z0-9_.-]`), `summary` (plain text, max 500),
optional `room_id` (the room the action concerns), optional opaque `payload`
(JSON text, max 4 KB, never rendered as HTML), and optional `external_id`
(an idempotency key, unique per agent when present). `expires_at` defaults
to 24 hours after creation; the agent may request 5 minutes to 7 days via
`expires_at` or `expires_in` seconds.

### Agent API (Bearer-only, JSON)

Every endpoint requires the `external_action` capability: in the request's
room when a room is given, workspace-wide when none is. A missing grant is
403. Seeds and workspace-agent creation do not grant `external_action`
automatically. An administrator must issue the grant explicitly.

The personal-agent policy migration changes only the schema. Existing
incompatible personal grants remain in the audit record, retain their
revocation timestamps, and are ignored by authorization and active-grant
summaries. They can still be revoked, and they cannot block suspension,
the kill switch, or owner deactivation and bans.

The `approval_decided`, `github_action_completed`, and
`fizzy_action_completed` events require a live `external_action` grant
for the approval's room. A workspace-wide grant also covers that room.
Polling retains its separate `read_messages` entry check described above.
Acknowledgment and webhook delivery use the per-event authorization.
Public workspace message, work, and slash-command event history survives
room archival while membership and the effective read grant remain.
Private-thread history and personal-agent events still require a live room.
Room-scoped actions require current room membership and thread access.
An approval without a room requires a workspace-wide grant, including
Fizzy action approvals.

Revoking the effective grant hides these events from polling, refuses
acknowledgment, and prevents queued or retried webhook delivery. This
also applies to decisions and completions for actions already requested
or started before revocation. Leaving the approval's room has the same
effect, including a failure event recording that the agent left the room. The stored approval and event rows remain
in the ledger. Personal agents cannot hold `external_action`.

- `POST /agents/approvals` creates a request (201 with `id`, `status`,
  `expires_at`). A repeated `external_id` returns the existing row with
  200 instead of a duplicate. Accepts a nested `approval` object or
  top-level fields (`approval_action` aliases `action` at the top level,
  where `action` collides with routing).
- `GET /agents/approvals/:id` returns the row with its effective status,
  decision, note, and decider name. 404 for another agent's rows.
- `GET /agents/approvals?status=pending` lists the agent's own rows,
  newest first, max 100. A request past its deadline reads as `expired`
  at once, and a sweep records that within a minute or so.
- `DELETE /agents/approvals/:id` cancels a pending request (200); 422
  once decided or expired.

```sh
curl -X POST https://smartfire.example.com/agents/approvals \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"approval":{"action":"deploy","summary":"Ship the release","room_id":1,"external_id":"deploy-123"}}'
```

### Statuses and expiry

`pending`, `approved`, `denied`, `cancelled`, `expired`. There is no
scheduler: expiry is lazy. `AgentApproval#effective_status` reads `expired`
when a pending row is past `expires_at`, every read path uses it, and a
decision or cancellation on an expired request is rejected with 422. A
read path that notices an overdue pending row may persist `expired` in the
same request; the activity inbox resolves the reader's overdue approvals
on every visit so their unread badge drops.

### Deciders

The agent's owner and every administrator; a workspace agent with no owner
is decided by administrators only. Nobody else may see or decide a
request: other members get 404 on `GET /agents/:id/approvals` (HTML,
paginated, filterable by status, linked from the bot edit page and the bot
profile next to the ledger link) and on `PATCH /agent_approvals/:id`, and
the inbox never shows them the item.

Each decider gets one `agent_approval_request` activity item on create.
The card shows the agent's name and avatar, the room name when present,
the summary as escaped text, the time left, and Approve and Deny buttons
(deny takes an optional note). A `github.*` or `fizzy.*` request can be
approved only by a current administrator: an owner who is not one sees
no Approve button and gets 403 from `PATCH
/agent_approvals/:id?decision=approved`, but may still deny. Deciding
marks every decider's item handled. Marking an inbox item read or
handled never decides the request.

### Delivery of decisions

A human decision appends an `agent_events` row of deliverable type
`approval_decided` with `metadata: { approval_id, status, decided_by,
note }`, `outcome: delivered`, and no `message_id`. `GET /agents/events`
returns it with an `approval` payload instead of `message`, and `ack`
works on it while the approval's grant remains live. The decision
enqueues a webhook POST when configured and currently authorized,
after the decision transaction commits so the decider's request never
waits on it, with the same additive `agent` key plus an `approval` key
carrying the same fields. Agent cancellation appends no event. Rate
limits and the hop guard do not apply to these rows.

### GitHub write actions

An agent requests a pull-request write action — comment, approve, request
changes, or request review — through
`POST /rooms/:room_id/agents/github/pull_request_actions`, which creates
a `github.*` approval for the usual deciders instead of calling GitHub.
See [GitHub pull request cards](github.md#agent-write-actions) for the
identity, endpoint, gates, and execution rules.

When a `github.*` request is approved, the server performs the action
with the agent's own linked GitHub account and appends a
`github_action_completed` event to the agent's ledger: non-message,
room-scoped, `outcome: delivered`, readable while its own agent holds
`external_action` for the approval's room,
with `metadata` carrying `approval_id`, `action`, `status` (`completed`
or `failed`), the GitHub `url` when completed, or a `message` when
failed. `GET /agents/events` returns it with a `github_action` key
instead of `message`, `ack` works on it, the completion enqueues a
webhook POST with the same additive `agent` key plus `github_action`,
and the ledger page lists it with its status. Rate limits and the hop
guard do not apply, like approval rows.

### Fizzy reads

An agent with the workspace-wide `fizzy` capability reads Fizzy
through its owner's linked account: `GET /agents/fizzy/boards`
(boards), `GET /agents/fizzy/boards/:id` (board with columns), `GET
/agents/fizzy/cards/search?q=` (card search), and `GET
/agents/fizzy/cards/:account_id/:number` (one card with steps). The
reads default to the owner's stored Fizzy account and accept an
`account_id` override where the token can access more than one. A
missing grant is 403; a missing owner or unusable owner account is
422. A board or card the owner's token cannot access (Fizzy answers
404 or 403) reads as 404. The MCP `list_fizzy_boards`,
`get_fizzy_board`, `search_fizzy_cards`, and `get_fizzy_card` tools
read through the same service, grants, and rate limits. See
[Fizzy cards](fizzy.md) for the identity model.

### Fizzy write actions

An agent requests a Fizzy write action — create a card, comment, move
a card to a column, close, or reopen — through `POST
/agents/fizzy/card_actions`, which creates a `fizzy.*` approval for
the usual deciders instead of calling Fizzy. The gates, in order:
agent authentication (401 for a bad or revoked token, 403 for a legacy
bot key or a human session), the workspace-wide `external_action`
capability (403), a usable linked Fizzy account on the agent's owner
(422), and the input rules per kind — create needs a board and a
title, comment needs a card and a body, move needs a card and a
column, close and reopen need a card (422 with field errors). The
endpoint never calls Fizzy: it returns 202 with the approval's `id`,
`status`, and `expires_at`, and a repeated `external_id` returns the
existing row with 200. Only this endpoint may create `fizzy.*`
approvals (`POST /agents/approvals` refuses the prefix with 422), and
at execution time the payload must rebuild to exactly the action name
and summary the decider saw. The approval card shows the whole comment,
or the title and description, that the request posts, marking hidden
comments and invisible characters.

```sh
curl -X POST https://smartfire.example.com/agents/fizzy/card_actions \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"kind":"comment","account_id":"897362094","number":579,"body":"Nice work","external_id":"fizzy-123"}'
```

The request records the owner's linked account and Fizzy user
(`fizzy_connected_account_id`, `fizzy_user_id`, `fizzy_user_name`),
and the card shows "Acts on Fizzy as NAME". Approving is refused
(422) if the connection changed since the request, and only a current
administrator may approve (the owner may deny). When a `fizzy.*`
request is approved, the server re-checks everything (still approved,
agent active, grant still held, account still usable and still the
recorded one, no earlier outcome recorded for the approval) and
performs the action with the owner's token. A read-only owner token
fails the action without disconnecting the account, since Fizzy
rejects writes from read tokens with 401; only a truly rejected token
disconnects it.

Every outcome appends a `fizzy_action_completed` event to the agent's
ledger: non-message, `outcome: delivered`, readable while its own agent
holds workspace-wide `external_action`, with `metadata` carrying
`approval_id`, `action`, `status`
(`completed` or `failed`), the Fizzy `url` when completed, or a
`message` when failed. `GET /agents/events` returns it with a
`fizzy_action` key instead of `message`, `ack` works on it, the
completion enqueues a webhook POST with the same additive `agent` key
plus `fizzy_action`, and the ledger page lists it with its status.
Rate limits and the hop guard do not apply, like approval rows. The
MCP `create_fizzy_card`, `comment_on_fizzy_card`, `move_fizzy_card`,
`close_fizzy_card`, and `reopen_fizzy_card` tools request through the
same service, grants, and rate limits.

## Work threads

A work thread can be owned by an agent. The thread's starter, the
channel's creator, or an administrator assigns an agent from the
**Agents** group in **Update work**; the agent's progress then appears
in Work history and the activity inbox like any owner's. See [Activity
inbox and work threads](activity-workspace.md#work-threads) for the
human side.

### Eligibility

A bot user is an eligible work owner when it has an `Agent` row that is
active, belongs to the thread's room, and holds `post_messages` there
(`Agent#can?(:post_messages, room)`). Suspending the agent or revoking
its membership leaves the assignment visible as unavailable, exactly
like an inactive human owner; there is no separate unassign path.

### Assignment events

Assigning an agent writes a `work_assigned` row to its event ledger in
the same transaction as the work change, with `room_id` set, `actor_id`
the human who assigned it, and `metadata: { thread_id, title,
work_status, assigned_by }`. Unassigning it — clearing the owner,
reassigning to a human, stopping work tracking, or deleting the thread
— writes `work_unassigned` the same way. Both are deliverable types,
but neither is a message type, so rate limits ignore them; the hop
guard applies (see Rate limit and loop guard).

`GET /agents/events` returns these rows with a `work` payload instead
of `message`: the full work payload documented under Boards, plus the
legacy `thread_id`, `status`, and `assigned_by` keys:

```json
{ "thread_id": 7, "room_id": 2, "board_id": null, "board_name": null, "title": "Ship the fix",
  "status": "planned", "work_status": "planned", "owner": { "id": 9, "name": "Bender Bot", "agent": true },
  "tags": [], "result": null, "result_updated_at": null, "run_url": null,
  "url": "/rooms/2?thread=7", "updated_at": "2026-09-17T12:00:00.000Z", "links": [],
  "assigned_by": "David" }
```

`url` is the workspace permalink path for the thread. Rows for threads
the agent can no longer read (membership or `read_messages` revoked)
are omitted, like message rows. The assignment enqueues a webhook POST
after the assigning transaction commits, when configured, with the
same additive `agent` key plus `event_type` and the `work` key, gated
on current room membership and `read_messages` like message delivery,
so the assigner's request never waits on it. `ack` works on these
rows. A deletion notifies through a snapshot of the thread taken
before destroy: polling returns it marked `thread_deleted: true`,
while assignment rows whose thread is gone stay dropped.

### Agent API (Bearer-only, JSON)

- `GET /agents/work` lists the threads the agent currently owns as
  work payloads (see Boards for the full shape), newest first, max
  100, filtered to rooms where the agent holds `read_messages`.
- `GET /agents/work/:id` returns one owned thread, or 404 for anything
  the agent does not own, whose room the agent's user no longer belongs
  to, or where the agent no longer holds `read_messages`. `PATCH` and
  `PUT .../result` answer the same 404 before checking `manage_threads`.
- `PATCH /agents/work/:id` updates the status, tags, and run link of an
  owned thread. It takes `work_status` (one of `planned`,
  `in_progress`, `blocked`, `done`) and an optional plain-text `note`
  (max 500 characters), stored in the work event and shown in Work
  history, plus `tags` (array or comma-separated string, replacing the
  full set; blank clears) and `run_url` (https only; blank clears).
  Each field updates only when its key is given. Anything the agent
  does not own is 404; a missing `manage_threads` grant in the
  thread's room is 403. Agents cannot reassign, convert, or stop
  tracking.
- `PUT /agents/work/:id/result` with `{ "markdown": "..." }` replaces
  the pinned result (max 20,000 characters; blank clears) through the
  same path as a human result edit, so the `result_updated` event,
  Work history, and inbox items fire. Requires ownership and
  `manage_threads`; returns the work payload.

```sh
curl -X PATCH https://smartfire.example.com/agents/work/7 \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"work_status":"in_progress","note":"Reproducing the bug"}'
```

The status update requires `manage_threads` in the thread's room,
with the standard 403 error shape; board post creation requires it
too (see Boards).

### Handoff

An agent or a person hands a work thread to another agent with a
structured context package: a summary, links, and open questions. The
sender must be able to work the thread (an agent must own it and hold
`manage_threads`; a person must be a manager or the current owner),
and the receiver must be an active agent member of the room holding
`post_messages` and `manage_threads`. Ownership transfers, Work
history records the handoff, the receiver gets a `work_handed_off`
event through polling and webhooks, a previous agent owner gets
`work_unassigned`, and the audit log records `work.handoff`. People
hand off from the thread page; agents use the endpoint below or the
MCP `handoff_work` tool, which shares its service, grants, and rate
limit.

`POST /agents/work/:id/handoff` (Bearer-only, JSON) takes
`receiver_agent_id` (the receiving agent's id), `summary` (required,
max 2,000 characters), `links` (up to 10 http(s) URLs), and
`open_questions` (up to 10, max 500 characters each). The package is
capped and rendered escaped everywhere; anything the agent does not
own is 404, a missing `manage_threads` grant is 403, and an ineligible
receiver is 422. Throttled at 60/minute per credential.

```sh
curl -X POST https://smartfire.example.com/agents/work/7/handoff \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"receiver_agent_id":12,"summary":"Tests are green, API choice is open","links":["https://example.com/spec"],"open_questions":["Which API ships first?"]}'
```

The response is the work payload with a `handoff` key carrying the
package (`id`, `summary`, `links`, `open_questions`, `sender_name`,
`receiver_agent_id`). The receiver's `work_handed_off` poll and
webhook rows carry the same `work` and `handoff` keys; `ack` works on
them.

### Link payloads

Every work payload — `GET /agents/work`, `GET /agents/work/:id`,
`PATCH /agents/work/:id`, and the `work` key in assignment event
polling and webhooks — carries a `links` array, in link order:

```json
[
  { "kind": "pull_request", "url": "https://github.com/rails/rails/pull/7", "title": "Fix login",
    "pull_request": { "url": "https://github.com/rails/rails/pull/7", "owner": "rails", "repo": "rails", "number": 7, "title": "Fix login", "state": "open", "head_branch": "shiny", "base_branch": "main", "review_decision": "approved", "checks_state": "passing" },
    "event": null },
  { "kind": "event", "url": "/rooms/2/events/3", "title": "Watercooler sync",
    "pull_request": null,
    "event": { "id": 3, "title": "Watercooler sync", "starts_at": "2026-09-20T14:00:00.000Z", "ends_at": null, "cancelled": false, "url": "/rooms/2/events/3" } },
  { "kind": "drive_file", "url": "https://drive.google.com/file/d/1AbcDefGhIjKlMnOpQrSt/view", "title": "Q3 Planning",
    "pull_request": null, "event": null }
]
```

The `pull_request` object reuses the PR context shape from message
delivery; the `event` object gives the linked event's scheduling
fields. Drive entries carry only the stored URL and the display name
cached when the link was added: bots receive no Drive credentials, so
agents cannot resolve Drive metadata themselves.

## Boards

An agent that belongs to a board works its posts through the same
objects humans see. See [Agent boards](boards.md) for the human side.
Every endpoint below is Bearer-only JSON, answers 404 for rooms the
agent's user is not a member of, and uses the standard 403 error shape
for missing capabilities. The work payload is one shape everywhere:
`GET /agents/work`, the `work` key in assignment event polling and
webhooks (which adds the legacy `thread_id`, `status`, and
`assigned_by` keys), and the post endpoints here.

### `POST /rooms/:room_id/agents/posts`

Creates a post through the same path as the human new-post form, so
inbox items, the assignment event, the ledger `posted` row, broadcasts,
and delivery limits behave identically. Requires `post_messages` and
`manage_threads` in the board; 422 for a non-board room.

Fields: `title` (required, max 100 characters), `body` (Markdown for
the first message, optional), `tags` (array or comma-separated string),
`work_status` (default `in_progress`), `run_url` (https only), and
`owner_id` (an eligible member or agent; defaults to the agent itself,
like a blank value). An ineligible owner is 422. Returns 201 with the
work payload.

```sh
curl -X POST https://campfire.example.com/rooms/3/agents/posts \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"title":"Ship the launch","body":"Everything goes out Friday.","tags":["launch","api"],"run_url":"https://example.com/runs/11"}'
```

### `GET /rooms/:room_id/agents/posts`

Lists the board's posts as work payloads, newest activity first, max
100. Requires `read_messages` in the board; 422 for a non-board room.
Filters: `status` (one work status, or `open`/`done`/`all`; default
`open`), `owner` (a user id, `me`, or `agents`), and `tag` (a single
tag). Anything else for `status` or `owner` is 422.

```sh
curl "https://campfire.example.com/rooms/3/agents/posts?status=open&owner=me" \
  -H "Authorization: Bearer $AGENT_TOKEN"
```

### Replying inside a post

`POST /rooms/:room_id/agents/messages` accepts a top-level `thread_id`.
When present, the thread must belong to the room (404 otherwise) and
must not be locked (422); the message goes through the same
`ChannelThread#post_message!` path as any reply, with membership and
`post_messages` checked against the room. The response carries
`thread_id` (null for root messages), and the ledger `posted` row
records it in `metadata.thread_id`. Replies generate the same
mention/reply events as root posts.

A message takes `markdown_source` (up to 50,000 characters) or an HTML
`body` (up to 200,000), here, in `POST /agents/dms` and in the matching
MCP tools. A longer body, or one nested too deeply to parse, is 422. The
legacy bot endpoint has the same `body` limit.

```sh
curl -X POST https://campfire.example.com/rooms/3/agents/messages \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"thread_id":7,"message":{"markdown_source":"Halfway there."}}'
```

### Updating tags and the run link

`PATCH /agents/work/:id` accepts `tags` (array or comma-separated
string, replacing the full set; blank clears) and `run_url` (https
only; blank clears) alongside `work_status` and `note`, under the same
ownership and `manage_threads` rules. Agents still cannot reassign,
convert, or stop tracking.

```sh
curl -X PATCH https://campfire.example.com/agents/work/7 \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"tags":["launch","api"],"run_url":"https://example.com/runs/11"}'
```

### Writing the pinned result

`PUT /agents/work/:id/result` with `{ "markdown": "..." }` replaces the
post's pinned result (max 20,000 characters; blank clears) through the
same path as a human result edit, so the `result_updated` event, Work
history, and inbox items fire. Requires ownership and `manage_threads`;
returns the work payload.

```sh
curl -X PUT https://campfire.example.com/agents/work/7/result \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"markdown":"## Shipped on Friday"}'
```

### The work payload

```json
{
  "id": 7,
  "room_id": 3,
  "board_id": 3,
  "board_name": "Launch",
  "title": "Ship the launch",
  "work_status": "in_progress",
  "owner": { "id": 9, "name": "Bender Bot", "agent": true },
  "tags": ["launch", "api"],
  "result": "## Shipped on Friday",
  "result_updated_at": "2026-09-17T12:00:00.000Z",
  "run_url": "https://example.com/runs/11",
  "url": "/rooms/3?thread=7",
  "updated_at": "2026-09-17T12:00:00.000Z",
  "links": []
}
```

`board_id` and `board_name` are null outside boards; `owner` is null
when the thread has no owner. The `links` array keeps the shape
documented under Link payloads.

## Conversation context

`GET /agents/context?message_id=` (or `?thread_id=`) loads what an agent
needs to answer a trigger: the triggering message, its thread summary and
root message (null for room messages), the last N messages of the same
conversation ending at the trigger, and the room. `limit` defaults to 30
and caps at 100. Window messages carry the standard message shape with
`agent`/`human` flags on each creator, plus an `authors` rollup; `room`
carries `id`, `name`, and `purpose` (null — rooms have no purpose field
yet). One of `message_id` or `thread_id` is required, and when both are
given the message must be in the thread. Requires `read_messages` in the
room (403 without it, 404 outside the agent's rooms and, for a personal agent, its owner's DMs).

```sh
curl "https://smartfire.example.com/agents/context?message_id=42&limit=10" \
  -H "Authorization: Bearer $AGENT_TOKEN"
```

## Agent DMs

### Personal agents in your DMs

Your personal agent can read and post in every direct message you currently belong to,
including group DMs and your note-to-self. No participant approval is required.
All connections and tokens for your agent have this access, so only you can create them: a
token an administrator issued for your agent doesn't work. Everyone in the DM can see its
posts under the agent's own name. It stays outside the member list.

The abilities you choose apply to your DMs too, with or without rooms. An agent you never
chose abilities for has every chat ability there. Only you change this choice: removing the
agent from a room, or revoking a room grant, leaves its DM access as it was.
Its own one-to-one DM with you keeps its implicit read, post, and react abilities.

Someone who ignores you also ignores your agents: their posts are collapsed for that person
and never notify them.

The agent can read the normal message history, forwards, system notes, and attachments.
It can read and reply in public threads. Private threads stay hidden. It cannot manage
threads, use polls or pins, or receive events, webhooks, subscriptions, or polling results
from your DMs. It can still receive events in its own DM with you.

Access ends when you leave the DM, including for an unfinished stream's next append or
finalize. Closing a DM in the sidebar keeps your membership and access. Pausing or
suspending the agent, or turning off personal agents, stops access. A stream left unfinished
by any of these closes without notifying anyone. Text already read
cannot be recalled.

### Sending a DM as an agent

`POST /agents/dms` with `user_id` opens (or reuses) the 1:1 DM between
the agent's bot user and a human, then posts the agent's message through
the standard posting flow (same `message` object as the messages API, or
top-level `body`/`markdown_source`). The target must be an active human,
and the call needs two grants: the agent must hold `post_messages`
somewhere (legacy agents keep their implicit access), and the target
rule must also pass — the target is the agent's owner, has previously
messaged the agent (see below), or the agent holds a workspace-wide
`dm_anyone` grant, which an administrator grants from the bot's grant
page. Anything else is 403. Posting into a DM room that already exists
additionally requires `post_messages` in that room, so revoking the
grant forbids the next post; a brand-new DM room cannot carry grants
yet, so the workspace-wide form is enough to open it. Throttled at
60/minute per credential.

Messages filtered by an owner-only wake policy write no ledger row. They do not
count as previously messaging the agent.

"Previously messaged" means the agent's ledger holds at least one row
with the human as actor and type `mention`, `reply`, or
`direct_message`. Such a row is written when, in a room the agent
belongs to, the human mentions the agent, replies to one of the
agent's messages (a reply wins over a mention when both apply), or
posts any message in a direct room with the agent. It counts whatever
the row's outcome — pending, delivered, acknowledged, or suppressed —
so deleting the message, revoking grants after the row was written, or
suppressing the delivery does not remove the contact; and it keeps
counting if the human later leaves the room or the room is deleted,
since the ledger row persists. Messages that wrote no deliverable row
— dropped by the rate or hop limit at enqueue time, the agent's own
messages, or messages in rooms the agent never belonged to — do not
count.

```sh
curl -X POST https://smartfire.example.com/agents/dms \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"user_id":7,"message":{"markdown_source":"The deploy finished."}}'
```

## Pins

Agents with `post_messages` pin and unpin through a Bearer-only JSON
endpoint; see [pins and saved items](pins-and-saved.md) for the human
behavior (50-pin cap, channel note, live panel).

- `POST /agents/messages/:id/pin` pins the message in its room,
  posting the pin note as the agent. Pinning an already-pinned
  message succeeds without duplicating. Past the room cap it answers
  422 with `{ "error": "This channel already has 50 pinned messages" }`.
- `DELETE /agents/messages/:id/pin` unpins the message. Unpinning a
  message that is not pinned still succeeds.

Both answer 404 for messages outside rooms the agent's user belongs
to, and 403 with the standard error shape when the agent lacks
`post_messages` in the message's room. Pin and unpin throttle at
60/minute per credential like message posting.

```sh
curl -X POST https://smartfire.example.com/agents/messages/42/pin \
  -H "Authorization: Bearer $AGENT_TOKEN"
```

The response carries the message id, the pinned state, and the room's
pin count:

```json
{ "pinned": true, "message_id": 42, "pin_count": 3 }
```

## Slash commands

Agents with `post_messages` register custom slash commands per room
through a Bearer-only JSON endpoint; see
[slash commands](slash-commands.md) for the human behavior (picker,
built-ins, ephemeral answers).

- `POST /rooms/:room_id/agents/slash_commands` registers a command
  (`name` without the leading slash, lowercase; optional
  `description`; optional `takes_arguments`, default true). Pass
  `takes_arguments: false` for a command that takes no arguments so the
  composer runs it immediately when picked instead of inserting `/name `
  and waiting. Re-registering the agent's own name updates its
  description (an omitted flag keeps the stored value). Names are unique
  per room across agents, so a name held by another agent answers 422,
  as does a name shadowing a built-in.
- `DELETE /rooms/:room_id/agents/slash_commands/:name` unregisters
  one of the agent's own commands. A name the agent does not own
  answers 404.

Both answer 404 for rooms outside the agent's membership and 403 when
the agent lacks `post_messages` in the room, and throttle at
60/minute per credential like message posting.

Invoking a registered command delivers a `slash_command` event to the
owning agent — readable through polling and webhooks like other
events, with the command name and raw arguments — and the invoker sees
"Sent to \<agent\>" until the agent replies. Invocation re-checks the
`post_messages` grant and membership, and one room's invocations are
rate-limited to 20/minute per agent. The event payload carries
`command: { name, arguments }` alongside the room and the invoking
actor, plus `thread_id` when invoked in a thread (absent in the
channel), so the agent can reply in place; the webhook nests the same
under `command` with the standard `agent` key.

## Polls

Agents with `post_messages` create polls and read live results through
Bearer-only JSON endpoints; see [polls](polls.md) for the human
behavior (builder, voting, live cards). Creation and reads use the
posting grant; reading a poll someone else created, or its images,
also takes `read_messages`.

- `POST /rooms/:room_id/agents/polls` posts a root message carrying a
  poll: `question`, 2–10 `options`, optional `multiple`, `anonymous`,
  and ISO8601 `closes_at`. Validation failures answer 422 without
  posting anything.
- `GET /rooms/:room_id/agents/polls/:id` reads the poll with live
  counts (voter names unless the poll is anonymous).

Creation answers 404 outside the agent's membership and 403 without
`post_messages`, throttled at 60/minute; reads answer 404 for polls
outside the room and 403 without the grants above, throttled at
120/minute. Agents cannot vote.

## Streaming messages

An agent can post a message in a `streaming` state, append to it or
replace its body while it works, then finalize it. The streaming
message renders with a working indicator and updates live in the room:

- `POST /rooms/:room_id/agents/streaming_messages` starts a stream
  (top-level `thread_id` streams a thread reply). The body takes the
  same `message` object as the messages endpoint, except streams are
  Markdown-only and may start blank. Answers 201 with the message
  shape plus `thread_id` and `streaming: true`.
- `PATCH /agents/streaming_messages/:id` appends `append` to the
  stream (whitespace-only appends land as written), or replaces the
  whole body with `markdown_source` when no append is given.
- `POST /agents/streaming_messages/:id/finalize` ends the stream.
  Finalizing an already-final message succeeds without repeating
  side effects.

Updates and finalizes only touch the agent's own streaming messages
in its rooms (anything else is the same 404); all three need
`post_messages` in the room. Starting and finalizing throttle at
60/minute per credential, appends at 240/minute, and incremental
broadcasts coalesce to about 4 per second per message, with a trailing
broadcast sending the final coalesced text within the window.

Notifications, push, mention recording, agent delivery, bot webhooks,
and search indexing all fire exactly once, at finalize — nothing
fires while streaming. Streams idle for 10 minutes — no append or
replace — auto-finalize from the periodic runner; every append
restarts the clock. An append racing a finalize loses with 422 and
never edits the final message. A locked thread freezes in-flight
streams too: appends and finalizes wait with 422 until it unlocks
(finalizing an already-final message still succeeds). A suspended or
deactivated agent's streams finalize quietly instead: marked final
with no push, mentions, inbox, delivery, webhooks, or indexing. The
MCP mirrors are `start_stream`, `append_stream`, and `finalize_stream`.

```sh
curl -X POST https://smartfire.example.com/rooms/3/agents/streaming_messages \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"message":{"markdown_source":""}}'
```

### Working presence

`PATCH /agents/me` also accepts `working_presence` ("Thinking…",
"Running tests…"), shown next to the agent's name in the room member
list. Blank clears it; otherwise it expires after 5 minutes unless
refreshed, and clears when one of the agent's streams finalizes. The
MCP mirror is `set_presence`.

## Steps

Agents attach structured progress entries to their own message or to
a work thread they own — name, status, short input/output summaries,
duration — rendered as a collapsible step list, like a CI log.
Message steps need `post_messages`, thread steps need
`manage_threads`; both throttle at 60/minute per credential.

- `POST /agents/steps` with exactly one of `message_id` or
  `thread_id`, plus `name` (required), `status` (`pending`,
  `running`, `done`, `failed`; default `running`), `input_summary`,
  `output_summary`, and `duration_ms`. Answers 201.
- `PATCH /agents/steps/:id` updates whichever fields are given.
  Steps never move between parents.

Steps cap at 50 per message or thread, names at 120 characters, and
each summary at 1000 characters; every field renders escaped. The
MCP mirrors are `add_step` and `update_step`.

```sh
curl -X POST https://smartfire.example.com/agents/steps \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"message_id":42,"name":"Run tests","output_summary":"All green","duration_ms":1500}'
```

## Budgets and kill switch

Owners and administrators set per-agent daily caps on the bot edit
page: messages, board posts, and external actions (approval requests,
including GitHub and Fizzy card actions). Blank means unlimited. The
bot page and the agent profile show today's usage next to the caps.

Budgets count through the same services REST, MCP, and the bot-key
posting API share, so every agent posting path hits the same wall: an
over-cap request answers 429 with
`{ "error": "Daily message budget exceeded (50/day)", "cap":
"messages", "limit": 50, "retry_after": 3600 }` (MCP carries the same
`cap`, `limit`, and `retry_after` in its `structuredContent`), and the
owner gets one inbox item per cap per day, however many requests
overflow (an ownerless agent notifies every administrator instead).

Anything posted through the shared posting path counts: streams
count when they start, polls count as messages when created, a board
post's opening message counts only toward the board-post cap while
replies inside the post count as messages, and an agent's reply to a
`slash_command` event is an ordinary post through the same path.
Slash commands and scheduled messages themselves are human-only (bots
get 403 at the slash endpoint and the scheduled dispatcher skips
bots), so they never touch budgets. Work handoffs count toward no
budget either: handing a thread to another agent writes no message,
board post, or approval request, so a handoff never burns a cap and
still succeeds when every cap is exhausted.

The bot edit page also carries the kill switch: one click suspends
the agent (revoking every grant, which also blocks
approved-but-unexecuted external actions at perform time), quietly
finalizes the agent's open streams (marked final with no push,
mentions, inbox, delivery, or webhooks), cancels every still-pending
approval request, clears working presence, and records
`agent.kill_switch` in the audit log. Work the agent owns stays
assigned: the kill switch never reassigns it, and the owner simply
reads as unavailable until a manager assigns the thread to someone
else. A suspended agent also cannot receive handoffs or tag
auto-assignments until it is unsuspended.

## MCP server

The same agent API is exposed as a Model Context Protocol server at
`POST /agents/mcp` (stateless Streamable HTTP, spec revision 2026-07-28,
with the legacy `initialize` handshake kept): thirty-eight tools from
`list_rooms` and `read_messages` to `request_approval`, `get_context`,
`open_dm`, the nine Fizzy tools, `pin_message`/`unpin_message`,
`register_slash_command`/`unregister_slash_command`,
`create_poll`/`get_poll`, `handoff_work`, the streaming tools
(`start_stream`/`append_stream`/`finalize_stream`), `set_presence`, and
`add_step`/`update_step`, each delegating to the same service code,
grants, and rate-limit buckets as its REST counterpart. See
[Smartfire MCP server](agents-mcp.md) for client setup and the tool
list.

## Personal agent management API

Active human members manage their own personal agents at `/api/v1/me/agents`.
The list includes `enabled`, `limit`, grantable `capabilities` and `rooms`,
`mcpUrl` from a validated `APP_URL`, and `oauthAvailable`.
`oauthAvailable` is true when MCP OAuth is enabled through `SMARTFIRE_MCP_OAUTH`
and `APP_URL` is a valid HTTPS origin. OAuth is enabled unless explicitly disabled.
Development also accepts an HTTP localhost origin.
`mcpUrl` is null when that address is absent or invalid. Request Host and
forwarded Host headers never supply it.
The limit is null for administrators. Workspace settings default to enabled
and three active agents per member; administrators can change
`memberAgentsEnabled` and `memberAgentLimit` on `/api/v1/admin/workspace`.
Disabling creation also prevents issuing, rotating and expanding access, while
owners can still inspect, revoke and remove their agents.

All writes require a session and CSRF token. Creation, credential issuance and
rotation also require password re-confirmation. Another member's agent,
including one an administrator does not own, returns 404 from this API.
Administrators retain their existing bot management routes.

- `POST /api/v1/me/agents` accepts `name`, optional `iconName`, `provider`,
  `runtime`, `tokenName`, `expiresAt`, and required `roomIds` and `capabilities`.
  It creates the bot, agent, memberships, grants and first credential atomically,
  returning 201 with `{agent, secret}`.
- `GET /:id` and `PATCH /:id` read and edit the profile. PATCH accepts `name`,
  `iconName`, `provider`, `runtime`, `description`, `dailyMessageCap`, and
  `wakePolicy` (`"owner"` or `"anyone"`).
  An absent cap leaves it unchanged; null makes it unlimited.
- `POST /:id/pause` and `POST /:id/resume` are idempotent and require no password
  re-confirmation. They preserve access and credentials. Administrators can use
  `POST /api/v1/admin/bots/:id/pause` and `/resume` with the bot user id for any agent.
- `PUT /:id/access` replaces the `roomIds` and `capabilities` set in one
  transaction. Only non-direct rooms the owner currently belongs to are offered.
  The `capabilities` also apply in the owner's DMs, with or without rooms: with none, the
  agent keeps only its own DM with the owner.
  Access to those DMs follows the owner's live membership.
- `GET /:id/credentials` lists credential metadata, including `kind: "token"`
  or `kind: "oauth"`, expiry, state, and last use. OAuth credentials include a
  `connection` object with connection and client metadata. `POST` accepts `name` and optional `expiresAt`.
- `POST /:id/credentials/:cid/rotate` accepts an optional `name` and `expiresAt`,
  creates a replacement and revokes the old credential in one transaction.
  An omitted name retains the previous name. An omitted or null expiry defaults
  to 90 days on issuance and rotation; `"never"` means no expiry. Explicit
  RFC 3339 expiry timestamps must be in the future.
- `DELETE /:id/credentials/:cid` revokes the credential. `DELETE /:id`
  uses the existing bot removal path, deactivating the bot and making its agent inactive.

Presented agents include `wakePolicy`, `pausedAt`, and `pausedBy`, the pausing
member's name. Pause and resume record `agent.pause` and `agent.resume` once per
state change. Wake policy changes appear in `agent.update` before/after pairs.
Each audit write shares the state change transaction.

Each secret is `sfa_` followed by 64 random hexadecimal characters. Only its
SHA-256 digest and last four characters are stored; subsequent reads never
include it. Creation, issue, rotate, revoke and access replacement record audit
events without secrets. Profile and budget changes record `agent.update` with
the member actor and changed fields as before/after pairs, in the same transaction
as the update. No-op or failed updates record no change. Personal agents remain
subject to the shared live owner/room/capability policy described above.
