// Smartfire service worker: push notifications and the offline shell.
//
// Caching policy (pinned by test/system/service_worker_test.rb): the only
// requests ever written to the cache are same-origin GETs for fingerprinted
// static assets under /assets/ and the offline shell page itself.
// Navigations always go to the network and fall back to the cached offline
// shell only when the network fails; API responses, authenticated HTML, and
// everything else are never cached and never served from the cache.
const STATIC_CACHE = "smartfire-static-v1"
const OFFLINE_URL = "/offline.html"
// The SPA worker's build caches outlive a switch to this worker: SPA tabs still open on an
// older build keep loading its chunks from them. They are read here, never written.
const SPA_CACHE_PREFIX = "smartfire-spa-"
const SPA_ASSETS = "/app/assets/"
const OAUTH_NAVIGATION_PATHS = [
  "/google/callback",
  "/session/google/callback",
  "/github/app/callback",
  "/github/app/connect",
  "/slack/oauth/callback",
  "/slack/oauth/start"
]

function isOauthNavigation(url) {
  const path = url.pathname.replace(/\.[^/.]+$/, "")
  return OAUTH_NAVIGATION_PATHS.includes(path) || url.pathname.startsWith("/oauth/")
}

// Pass-through requests reach the network without waking the worker during a script swap.
async function installNetworkRoute(event) {
  if (!("addRoutes" in event) || typeof event.addRoutes !== "function") return

  const oauthRoutes = [
    ...OAUTH_NAVIGATION_PATHS.map((path) => `${new URL(path, self.location.origin).href}{.:format}?`),
    `${new URL("/oauth/", self.location.origin).href}*`
  ].map((urlPattern) => ({
    condition: { requestMethod: "GET", requestMode: "navigate", urlPattern },
    source: "network"
  }))

  try {
    await event.addRoutes([
      ...oauthRoutes,
      {
        condition: { not: { or: [
          { requestMethod: "GET", requestMode: "navigate" },
          { requestMethod: "GET", urlPattern: new URL("/assets/*", self.location.origin).href },
          { requestMethod: "GET", urlPattern: new URL(`${SPA_ASSETS}*`, self.location.origin).href },
          { requestMethod: "GET", urlPattern: new URL(OFFLINE_URL, self.location.origin).href }
        ] } },
        source: "network"
      }
    ])
  } catch {
    // Older implementations expose addRoutes but reject not/or; keep the fetch handler.
  }
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    Promise.all([
      installNetworkRoute(event),
      caches.open(STATIC_CACHE).then((cache) => cache.add(OFFLINE_URL))
    ]).then(() => self.skipWaiting())
  )
})

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((key) => key !== STATIC_CACHE && !key.startsWith(SPA_CACHE_PREFIX)).map((key) => caches.delete(key))))
      .then(() => self.clients.claim())
  )
})

self.addEventListener("fetch", (event) => {
  const { request } = event
  if (request.method !== "GET") return

  const url = new URL(request.url)
  if (url.origin !== self.location.origin) return

  if (isCacheableStaticAsset(url)) {
    event.respondWith(cacheFirst(request))
    return
  }

  if (url.pathname.startsWith(SPA_ASSETS)) {
    event.respondWith(spaAsset(request))
    return
  }

  if (request.mode === "navigate" && !isOauthNavigation(url)) {
    event.respondWith(networkThenOffline(request))
  }
  // Anything else (API calls, Turbo stream Response bodies, authenticated
  // HTML fragments) passes through to the network untouched.
})

// Only fingerprinted static assets and the offline shell are cacheable.
// Never extend this to authenticated HTML or API responses.
function isCacheableStaticAsset(url) {
  return url.pathname === OFFLINE_URL || url.pathname.startsWith("/assets/")
}

async function cacheFirst(request) {
  const cached = await caches.match(request, { cacheName: STATIC_CACHE })
  if (cached) return cached

  const response = await fetch(request)
  if (response.ok) {
    const cache = await caches.open(STATIC_CACHE)
    await cache.put(request, response.clone())
  }
  return response
}

async function spaAsset(request) {
  for (const key of await caches.keys()) {
    if (!key.startsWith(SPA_CACHE_PREFIX)) continue
    const cached = await caches.match(request, { cacheName: key, ignoreVary: true })
    if (cached) return cached
  }
  return fetch(request)
}

async function networkThenOffline(request) {
  try {
    return await fetch(request)
  } catch (error) {
    const offline = await caches.match(OFFLINE_URL, { cacheName: STATIC_CACHE })
    if (offline) return offline
    throw error
  }
}

self.addEventListener("push", (event) => {
  const data = event.data.json()
  event.waitUntil(Promise.all([ showNotification(data), updateBadgeCount(data.options) ]))
})

async function showNotification({ title, options }) {
  return self.registration.showNotification(title, options)
}

async function updateBadgeCount({ data: { badge } }) {
  await self.navigator.setAppBadge?.(badge || 0)?.catch(() => undefined)
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true })
  for (const client of clients) {
    client.postMessage({ type: "badge-pushed" })
  }
}

self.addEventListener("notificationclick", (event) => {
  event.notification.close()

  const data = event.notification.data
  const path = data && !Array.isArray(data) ? data.path : undefined
  event.waitUntil(openURL(notificationURL(path)))
})

// A missing, non-HTTP(S) or foreign path opens the app's home.
function notificationURL(path) {
  const home = new URL("/app/", self.location.origin)
  if (typeof path !== "string" || path === "") return home.href

  try {
    const url = new URL(path, self.location.origin)
    return url.origin === self.location.origin && (url.protocol === "https:" || url.protocol === "http:") ? url.href : home.href
  } catch {
    return home.href
  }
}

async function openURL(url) {
  // A worker can't navigate a window it doesn't control.
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: false })
  const existing = clients.find((client) => {
    try {
      return new URL(client.url).origin === self.location.origin
    } catch {
      return false
    }
  })

  if (!existing) return self.clients.openWindow(url)

  // Focus first: navigating replaces the client, and its load can outlast the click's activation.
  let focused = false
  try {
    await existing.focus()
    focused = true
  } catch {
    if (!await self.clients.get(existing.id)) return self.clients.openWindow(url)
  }

  const navigated = await existing.navigate(url).catch(() => null)
  if (navigated) return focused ? navigated : navigated.focus().catch(() => navigated)

  try {
    return await self.clients.openWindow(url)
  } catch {
    return focused ? existing : null
  }
}
