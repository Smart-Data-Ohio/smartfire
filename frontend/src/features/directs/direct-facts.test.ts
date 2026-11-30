import { describe, expect, it } from "vitest";
import { sidebarRowFixture } from "../../api/testing.ts";
import type { SidebarRow } from "../../store/model.ts";
import { directFacts } from "./direct-facts.ts";
import { addPlan } from "./picker.ts";

const pair = sidebarRowFixture(50, "Grace", "direct", [3]);

const named = (row: SidebarRow): SidebarRow => ({
  ...row,
  room: { ...row.room, name: "Road trip" },
});

describe("directFacts", () => {
  it("is null for a room that isn't a DM", () => {
    expect(directFacts(sidebarRowFixture(51, "general"))).toBeNull();
    expect(directFacts(null)).toBeNull();
  });

  it("falls back to more than one other member, or a name, without the server's flag", () => {
    expect(directFacts(pair)?.groupCapable).toBe(false);
    expect(directFacts(named(pair))?.groupCapable).toBe(true);
    expect(directFacts(sidebarRowFixture(52, "Trio", "direct", [3, 4]))?.groupCapable).toBe(true);
  });

  it("follows the server's flag over the members and name", () => {
    expect(directFacts({ ...named(pair), groupCapable: false })?.groupCapable).toBe(false);
  });

  it("keeps an unnamed two-person imported group DM a group: Rename stays, Add grows it", () => {
    const facts = directFacts({ ...pair, groupCapable: true });

    expect(facts).toMatchObject({ memberIds: [3], name: null, groupCapable: true });
    expect(addPlan(facts?.memberIds ?? [], facts?.groupCapable ?? false, [4])).toEqual({
      kind: "add",
      userIds: [4],
    });
  });
});
