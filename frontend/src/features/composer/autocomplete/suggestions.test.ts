import { afterEach, expect, it, vi } from "vitest";
import { roomDetailFixture, userFixture } from "../../../api/testing.ts";
import { beginRoomRequest } from "../../../store/join-state.ts";
import { mutations } from "../../../store/store.ts";
import { composerActions } from "../../../sync/composer-actions.ts";
import { mentionSuggestions } from "./suggestions.ts";

afterEach(() => vi.restoreAllMocks());

it("offers literal group words after matching people, with room and thread hints", async () => {
  vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
    { user: userFixture(14, "Maya"), mentionToken: "<@14>" },
  ]);
  const room = await mentionSuggestions(12, "");
  expect(room.map((row) => row.insert)).toEqual([
    "<@14>",
    "@channel",
    "@here",
    "@everyone",
    "@agents",
    "@humans",
    "@myagents",
  ]);
  expect(room[1]).toMatchObject({ hint: "Notify everyone in this room" });
  const thread = await mentionSuggestions(12, "he", true);
  expect(thread[1]).toMatchObject({
    insert: "@here",
    hint: "Notify this thread's followers who are online",
  });
  expect((await mentionSuggestions(12, "here"))[0]).toMatchObject({ insert: "@here" });
});

it("leaves @myagents out of a 1:1 with none of yours, and marks an agent tagging brings in", async () => {
  vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
    { user: userFixture(21, "Ember"), mentionToken: "<@21>", joinsOnMention: true },
  ]);

  const detail = roomDetailFixture(31);

  mutations.setRoomDetail(
    { ...detail, dmAgents: { participating: [], addable: [] } },
    beginRoomRequest(),
  );

  const found = await mentionSuggestions(31, "");

  expect(found.map((row) => row.insert)).toEqual([
    "<@21>",
    "@channel",
    "@here",
    "@everyone",
    "@agents",
    "@humans",
  ]);
  expect(found[0]).toMatchObject({ joins: true });
});
