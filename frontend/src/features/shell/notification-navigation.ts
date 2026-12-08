import { useRouter } from "@tanstack/react-router";
import { useEffect } from "react";
import { notificationNavigateHref } from "../../service-worker/messages.ts";
import { useStore } from "../../store/store.ts";
import { messageLinkSnapshot } from "../room/message-link.ts";

/**
 * Opens a clicked notification inside the running app. The answer tells the service worker not to
 * load the page; once another account has signed in there is none, so the window reloads as them.
 */
export function useNotificationNavigation(): void {
  const router = useRouter();
  const accountChanged = useStore((state) => state.accountChanged);

  useEffect(() => {
    if (accountChanged) {
      return;
    }

    const onMessage = (event: MessageEvent<unknown>) => {
      const href = notificationNavigateHref(event, window.location.origin);

      if (href === null) {
        return;
      }

      event.ports[0]?.postMessage(true);
      const snapshot = messageLinkSnapshot(href);

      if (snapshot === null) {
        void router.navigate({ href });
      } else {
        void router.navigate({ href, state: { smartfireMessageLink: snapshot } });
      }
    };

    navigator.serviceWorker?.addEventListener("message", onMessage);

    return () => navigator.serviceWorker?.removeEventListener("message", onMessage);
  }, [router, accountChanged]);
}
