import { useRouter } from "@tanstack/react-router";
import { useEffect } from "react";
import { isShellSpaPath, spaUrlFor } from "../../lib/screens.ts";
import { useStore } from "../../store/store.ts";
import { messageLinkSnapshot } from "../room/message-link.ts";

/** A plain left click: no modifier keys, so it isn't asking for a new tab or window. */
function isPlainClick(event: MouseEvent): boolean {
  return (
    event.button === 0 &&
    !event.defaultPrevented &&
    !event.metaKey &&
    !event.ctrlKey &&
    !event.shiftKey &&
    !event.altKey
  );
}

/**
 * The SPA path a click on `anchor` should open in place: a same-origin link to one of the shell's
 * screens, or to a classic page the SPA has ported (a permalink pasted into a message,
 * `/rooms/12/@34`, even with an old `?classic=1`). Loading the page instead would end a call.
 * `null` leaves the click to the browser: other origins, downloads, links to their own window,
 * jumps within the page, and sign-in pages, files and protocol URLs outside the shell.
 */
export function inPlaceTarget(
  anchor: HTMLAnchorElement,
  origin = window.location.origin,
  viewerId?: number,
): string | null {
  const target = anchor.getAttribute("target");

  if ((target !== null && target !== "" && target !== "_self") || anchor.hasAttribute("download")) {
    return null;
  }

  if (anchor.getAttribute("href")?.startsWith("#") === true) {
    return null;
  }

  const url = new URL(anchor.href, origin);

  if (url.origin !== origin) {
    return null;
  }

  if (isShellSpaPath(url.pathname)) {
    return `${url.pathname}${url.search}${url.hash}`;
  }

  const spa = spaUrlFor(url.pathname, url.search, viewerId);

  return spa === null ? null : `${spa}${url.hash}`;
}

/**
 * Opens links to the app's screens and to ported classic pages inside the SPA instead of loading
 * the page: one document-level listener, so message bodies' server-rendered HTML is covered too.
 */
export function useClassicLinks(): void {
  const router = useRouter();
  const viewerId = useStore((state) => state.me?.user.id);

  useEffect(() => {
    const onClick = (event: MouseEvent) => {
      if (!isPlainClick(event) || !(event.target instanceof Element)) {
        return;
      }

      const anchor = event.target.closest("a[href]");

      if (!(anchor instanceof HTMLAnchorElement)) {
        return;
      }

      const spa = inPlaceTarget(anchor, window.location.origin, viewerId);

      if (spa === null) {
        return;
      }

      event.preventDefault();
      const snapshot = messageLinkSnapshot(spa);

      // `href` is the public path: the router strips its `/app/` basepath itself.
      if (snapshot === null) {
        void router.navigate({ href: spa });
      } else {
        void router.navigate({ href: spa, state: { smartfireMessageLink: snapshot } });
      }
    };

    document.addEventListener("click", onClick);

    return () => document.removeEventListener("click", onClick);
  }, [router, viewerId]);
}
