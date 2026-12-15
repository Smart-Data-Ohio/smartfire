import { Suspense } from "react";
import { lazyForUpdate as lazy } from "../../service-worker/lazy.ts";
import { useCall } from "./call-store.ts";

/** The dock's controls, settings and connection details, loaded once a call is under way. */
const HuddleDockPanel = lazy(() => import("./huddle-dock-panel.tsx"));

export interface HuddleDockProps {
  /** The phone bar over the conversation rather than the sidebar panel. */
  readonly compact?: boolean;
}

/**
 * The huddle dock, Discord's "Voice connected" panel (huddle-dock-panel.tsx): nothing, and
 * nothing loaded, until the viewer joins a call.
 */
export function HuddleDock({ compact = false }: HuddleDockProps) {
  const docked = useCall(
    (state) => state.phase !== "idle" && state.phase !== "prejoin" && state.roomId !== null,
  );

  return docked ? (
    <Suspense fallback={null}>
      <HuddleDockPanel compact={compact} />
    </Suspense>
  ) : null;
}
