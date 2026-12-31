# Installed app

Smartfire uses one service worker at `/service-worker.js`, registered with scope `/` by the SPA
and retained auth pages. `campfire_spa::pwa` owns the manifest, fallback worker, offline page and
illustrations. A production build supplies the SPA worker; Cargo-only builds use the standalone
fallback. `/app/service-worker.js` remains a compatibility alias with the same bytes.

Retained auth pages register on load. The SPA boot names `/service-worker.js` and quietly calls
`registration.update()` on startup; development builds skip registration. Updating the script
preserves the registration and existing push subscription.

A browser fetches the worker script again only on navigations, and a tab left open makes none.
The SPA asks for it (`checkForWorkerUpdate()`, at most once a minute) when the tab is shown, comes
back online or out of the page cache, when sync reconnects, and every 15 minutes while the tab
stays visible.

The manifest at `/webmanifest.json` preserves its absent `id`, `start_url: "/"` and `scope: "/"`.
`/app/manifest.webmanifest` redirects there. Shortcuts always open SPA destinations.
Manifests use private, revalidating caching.

## Offline shell and caching policy

The root offline page uses the page built from `frontend/offline.html`, with a standalone
fallback when no dist exists.
`/app/offline.html` remains a compatibility alias. Its module scripts and CSS
are same-origin content-hashed build assets, cached during installation. This page
does not contain boot JSON or an authenticated shell.

The Vite build generates the precache list from every hashed file under `assets/`
and `offline.html`. The stable `service-worker.js` imports a hashed worker runtime.
A hashed copy of the offline HTML also contributes to the list, so worker-only or
HTML-only changes produce a new version. The version comes from the sorted file
names; identical builds produce the same version. No list is maintained by hand.

The SPA worker handles only same-origin GET requests:

- Precached assets use cache first, including assets retained from the previous build.
- Opening or downloading an uploaded file (`/rails/active_storage/`) and the OAuth pages are
  left to the browser.
- Other navigations use the network. Only a failed network request falls back to the
  precached offline page. Navigation responses and the authenticated shell are
  never cached.
- Retained media under `/assets/` retain cache-first runtime caching.
- API requests, `/cable`, `/rails/`, uploads, account data, transfer links, QR codes
  and other non-navigation requests pass through untouched.
- A response with `Cache-Control: no-store` is never written to a cache.
- Partial responses and `Vary: *` responses also pass through, because the
  [Cache API cannot store them](https://w3c.github.io/ServiceWorker/#cache-put).

The worker response has `Service-Worker-Allowed: /`, JavaScript content type and
`Cache-Control: no-cache`. The offline page uses the app's revalidating file policy.
Neither stable URL is immutable. Same-origin scripts work with the app's content
security policy.

Installation precaches the new build before calling `skipWaiting`. Activation
claims clients, then retains the current cache, the immediately preceding activated
version, and caches needed by every live window. Pages report the identity of their
actual bundled entry script, including after a controller change. If an entry is
shared by several builds, all matching caches survive. An unknown client keeps
retention conservative, including tabs loaded before this reporting protocol.
Activation records retain their original `/app/offline.html.activation` key across the
move to the root offline URL. Activation records determine the previous version, including when a failed
installation or a rollback creates caches out of order. Activation and later
fetches/messages check live clients again; closed tabs stop retaining their builds.
An unactivated cache also survives: another worker may still be installing it.
This conservatively retains failed-install remnants rather than interrupting a
concurrent installation. There is no worker timer to keep it alive.

Installations pin their cache before fetching, including when a rollback reuses
an activated cache. Short [Web Locks](https://www.w3.org/TR/web-locks/) serialize
that pin and activation metadata with pruning across worker instances; the lock
does not span network fetching. Failed installation pins stay retained. Browsers
without Web Locks keep serving and installing but skip cache pruning.

If a lazy module still fails to load, the SPA records that an update is required
(`useAppUpdateRequired()`) and asks the server whether a newer build exists: it
fetches the public About page, `/app/about`, with `cache: "no-store"` and without
cookies, and compares that page's entry module with the one this tab runs
(`newerBuildAvailable()`). The server renders that page from the same shell as the
app without reading the session, so the check never spends a flash message, records
a return-to or follows a signed-out redirect, as `/app/` would. A strip then slides open over
the panes with a Reload button (`reloadForUpdate()`). When the server names a
different entry it says "Smartfire has been updated. Reload to get the latest
version." Otherwise, including offline and failed checks, it says "Couldn't load
part of Smartfire. Reload to try again." A later failure re-checks, so a deploy
after an offline blip still gets the update wording. A failed load never reloads
the page by itself. Module-import guards and `vite:preloadError`
detection keep a failed import from crashing the view. They do not catch unrelated
component render errors or API failures.

## Moving an open tab onto a new build

A tab left open across a deploy keeps running the build it loaded. The SPA hears of a deploy in
three ways: an API response or a boot read names another revision than the page booted from
(`X-Rev`, or the version when the server sets no revision), the worker of another build says the
page reported a different entry than its own (`smartfire:update-available`), or the server ends
sync for good. None of these says which side is newer. The page makes the same `/app/about`
request and goes on only when the server names a different entry module (`newerBuildEntry()`).
While a deploy rolls out, the answer depends on which instance replied, so a revision the page
already asked about is asked about again once five minutes have passed.

The tab then reloads by itself (`frontend/src/service-worker/auto-update.ts`) once it is hidden,
has gone a minute without input, or its person comes back to it. It waits while a reload would
cost something:

- the browser is offline, where a reload would show the offline page;
- a call is being joined, is connected or is reconnecting, a message is unsent or a dialog is
  open;
- files wait in a composer's tray, a room doc edit is unsaved or new recovery codes aren't
  saved yet (`acquireAutoReloadBlocker()`);
- a composer holds Drive files, a picked sticker or the message it replies to;
- a field someone typed in still holds text, or audio or video is playing.

A call that failed holds nothing, even while its notice is still up. The composer's text doesn't
hold the reload off either (`data-keeps-draft`): the draft is in session storage and survives the
reload. The draft keeps only the text, so Drive files, a picked sticker and a reply do hold it
off. Search fields don't. An update that has waited two minutes opens the "Smartfire has been
updated" strip, and the tab still reloads by itself once it can.

Right before it reloads, the tab asks the server once more (`probeBuildEntry()`), because the
answer it acted on may be minutes old. It reloads only when the server still names a newer entry,
and records the reload for that entry. The server may instead name the entry the tab already
runs, after a rollback or when an older instance answers mid-deploy. The tab then drops the
update until it hears of one again. When the check fails, the tab stays on its build and asks
again the next time it looks for a safe moment. If its person used the tab while the check was
out, the reload waits for the next safe moment.

Session storage remembers the last automatic reload. A tab doesn't reload twice within a minute,
or again within ten minutes for the build it already reloaded for. It opens the strip instead,
as it does when session storage is unavailable.

The reload also leaves behind when the tab was last used. The next page's first presence `hello`
reports that instead of counting the load as input, so a desktop left idle overnight stays idle
and the server keeps sending its phone notifications. The record counts for five minutes, enough
for a page that reloaded into a deploy to connect. Input on the new page before it connects is
newer than the record and wins.

The SPA worker cleans only its own cache namespace. It leaves the classic
`smartfire-static-v1` cache in place so classic assets remain available and
configuration rollback does not discard the classic cache.

The standalone fallback is the Rails worker byte for byte except for its documented
patch (`SERVICE_WORKER_SPA_PATCH` in `crates/spa/src/pwa.rs`)
that the parity tests apply to the Rails source before comparing. Its activation
cleanup keeps `smartfire-spa-*` caches, and it answers `/app/assets/` requests from
them (ignoring Vary, like the SPA worker) before falling back to the network. It
never writes to those caches. An SPA tab still open on an older build can keep
loading its unloaded chunks after the SPA is disabled.

## Saving files

`frontend/src/features/files/save-file.ts` saves every file: attachments, backup codes, the audit
log export and templates. Browsers follow a download link. An app opened from the iPhone or iPad
Home Screen can't: the link does nothing, or shows an "Open in…" page with no way back
([WebKit 290847](https://bugs.webkit.org/show_bug.cgi?id=290847)). There the app fetches the file
and opens the share sheet, where "Save to Files" or "Save Image" keeps it. When the file takes so
long that iOS no longer counts the tap, a toast with a "Save" button opens the sheet instead, and
stays until it's used or dismissed.

The server sends most files as downloads, so opening one there would leave a white page over the
app. Only common images and PDFs open in a view of their own (`VIEWABLE`); the name of any other
file opens the share sheet too.

## Notifications

Both workers show notifications and update the app badge on each push. Push tags group
room messages, event reminders, saved-item reminders and huddle invitations rather than
stacking repeated notifications.

A notification click opens the payload's path at its SPA URL, through the same screen map as
the server's redirects, so older payloads with classic paths still work. A missing or
cross-origin path opens `/app/`. The worker picks a window it controls (the app first, then
the focused, then a visible one) and focuses it before anything else. A mounted app routes
itself in place and answers the worker. If no answer comes within 3 seconds, the worker navigates
the window. It opens a new window when it controls none, or when that window has closed or
can't navigate. The standalone fallback does the same, except that it leaves the path to the
server's redirects and always loads the page.

Only the signed-in shell routes in place. The pages under `/app/` that the shell doesn't mount
(About, sign-in, two-factor, the OAuth error page and the other public pages; `isShellSpaPath()`)
are loaded by the worker, and a window showing one of them is picked after a window showing the
shell.

Loading a page over a window in a call would end the call. The app tells the worker when a call
starts and ends (`smartfire:call-active`), and says so again when the worker asks about a
destination the app can't show in place. The worker opens that destination in a new window and
leaves the call's window alone. Links to app pages inside the app, such as a permalink in a
message, route in place for the same reason (`frontend/src/features/shell/classic-links.ts`).

The browser stops a worker that sat idle for seconds, and the next push or click starts one that
remembers nothing. The worker therefore keeps the ids of the windows in a call in Cache Storage
(`smartfire-call-state`, outside the `smartfire-spa-*` build caches, so pruning never deletes it
and no request is answered from it). A click reads the list back and drops windows that have
closed. Where Cache Storage is unavailable the list lasts only as long as the worker runs.

Settings → Push devices has a "This browser" row: notifications off (with an
"Enable notifications" button), on, blocked by the browser, or unsupported. "On"
needs the browser's permission, a subscription and a saved device whose endpoint
matches it. A browser that subscribed but whose save failed shows "Notifications
aren't set up yet" with a "Finish setting up" button, which saves the existing
subscription without prompting again. While the device list loads the row says it is
checking. The
button calls `enablePushNotifications()`, the only place that requests permission.
It registers the selected script at root scope,
subscribes with the same VAPID public key as the classic page, and saves through
the classic subscription creation path. `usePushEnrollment()` exposes permission,
subscription, endpoint and busy state for that row. The flow refreshes the
existing Devices list. Removing the last saved subscription with the current
browser's endpoint also unsubscribes it locally; another saved key triple for
that endpoint keeps the browser subscribed.

`keepPushSubscriptionFresh()` saves this browser's subscription again at most once every ten
minutes: when the page is shown, the browser comes back online, a new worker takes over or sync
reconnects, and ten minutes after the last refresh while the page stays visible. When the browser
replaces or drops the subscription (`pushsubscriptionchange`), the SPA worker subscribes again
with the same server key if the browser left none, and tells every open window. A window saves
the new subscription in place of the row that held the old endpoint. If the browser changes it
again before that save answers, the next save names every endpoint replaced since, and the
newest subscription takes whichever of their rows the server has.

With no window open, nothing hears the change. The app therefore keeps, for each account, the
row this browser was last saved under: its id and endpoint, in local storage under
`smartfire.push.enrolled.<user id>`. Enabling notifications writes the record, and so does every
refresh that saves. The next refresh uses the record:

- A subscription the server doesn't list is saved in place of the remembered row.
- When the browser holds no subscription and notifications are still allowed, the app subscribes
  again, and the new subscription takes that row.
- When the server no longer lists the remembered row, it was either removed from another device
  or pruned after a 410 delivery failure before the app reopened. The app drops the record and
  saves nothing rather than silently re-enrolling a removed device; Settings -> Devices offers
  "Finish setting up" if notifications are still wanted there.

Signing out drops the record. So does removing the device in settings, and another account
signing in on the browser.

`GET /api/v1/settings/push_subscriptions/key` returns the public key, and
`POST /api/v1/settings/push_subscriptions` accepts endpoint, p256dhKey and authKey.
These personal settings routes require a human session. Creation preserves the
classic key-triple deduplication, user-agent and user-ownership rules; the existing
subscription table has no session link. Deletion preserves the classic destroy
behaviour.

Unit tests cover root registration, legacy activation metadata, request policy, no-store responses and cache
retention. Rust tests cover selection, manifests, embedding and response headers.
The production-preview Playwright suite exercises offline navigation, worker
click handling and successive worker updates. It runs in the first Frontend e2e
shard beside the mock suite. The separate Rust PWA browser suite has been removed.
A healthy deployment checks the public auth pages and the SPA's offline
shell, including their JS and CSS responses, without a browser.
