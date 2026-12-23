import { describe, expect, it } from "@effect/vitest";
import { Effect } from "effect";
import { checkGroupMentions } from "./composer-endpoints.ts";
import { FakeApi } from "./testing.ts";

describe("group mention estimates", () => {
  it.effect("takes the server decision and sends the full destination", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const estimate = { kinds: ["channel"], count: 6, confirm: true };
      yield* fake.reply("POST /rooms/12/messages/group_mentions", estimate);
      expect(yield* checkGroupMentions(12, 7, "@channel")).toEqual(estimate);
      expect((yield* fake.requests).at(-1)?.body).toEqual({
        markdownSource: "@channel",
        threadId: 7,
        newThread: null,
        previousMarkdownSource: null,
        reminder: false,
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
  it.effect("rejects malformed answers so the composer asks without a number", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      for (const response of [
        {},
        { kinds: ["here"], count: -1, confirm: false },
        { kinds: ["here"], count: 6 },
      ]) {
        yield* fake.reply("POST /rooms/12/messages/group_mentions", response);
        expect((yield* checkGroupMentions(12, null, "@here").pipe(Effect.flip))._tag).toBe(
          "ServerError",
        );
      }
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
