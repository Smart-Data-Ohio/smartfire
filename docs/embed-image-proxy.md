# Embed image proxy

Link preview cards show the linked page's OpenGraph image. The image bytes
are served from Smartfire itself through `GET /embeds/image/:signed`, so a
viewer's browser never contacts the remote host: no viewer IP address,
cookies, or `Referer` leak to the linked site. The server-side fetch runs
from the Smartfire host with no cookies.

## How it works

Every embed `<img>` points at the proxy with a signed source URL
(`signed_path` in `crates/app/src/integrations/image_proxy.rs`), rendered by the
rich-text OpenGraph embed renderer. The signature
(`embed_image` message verifier) binds the exact remote URL, so the
endpoint is not an open proxy: it serves only image URLs the server
itself rendered into an embed. Tampered signatures answer 404 without
touching the network, and the endpoint requires a signed-in member.

Fetches follow the same rules as the unfurl fetcher
(`crates/app/src/integrations/opengraph`):

- Each hop resolves through the private-network guard and the
  connection is pinned to the resolved public address. Loopback, private,
  and unresolvable hosts are refused with 404, including redirect
  targets. Redirects are capped at 10; non-HTTP targets are denied.
- Only `200` responses with a raster image content type
  (`jpeg`, `png`, `gif`, `webp`, `avif`, `bmp`, `ico`) are served.
  Anything else — HTML, text, and SVG in particular — answers 502.
  SVG is excluded on purpose: an `<img>` cannot run its scripts, but the
  same proxied URL navigated to directly would run them as same-origin
  script.
- Bodies are capped at 5 MB: an excessive `Content-Length` is rejected
  before reading, and the body is also read in chunks with the same cap
  in case the header lies. Timeouts, connection failures, and upstream
  errors answer 502. Every failure body is empty.
- An image has 10 seconds from its first name lookup to the end of its
  body, redirects included. A member can have 8 images under way at once,
  and everyone together 32; an image counts until its response has been
  sent. Further requests wait their turn for up to 15 seconds, then
  answer 502.

Successful responses carry `Cache-Control: private, max-age=3600` and
`Content-Disposition: inline`. Private keeps shared caches (proxies and
the like) from serving one member's authenticated fetch to another; the
signature is deterministic per source URL, so cached message fragments
keep stable `src` attributes.

## Integration note

[Link embed cards](link-embeds.md) still render their image directly from
`embed.image_url` in the SPA card.
Routing that image through `signed_path` too would close the per-viewer
image disclosure documented in their [privacy section](link-embeds.md#privacy).
