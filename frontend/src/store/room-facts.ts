import type { RoomDetail } from "../gen/RoomDetail.ts";
import type { SidebarRow } from "../gen/SidebarRow.ts";

/**
 * A room's sidebar row and its loaded detail repeat the same header facts. Sync-driven sidebar
 * rows are authoritative for those fields (`row-touches.ts`: preferring sync converges), while
 * direct-room write replies project their returned detail onto the row before sync echoes it.
 * `groupCapable` is optional, so omitting it clears a previous `true` (a group shrunk to a pair).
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
