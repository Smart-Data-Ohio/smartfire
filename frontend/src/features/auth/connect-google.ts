import { useEffect, useRef } from "react";
import { settings } from "../../sync/settings.ts";
import { toast } from "../../ui/toast-store.ts";
import { pageExit } from "./auth-navigation.ts";
import { stoppedAtConfirmation } from "./confirmation.ts";

export function useConnectGoogle(active = true): (drive: boolean) => void {
  const pending = useRef<{ readonly release: () => void } | null>(null);

  useEffect(() => {
    if (!active) return;

    const onPageShow = () => pending.current?.release();

    window.addEventListener("pageshow", onPageShow);

    return () => {
      window.removeEventListener("pageshow", onPageShow);
      pending.current?.release();
    };
  }, [active]);

  return (drive) => {
    if (!active || pending.current !== null) return;

    const controller = new AbortController();

    const release = () => {
      controller.abort();

      if (pending.current === mine) pending.current = null;
    };

    const mine = { release };

    pending.current = mine;
    void settings.connectGoogle(drive, controller.signal).then(
      ({ location }) => {
        if (controller.signal.aborted) {
          release();

          return;
        }

        // Hold the guard for the whole navigation, however slowly Google answers, so a second
        // click can't overwrite `google_oauth_state`. Coming back (`pageshow`) releases it.
        pageExit.assign(location);
      },
      (error: Error) => {
        const aborted = controller.signal.aborted;

        release();

        if (!aborted && !stoppedAtConfirmation(error)) {
          toast({ title: "Couldn't connect Google", description: error.message, tone: "danger" });
        }
      },
    );
  };
}
