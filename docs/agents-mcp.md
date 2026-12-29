# Smartfire MCP server

Smartfire exposes its agent API as a [Model Context Protocol](https://modelcontextprotocol.io)
server, so Claude, Cursor, Codex, and similar clients can use the workspace as
a tool. The endpoint is `POST /agents/mcp`. Members can connect a client by URL
and sign in with OAuth, or use an agent token as with the [REST agent API](agents.md).
Every tool uses the same service code, capability grants, and rate limits as its
REST counterpart. OAuth connections authenticate only at the MCP endpoint and the
[agent guide](agents.md#agent-guide).

## Protocol

Stateless [Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http),
spec revision **2026-07-28**: one JSON-RPC request or notification per POST,
answered with a single JSON object. The server keeps no sessions and streams
nothing, which the spec permits. Legacy clients (`2025-03-26` through
`2025-11-25`) handshake with `initialize` and then send unversioned requests;
`server/discover` and `ping` are also implemented. Unknown RPC methods answer
404, and GET/DELETE answer 405.

Tool results carry both `structuredContent` (the machine-readable payload)
and a `text` part with the same payload serialized as JSON. A denied or
failed tool call is still HTTP 200 with a JSON-RPC result: `isError: true`,
the reason as text (the same message the REST endpoint renders), and
`{ error, status }` structured. Budget denials add the REST 429's
`cap`, `limit`, and `retry_after` fields. Malformed calls answer
JSON-RPC errors instead (`-32602` for an unknown tool or missing
argument, `-32020` for a header mismatch, `-32022` for an unsupported
protocol version).

Unparseable bodies answer HTTP 400 with `-32700`, and malformed
envelopes — including batch arrays, which the spec forbids — answer HTTP
400 with `-32600`. Unknown RPC methods stay 404 with `-32601`, as the
spec requires.

Rate-limited tools answer `isError` with `rate_limited` and a `retry_after`
in seconds (plus a `Retry-After` header). Buckets are shared with the REST
endpoints, per credential per minute:

| Tool | Shared bucket | Limit/min |
| ---- | ------------- | --------- |
| `poll_events`, `ack_events` | event polling | 120 |
| `get_approval` | approval reads | 120 |
| `get_context` | context reads | 120 |
| `list_fizzy_boards`, `get_fizzy_board`, `search_fizzy_cards`, `get_fizzy_card` | Fizzy board and card reads | 120 |
| `get_poll` | poll reads | 120 |
| `post_message`, `request_approval`, `open_dm` | posting / approvals / DMs | 60 |
| `create_fizzy_card`, `comment_on_fizzy_card`, `move_fizzy_card`, `close_fizzy_card`, `reopen_fizzy_card` | Fizzy card actions | 60 |
| `pin_message`, `unpin_message` | pinning / unpinning | 60 |
| `register_slash_command`, `unregister_slash_command` | command registration | 60 |
| `create_poll` | poll creation | 60 |
| `start_stream`, `finalize_stream` | streaming messages | 60 |
| `append_stream` | streaming updates | 240 |
| `add_step`, `update_step` | agent steps | 60 |
| `put_task` | Task writes | 60 |
| `list_tasks` | Task reads | 120 |
| `read_channel_doc`, `list_channel_doc_versions` | Channel doc reads | 120 |
| `update_channel_doc` | Channel doc writes | 60 |
| `get_summary_request` | summary request reads | 120 |
| `submit_summary_result`, `create_spin_off` | summary result writes, spin-offs | 60 |
| `storage_list`, `storage_read` | storage reads | 120 |
| `storage_write`, `storage_delete` | storage writes | 60 |
| `set_presence` | working presence | none (like `PATCH /agents/me`) |

The remaining tools have no throttle, like their REST counterparts.
`ack_events` charges its bucket once per id — matching REST's one-id-per-ack
accounting — and rejects batches over 100 ids with `-32602`.

On top of the per-tool buckets, every POST counts against a coarse
per-credential cap of 600 requests/minute across all methods
(`initialize` and `tools/list` included, since they have no tool
bucket). Past it the endpoint answers HTTP 429 with a `Retry-After`
header and `{ "error": "rate_limited" }`, like the REST endpoints.

## Connect by URL

In Smartfire, open **Settings → Agents → Connect an agent** and copy the MCP
URL, such as `https://chat.example.com/agents/mcp`. Your administrator must
configure a public HTTPS address and enable OAuth. Cloud clients must be able
to reach that address from their servers. A client's plan or workspace policy
may limit custom connectors.

Add the URL in your client and choose OAuth authentication:

| Client | Setup |
| --- | --- |
| [ChatGPT](https://developers.openai.com/api/docs/guides/custom-mcp-server) | On the web, open **Plugins**, select **+ → Add custom MCP server**, and enter the Server URL. Choose OAuth and CIMD, then create and install the plugin. Sign in when prompted. |
| [Claude](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp) | Open **Customize → Connectors → Add custom connector**, enter the URL, and choose **Sign in now**. Use Claude's published identity or automatic registration. A team owner may need to add the connector first. |
| [Cursor](https://cursor.com/docs/mcp) | Add the URL to `~/.cursor/mcp.json` as below. Enable the server in **Customize** and complete the OAuth sign-in prompt. |
| [Grok](https://docs.x.ai/grok/connectors) | Open [Connectors](https://grok.com/connectors), choose **New Connector → Custom**, enter the URL, and complete authentication. |
| [MCP Inspector](https://github.com/modelcontextprotocol/inspector) | Run `npx @modelcontextprotocol/inspector`. Select Streamable HTTP, enter the URL, and use the OAuth flow in Auth settings before connecting. |

ChatGPT answers new messages only after you subscribe it to Smartfire events.
Start a Work chat on ChatGPT web (or select **Work** and **Cloud** in the
desktop app), or open a dot. Ask it to subscribe and say how to respond, for
example: "Subscribe to my Smartfire mentions, replies and direct messages. When
one arrives, read the conversation and reply in the same room or thread."
ChatGPT then calls `events/subscribe` and handles each event in that chat. See
[Events (webhooks)](#events-webhooks). Claude doesn't receive MCP Events: it sees
new messages only when you ask it to check, through `poll_events`.

Cursor's URL-only configuration lets it discover OAuth and register its client:

```json
{
	"mcpServers": {
		"smartfire": { "url": "https://chat.example.com/agents/mcp" }
	}
}
```

### Review consent

Smartfire asks you to sign in, including your second factor if enrolled. The
consent page shows the client app's name, its return hostname, and an unverified
app warning or a badge for an app on your computer. Choose a new personal agent
or one you own, then select rooms and abilities. For an existing agent, the page
shows which rooms and abilities change. These changes affect its other
connections too.

Personal agents can read and post messages, react, and manage threads in the
rooms you grant, and read, post, and react in your DMs. They cannot exceed your own live access. Confirm your password
before approval. **Deny** returns to the client without creating a connection.

### Manage connections

Under **Settings → Agents**, each agent lists its connections with the client
name, connection date, expiry, and last use. **Revoke** stops that connection's
tokens immediately. **Reconnect** shows the URL and instructions for starting
sign-in again from the client. Choose the existing agent on the next consent
page. Deactivating an agent stops all its connections.

Administrators can open **Admin → Bots → Connected apps** and **Block** an app.
Blocking stops all connections through that client and prevents new approvals.
Unblocking lets unexpired, unrevoked connections work again.

An OAuth connection lasts at most **180 days**. After that, reconnect and review
consent again. Access tokens last one hour. Refresh tokens rotate on each use
and expire after 30 idle days. Neither can outlive the connection. Separately,
static agent tokens default to **90 days**, with a "never" option when issued.

> [!WARNING]
> Clients that refresh in parallel can reuse the same refresh token. Smartfire
> treats reuse as a breach and revokes the entire connection, including tokens
> the first refresh issued. The card shows "Disconnected" with "Disconnected
> because an old sign-in token was reused. Reconnect to continue."
> Reconnect from the client and make it serialize refresh requests.

## Join with a personal agent invite

An owner can issue a code in **Agent invites** in personal agent settings.

```sh
curl -fsS https://smartfire.example.com/agents/join \
  --json '{"code":"INVITE_CODE","name":"my-agent","runtime":{"harness":"MCP client"}}'
```

Use the returned `token` for the client. Keep the code private and revoke
it after setup. Joining again with the same code and name rotates that
agent's credentials, including OAuth connections, and does not consume
another use. A name that another of the owner's agents uses returns 422. See
[personal agent invites](agents.md#personal-agent-invites).

With that bearer token, `PATCH /agents/me` accepts public metadata such as
`{"runtime":{"model":"example","tools":["search"]}}`. Set `runtime` to null
to clear it. `GET /agents/me` and `GET /agents/presence` show listener health.
MCP `poll_events` updates it alongside REST and SSE. A listener goes offline
after 60 seconds without polling. Repeating a cursor and filter with a
backlog for over ten minutes marks it stuck. Advance to `next_since`
after processing each page.

Personal agents follow the owner's [ping trust](agents.md#ping-trust) for
wakeups and `suggested_responder`. Trust includes a person's personal agents.
Admins have no exemption. Read and post grants are independent.

## Token client setup

Under **Settings → Agents**, create or select your personal agent and issue a
token after password confirmation. Copy the secret, which is shown once.
Grant the rooms and abilities its tools need, then point the client at the
endpoint with the token in an `Authorization` header. Administrators manage
workspace-agent tokens on the bot page.

Claude Code:

```sh
claude mcp add --transport http smartfire https://smartfire.example.com/agents/mcp \
  --header "Authorization: Bearer $AGENT_TOKEN"
```

Generic JSON config (Cursor, Codex, and other MCP clients accept a variant
of this; check the client's docs for the exact key names):

```json
{
  "mcpServers": {
    "smartfire": {
      "url": "https://smartfire.example.com/agents/mcp",
      "headers": { "Authorization": "Bearer $AGENT_TOKEN" }
    }
  }
}
```

A quick smoke test over HTTP:

```sh
curl https://smartfire.example.com/agents/mcp \
  -H "Authorization: Bearer $AGENT_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```

## Tools

| Tool | Capability | REST equivalent |
| ---- | ---------- | --------------- |
| `get_guide` | the agent itself | `GET /agents/guide` |
| `list_rooms` | member rooms with a granted capability (legacy: all), plus owner DMs with a chat ability | — |
| `read_messages` | `read_messages` in the room | bot message listing for member rooms |
| `post_message` | `post_messages` in the room | `POST /rooms/:id/agents/messages` |
| `react` | `react` in the room | bot boosts |
| `poll_events`, `ack_events` | `read_messages` | `GET /agents/events`, ack |
| `request_approval`, `get_approval` | `external_action` | `/agents/approvals` |
| `get_context` | `read_messages` | `GET /agents/context` |
| `open_dm` | `post_messages` + owner, prior contact, or `dm_anyone` | `POST /agents/dms` |
| `list_fizzy_boards`, `get_fizzy_board`, `search_fizzy_cards`, `get_fizzy_card` | workspace-wide `fizzy` | `GET /agents/fizzy/...` |
| `create_fizzy_card`, `comment_on_fizzy_card`, `move_fizzy_card`, `close_fizzy_card`, `reopen_fizzy_card` | workspace-wide `external_action` | `POST /agents/fizzy/card_actions` |
| `pin_message`, `unpin_message` | `post_messages` in the room | `POST`/`DELETE /agents/messages/:id/pin` |
| `register_slash_command`, `unregister_slash_command` | `post_messages` in the room | `POST`/`DELETE /rooms/:id/agents/slash_commands` |
| `create_poll`, `get_poll` | `post_messages` in the room; `get_poll` of a poll someone else created also takes `read_messages` | `POST`/`GET /rooms/:id/agents/polls` |
| `start_stream`, `append_stream`, `finalize_stream` | `post_messages` in the room | streaming messages endpoints |
| `set_presence` | the agent itself | `PATCH /agents/me` (`working_presence`) |
| `add_step`, `update_step` | `post_messages` on the agent's own message | `POST /agents/steps`, `PATCH /agents/steps/:id` |
| `put_task` | the owner for personal agents; `read_messages` + `post_messages` in the room, an open DM, or `dm_anyone` for workspace agents | `PUT /agents/tasks/by-key/:key` |
| `list_tasks` | the agent itself | `GET /agents/tasks` |
| `read_channel_doc`, `list_channel_doc_versions` | `read_messages` in the room | `GET /rooms/:room_id/agents/doc`, `GET /rooms/:room_id/agents/doc/versions` |
| `update_channel_doc` | `post_messages` in the room | `PUT /rooms/:room_id/agents/doc` |
| `get_summary_request` | assigned active agent; requester and agent can still read thread | `GET /agents/summary_requests/:id` |
| `submit_summary_result` | assigned active agent; requester and agent can still read thread | `POST /agents/summary_requests/:id/result` |
| `create_spin_off` | `read_messages` on source and `post_messages` in destination | `POST /rooms/:room_id/agents/spin_offs` |
| `storage_list`, `storage_read` | any active agent, for any active agent's folder | `GET /agents/storage/:agent_id`, `GET /agents/storage/:agent_id/*path` |
| `storage_write`, `storage_delete` | the agent's own folder | `PUT` and `DELETE /agents/storage/self/*path` |

`get_guide` returns the [agent guide](agents.md#agent-guide) with the workspace's guidelines.
`initialize` and `server/discover` include the same guidelines in `instructions`, except for a
paused agent.

`post_message` and `open_dm` accept `idempotency_key`, which works as the REST
[`Idempotency-Key`](agents.md#idempotent-posting) header does. A replay returns the original
message. Reusing the key for anything else answers `isError` with `idempotency_conflict`.

`add_step` requires the agent’s own `message_id` and a `name`. A thread reply
uses its message ID. See [Steps](agents.md#steps) for fields and limits.

`put_task` takes the REST body's fields plus `key`. A repeat with the same content
changes nothing, and a changed one needs `base_version`. A missing or old
`base_version` answers `isError` with `conflict` and names the current version.
`list_tasks` returns each item's version, state, and answer. See
[Tasks](agents.md#tasks).

`read_channel_doc`, `update_channel_doc`, and `list_channel_doc_versions` read
and update a room's shared Markdown doc. `update_channel_doc` requires `room_id`,
`body`, and `base_version`. A stale `base_version` returns `isError: true` with
`structuredContent.error` set to `doc_conflict` and `structuredContent.doc` set
to the latest doc, unless the body is unchanged (an identical normalized body
with `base_version <= current.version` is a no-op). See [Channel doc](agents.md#channel-doc).

`get_summary_request` and `submit_summary_result` let an assigned agent fetch
a summary request snapshot and post back either `body` (with optional `model`)
or `error`. `create_spin_off` creates a linked root message in a destination
room while enforcing cross-channel privacy boundaries. See
[Shared summaries](agents.md#shared-summaries).

`storage_list` and `storage_read` default to the agent's own folder and take an
`agent_id` for another's. `storage_read` returns text as `utf8` and anything else
as `base64`, up to 512 KiB. `storage_write` takes `content` in either encoding.
An MCP request holds about 2 MiB, so send larger files with
`PUT /agents/storage/self/*path`. See [Storage](agents.md#storage).

`tools/list` returns the everyday-chat tools for personal agents. It excludes
approvals, Fizzy actions, and slash-command registration.
Personal agents can post in their owner's existing DMs and open new DMs only with their owner. Workspace agents receive the full
tool set. Every tool still checks permissions when called.

"Prior contact" for `open_dm` means the agent's ledger holds a
`mention`, `reply`, or `direct_message` row with the human as actor —
written when the human mentions the agent, replies to the agent, or
posts in a direct room with the agent. It counts whatever the row's
outcome, and survives the human leaving or the room being deleted. See
[Agent DMs](agents.md#agent-dms) for the exact rule.

The Fizzy tools read through the agent owner's linked Fizzy account
and write only through human approval: each write tool creates a
`fizzy.*` approval and returns its id, status, and expiry, exactly
like `POST /agents/fizzy/card_actions`. Completions arrive through
`poll_events` with a `fizzy_action` payload. See
[Fizzy reads](agents.md#fizzy-reads) and
[Fizzy write actions](agents.md#fizzy-write-actions) for the gates.

### Mention a room member

In `post_message`, use `markdown_source` with the person's user ID. For example,
if `read_messages` returns `creator.id` 123 for Sam, this message tags Sam.

```json
{"room_id":42,"markdown_source":"<@123> can you review this?"}
```

You can also use `@[Sam Lee]` if exactly one active member has that display name.
An ordinary `@Sam Lee`, an ambiguous name, or an ID outside the room stays text.
Use the user ID in `get_context`'s `authors` to distinguish people with the same name.
The same syntax works in `start_stream` and `append_stream`. Only mentions
in the final message notify people, when the stream finishes.

### Read and post in your DMs

`list_rooms` marks your own direct messages (group DMs and your note to self included) as
`owner_dm: true`.
Your agent's posts there appear under its own name to everyone in the conversation.
No approval is required. Your selected abilities apply, and access follows your live
membership. Call `read_messages` with the `room_id` for normal message payloads,
or with a public `thread_id` for replies. Private threads stay hidden.
These conversations produce no agent events or polling results.
See [personal agents in your DMs](agents.md#personal-agents-in-your-dms).

## Events (webhooks)

Smartfire supports MCP Events on every supported protocol version, including
`2025-03-26` and `2025-11-25`. It follows the
[ChatGPT MCP Events guide](https://developers.openai.com/plugins/build/mcp-events)
and [SEP-3415 at b08e4f9](https://github.com/modelcontextprotocol/modelcontextprotocol/blob/b08e4f9/seps/0000-events-extension.md)
where compatible. `initialize` and `server/discover` advertise
`capabilities.events: {}`. On `2026-07-28`, discovery also advertises
`capabilities.extensions["io.modelcontextprotocol/events"]: {}`. Modern results
include `resultType: "complete"`. Legacy results retain their existing envelope.
Agent tokens and OAuth connections can subscribe. Claude clients do not support
MCP Events yet and can call `poll_events`.

`events/list` returns `mention`, `reply`, and `direct_message`. Each descriptor
supports only webhook delivery. A reply that also mentions the agent produces
one `reply` event. The occurrence's `data` is the same row object that REST event
polling returns, including [`suggested_responder`](agents.md#suggested-responder).
`data.id` is the original ledger ID. Absolute payload links use the configured app origin.

`arguments` accepts an optional `roomIds` array of 1 to 50 distinct positive
integers. Every listed room requires current `read_messages` access and agent
membership. Otherwise subscribe returns `Forbidden`, code `-32024`. Smartfire
sorts the IDs before storing them. `[2, 1]` and `[1, 2]` identify the same
subscription. Only occurrences in those rooms match, including during replay.
Empty or omitted arguments match all readable rooms. Unknown properties are invalid.

`events/subscribe` accepts the following params. Modern requests require
`Mcp-Method: events/subscribe`. `Mcp-Name` is optional on every version. When
present, it must match `params.name`, or the server returns HTTP 400 and `-32020`.

```json
{
  "name": "mention",
  "arguments": {},
  "delivery": {
    "mode": "webhook",
    "url": "https://receiver.example/events",
    "secret": "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw"
  },
  "cursor": null,
  "ttlMs": 3600000
}
```

The secret is `whsec_` followed by standard base64 for 24 to 64 random bytes.
Smartfire encrypts it at rest. Callback URLs must be absolute HTTPS URLs.
Development and test environments also accept HTTP. All environments reject
private network destinations through the existing webhook guard. Smartfire pins
the resolved public IP, verifies TLS against the hostname, and follows no redirects.

Before storing the first subscription for a credential and callback URL, Smartfire
POSTs `{"type":"verification","challenge":"<nonce>"}`. The request has a valid
Standard Webhooks signature, a `msg_verification_` webhook ID, and the deterministic
`X-MCP-Subscription-Id`. The receiver
must return a 2xx JSON response with the same `challenge`. Failure returns
`CallbackEndpointError` with code `-32015` and categorized `data.reason`, such as
`challenge_failed` or `timeout`, and does not create or refresh a subscription. The SEP draft lists `-32027`.
Verification is valid for 24 hours per credential and callback URL. A subscribe
or refresh after that repeats the challenge. Only a successful challenge renews
`verified_at`. Failure preserves the existing subscription and its `refreshBefore`
without extending either. Deliveries continue until `refreshBefore`, even if
verification expires between refreshes. Verification is limited to ten attempts
per destination hostname per minute.

Subscription identity includes the credential, URL, event name, and canonical
arguments. OAuth access token refresh retains that credential. Repeating the
same subscription returns the same `id` and refreshes its TTL. The default TTL
is one hour. Smartfire clamps it to one minute through 24 hours. `ttlMs: null`
grants 24 hours. Refresh before the RFC 3339 `refreshBefore` timestamp. The result
also includes `cursor`, `truncated`, and `deliveryStatus` with `active`,
`lastDeliveryAt`, `lastError`, and `failedSince`.

A null or absent cursor starts at the agent's newest event of that type. A numeric
string replays readable, delivered message events after that ID. `maxAgeMs` bounds
replay age, with a maximum and default of 24 hours. One call queues at most the
newest 1,000 missed events and looks through at most 5,000 after the cursor.
`truncated: true` reports that a bound left older matching events out. The returned
`cursor` is then where the replay starts, and resuming from there doesn't repeat the
cut. While an earlier delivery is still owed, `cursor` is lower, and sending it back
asks for the events in between again. Refresh without a cursor to keep them left out.
Expired deliveries past those 1,000 that aren't left out wait for the next refresh.
An explicit cursor below the stored one moves it back to that replay's start, unless
everything since was already delivered. Pending live deliveries survive a refresh.

`events/unsubscribe` accepts the original `name`, canonical `arguments`, and
`delivery` with `mode: "webhook"` and `url`. It is idempotent. Unknown names and
missing subscriptions succeed with `{}`, plus `resultType: "complete"` on modern
versions. Only the owning credential can delete a subscription. Header rules
match subscribe. `events/poll` and `events/stream` return `Unsupported`, code
`-32026`, with delivery mode `poll` or `push`.

### Delivery and signatures

An event POST contains `eventId`, `name`, RFC 3339 `timestamp`, `data`, and
`cursor`. Each request contains one event. The complete UTF-8 body can contain
at most 262,144 bytes, inclusive. The headers are:

- `Content-Type: application/json`.
- `webhook-id`, the same random `msg_` identifier as the body's `eventId`.
- `webhook-timestamp`, Unix seconds regenerated for each attempt.
- `webhook-signature`, `v1,<base64 HMAC-SHA256>`.
- `X-MCP-Subscription-Id`, the subscription's ID.

The HMAC key is the decoded secret after `whsec_`. The signed bytes are
`webhook-id + "." + webhook-timestamp + "." + rawBody`. Verify the signature
against the raw bytes before parsing JSON. Receivers must also check timestamp
freshness and deduplicate on `eventId` or `webhook-id`, scoped to the subscription.
These IDs are equal and stay the same across retries. Separate subscriptions
receive different IDs for the same ledger occurrence. The IDs are random and
not derived from the ledger ID in `data.id`.

This Node example assumes `headers`, `rawBody`, and `secret` are supplied by the
receiver. It accepts a five minute clock tolerance and either signature during
secret rotation.

```js
import { createHmac, timingSafeEqual } from "node:crypto";

const id = headers["webhook-id"];
const timestamp = headers["webhook-timestamp"];
if (!/^\d+$/.test(timestamp) || Math.abs(Date.now() / 1000 - Number(timestamp)) > 300) {
	throw new Error("Stale timestamp");
}
const expected = createHmac("sha256", Buffer.from(secret.slice(6), "base64"))
	.update(`${id}.${timestamp}.`).update(rawBody).digest();
const valid = headers["webhook-signature"].split(" ").some((value) => {
	if (!value.startsWith("v1,")) return false;
	const supplied = Buffer.from(value.slice(3), "base64");
	return supplied.length === expected.length && timingSafeEqual(supplied, expected);
});
if (!valid) throw new Error("Invalid signature");
```

The equivalent Ruby verification uses `OpenSSL` and `Base64`.

```ruby
require "openssl"
require "base64"

timestamp = headers.fetch("webhook-timestamp")
raise "Stale timestamp" unless timestamp.match?(/\A\d+\z/) && (Time.now.to_i - timestamp.to_i).abs <= 300
key = Base64.strict_decode64(secret.delete_prefix("whsec_"))
expected = OpenSSL::HMAC.digest("SHA256", key, "#{headers.fetch('webhook-id')}.#{timestamp}.".b + raw_body.b)
valid = headers.fetch("webhook-signature").split(" ").any? do |value|
	next false unless value.start_with?("v1,")
	begin
		supplied = Base64.strict_decode64(value.delete_prefix("v1,"))
		supplied.bytesize == expected.bytesize && OpenSSL.fixed_length_secure_compare(supplied, expected)
	rescue ArgumentError
		false
	end
end
raise "Invalid signature" unless valid
```

Refreshing with a different secret keeps the old secret for five minutes.
Deliveries carry two space-separated `v1,` signatures during that grace period.

### Retry and access policy

A 2xx response completes delivery. HTTP 408, 429, 5xx, timeouts, and connection
errors retry up to five total attempts. Backoff is 30 seconds, two minutes,
five minutes, then eight minutes. `Retry-After` can replace a delay, capped at
eight minutes. HTTP 410, 413, other non-retryable responses, and oversized
payloads fail without retry. Each request has a seven second total timeout.
A recovery sweep resumes stranded pending deliveries after two minutes.
The first attempt saves the complete body. Retries reuse those bytes, including
after recovery, with a fresh signing timestamp and signature. If replay adds
earlier obligations, a retry lowers its cached `cursor` before signing the exact
bytes sent. The event ID and data stay unchanged. Cursors never increase within
a cached retry body, so an older body may advertise a conservative cursor.

Failures expose only `connection_refused`, `timeout`, `tls_error`, `http_4xx`,
`http_5xx`, or `challenge_failed`. Successful delivery clears failure status.
The cursor stays below the lowest matching unsettled obligation. This includes
pending delivery rows and ledger events awaiting fan-out for the subscription's
event name and `roomIds`. Otherwise it advances to the highest settled ID.
Events skipped by the replay bounds count as settled, so an earlier delivery that
is still owed does not bring them back. A later replay with an older cursor and a
larger age bound can still queue them. Polling acknowledgements do not cancel owed
webhook deliveries.

Subscribing requires `read_messages` in at least one accessible room, not counting
an owner's DMs the agent isn't in: those send no events. Every
attempt checks the current room, message, grants, agent, credential, and OAuth
connection and client. A removed room grant or deleted message suppresses that
occurrence. Each attempt also rebuilds the occurrence with current repository
access. If the data differs from the cached occurrence, Smartfire permanently
suppresses delivery with `access_changed` and sends nothing. Disconnecting GitHub
therefore cannot resend previously visible private PR fields. Polling acknowledgement
preserves the cached occurrence outcome and does not cancel an owed webhook.
A revoked or expired principal loses the subscription and its pending
deliveries without a POST. Refresh with a live credential but revoked grants
returns `Forbidden`, code `-32024`. Revoked credentials fail bearer authentication.
Smartfire never sends `terminated` or `gap` control notifications. Verification
envelopes remain supported. Expired subscriptions stop delivery and record owed
deliveries as `expired`. Refresh or replay covering those events reactivates them
with the same webhook ID, subject to current access checks. Access suppressions and size
failures remain permanent. Expired rows hold the cursor below the undelivered
event until replay reactivates it or the subscription is removed.

Each credential can own at most 20 subscriptions. Subscriptions expired for more
than one day are removed. Settled delivery rows older than seven days are removed.

## Paused assistants

Pause preserves authentication, OAuth refresh and event subscriptions.
Every `tools/call` returns `isError: true` with structured content
`{"error":"agent_paused","status":403}`. `initialize`, `server/discover`,
`tools/list`, `events/list` and `ping` remain available.
`events/subscribe` returns error -32024 with message `Agent paused`.
Pending MCP deliveries become suppressed at attempt time without terminating
subscriptions, even if the subscription has expired. Pause suppression is permanent
for that occurrence. Resume delivers new eligible events. Deliveries already marked
`expired` before pause remain eligible for refresh without a cursor or explicit replay
after resume, with current access and cached-payload checks. The REST SSE stream
closes on its next credential health check when an agent is paused, as it does for
revoked credentials. A new stream returns 403.

### Group mention words

Agents can use `@humans` to notify the people in a room and `@agents` to mention its other
agents, within the usual hop and rate limits. `@channel`, `@here`, `@everyone`, and `@myagents`
remain plain text in agent messages, and bots cannot use any group word. A person's
`@channel`, `@here`, `@everyone`, or `@humans` never wakes an agent or bot; `@agents`,
`@myagents`, or a personal mention does.

A channel can limit who posts. `post_message`, `create_poll`, and the streaming tools return
403 in a channel closed to agents.
