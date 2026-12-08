import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { PushSubscriptionList } from "../../gen/PushSubscriptionList.ts";
import {
  enablePushNotifications,
  inspectPush,
  type PushEnrollmentOutcome,
  type PushPermission,
} from "../../sync/settings.ts";

export interface PushEnrollment {
  readonly permission: PushPermission;
  /** The browser holds a push subscription; the server may still lack it (a failed save). */
  readonly subscribed: boolean;
  /** That subscription's endpoint, which the Devices list must contain for push to work. */
  readonly endpoint: string | null;
  /** The subscription was made for a server key Smartfire no longer signs with: pushes can't reach it. */
  readonly staleKey: boolean;
  readonly busy: boolean;
  enable(): Promise<PushEnrollmentOutcome>;
  refresh(): void;
}

declare global {
  interface Window {
    /** Mock-mode enrollment driver: lets e2e exercise the flow without a real push service. */
    __smartfirePushEnrollment?: PushEnrollment;
  }
}

/**
 * The Devices "This browser" row reads this state and calls `enable` directly from its click.
 * `userId` is the account the page shows, which enabling names to the server; without it enabling
 * uses the signed-in person the app knows, and fails while it knows nobody.
 */
export function usePushEnrollment(
  onEnabled: (list: PushSubscriptionList) => void,
  userId?: number,
): PushEnrollment {
  const [permission, setPermission] = useState<PushPermission>("unsupported");
  const [subscribed, setSubscribed] = useState(false);
  const [endpoint, setEndpoint] = useState<string | null>(null);
  const [staleKey, setStaleKey] = useState(false);
  const [busy, setBusy] = useState(false);
  const running = useRef(false);
  const inspection = useRef(0);

  const refresh = useCallback(() => {
    const revision = ++inspection.current;

    void inspectPush().then(
      (state) => {
        if (revision !== inspection.current) return;

        setPermission(state.permission);
        setSubscribed(state.subscribed);
        setEndpoint(state.endpoint);
        setStaleKey(state.staleKey);
      },
      () => undefined,
    );
  }, []);

  useEffect(() => {
    refresh();

    return () => {
      inspection.current += 1;
    };
  }, [refresh]);

  const enable = useCallback((): Promise<PushEnrollmentOutcome> => {
    if (running.current)
      return Promise.resolve({ kind: "failed", message: "Enrollment is already in progress." });

    running.current = true;
    inspection.current += 1;
    // Start before scheduling React work: requestPermission stays on the click's synchronous path.
    const run = enablePushNotifications(undefined, undefined, userId);

    setBusy(true);

    return run
      .then((outcome) => {
        if (outcome.kind === "enabled") {
          setPermission("granted");
          setSubscribed(true);
          setEndpoint(outcome.endpoint);
          setStaleKey(false);
          onEnabled(outcome.list);
        } else if (outcome.kind !== "failed" || outcome.accountUnknown !== true) {
          // Not knowing the account changed nothing, so there's nothing new to inspect.
          refresh();
        }

        return outcome;
      })
      .finally(() => {
        running.current = false;
        setBusy(false);
      });
  }, [onEnabled, refresh, userId]);

  const enrollment = useMemo<PushEnrollment>(
    () => ({ permission, subscribed, endpoint, staleKey, busy, enable, refresh }),
    [permission, subscribed, endpoint, staleKey, busy, enable, refresh],
  );

  useEffect(() => {
    if (import.meta.env.MODE !== "mock") return;

    window.__smartfirePushEnrollment = enrollment;

    return () => {
      delete window.__smartfirePushEnrollment;
    };
  }, [enrollment]);

  return enrollment;
}
