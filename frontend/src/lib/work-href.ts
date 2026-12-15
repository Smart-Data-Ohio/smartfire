/**
 * Whether `url` is safe in an `href`: an `https://` URL or a site-relative path (one leading
 * slash, not `//` or `/\`, which browsers read as another host). The server sends only these
 * for work URLs; this checks again so nothing else (a `javascript:` URL) reaches the DOM.
 */
export function isSafeWorkHref(url: string): boolean {
  return /^https:\/\//i.test(url) || /^\/(?![/\\])/.test(url);
}
