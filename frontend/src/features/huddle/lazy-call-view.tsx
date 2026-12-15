import { Suspense } from "react";
import { lazyForUpdate as lazy } from "../../service-worker/lazy.ts";
import { useCall } from "./call-store.ts";
import { callActiveIn, useCallParamCleanup, useCallViewNavigation } from "./call-view-cover.ts";

const CallView = lazy(async () => {
  const module = await import("./call-view.tsx");

  return { default: module.CallView };
});

/** Keeps `call=1` honest while no call is on here, without loading the call view. */
function CallParamCleanup({ roomId }: { readonly roomId: number }) {
  const navigation = useCallViewNavigation();

  useCallParamCleanup(roomId, navigation.close);

  return null;
}

/** `roomId`'s call view, loaded once a call there is on (or coming): until then it never shows. */
export function LazyCallView({ roomId }: { readonly roomId: number }) {
  const active = useCall((state) => callActiveIn(state, roomId));

  return active ? (
    <Suspense fallback={null}>
      <CallView roomId={roomId} />
    </Suspense>
  ) : (
    <CallParamCleanup roomId={roomId} />
  );
}
