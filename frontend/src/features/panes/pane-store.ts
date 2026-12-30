import { useStore as useZustand } from "zustand";
import { createStore } from "zustand/vanilla";

/** The right pane's non-thread views. An open thread is in the URL (`/r/$roomId/t/$threadId`). */
export type PaneKind = "members" | "pins" | "files" | "threads" | "doc" | "stage" | "details";

/** The existing side panes that also have classic page mappings. */
export type RoutePaneKind = Extract<PaneKind, "threads" | "files" | "pins">;

type OpenPane =
  | {
      readonly kind: "local";
      readonly pane: PaneKind;
      /** The pane it was opened from (a room's details), which its back button returns to. */
      readonly from: PaneKind | null;
    }
  | { readonly kind: "route"; readonly pane: RoutePaneKind; readonly roomId: number };

/** A file or a folder in an agent's storage; the empty path is the whole folder. */
export interface StorageLocation {
  readonly kind: "file" | "folder";
  readonly agentId: number;
  readonly path: string;
}

interface PaneState {
  readonly open: OpenPane | null;
  /** Agent storage, shown over whatever else is open; closing it uncovers that. */
  readonly storage: StorageLocation | null;
  /** Bumped on each explicit open so clicking the same storage link again reloads it. */
  readonly storageRevision: number;
  /** How many right panes are mounted. Without one, storage opens in a dialog. */
  readonly hosts: number;
}

const paneStore = createStore<PaneState>()(() => ({
  open: null,
  storage: null,
  storageRevision: 0,
  hosts: 0,
}));

/** The local side pane, or a routed list remembered below a thread in this room. */
export function useOpenPane(roomId: number): PaneKind | null {
  return useZustand(paneStore, (state) => {
    const open = state.open;

    return open === null || (open.kind === "route" && open.roomId !== roomId) ? null : open.pane;
  });
}

export function openPane(open: PaneKind | null, from: PaneKind | null = null): void {
  paneStore.setState({ open: open === null ? null : { kind: "local", pane: open, from } });
}

/** The pane the open local pane was opened from, or null. */
export function useOpenPaneFrom(): PaneKind | null {
  return useZustand(paneStore, (state) => (state.open?.kind === "local" ? state.open.from : null));
}

/** Remembers the URL list under a thread, so Back returns to the list's URL too. */
export function openRoutePane(roomId: number, pane: RoutePaneKind): void {
  paneStore.setState({ open: { kind: "route", pane, roomId } });
}

export function useRoutePaneReturn(roomId: number): RoutePaneKind | null {
  return useZustand(paneStore, (state) =>
    state.open?.kind === "route" && state.open.roomId === roomId ? state.open.pane : null,
  );
}

/** Forgets a routed return destination; room cleanup only forgets its own list. */
export function clearRoutePane(roomId?: number): void {
  const open = paneStore.getState().open;

  if (open?.kind === "route" && (roomId === undefined || open.roomId === roomId)) {
    paneStore.setState({ open: null });
  }
}

/** Header buttons toggle their pane. */
export function togglePane(kind: PaneKind): void {
  paneStore.setState((state) => ({
    open: state.open?.pane === kind ? null : { kind: "local", pane: kind, from: null },
  }));
}

export function openStorage(storage: StorageLocation): void {
  paneStore.setState((state) => ({ storage, storageRevision: state.storageRevision + 1 }));
}

export function closeStorage(): void {
  paneStore.setState({ storage: null });
}

export function useStorageLocation(): StorageLocation | null {
  return useZustand(paneStore, (state) => state.storage);
}

export function useStorageRevision(): number {
  return useZustand(paneStore, (state) => state.storageRevision);
}

/** Says a right pane is there to show storage, until the returned cleanup runs. */
export function hostStorage(): () => void {
  paneStore.setState((state) => ({ hosts: state.hosts + 1 }));

  return () => paneStore.setState((state) => ({ hosts: state.hosts - 1 }));
}

export function useStorageHosted(): boolean {
  return useZustand(paneStore, (state) => state.hosts > 0);
}
