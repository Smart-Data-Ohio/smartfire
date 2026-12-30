import { useLocation } from "@tanstack/react-router";
import { Suspense, useLayoutEffect, useRef, useState } from "react";
import { lazyForUpdate as lazy } from "../../service-worker/lazy.ts";
import { loadForUpdate } from "../../service-worker/update-required.ts";
import { Dialog } from "../../ui/dialog.tsx";
import { closeStorage, useStorageHosted, useStorageLocation } from "./pane-store.ts";

const StoragePane = lazy(async () => {
  const module = await loadForUpdate(() => import("./storage-pane.tsx"));

  return { default: module.StoragePane };
});

/**
 * Agent storage opened away from a room (a saved message, an agent's profile), where there is no
 * right pane to show it. Mounted once by the app shell; going anywhere closes the storage.
 */
export function StorageDialog() {
  const location = useStorageLocation();
  const hosted = useStorageHosted();
  const pathname = useLocation({ select: ({ pathname }) => pathname });
  const lastPath = useRef(pathname);
  const open = location !== null && !hosted;
  // Kept through the exit, so the dialog doesn't go blank as it fades.
  const [shown, setShown] = useState(location);

  if (open && shown !== location) {
    setShown(location);
  }

  useLayoutEffect(() => {
    if (lastPath.current !== pathname) {
      lastPath.current = pathname;
      closeStorage();
    }
  }, [pathname]);

  return (
    <Dialog open={open} onOpenChange={closeStorage} size="lg" title="Storage">
      {shown === null ? null : (
        <Suspense fallback={null}>
          <StoragePane location={shown} dialog />
        </Suspense>
      )}
    </Dialog>
  );
}
