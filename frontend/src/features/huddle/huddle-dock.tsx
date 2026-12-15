import { Component, type ReactNode, Suspense } from "react";
import { lazyForUpdate as lazy } from "../../service-worker/lazy.ts";
import { IconButton } from "../../ui/icon-button.tsx";
import { LiveStatus } from "../../ui/live-status.tsx";
import { callController } from "./call-controller.ts";
import { useCall } from "./call-store.ts";

export interface HuddleDockProps {
  /** The phone bar over the conversation rather than the sidebar panel. */
  readonly compact?: boolean;
}

/**
 * The dock's minimum, part of the main bundle: the call's status, the microphone and leave. It
 * stands in while the full dock loads, and for good when the dock can't load, so a call is never
 * on without a way to mute or leave it.
 */
export function HuddleDockFallback({ compact = false }: HuddleDockProps) {
  const phase = useCall((state) => state.phase);
  const status = useCall((state) => state.status);
  const canPublish = useCall((state) => state.canPublish);
  const busy = useCall((state) => state.busy.microphone);
  const microphone = useCall((state) => state.snapshot.microphoneEnabled);

  return (
    <section
      className="huddle-dock huddle-dock-fallback"
      data-compact={compact || undefined}
      aria-label="Call"
    >
      <div className="huddle-dock-head">
        <LiveStatus as="span" className="huddle-dock-status">
          {status}
        </LiveStatus>
        <IconButton
          icon={microphone ? "mic" : "mic-off"}
          label={microphone ? "Mute microphone" : "Unmute microphone"}
          size="sm"
          aria-pressed={!microphone}
          disabled={phase !== "connected" || !canPublish || busy}
          onClick={() => void callController.toggleMute()}
        />
        <IconButton
          icon="phone-off"
          label="Leave call"
          size="sm"
          onClick={() => void callController.leave()}
        />
      </div>
    </section>
  );
}

/** Shows the minimal dock in place of a full dock that failed to load or render. */
class DockBoundary extends Component<
  { readonly compact: boolean; readonly children: ReactNode },
  { readonly failed: boolean }
> {
  override state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  override render() {
    return this.state.failed ? (
      <HuddleDockFallback compact={this.props.compact} />
    ) : (
      this.props.children
    );
  }
}

/** The full dock's module: its controls, settings and connection details. */
export type DockPanelLoader = () => Promise<{
  readonly default: (props: HuddleDockProps) => ReactNode;
}>;

/** A dock whose full panel `load` fetches, the minimal dock standing in until it renders. */
export function dockWithPanel(load: DockPanelLoader) {
  const HuddleDockPanel = lazy(load, HuddleDockFallback);

  return function Dock({ compact = false }: HuddleDockProps) {
    const docked = useCall(
      (state) => state.phase !== "idle" && state.phase !== "prejoin" && state.roomId !== null,
    );

    return docked ? (
      <DockBoundary compact={compact}>
        <Suspense fallback={<HuddleDockFallback compact={compact} />}>
          <HuddleDockPanel compact={compact} />
        </Suspense>
      </DockBoundary>
    ) : null;
  };
}

/**
 * The huddle dock, Discord's "Voice connected" panel (huddle-dock-panel.tsx): nothing, and
 * nothing loaded, until the viewer joins a call.
 */
export const HuddleDock = dockWithPanel(() => import("./huddle-dock-panel.tsx"));
