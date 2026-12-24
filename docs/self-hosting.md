## Self-hosting Smartfire

Smartfire's Docker image contains everything needed for a fully-functional, single-machine deployment.
This includes the web app, background jobs, caching, file serving, and SSL.
This guide covers running the Docker image by hand.

### Build the image

```sh
git clone https://github.com/Smart-Data-Ohio/smartfire.git
cd smartfire
docker build -t smartfire .
```

The image is built from the [`Dockerfile`](../Dockerfile), with the repository root as the build context.
To pin a version, check out a commit or a `v*` tag before building.
To upgrade, pull the repository and rebuild.

To run it you'll need three things:
1. a machine that runs Docker
2. a mounted volume (so that your database and file attachments are kept around between restarts)
3. some environment variables for configuration

### Mounting a storage volume

Smartfire keeps all of its storage - the database and uploaded file attachments - inside the path `/rails/storage`.
By default Docker containers don't persist storage between runs, so you'll want to mount a persistent volume into that location.

The simplest way to do this is with the `--volume` flag with `docker run`. For example:

```sh
docker run --volume smartfire:/rails/storage smartfire
```

That will create a named volume (called `smartfire`) and mount it into the correct path.
Docker will manage where that volume is actually stored on your server.

You can also specify the data location yourself, mount a network drive, and more.
Check the Docker documentation to find out more about what's available.

### Configuring with environment variables

To configure your Smartfire installation, you can use environment variables.
At a minimum you'll want to configure your secret key and your SSL domain.

#### Secrets

Smartfire needs a few secret values that are specific to your instance:

- `SECRET_KEY_BASE` - the basis for cryptographic features like signed cookies. This should be a long, unguessable random string.
- `VAPID_PRIVATE_KEY`/`VAPID_PUBLIC_KEY` - a key pair used for sending Web Push notifications.

You can generate them with OpenSSL. The VAPID keys are a P-256 key pair, each half encoded as unpadded URL-safe Base64:

```sh
openssl ecparam -name prime256v1 -genkey -noout -out vapid.pem
echo "SECRET_KEY_BASE=$(openssl rand -hex 64)"
echo "VAPID_PRIVATE_KEY=$(openssl ec -in vapid.pem -outform DER 2>/dev/null | tail -c +8 | head -c 32 | base64 | tr '+/' '-_' | tr -d '=\n')"
echo "VAPID_PUBLIC_KEY=$(openssl ec -in vapid.pem -pubout -outform DER 2>/dev/null | tail -c 65 | base64 | tr '+/' '-_' | tr -d '=\n')"
rm vapid.pem
```

It prints a fresh set of values ready to set as environment variables:

```
SECRET_KEY_BASE=...
VAPID_PRIVATE_KEY=...
VAPID_PUBLIC_KEY=...
```

Keep them safe and reuse the same values across restarts and upgrades - changing them later will invalidate sessions and push notification subscriptions.

#### SSL

If you want the Smartfire container to handle its own SSL (HTTPS) automatically (via Let's Encrypt), you just need to specify the domain name that you're running it on.
You can do that with the `TLS_DOMAIN` environment variable.

> [!NOTE]
> If you're using SSL, you'll want to allow traffic on ports 80 and 443.

So if you were running on `chat.example.com` you could enable SSL like this:

```sh
docker run --publish 80:80 --publish 443:443 --env TLS_DOMAIN=chat.example.com ...
```

If you are terminating SSL in some other proxy in front of Smartfire, or aren't using SSL at all (for example, if you want to run it locally on your laptop), then you should set `DISABLE_SSL=true` instead and just publish port 80:

```sh
docker run --publish 80:80 --env DISABLE_SSL=true ...
```

Cookies get the `Secure` flag on every request that came over HTTPS, whichever part of the setup handles
it: `TLS_DOMAIN`, or a proxy that says so with `X-Forwarded-Proto: https`, `X-Forwarded-Scheme: https` or
`X-Forwarded-SSL: on`. Plain HTTP keeps working without it.

#### Behind a proxy

Smartfire uses each visitor's address for its rate limits, bans and audit log. With a proxy in front, that
address comes from the `X-Forwarded-For` header the proxy sets. By default Smartfire believes the header
from any private or loopback address, so a proxy on the same machine or Docker network, ONCE's
included, needs no setting. A visitor who connects from a public address is known by that address, whatever
headers they send.

Set `TRUSTED_PROXIES` to the addresses and networks of your proxies, separated by commas, when the
default doesn't match your setup:

- People on your local network can reach Smartfire's port without the proxy. To Smartfire they look
  just like a proxy, so by default they can choose the address they are seen as.
- Your proxy connects from a public address, as a CDN or a proxy on another host does. By default
  everyone behind it shares one address, and so shares its rate limits and a ban on any one of them.
  Earlier releases believed such a proxy without this setting, so add it before you upgrade.

```sh
docker run --env TRUSTED_PROXIES=172.18.0.2,203.0.113.0/24 ...
```

Name every proxy between the visitor and Smartfire. Only these are believed, so an address that is missing
or wrong makes all visitors look like the proxy. Smartfire doesn't start if it can't read the value. Without
`TRUSTED_PROXIES`, a Smartfire that handles its own SSL (`TLS_DOMAIN`) replaces the headers from everyone;
`FORWARD_HEADERS` still overrides that. Docker can hand every published connection to the container
from its own gateway address. Such visitors all share that address, with or without this setting.

#### Error reporting (optional)

To enable error reporting to Sentry in production, supply your DSN in the `SENTRY_DSN` environment variable.
To disable Sentry initialization entirely, set `SKIP_TELEMETRY=true`.

#### Bot key storage

Bot keys authenticate against a SHA-256 digest only
(`users.bot_token_digest`, backfilled by migration `20260922210200`).
The retired plaintext `users.bot_token` column is never read or written;
the server's periodic runner nulls leftover values wherever a digest
exists, once per process start. The column itself stays because migrations must remain strictly
additive. Rolling back to a release before digests would require
resetting every bot key.

#### Google sign-in email links after upgrading

Migration `20260922210400` marks every existing human account whose email
was never self-changed as allowed to link Google sign-in by email
(`users.google_email_link_allowed`). It trusts the email addresses already
stored, so an address a member typed in before this release (for example
at a join-code signup) is trusted too. After deploying, an administrator
should review members' email addresses. The account page has no control
yet to withdraw an email link, so for any address that is not the
member's own Workspace address, have it corrected (or deactivate the
account) before the real owner of that address signs in with Google; an
identity already linked by mistake can be unlinked on the account page.

#### Content Security Policy

Every page sends an enforced `Content-Security-Policy` header (see
`content_security_policy` in `crates/app/src/security.rs` for
each allowed source). Browsers report violations to `POST /csp_reports`, which logs one
`CSP violation:` line per report (directive, blocked origin, and document
path; never query strings), rate-limited to 20 reports per client per
minute. The LiveKit origin comes from `LIVEKIT_URL`. The policy blocks
nothing yet; once the logs stay quiet it can be enforced by setting
`content_security_policy_report_only` to false.

#### Google sign-in (optional)

Set `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`, and a comma-separated
`GOOGLE_SIGN_IN_DOMAINS` allowlist. Register
`https://<your host>/session/google/callback` on the Google OAuth web client.
There are no default domains; each installation configures its own allowlist.
A missing or empty allowlist disables Google sign-in. Update the environment
and restart the application to add or remove domains without changing code.
Email/password login remains available
regardless of this setting. See [Google sign-in](google-sign-in.md) for
account linking, onboarding, and Google Cloud setup.

Calendar and Drive use additional configuration. Follow the
[Google Workspace deployment checklist](google-workspace-setup.md), including
`APP_URL` for links created by background Calendar jobs and the restricted
browser key for Drive Picker.

#### MCP OAuth

MCP OAuth is on by default. Set `APP_URL=https://chat.example.com` to your
public origin, with no path. OAuth discovery and `/oauth/*` are available only
with an HTTPS `APP_URL`. Development also allows `http://localhost` when
`RAILS_ENV=development`. An absent or unsuitable `APP_URL` keeps OAuth
unavailable. See [Connect by URL](agents-mcp.md#connect-by-url) for member setup.

When a proxy terminates TLS, set `DISABLE_SSL=true` and keep `APP_URL` as the
external HTTPS origin. Forward the OAuth paths and `/.well-known/*` unchanged.
Set `X-Forwarded-Proto: https` and preserve the external host. Restrict direct
access to the app so clients cannot bypass the proxy.

Client registration is limited to **120 requests per hour per client IP**.
At the public proxy, discard incoming `Forwarded`, `X-Forwarded-For`, and
`Client-IP` headers, then set `X-Forwarded-For` to the actual client IP.
Additional trusted proxies may append their hop. Smartfire uses the first
untrusted address from the right, skipping loopback, private, and link-local
proxy addresses. A conflicting `Client-IP` header is rejected. Without the
correct forwarded IP, users behind the proxy share its registration limit.

These limits also apply, each per minute unless it says otherwise. An IPv6
client counts as its /64 network here and in every other per-IP limit.

- **Token and revocation:** 600 requests per client IP, and 60 per client IP for
  each client app. Unknown client IDs share one count of 60.
- **Client metadata documents** (clients identified by a URL): 10 fetches per
  signed-in member and 60 for all members. Signed-out visitors have their own 10
  per client IP and 30 in total. When those run out, a visitor signs in before
  Smartfire checks the client. A stored document serves for up to 24 hours after
  it was due for renewal while no fetch is allowed.
- **Personal agents off:** while "Members can connect their own agents" is off, no
  client can register, and visitors sign in before Smartfire checks a client.
- **Unused clients:** clients without a connection are removed after 24 hours.
  Past 5,000 of them, a new client replaces the oldest. Blocked metadata clients
  stay.

To turn OAuth off, set `SMARTFIRE_MCP_OAUTH=0` and restart. `false`, `off`, and
`no` also disable it, regardless of case or surrounding whitespace. Unset,
blank, or other values leave it on. This hides OAuth discovery, authorization,
registration, token, and revocation endpoints and the web connector choices.
Existing OAuth access tokens keep working until expiry or revocation. To stop
them immediately, revoke the connection or block its client app. Static agent
tokens remain available.

After a release, run the unauthenticated deployment check:

```sh
ops/scripts/mcp-oauth-smoke.sh https://chat.example.com
```

#### GIF search (optional)

Set `KLIPY_API_KEY` from the [KLIPY Partner Panel](https://partner.klipy.com) to
turn on GIF search. Blank or absent disables it. The SPA reads
`GET /api/v1/gifs/config`; discovery and preview endpoints return a typed
404 with "GIFs are disabled on this server" when it is off.

The server proxies search, trending, suggestions, autocomplete, categories,
and previews. Requests include a stable HMAC customer id derived from
`SECRET_KEY_BASE`, `rating=pg`, and the documented `content_filter=high`.
KLIPY's native docs do not document `rating`; whether it enforces PG is
unverified. Configure the Partner Panel's content policy too. Extra customer
and filter parameters on categories, terms, and item lookup are also
unverified against a live key.

Each user can make 30 discovery requests, 240 preview requests, and 10 sends
per minute. Successful discovery responses are cached for 60 seconds per
customer, with at most 512 entries. A process restart clears these limits
and the cache. Only HTTPS on port 443 at `static.klipy.com`,
`static1.klipy.com`, and `static2.klipy.com` is allowed for media. Redirects
are rejected. Preview bodies are limited to 5 MiB. Sent GIFs are limited to
20 MiB or the workspace upload limit, whichever is smaller.

Posting `gifSlug` downloads a rendition into ordinary message storage.
The blob metadata retains the KLIPY id, slug, title, and attribution without
a schema change. Sent files remain local after provider content changes.
The picker UI is a separate slice. The [integration requirements](https://docs.klipy.com/integration-requirements)
require KLIPY approval for server proxying and rehosting.

#### Public privacy and terms pages

`/about`, `/privacy`, and `/terms` are available without sign-in. Set
`LEGAL_OPERATOR_NAME` and `LEGAL_CONTACT_EMAIL` to identify the organization
hosting your workspace and its privacy contact. Review the texts against your
actual retention, backup, and access practices before publishing them as your
policies or submitting the app for Google verification. See
[public policy configuration](public-policies.md).

### Example

Putting it all together, here's a complete `docker run` invocation:

```sh
docker run \
  --name smartfire \
  --publish 80:80 --publish 443:443 \
  --restart unless-stopped \
  --volume smartfire:/rails/storage \
  --env SECRET_KEY_BASE=$YOUR_SECRET_KEY_BASE \
  --env VAPID_PUBLIC_KEY=$YOUR_PUBLIC_KEY \
  --env VAPID_PRIVATE_KEY=$YOUR_PRIVATE_KEY \
  --env TLS_DOMAIN=chat.example.com \
  smartfire
```

And here's an equivalent `docker-compose.yml` that you could use to run Smartfire via `docker compose up`:

```yaml
services:
  web:
    image: smartfire
    restart: unless-stopped
    ports:
      - "80:80"
      - "443:443"
    environment:
      - SECRET_KEY_BASE=abcdefabcdef
      - TLS_DOMAIN=chat.example.com
      - VAPID_PRIVATE_KEY=myvapidprivatekey
      - VAPID_PUBLIC_KEY=myvapidpublickey
    volumes:
      - smartfire:/rails/storage

volumes:
  smartfire:
```

### First run

When you start Smartfire for the first time, you'll be guided through creating an admin account.
The form asks for a setup code, which shows that you run the server. Smartfire writes one to its log each
time it starts without an account:

```sh
docker logs smartfire 2>&1 | grep "setup code"
```

To choose the code yourself, set `SMARTFIRE_SETUP_CODE` to at least 12 characters before you start the
server. It isn't written to the log. Capitals, spaces and dashes don't matter when you type a code. An
address gets 10 tries in 3 minutes. Once the account exists, no code is made or asked for, and you
can remove the variable.

> [!TIP]
> The email address of this admin account will be shown on the login page so that people who forget their password know who to contact for help.
> (You can change this email later in the settings.)

Smartfire is single-tenant: any rooms designated "public" will be accessible by all users in the system.
To support entirely distinct groups of customers, you would deploy multiple instances of the application.

### Upgrading

All of Smartfire's state lives in the mounted volume, so upgrading is a matter of rebuilding the image and recreating the container:

```sh
git pull && docker build -t smartfire .
```

The server never migrates the database on boot: it refuses to start on a database whose schema version differs from its own.
When a release brings migrations, take a backup (below), stop the container, and apply them with the new image before starting it again:

```sh
docker stop smartfire
docker run --rm --volume smartfire:/rails/storage \
  smartfire \
  campfire db-migrate /rails/storage/db/production.sqlite3
```

Running it when there's nothing to apply is harmless.

### Backups

To back up your instance, back up the contents of the `/rails/storage` volume.

Because the SQLite database may be written to at any moment, you shouldn't copy its files directly while Smartfire is running.
Instead, first run `script/admin/prepare-backup` inside the running container to produce a consistent snapshot of the database (it's written to `storage/backups/` inside the volume):

```sh
docker exec smartfire script/admin/prepare-backup
```

(If you're using Docker Compose, replace `docker exec smartfire` with `docker compose exec web`)

Then archive the whole storage volume to a file on the host:

```sh
docker run --rm \
  --user root \
  --volume smartfire:/rails/storage \
  --volume "$PWD":/backup \
  smartfire \
  tar czf "/backup/smartfire-backup.tar.gz" -C /rails storage
```

This gives you a `smartfire-backup.tar.gz` in your current directory containing the database snapshot and all uploaded files.
Copy it somewhere safe, ideally off the machine.

To restore, extract the archive back into a (stopped) instance's volume, and replace the live database with the snapshot:

```sh
docker run --rm \
  --user root \
  --volume smartfire:/rails/storage \
  --volume "$PWD":/backup \
  smartfire \
  bash -c "tar xzf /backup/smartfire-backup.tar.gz -C /rails &&
           cp /rails/storage/backups/production.sqlite3 /rails/storage/db/production.sqlite3 &&
           rm -f /rails/storage/db/production.sqlite3-wal /rails/storage/db/production.sqlite3-shm &&
           chown -R rails:rails /rails/storage"
```

Then start Smartfire again.
