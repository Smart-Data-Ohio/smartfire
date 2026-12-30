import { useMatchRoute, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { PHONE_QUERY } from "../../lib/breakpoints.ts";
import {
  type BasePaneView,
  closeStep,
  isPaneShowing,
  paneRoute,
  type RightPaneView,
  selectRightPaneView,
} from "./pane-selection.ts";
import {
  clearRoutePane,
  closeStorage,
  openPane,
  openRoutePane,
  type PaneKind,
  type RoutePaneKind,
  type StorageLocation,
  togglePane,
  useOpenPane,
  useOpenPaneFrom,
  useRoutePaneReturn,
  useStorageLocation,
} from "./pane-store.ts";

/** Which classic side-pane page is currently in the URL. */
function useRoutePane(): RoutePaneKind | null {
  const matchRoute = useMatchRoute();

  if (matchRoute({ to: "/r/$roomId/threads" }) !== false) {
    return "threads";
  }

  if (matchRoute({ to: "/r/$roomId/files" }) !== false) {
    return "files";
  }

  return matchRoute({ to: "/r/$roomId/pins" }) === false ? null : "pins";
}

/** The thread or draft in the URL, else the open side pane: what storage may be covering. */
export function useBasePaneView(): BasePaneView | null {
  const params = useParams({ strict: false });
  const search = useSearch({ strict: false });
  const matchRoute = useMatchRoute();
  const pane = useOpenPane(params.roomId ?? 0);
  const routePane = useRoutePane();

  const drafting = matchRoute({ to: "/r/$roomId/t/new" }) !== false;
  // The notification URL is the room with its header menu open, never under a side pane. Read
  // at render, so the conversation is not inert when the menu mounts and takes focus.
  const notifying = matchRoute({ to: "/r/$roomId/notifications" }) !== false;

  return selectRightPaneView({
    threadId: params.threadId ?? null,
    newThreadParent: drafting ? (search.parent ?? null) : null,
    routePane,
    openPane: notifying ? null : pane,
  });
}

/** The storage to show, if any. Like a side pane, it gives way to the notification URL at once. */
export function useShownStorage(): StorageLocation | null {
  const matchRoute = useMatchRoute();
  const storage = useStorageLocation();

  return matchRoute({ to: "/r/$roomId/notifications" }) === false ? storage : null;
}

const STORAGE_VIEW: RightPaneView = { kind: "storage" };

/** What the right pane shows now: agent storage, else what's under it. */
export function useRightPaneView(): RightPaneView | null {
  const base = useBasePaneView();
  const storage = useShownStorage();

  return storage === null ? base : STORAGE_VIEW;
}

export interface PaneNavigation {
  readonly view: RightPaneView | null;
  /** Opens a thread on top of whatever side pane is open. */
  readonly openThread: (threadId: number, options?: { readonly replace?: boolean }) => void;
  /** Esc and the back button: a thread uncovers the side pane under it; a side pane closes. */
  readonly closeTop: () => void;
  /** The close button: the thread and the side pane both go. */
  readonly closeAll: () => void;
  /** A header button: shows its pane (leaving any thread) or, when it's showing, closes it. */
  readonly toggle: (pane: PaneKind) => void;
  /** A row in a pane (the room's details): opens its pane over this one; Back returns here. */
  readonly push: (pane: PaneKind) => void;
}

/** The persistent room owns URL pane memory; nested pane bodies only navigate. */
export function useRoomPaneLifecycle(roomId: number): void {
  const routePane = useRoutePane();
  const params = useParams({ strict: false });
  const matchRoute = useMatchRoute();
  const drafting = matchRoute({ to: "/r/$roomId/t/new" }) !== false;
  const notifying = matchRoute({ to: "/r/$roomId/notifications" }) !== false;

  // Browser Back and room changes must not leave a URL pane as a local pane on the base room.
  useEffect(() => {
    if (routePane !== null) {
      openRoutePane(roomId, routePane);
    } else if (params.threadId === undefined && !drafting) {
      clearRoutePane();
    }
  }, [params.threadId, drafting, routePane, roomId]);

  // A side pane left open locally (say, opened after Escape and before Back) is hidden at once
  // on the notification URL (see useRightPaneView); this forgets it, so it doesn't reappear when
  // the menu closes.
  useEffect(() => {
    if (notifying) {
      openPane(null);
    }
  }, [notifying]);

  useEffect(() => () => clearRoutePane(roomId), [roomId]);
}

/** The right pane's navigation for one room. */
export function usePaneNavigation(roomId: number): PaneNavigation {
  const navigate = useNavigate();
  const base = useBasePaneView();
  const view = useRightPaneView();
  const routePane = useRoutePane();
  const returnPane = useRoutePaneReturn(roomId);
  const fromPane = useOpenPaneFrom();

  const leaveThread = () => {
    void navigate({ to: "/r/$roomId", params: { roomId } });
  };

  return {
    view,
    openThread: (threadId, options) => {
      closeStorage();

      if (routePane !== null) {
        openRoutePane(roomId, routePane);
      }

      void navigate({
        to: "/r/$roomId/t/$threadId",
        params: { roomId, threadId },
        replace: options?.replace ?? false,
      });
    },
    closeTop: () => {
      const step = closeStep(view);

      if (step === "close-storage") {
        closeStorage();
      } else if (step === "leave-thread") {
        if (returnPane === null) {
          leaveThread();
        } else {
          const to = paneRoute(returnPane);

          if (to !== null) {
            void navigate({ to, params: { roomId } });
          }
        }
      } else if (step === "close-pane") {
        openPane(routePane === null ? fromPane : null);

        if (routePane !== null) {
          leaveThread();
        }
      }
    },
    closeAll: () => {
      closeStorage();
      openPane(null);

      if (routePane !== null || (base !== null && base.kind !== "pane")) {
        leaveThread();
      }
    },
    toggle: (pane) => {
      closeStorage();

      // Under storage it wasn't showing: uncovering it is enough.
      if (view?.kind === "storage" && isPaneShowing(base, pane)) {
        return;
      }

      if (routePane !== null) {
        openPane(null);

        if (isPaneShowing(base, pane)) {
          leaveThread();

          return;
        }

        const to = paneRoute(pane);

        if (to === null) {
          openPane(pane);
          leaveThread();
        } else {
          void navigate({ to, params: { roomId } });
        }

        return;
      }

      if (base !== null && base.kind !== "pane") {
        openPane(pane);
        leaveThread();

        return;
      }

      if (isPaneShowing(base, pane)) {
        openPane(null);
      } else {
        togglePane(pane);
      }
    },
    push: (pane) => {
      closeStorage();
      openPane(pane, base?.kind === "pane" ? base.pane : null);

      if (routePane !== null || (base !== null && base.kind !== "pane")) {
        leaveThread();
      }
    },
  };
}

const OVERLAY_QUERY = "(width < 1100px)";

function useMedia(query: string): boolean {
  const [matches, setMatches] = useState(
    () => "matchMedia" in window && window.matchMedia(query).matches,
  );

  useEffect(() => {
    if (!("matchMedia" in window)) {
      return;
    }

    const media = window.matchMedia(query);
    const onChange = () => setMatches(media.matches);

    onChange();
    media.addEventListener("change", onChange);

    return () => media.removeEventListener("change", onChange);
  }, [query]);

  return matches;
}

/** Phones: the pane covers the conversation as a full-screen page. */
export function usePhoneLayout(): boolean {
  return useMedia(PHONE_QUERY);
}

/** Below 1100 px the pane floats over the conversation instead of taking a column. */
export function useOverlayLayout(): boolean {
  return useMedia(OVERLAY_QUERY);
}
