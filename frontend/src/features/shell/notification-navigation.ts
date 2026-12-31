import { useRouter } from "@tanstack/react-router";
import { useEffect } from "react";
import { asksAboutPageLoad, notificationNavigateHref } from "../../service-worker/messages.ts";
import { useStore } from "../../store/store.ts";
import { activePhase, callStore } from "../huddle/call-store.ts";
import { messageLinkSnapshot } from "../room/message-link.ts";

/**
 * Opens a clicked notification inside the running app. The answer tells the service worker not to
 * load the page; once another account has signed in there is none, so the window reloads as them.
 * For a page the app doesn't have, the answer says whether a call is up: the worker then opens
 * the page in another window instead of loading it over the call.
 */
export function useNotificationNavigation(): void {
  const router = useRouter();
  const accountChanged = useStore((state) => state.accountChanged);

  useEffect(() => {
    if (accountChanged) {
      return;
    }

    const onMessage = (event: MessageEvent<unknown>) => {
      if (asksAboutPageLoad(event)) {
        const inCall = activePhase(callStore.getState().phase);

        event.ports[0]?.postMessage(inCall ? "in-call" : "unhandled");

        return;
      }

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
