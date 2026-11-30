import { describe, expect, it } from "vitest";
import { roomDetailFixture, sidebarRowFixture } from "../api/testing.ts";
import type { RoomDetail, SidebarRow } from "./model.ts";
import { detailWithRowFacts, rowWithDetailFacts } from "./room-facts.ts";

const ROOM = 31;

function groupDetail(directMemberIds: readonly number[]): RoomDetail {
  return { ...roomDetailFixture(ROOM), directMemberIds: [...directMemberIds], groupCapable: true };
}

function directRow(directMemberIds: readonly number[], groupCapable?: boolean): SidebarRow {
  const row = sidebarRowFixture(ROOM, "Grace", "direct", directMemberIds);

  return groupCapable === undefined ? row : { ...row, groupCapable };
}

describe("detailWithRowFacts", () => {
  it("clears groupCapable when a group shrinks to a pair whose row omits it", () => {
    const merged = detailWithRowFacts(groupDetail([3, 4]), directRow([3]));

    expect(merged.directMemberIds).toEqual([3]);
    expect("groupCapable" in merged).toBe(false);
  });

  it("keeps groupCapable for an unnamed two-person group whose row carries it", () => {
    const merged = detailWithRowFacts(groupDetail([3, 4]), directRow([3], true));

    expect(merged).toMatchObject({ directMemberIds: [3], groupCapable: true });
  });
});

describe("rowWithDetailFacts", () => {
  it("clears a row's groupCapable when the fresher detail omits it", () => {
    const { groupCapable: _cleared, ...pair } = groupDetail([3]);
    const merged = rowWithDetailFacts(directRow([3, 4], true), pair);

    expect(merged.directMemberIds).toEqual([3]);
    expect("groupCapable" in merged).toBe(false);
  });

  it("carries the detail's groupCapable onto the row", () => {
    expect(rowWithDetailFacts(directRow([3]), groupDetail([3])).groupCapable).toBe(true);
  });
});
