import { describe, expect, it } from "@effect/vitest";
import { Effect } from "effect";
import { blocks, createSignInLink, setIgnored } from "./people-endpoints.ts";
import { FakeApi } from "./testing.ts";

describe("personal ignore endpoints", () => {
  it.effect("reads only the viewer's ignore list", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply("GET /blocks", { viewerId: 7, people: [], revision: 0 });
      expect(yield* blocks()).toEqual({ viewerId: 7, people: [], revision: 0 });
      expect((yield* fake.requests).at(-1)?.path).toBe("/blocks");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("uses PUT and DELETE for idempotent ignore changes", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      for (const ignoredByMe of [true, false]) {
        const method = ignoredByMe ? "PUT" : "DELETE";
        yield* fake.reply(`${method} /people/2/block`, {
          viewerId: 7,
          userId: 2,
          ignoredByMe,
          revision: 1,
        });
        expect(yield* setIgnored(2, ignoredByMe)).toEqual({
          viewerId: 7,
          userId: 2,
          ignoredByMe,
          revision: 1,
        });
        expect((yield* fake.requests).at(-1)?.method).toBe(method);
      }
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("a person's sign-in link", () => {
  it.effect("asks for a new link, and marks the write as one never to keep", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      const link = {
        transferUrl: "https://chat.example/session/transfers/t",
        transferQrSvg: "<svg/>",
      };

      yield* fake.reply("POST /people/2/sign_in_link", link);
      expect(yield* createSignInLink(2)).toEqual(link);
      expect((yield* fake.requests).at(-1)).toMatchObject({
        method: "POST",
        path: "/people/2/sign_in_link",
        secret: true,
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
