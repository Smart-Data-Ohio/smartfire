import { afterEach, expect, it, vi } from "vitest";
import { userFixture } from "../../../api/testing.ts";
import { composerActions } from "../../../sync/composer-actions.ts";
import { mentionSuggestions } from "./suggestions.ts";

afterEach(() => vi.restoreAllMocks());

it("offers literal group words after matching people, with room and thread hints", async () => {
  vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
    { user: userFixture(14, "Maya"), mentionToken: "<@14>" },
  ]);
  const room = await mentionSuggestions(12, "");
  expect(room.map((row) => row.insert)).toEqual(["<@14>", "@channel", "@here", "@everyone"]);
  expect(room[1]).toMatchObject({ hint: "Notify everyone in this room" });
  const thread = await mentionSuggestions(12, "he", true);
  expect(thread[1]).toMatchObject({
    insert: "@here",
    hint: "Notify this thread's followers who are online",
  });
  expect((await mentionSuggestions(12, "here"))[0]).toMatchObject({ insert: "@here" });
});
