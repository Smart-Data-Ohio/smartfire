import type { RoomDetail } from "../gen/RoomDetail.ts";
import type { SidebarRow } from "../gen/SidebarRow.ts";

/**
 * A room's sidebar row and its loaded detail repeat the same header facts; whichever is fresher
 * overwrites the other's. `groupCapable` is optional, so a fresher side that omits it clears it
 * (a group shrunk back to a pair) rather than leaving the older `true` behind.
 */
export function detailWithRowFacts(detail: RoomDetail, row: SidebarRow): RoomDetail {
  const { groupCapable: _older, ...rest } = detail;

  return {
    ...rest,
    room: row.room,
    membership: row.membership,
    displayName: row.displayName,
    sidebarDisplayName: row.sidebarDisplayName,
    directMemberIds: row.directMemberIds,
    ...groupCapable(row.groupCapable),
  };
}

/** The sidebar row a fresher room detail implies (its label, avatars and group capability). */
export function rowWithDetailFacts(row: SidebarRow, detail: RoomDetail): SidebarRow {
  const { groupCapable: _older, ...rest } = row;

  return {
    ...rest,
    room: detail.room,
    displayName: detail.displayName,
    sidebarDisplayName: detail.sidebarDisplayName,
    directMemberIds: detail.directMemberIds,
    ...groupCapable(detail.groupCapable),
  };
}

function groupCapable(value: boolean | undefined): { readonly groupCapable?: boolean } {
  return value === undefined ? {} : { groupCapable: value };
}
