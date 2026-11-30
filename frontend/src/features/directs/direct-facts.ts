import type { RoomDetail, SidebarRow } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";

/** A DM's members and name as the header knows them (detail first, the sidebar row meanwhile). */
export interface DirectFacts {
  readonly memberIds: readonly number[];
  readonly name: string | null;
  readonly displayName: string;
  /**
   * Whether it grows in place and can be named: the server's flag (an imported group DM stays
   * one with two members and no name), else more than one other member or a name.
   */
  readonly groupCapable: boolean;
}

/** The facts of a DM's detail or sidebar row; null for any other kind of room. */
export function directFacts(source: RoomDetail | SidebarRow | null): DirectFacts | null {
  if (source === null || source.room.kind !== "direct") {
    return null;
  }

  return {
    memberIds: source.directMemberIds,
    name: source.room.name,
    displayName: source.displayName,
    groupCapable:
      source.groupCapable ?? (source.directMemberIds.length > 1 || source.room.name !== null),
  };
}

export function useDirectFacts(roomId: number): DirectFacts | null {
  const detail = useStore((state) => state.rooms[roomId]?.detail ?? null);
  const row = useStore((state) => state.sidebar.rows[roomId] ?? null);

  return directFacts(detail ?? row);
}
