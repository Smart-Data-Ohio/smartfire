# Upload size policy

Workspace administrators set the maximum file size under **Workspace > Uploads**. The
default is 100 MB, where the UI uses 1 MB = 1,048,576 bytes. The policy is stored as
`upload_limit_bytes` in the existing `accounts.settings` JSON. Missing or invalid stored
values use the default. No schema migration is needed.

The SPA boot account and the workspace API publish `uploadLimitBytes`. The composer rejects
oversized files before adding them to its tray. Every SPA direct upload checks the limit
before hashing, creating a blob or sending bytes. The server also rejects oversized blob
creation with a readable 422, through both `/api/v1/uploads` and the retained Active Storage
endpoint.

## Thumbnails, copies and sounds

The server draws thumbnails from images of up to 268 megapixels (16384 × 16384) that decode to at
most 1 GB, which covers 200-megapixel photos and A0 scans at 300 dpi. A video preview takes frames
of up to 100 megapixels. Each has 60 seconds. An image over the megapixel limit shows as a file to
download. A file whose thumbnail fails three times isn't tried again until an hour after the last
failure; until then its thumbnail URL answers 422. The original always stays downloadable.

A forward's files are copied before its database write starts. The copies are hard links where the
filesystem allows, so they share the original's disk space, which is freed with the last message
that uses it.

A custom sound is checked for its name and the library's room before its audio is read. One person
can have 100 uploads an hour read as audio. A refused sound deletes its upload.

## Transport limits

The deployment in `deploy/gcp` is ONCE on a Compute Engine VM. Uploads use signed
`/rails/active_storage/disk/...` URLs on the app, not GCS signed URLs. The raw PUT bypasses
the kit's body parser and its default limit. Once the URL's token and the session check out, the
adapter spools chunks to a temporary file, and
the disk service streams that file into storage while verifying its checksum. The browser
hashes in 2 MiB chunks and sends the original File through XHR.

The front server defaults `MAX_REQUEST_BODY` to 0, meaning no transport size ceiling of its own.
The Dockerfile sets the read and write timeouts to 300 seconds. With those defaults,
the application ceiling is the configured policy, initially 104,857,600 bytes. The regression
test `upload_size_100_mb_streams_through_the_real_front_server_to_disk` sends that many
bytes over HTTP/1.1 through the front server and checks the stored content. No infrastructure
change was needed for this VM path. Production traffic was not tested by this slice.

If an operator sets `MAX_REQUEST_BODY`, `THRUSTER_MAX_REQUEST_BODY`, or a reverse proxy limit
below the policy, that smaller ceiling wins. Allow sufficient temporary and final disk space,
including filesystem quotas.

### Request body limits

The app reads at most 2 MiB of a request's body (`DEFAULT_BODY_LIMIT` in `crates/kit/src/body.rs`)
and answers 413 to more. These routes take more, but only from a request whose credential checks
out; any other gets the default limit (`crates/campfire/src/server/body_limits.rs`):

| Request | Credential | Limit |
|---|---|---|
| Direct upload to `/rails/active_storage/disk/:token` | The signed token | The size it was signed for |
| Form posted to `/rooms/:room_id/:bot_key/messages`, or `PUT`/`PATCH` to one of its messages | Bot key, webhook reply token, agent token or session | One file and 2 MiB |
| Form posted to `/rooms/:room_id/agents/messages` | Agent token | One file and 2 MiB |
| Form posted to `/api/webhooks/:id/:token` | The webhook's token | Ten files and 2 MiB |
| Form with an avatar posted to `/api/v1/join/:code`, `/api/v1/invite/:token` or `/api/v1/first_run` | A usable code or invite, or a workspace that isn't set up yet | One file and 2 MiB |
| `/api/v1/admin/templates/preview` and `import` | An administrator's session | 10 MiB (the endpoints accept 8 MiB) |
| `/rails/action_mailbox/relay/inbound_emails` | The relay's password | 16 MiB |
| `/github/webhooks` | A delivery id and a well-formed signature | 25 MiB, GitHub's largest payload |

A GitHub delivery without those headers is refused before its body is read. The signature is
checked against the body on disk, whatever its content type, and the payload is loaded only once
they match.

"One file" is the workspace's maximum file size. It also limits each file in a form, whatever the
field. A form's text fields and part headers may hold 2 MiB together.

Cloud Run with an HTTP/1 backend has a [32 MiB request ceiling](https://docs.cloud.google.com/run/quotas).
This upload path cannot support 100 MB on that configuration. Such a deployment would need
end-to-end HTTP/2 with the app's H2C listener enabled, or a separate storage upload route.
